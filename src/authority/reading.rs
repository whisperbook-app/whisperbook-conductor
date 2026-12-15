//! The accepted v2 reading of a book, kept out of `books.state_json` and stored
//! once per book in `book_readings` (plus verified from the CAS store).

use crate::{
    artifact::{canonical, digest, ArtifactRef, Store},
    planner::TextRange,
    Error, Result,
};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

fn once_lock_with<T>(value: T) -> OnceLock<T> {
    let cell = OnceLock::new();
    let _ = cell.set(value);
    cell
}

type BlockStrings<'a> = Vec<(Option<&'a str>, Option<&'a str>, Option<&'a str>)>;
type FactsCache = Mutex<VecDeque<(ArtifactRef, Arc<ReadingFacts>)>>;

const UNSPOKEN: [&str; 3] = ["heading", "note", "furniture"];

#[derive(Clone, Default)]
struct Source {
    store: Option<Store>,
    database: Option<(PathBuf, String)>,
}

/// Lazy verified reading handle attached to `BookState` (never serialized into `state_json`).
#[derive(Default)]
pub(crate) struct ReadingSlot {
    tree: OnceLock<Arc<Value>>,
    facts: OnceLock<Arc<ReadingFacts>>,
    source: Source,
    failure: Mutex<Option<Error>>,
}

impl Clone for ReadingSlot {
    fn clone(&self) -> Self {
        Self {
            tree: self
                .tree
                .get()
                .cloned()
                .map(once_lock_with)
                .unwrap_or_default(),
            facts: self
                .facts
                .get()
                .cloned()
                .map(once_lock_with)
                .unwrap_or_default(),
            source: self.source.clone(),
            failure: Mutex::new(None),
        }
    }
}

impl std::fmt::Debug for ReadingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadingSlot")
            .field("tree", &self.tree.get().is_some())
            .field("facts", &self.facts.get().is_some())
            .finish()
    }
}

impl ReadingSlot {
    pub(crate) fn attach(&mut self, store: Option<&Store>, database: Option<&str>, book_id: &str) {
        self.source = Source {
            store: store.cloned(),
            database: database
                .filter(|path| !path.is_empty())
                .map(|path| (PathBuf::from(path), book_id.to_owned())),
        };
    }

    pub(crate) fn present(&self, reference: Option<&ArtifactRef>) -> bool {
        reference.is_some() || self.tree.get().is_some()
    }

    pub(crate) fn accept(&mut self, reference: &ArtifactRef, tree: Value) {
        let facts = Arc::new(ReadingFacts::of_tree(&tree));
        cache_insert(reference.clone(), facts.clone());
        self.tree = once_lock_with(Arc::new(tree));
        self.facts = once_lock_with(facts);
    }

    fn fail(&self, error: Error) {
        let mut failure = self.failure.lock().unwrap_or_else(|e| e.into_inner());
        if failure.is_none() {
            *failure = Some(error);
        }
    }

