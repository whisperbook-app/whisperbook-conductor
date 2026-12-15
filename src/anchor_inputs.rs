//! Command-scoped verified & indexed inputs for character identity and anchor resolution.

use super::*;
use std::{
    collections::{HashMap, VecDeque},
    ops::Deref,
    sync::Arc,
};

type IdIndex = HashMap<String, Vec<usize>>;

fn build_index(value: &Value, array: &str, key_field: &str) -> IdIndex {
    let mut result = IdIndex::new();
    if let Some(rows) = value[array].as_array() {
        for (position, row) in rows.iter().enumerate() {
            if let Some(id) = row[key_field].as_str() {
                result.entry(id.to_owned()).or_default().push(position);
            }
        }
    }
    result
}

fn index_bytes(index: &IdIndex) -> usize {
    1024 + index
        .iter()
        .map(|(k, rows)| 128 + k.capacity() + rows.capacity() * std::mem::size_of::<usize>())
        .sum::<usize>()
}

pub(super) struct IndexedJson {
    value: Arc<Value>,
    mentions: IdIndex,
    blocks: IdIndex,
    maps: IdIndex,
}

impl Deref for IndexedJson {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.value
    }
}

impl IndexedJson {
    pub(super) fn new(value: Arc<Value>) -> Self {
        Self {
            mentions: build_index(&value, "mentions", "mention_id"),
            blocks: build_index(&value, "blocks", "block_id"),
            maps: build_index(&value, "source_map", "block_id"),
            value,
        }
    }

    fn find<'a>(
        &'a self,
        array: &str,
        key_field: &str,
        index: &IdIndex,
        id: &Value,
    ) -> Result<Option<&'a Value>> {
        let rows = arr(&self.value, array)?;
        if let Some(id) = id.as_str() {
            Ok(index
                .get(id)
                .and_then(|positions| positions.first())
                .map(|&position| &rows[position]))
        } else {
            Ok(rows.iter().find(|row| row[key_field] == *id))
        }
    }

    pub(super) fn mention(&self, id: &Value) -> Result<Option<&Value>> {
        self.find("mentions", "mention_id", &self.mentions, id)
    }

    pub(super) fn block(&self, id: &Value) -> Result<Option<&Value>> {
        self.find("blocks", "block_id", &self.blocks, id)
    }

    pub(super) fn maps<'a>(&'a self, block: &str) -> Result<impl Iterator<Item = &'a Value>> {
        let rows = arr(&self.value, "source_map")?;
        Ok(self
            .maps
            .get(block)
            .into_iter()
            .flatten()
            .map(move |&position| &rows[position]))
    }

    fn index_bytes(&self) -> usize {
        index_bytes(&self.mentions) + index_bytes(&self.blocks) + index_bytes(&self.maps)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum CacheKey {
    Json(ArtifactRef),
    Text(ArtifactRef),
}

enum Input {
    Json(Arc<IndexedJson>),
    Text(Arc<String>),
}

struct Entry {
    input: Input,
    bytes: usize,
}

pub(super) struct AnchorInputs<'a> {
    store: &'a Store,
    entries: HashMap<CacheKey, Entry>,
    order: VecDeque<CacheKey>,
    cached_bytes: usize,
    limit: usize,
}

impl<'a> AnchorInputs<'a> {
    pub(super) fn new(store: &'a Store) -> Self {
        Self {
            store,
            entries: HashMap::new(),
            order: VecDeque::new(),
            cached_bytes: 0,
            limit: 32 * 1024 * 1024,
        }
    }

    fn insert(&mut self, key: CacheKey, input: Input, bytes: usize) {
        let bytes = bytes.saturating_add(1024);
        if bytes > self.limit {
            return;
        }
        while self.cached_bytes.saturating_add(bytes) > self.limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.cached_bytes = self.cached_bytes.saturating_sub(entry.bytes);
            }
        }
        self.cached_bytes += bytes;
        self.order.push_back(key.clone());
        self.entries.insert(key, Entry { input, bytes });
    }

    pub(super) fn json(&mut self, r: &ArtifactRef) -> Result<Arc<IndexedJson>> {
        let key = CacheKey::Json(r.clone());
        if let Some(Entry {
            input: Input::Json(value),
            ..
        }) = self.entries.get(&key)
        {
            return Ok(value.clone());
        }
        let doc = self.store.json_shared(r, std::slice::from_ref(r))?;
        let value = Arc::new(IndexedJson::new(doc));
        let bytes = (r.byte_length as usize).saturating_add(value.index_bytes());
        self.insert(key, Input::Json(value.clone()), bytes);
        Ok(value)
    }

    pub(super) fn text(
        &mut self,
        r: &ArtifactRef,
        code: &str,
        message: &str,
    ) -> Result<Arc<String>> {
        let key = CacheKey::Text(r.clone());
        if let Some(Entry {
            input: Input::Text(value),
            ..
        }) = self.entries.get(&key)
        {
            return Ok(value.clone());
        }
        let bytes = self.store.read(r, std::slice::from_ref(r))?;
        let text = Arc::new(String::from_utf8(bytes).map_err(|_| Error::domain(code, message))?);
        self.insert(key, Input::Text(text.clone()), text.capacity());
        Ok(text)
    }
}
