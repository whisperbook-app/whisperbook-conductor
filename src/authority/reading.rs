//! The accepted reading of a book, kept out of its stored state.
//!
//! Up to 1.4.1 the state held the reading as a decoded tree, so every command
//! and every read decoded the whole reading from SQLite, and every command
//! encoded it back, whatever it did. A tree costs about 13 times its bytes:
//! on a 2,390-page PDF (a 25 MB reading) each call took seconds on an
//! emulator. From 1.4.2 the state stores the reading's reference
//! (`reading_book`) and not the reading. The reading's canonical bytes are in
//! the artifact store, where they were accepted, and once per book in the
//! database (`book_readings`), written by the command that accepts them, so a
//! host without a store can still read the book. A command or a read gets
//!
//! - [`ReadingFacts`], what the frequent paths need: the chapters and their
//!   block ids, each block's role and text, the book's languages. They are
//!   parsed from the reading's bytes without building a tree, after the
//!   length and SHA-256 checks, and shared within the process by the
//!   reading's full reference;
//! - the decoded tree, only when it needs it: the same checks on fresh bytes,
//!   then the envelope and canonical checks (with the decoded-JSON cache).
//!
//! The bytes come from the artifact store when the host configured one, and
//! from the database otherwise.
//!
//! A state stored by an earlier version still holds its reading inline. It is
//! read from there, as before, until the next accepted command stores the
//! state again: that command puts the reading's bytes in `book_readings`, when
//! they are by their length and digest the accepted reading's, and only then
//! leaves the reading out of the state.
//!
//! Loading can fail (a missing or altered object). The accessors then answer
//! as if they had no reading and keep the first error; every entry point of
//! the Conductor returns that error instead of its result, and stores nothing.
use crate::{
    artifact::{canonical, digest, ArtifactRef, Store},
    planner::TextRange,
    Error, Result,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{value::RawValue, Map, Value};
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Each block's string id, text and role, in order.
type BlockStrings<'a> = Vec<(Option<&'a str>, Option<&'a str>, Option<&'a str>)>;
/// Facts by the reading's full reference, most recent last.
type FactsCache = Mutex<VecDeque<(ArtifactRef, Arc<ReadingFacts>)>>;

/// Roles whose blocks are not read aloud unless a correction includes them.
const UNSPOKEN: [&str; 3] = ["heading", "note", "furniture"];

/// The database's copy of each book's accepted reading.
pub(crate) const TABLE: &str = "CREATE TABLE IF NOT EXISTS book_readings(book_id TEXT PRIMARY KEY,sha256 TEXT NOT NULL,reading BLOB NOT NULL);";

/// Where a state's reading is read from: the artifact store, else this book's
/// row in the database file.
#[derive(Clone, Default)]
struct Source {
    store: Option<Store>,
    database: Option<(PathBuf, String)>,
}

/// The reading of one book state: where to get it, and what was got of it.
#[derive(Default)]
pub(crate) struct ReadingSlot {
    /// The reading inline, as a state stored by an earlier version holds it.
    legacy: Option<Box<RawValue>>,
    tree: OnceCell<Arc<Value>>,
    facts: OnceCell<Arc<ReadingFacts>>,
    source: Source,
    failure: RefCell<Option<Error>>,
}
impl Clone for ReadingSlot {
    fn clone(&self) -> Self {
        Self {
            legacy: self.legacy.clone(),
            tree: self.tree.clone(),
            facts: self.facts.clone(),
            source: self.source.clone(),
            failure: RefCell::new(None),
        }
    }
}
impl std::fmt::Debug for ReadingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadingSlot")
            .field("inline", &self.legacy.as_ref().map(|r| r.get().len()))
            .field("tree", &self.tree.get().is_some())
            .field("facts", &self.facts.get().is_some())
            .finish()
    }
}
/// Only a reading an earlier version stored inline, and that is not yet in
/// `book_readings`, is written with the state.
impl Serialize for ReadingSlot {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.legacy.serialize(serializer)
    }
}
impl ReadingSlot {
    pub(crate) fn not_inline(&self) -> bool {
        self.legacy.is_none()
    }
}
/// `"reading"` in a stored state: the tree an earlier version kept inline, or
/// null. Its bytes are kept as they are, never decoded here.
pub(crate) fn inline<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<ReadingSlot, D::Error> {
    let legacy = Option::<Box<RawValue>>::deserialize(deserializer)?;
    Ok(ReadingSlot {
        legacy: legacy.filter(|raw| raw.get() != "null"),
        ..ReadingSlot::default()
    })
}