    pub(crate) fn take_failure(&self) -> Option<Error> {
        self.failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn tree(&self, reference: Option<&ArtifactRef>) -> Option<Arc<Value>> {
        if let Some(tree) = self.tree.get() {
            return Some(tree.clone());
        }
        let loaded = self.verified_tree(reference?);
        match loaded {
            Ok(tree) => Some(self.tree.get_or_init(|| tree).clone()),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }

    pub(crate) fn facts(&self, reference: Option<&ArtifactRef>) -> Option<Arc<ReadingFacts>> {
        if let Some(facts) = self.facts.get() {
            return Some(facts.clone());
        }
        let loaded = if let Some(tree) = self.tree.get() {
            Ok(Arc::new(ReadingFacts::of_tree(tree)))
        } else {
            self.shared_facts(reference?)
        };
        match loaded {
            Ok(facts) => Some(self.facts.get_or_init(|| facts).clone()),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }

    fn bytes(&self, reference: &ArtifactRef) -> Result<Vec<u8>> {
        if reference.media_type != "application/json" {
            return Err(Error::domain("invalid_artifact", "expected JSON"));
        }
        if let Some(store) = &self.source.store {
            return store.read(reference, std::slice::from_ref(reference));
        }
        let Some((path, book_id)) = &self.source.database else {
            return Err(Error::domain(
                "artifact_store_required",
                "configure host-local artifact store",
            ));
        };
        let (conn_arc, _) = super::pool::acquire(path)?;
        let connection = conn_arc.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = connection
            .query_row(
                "SELECT reading FROM book_readings WHERE book_id=?1 AND sha256=?2",
                [book_id, &reference.sha256],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()?
            .ok_or_else(|| Error::domain("artifact_integrity", reference.sha256.clone()))?;
        if bytes.len() as u64 != reference.byte_length || digest(&bytes) != reference.sha256 {
            return Err(Error::domain(
                "artifact_integrity",
                reference.sha256.clone(),
            ));
        }
        Ok(bytes)
    }

    fn verified_tree(&self, reference: &ArtifactRef) -> Result<Arc<Value>> {
        if let Some(store) = &self.source.store {
            return store.json_shared(reference, std::slice::from_ref(reference));
        }
        crate::artifact::verified_json(reference, &self.bytes(reference)?)
    }

    fn shared_facts(&self, reference: &ArtifactRef) -> Result<Arc<ReadingFacts>> {
        if let Some(facts) = cache_get(reference) {
            return Ok(facts);
        }
        let bytes = self.bytes(reference)?;
        let facts = match ReadingFacts::of_bytes(&bytes, Some(reference)) {
            Some(facts) => facts,
            None => {
                let tree = crate::artifact::verified_json(reference, &bytes)?;
                drop(bytes);
                let facts = ReadingFacts::of_tree(&tree);
                let _ = self.tree.set(tree);
                facts
            }
        };
        let facts = Arc::new(facts);
        cache_insert(reference.clone(), facts.clone());
        Ok(facts)
    }

    pub(crate) fn stored_bytes(&self, reference: &ArtifactRef) -> Option<Vec<u8>> {
        if let Some(store) = &self.source.store {
            if let Ok(bytes) = store.read(reference, std::slice::from_ref(reference)) {
                return Some(bytes);
            }
        }
        let tree = self.tree.get()?;
        canonical(tree).ok().filter(|bytes| {
            bytes.len() as u64 == reference.byte_length && digest(bytes) == reference.sha256
        })
    }

    pub(crate) fn take_tree(&mut self, reference: Option<&ArtifactRef>) -> Option<Value> {
        let tree = self.tree(reference)?;
        self.tree = OnceLock::new();
        Some(Arc::try_unwrap(tree).unwrap_or_else(|tree| (*tree).clone()))
    }
}

/// Lightweight indexed facts extracted from a v2 `reading_book`.
#[derive(Debug)]
pub(crate) struct ReadingFacts {
    outline: Value,
    blocks: Option<Vec<BlockFacts>>,
    ids_are_strings: bool,
    by_id: HashMap<Box<str>, Vec<u32>>,
    members: HashMap<Box<str>, HashSet<Box<str>>>,
    text_languages: Option<BTreeSet<String>>,
}

#[derive(Debug)]
struct BlockFacts {
    text: Option<Box<str>>,
    role: Option<Box<str>>,
}

impl ReadingFacts {
    pub(crate) fn of_tree(reading: &Value) -> Self {
        let blocks = reading["blocks"].as_array().map(|blocks| {
            blocks
                .iter()
                .map(|b| {
                    (
                        b["block_id"].as_str(),
                        b["text"].as_str(),
                        b["role"].as_str(),
                    )
                })
                .collect::<Vec<_>>()
        });
        Self::build(
            reading,
            blocks,
            crate::language::book_languages(reading).ok(),
        )
    }

    fn of_bytes(bytes: &[u8], reference: Option<&ArtifactRef>) -> Option<Self> {
        let lite: LiteReading = serde_json::from_slice(bytes).ok()?;
        if let Some(reference) = reference {
            if lite.schema_id != reference.schema_id
                || lite.schema_version.as_ref().and_then(Value::as_u64)
                    != Some(u64::from(reference.schema_version))
            {
                return None;
            }
        }
        let mut outline = Map::new();
        for (k, value) in [
            ("schema_version", lite.schema_version),
            ("language", lite.language),
            ("chapters", lite.chapters),
        ] {
            if let Some(value) = value {
                outline.insert(k.into(), value);
            }
        }
        let outline = Value::Object(outline);
        let mut reading = outline.clone();
        reading["blocks"] = match &lite.blocks {
            Some(blocks) => Value::Array(
                blocks
                    .iter()
                    .map(|b| {
                        let mut block = Map::new();
                        if let Some(text) = &b.text {
                            block.insert("text".into(), text.clone());
                        }
                        if let Some(language) = &b.language {
                            block.insert("language".into(), language.clone());
                        }
                        if let Some(ranges) = &b.language_ranges {
                            block.insert("language_ranges".into(), ranges.clone());
                        }
                        Value::Object(block)
                    })
                    .collect(),
            ),
            None => Value::Null,
        };
        let text_languages = crate::language::book_languages(&reading).ok();
        fn string(v: &Option<Value>) -> Option<&str> {
            v.as_ref().and_then(Value::as_str)
        }
        let blocks = lite.blocks.as_ref().map(|blocks| {
            blocks
                .iter()
                .map(|b| (string(&b.block_id), string(&b.text), string(&b.role)))
                .collect::<Vec<_>>()
        });
        Some(Self::build_outline(outline, blocks, text_languages))
    }

    fn build(
        reading: &Value,
        blocks: Option<BlockStrings<'_>>,
        text_languages: Option<BTreeSet<String>>,
    ) -> Self {
        let mut outline = Map::new();
        for k in ["schema_version", "language", "chapters"] {
            if let Some(value) = reading.get(k) {
                outline.insert(k.into(), value.clone());
            }
        }
        Self::build_outline(Value::Object(outline), blocks, text_languages)
    }

    fn build_outline(
        outline: Value,
        blocks: Option<BlockStrings<'_>>,
        text_languages: Option<BTreeSet<String>>,
    ) -> Self {
        let mut by_id: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        let ids_are_strings = blocks
            .as_ref()
            .is_some_and(|blocks| blocks.iter().all(|(id, _, _)| id.is_some()));
        let blocks = blocks.map(|blocks| {
            blocks
                .into_iter()
                .enumerate()
                .map(|(i, (id, text, role))| {
                    if let Some(id) = id {
                        by_id.entry(id.into()).or_default().push(i as u32);
                    }
                    BlockFacts {
                        text: text.map(Into::into),
                        role: role.map(Into::into),
                    }
                })
                .collect()
        });
        let mut members: HashMap<Box<str>, HashSet<Box<str>>> = HashMap::new();
        for c in outline["chapters"].as_array().into_iter().flatten() {
            let Some(id) = c["chapter_id"].as_str() else {
                continue;
            };
            let set = members.entry(id.into()).or_default();
            for b in c["block_ids"].as_array().into_iter().flatten() {
                if let Some(b) = b.as_str() {
                    set.insert(b.into());
                }
            }
        }
        Self {
            outline,
            blocks,
            ids_are_strings,
            by_id,
            members,
            text_languages,
        }
    }

    pub(crate) fn outline(&self) -> &Value {
        &self.outline
    }

    pub(crate) fn in_chapter(&self, chapter: &str, block: &str) -> bool {
        self.members
            .get(chapter)
            .is_some_and(|blocks| blocks.contains(block))
    }

    fn with_id(&self, block: &str) -> impl Iterator<Item = &BlockFacts> {
        let blocks = self.blocks.as_deref().unwrap_or_default();
        self.by_id
            .get(block)
            .into_iter()
            .flatten()
            .map(move |&i| &blocks[i as usize])
    }

    pub(crate) fn text_at(&self, block: &str, range: &TextRange, text: &str) -> bool {
        self.with_id(block).any(|b| {
            b.text
                .as_deref()
                .is_some_and(|t| range.slice(t).ok() == Some(text))
        })
    }

    pub(crate) fn first_spoken(&self, block: &str) -> Option<bool> {
        self.with_id(block)
            .next()
            .map(|b| !b.role.as_deref().is_some_and(|r| UNSPOKEN.contains(&r)))
    }

    pub(crate) fn any_spoken(&self, block: &str) -> bool {
        self.with_id(block)
            .any(|b| !b.role.as_deref().is_some_and(|r| UNSPOKEN.contains(&r)))
    }

    pub(crate) fn block_ids_error(&self) -> Option<Error> {
        if self.blocks.is_none() {
            Some(Error::domain("invalid_artifact", "missing reading blocks"))
        } else if !self.ids_are_strings {
            Some(Error::domain("invalid_artifact", "missing block_id"))
        } else {
            None
        }
    }

    pub(crate) fn text_languages(&self) -> Option<&BTreeSet<String>> {
        self.text_languages.as_ref()
    }
}

#[derive(Deserialize)]
struct LiteReading {
    schema_id: String,
    #[serde(default, deserialize_with = "present")]
    schema_version: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    language: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    chapters: Option<Value>,
    #[serde(default)]
    blocks: Option<Vec<LiteBlock>>,
}

#[derive(Deserialize)]
struct LiteBlock {
    #[serde(default, deserialize_with = "present")]
    block_id: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    text: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    role: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    language: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    language_ranges: Option<Value>,
}

fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

const CACHED_READINGS: usize = 4;

fn cache() -> &'static FactsCache {
    static CACHE: OnceLock<FactsCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn cache_get(reference: &ArtifactRef) -> Option<Arc<ReadingFacts>> {
    let cache = cache().lock().ok()?;
    cache
        .iter()
        .find(|(known, _)| known == reference)
        .map(|(_, facts)| facts.clone())
}

fn cache_insert(reference: ArtifactRef, facts: Arc<ReadingFacts>) {
    if let Ok(mut cache) = cache().lock() {
        cache.retain(|(known, _)| *known != reference);
        cache.push_back((reference, facts));
        while cache.len() > CACHED_READINGS {
            cache.pop_front();
        }
    }
}