impl ReadingSlot {
    /// Where to read the reading from: `store`, else the row of `book_id` in
    /// the database file `database` (none for an in-memory database).
    pub(crate) fn attach(&mut self, store: Option<&Store>, database: Option<&str>, book_id: &str) {
        self.source = Source {
            store: store.cloned(),
            database: database
                .filter(|path| !path.is_empty())
                .map(|path| (PathBuf::from(path), book_id.to_owned())),
        };
    }
    pub(crate) fn present(&self, reference: Option<&ArtifactRef>) -> bool {
        reference.is_some() || self.legacy.is_some() || self.tree.get().is_some()
    }
    /// A reading just accepted: the tree verified from the store's bytes for
    /// `reference`. Its facts are shared within the process.
    pub(crate) fn accept(&mut self, reference: &ArtifactRef, tree: Value) {
        let facts = Arc::new(ReadingFacts::of_tree(&tree));
        cache_insert(reference.clone(), facts.clone());
        self.legacy = None;
        self.tree = OnceCell::from(Arc::new(tree));
        self.facts = OnceCell::from(facts);
    }
    /// A tree held in memory only, shared with nothing.
    #[cfg(test)]
    pub(crate) fn set(&mut self, tree: Value) {
        self.legacy = None;
        self.tree = OnceCell::from(Arc::new(tree));
        self.facts = OnceCell::new();
    }
    fn fail(&self, error: Error) {
        let mut failure = self.failure.borrow_mut();
        if failure.is_none() {
            *failure = Some(error);
        }
    }
    /// Back to what decoding the stored state gives: the reading not loaded yet, so that the
    /// next use reads and verifies it as a newly decoded state would.
    pub(crate) fn forget_loaded(&mut self) {
        self.tree = OnceCell::new();
        self.facts = OnceCell::new();
        *self.failure.get_mut() = None;
    }
    pub(crate) fn take_failure(&self) -> Option<Error> {
        self.failure.borrow_mut().take()
    }
    /// The tree of the accepted reading, verified by the caller from the
    /// store's bytes in this command; kept for the rest of the command.
    pub(crate) fn give(&self, tree: Arc<Value>) {
        let _ = self.tree.set(tree);
    }
    pub(crate) fn loaded_tree(&self) -> Option<Arc<Value>> {
        self.tree.get().cloned()
    }
    pub(crate) fn tree(&self, reference: Option<&ArtifactRef>) -> Option<Arc<Value>> {
        if let Some(tree) = self.tree.get() {
            return Some(tree.clone());
        }
        let loaded = if let Some(raw) = &self.legacy {
            serde_json::from_str::<Value>(raw.get())
                .map(Arc::new)
                .map_err(Error::from)
        } else {
            self.verified_tree(reference?)
        };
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
        } else if let Some(raw) = &self.legacy {
            match ReadingFacts::of_bytes(raw.get().as_bytes(), None) {
                Some(facts) => Ok(Arc::new(facts)),
                // Not the shape the parse expects: the tree says what it holds.
                None => {
                    let tree = self.tree(reference)?;
                    Ok(Arc::new(ReadingFacts::of_tree(&tree)))
                }
            }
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
    /// The reading's bytes, after the length and SHA-256 checks: from the
    /// store (with its grant check, the reference granting itself), else from
    /// the database's copy.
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
        let connection = rusqlite::Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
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
        crate::artifact::verified_json(reference, &self.bytes(reference)?)
    }
    /// Facts by reference. The first time in a process, the length and
    /// SHA-256 checks on the reading's bytes, then a parse of those bytes;
    /// later, the parse this process made of those exact bytes. (The stored
    /// state held its reading unhashed up to 1.4.1; a reading's facts are part
    /// of the state, not an input.)
    fn shared_facts(&self, reference: &ArtifactRef) -> Result<Arc<ReadingFacts>> {
        if let Some(facts) = cache_get(reference) {
            return Ok(facts);
        }
        let bytes = self.bytes(reference)?;
        let facts = match ReadingFacts::of_bytes(&bytes, Some(reference)) {
            Some(facts) => facts,
            None => {
                // Bytes the parse does not take (or a wrong envelope): the
                // verified decode, with its errors.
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
    /// The bytes the database keeps for the accepted reading `reference`: the
    /// store's, else the canonical bytes of the tree in hand (accepted by
    /// this command, or inline from an earlier version) when they are, by
    /// their length and digest, the reference's. None when neither is.
    pub(crate) fn stored_bytes(&self, reference: &ArtifactRef) -> Option<Vec<u8>> {
        if let Some(store) = &self.source.store {
            if let Ok(bytes) = store.read(reference, std::slice::from_ref(reference)) {
                return Some(bytes);
            }
        }
        let tree = match (self.tree.get(), &self.legacy) {
            (Some(tree), _) => tree.clone(),
            (None, Some(raw)) => Arc::new(serde_json::from_str::<Value>(raw.get()).ok()?),
            (None, None) => return None,
        };
        canonical(&tree).ok().filter(|bytes| {
            bytes.len() as u64 == reference.byte_length && digest(bytes) == reference.sha256
        })
    }
    /// The database keeps the reading: the state no longer needs it inline.
    pub(crate) fn drop_inline(&mut self) {
        self.legacy = None;
    }
    pub(crate) fn inline(&self) -> bool {
        self.legacy.is_some()
    }
    /// The tree, owned, for the full snapshot.
    pub(crate) fn take_tree(&mut self, reference: Option<&ArtifactRef>) -> Option<Value> {
        let tree = self.tree(reference)?;
        self.tree = OnceCell::new();
        Some(Arc::try_unwrap(tree).unwrap_or_else(|tree| (*tree).clone()))
    }
    #[cfg(test)]
    pub(crate) fn tree_mut(&mut self, reference: Option<&ArtifactRef>) -> Option<&mut Value> {
        self.tree(reference)?;
        self.legacy = None;
        self.facts = OnceCell::new();
        self.tree.get_mut().map(Arc::make_mut)
    }
}

/// What the frequent paths read of a reading, without its tree.
#[derive(Debug)]
pub(crate) struct ReadingFacts {
    /// The reading's `schema_version`, `language` and `chapters` members, as
    /// they are (absent ones absent): functions that read only those take it
    /// for the reading.
    outline: Value,
    /// Each block's text and role (string values only), in order; None when
    /// `blocks` is not an array.
    blocks: Option<Vec<BlockFacts>>,
    /// Every block has a string `block_id`.
    ids_are_strings: bool,
    /// Blocks by their string `block_id`, in order.
    by_id: HashMap<Box<str>, Vec<u32>>,
    /// The string block ids each string chapter id lists.
    members: HashMap<Box<str>, HashSet<Box<str>>>,
    /// `language::book_languages` of the reading; None when it fails, and the
    /// tree then gives the error.
    text_languages: Option<BTreeSet<String>>,
}
#[derive(Debug)]
struct BlockFacts {
    text: Option<Box<str>>,
    role: Option<Box<str>>,
}
impl ReadingFacts {
    /// The reference definition, from a decoded reading.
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
    /// The same facts, parsed from the reading's bytes without a tree. None
    /// when the bytes are not the shape the parse expects, or name another
    /// schema than `reference`: the caller then decodes them.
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
        for (key, value) in [
            ("schema_version", lite.schema_version),
            ("language", lite.language),
            ("chapters", lite.chapters),
        ] {
            if let Some(value) = value {
                outline.insert(key.into(), value);
            }
        }
        let outline = Value::Object(outline);
        // `book_languages` reads the book language and, in a version-2
        // reading, each block's text, language and language ranges.
        let text_languages = if outline["schema_version"] == 2 {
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
            crate::language::book_languages(&reading).ok()
        } else {
            crate::language::book_languages(&outline).ok()
        };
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
        for key in ["schema_version", "language", "chapters"] {
            if let Some(value) = reading.get(key) {
                outline.insert(key.into(), value.clone());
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
    /// The reading's `schema_version`, `language` and `chapters`, and nothing
    /// else: for functions that read only those members of a reading.
    pub(crate) fn outline(&self) -> &Value {
        &self.outline
    }
    /// Some chapter with this id lists this block.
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
    /// Some block with this id has a string text whose `range` is `text`.
    pub(crate) fn text_at(&self, block: &str, range: &TextRange, text: &str) -> bool {
        self.with_id(block).any(|b| {
            b.text
                .as_deref()
                .is_some_and(|t| range.slice(t).ok() == Some(text))
        })
    }
    /// The first block with this id, if any, is one read aloud by its role.
    /// None when there is no such block.
    pub(crate) fn first_spoken(&self, block: &str) -> Option<bool> {
        self.with_id(block)
            .next()
            .map(|b| !b.role.as_deref().is_some_and(|r| UNSPOKEN.contains(&r)))
    }
    /// Some block with this id is read aloud by its role.
    pub(crate) fn any_spoken(&self, block: &str) -> bool {
        self.with_id(block)
            .any(|b| !b.role.as_deref().is_some_and(|r| UNSPOKEN.contains(&r)))
    }
    /// What walking the reading's blocks for their ids finds wrong: `blocks`
    /// is not an array, or some block has no string `block_id`.
    pub(crate) fn block_ids_error(&self) -> Option<Error> {
        if self.blocks.is_none() {
            Some(Error::domain("invalid_artifact", "missing reading blocks"))
        } else if !self.ids_are_strings {
            Some(Error::domain("invalid_artifact", "missing block_id"))
        } else {
            None
        }
    }
    /// `language::book_languages` of the reading, when it succeeds.
    pub(crate) fn text_languages(&self) -> Option<&BTreeSet<String>> {
        self.text_languages.as_ref()
    }
}

/// The members of a reading the facts need; every other member is skipped
/// without being decoded.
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
/// A member that is present, null included, as `Some`.
fn present<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// Facts shared within the process, by the reading's full reference: the
/// two most recent readings, from bytes the store verified or a tree it
/// verified when the reading was accepted.
const CACHED_READINGS: usize = 2;
#[cfg(not(test))]
fn cache() -> &'static FactsCache {
    static CACHE: std::sync::OnceLock<FactsCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}
// Tests: one per test thread, so that what a test reads does not depend on the books of
// the tests that run beside it, which would push its reading out of two places.
#[cfg(test)]
thread_local! {
    static TEST_CACHE: &'static FactsCache = Box::leak(Box::new(Mutex::new(VecDeque::new())));
}
#[cfg(test)]
fn cache() -> &'static FactsCache {
    TEST_CACHE.with(|cache| *cache)
}
fn cache_get(reference: &ArtifactRef) -> Option<Arc<ReadingFacts>> {
    // A poisoned optimization never changes a result: parse again.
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

#[cfg(test)]
#[path = "reading_tests.rs"]
mod tests;
