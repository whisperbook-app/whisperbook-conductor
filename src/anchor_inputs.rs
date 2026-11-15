//! Immutable verified inputs owned only by one command pass and read through `register::Docs`.
use super::*;
use std::{collections::VecDeque, ops::Deref, sync::Arc};

type IdIndex = BTreeMap<String, Vec<usize>>;
fn index(value: &Value, array: &str, key: &str) -> IdIndex {
    let mut result = IdIndex::new();
    if let Some(rows) = value[array].as_array() {
        for (position, row) in rows.iter().enumerate() {
            if let Some(id) = row[key].as_str() {
                result.entry(id.to_owned()).or_default().push(position);
            }
        }
    }
    result
}
fn index_bytes(index: &IdIndex) -> usize {
    // BTree node slack/pointers, key storage and vector capacities. A small
    // root-node allowance also covers singleton indexes conservatively.
    1024 + index
        .iter()
        .map(|(key, rows)| 128 + key.capacity() + rows.capacity() * std::mem::size_of::<usize>())
        .sum::<usize>()
}
pub(super) struct IndexedJson<'a> {
    value: crate::artifact::VerifiedJson<'a>,
    mentions: IdIndex,
    blocks: IdIndex,
    maps: IdIndex,
}
impl Deref for IndexedJson<'_> {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.value
    }
}
impl<'input> IndexedJson<'input> {
    pub(super) fn new(value: crate::artifact::VerifiedJson<'input>) -> Self {
        Self {
            mentions: index(&value, "mentions", "mention_id"),
            blocks: index(&value, "blocks", "block_id"),
            maps: index(&value, "source_map", "block_id"),
            value,
        }
    }
    fn find<'a>(
        &'a self,
        array: &str,
        key: &str,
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
            // Preserve the original Value equality and first-match behavior
            // for malformed/non-string IDs instead of inventing new errors.
            Ok(rows.iter().find(|row| row[key] == *id))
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
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Json(ArtifactRef),
    Text(ArtifactRef),
}
enum Input<'a> {
    Json(Arc<IndexedJson<'a>>),
    Text(Arc<String>),
}
struct Entry<'a> {
    input: Input<'a>,
    bytes: usize,
}
pub(super) struct AnchorInputs<'a> {
    store: &'a Store,
    entries: BTreeMap<Key, Entry<'a>>,
    order: VecDeque<Key>,
    cached_bytes: usize,
    limit: usize,
    seed: Option<(&'a ArtifactRef, &'a Value)>,
}
impl<'a> AnchorInputs<'a> {
    #[cfg(test)]
    pub(super) fn new(store: &'a Store) -> Self {
        Self::seeded(store, None)
    }
    pub(super) fn seeded(store: &'a Store, seed: Option<(&'a ArtifactRef, &'a Value)>) -> Self {
        Self {
            store,
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            cached_bytes: 0,
            limit: 128 * 1024 * 1024,
            seed,
        }
    }
    fn insert(&mut self, key: Key, input: Input<'a>, bytes: usize) {
        // Count serialized JSON (or text capacity), indexes, two owned keys
        // and conservative cache metadata. Large inputs remain valid: bypass
        // or oldest-entry eviction affects reuse only, never authorization.
        let r = match &key {
            Key::Json(r) | Key::Text(r) => r,
        };
        let bytes = bytes.saturating_add(
            2 * (std::mem::size_of::<ArtifactRef>()
                + r.schema_id.capacity()
                + r.sha256.capacity()
                + r.media_type.capacity())
                + 1024,
        );
        if bytes > self.limit {
            return;
        }
        while self.cached_bytes + bytes > self.limit {
            let oldest = self.order.pop_front().expect("cache bytes have an entry");
            if let Some(entry) = self.entries.remove(&oldest) {
                self.cached_bytes -= entry.bytes;
            }
        }
        self.cached_bytes += bytes;
        self.order.push_back(key.clone());
        self.entries.insert(key, Entry { input, bytes });
    }
    pub(super) fn json(&mut self, r: &ArtifactRef) -> Result<Arc<IndexedJson<'a>>> {
        let key = Key::Json(r.clone());
        if let Some(Entry {
            input: Input::Json(value),
            ..
        }) = self.entries.get(&key)
        {
            return Ok(value.clone());
        }
        // Only completed byte/hash/envelope/JCS verification is reusable. Full
        // ArtifactRef keys preserve schema/media/length alias checks.
        let value = Arc::new(IndexedJson::new(self.store.json_seeded(
            r,
            std::slice::from_ref(r),
            self.seed,
        )?));
        let document_bytes = if matches!(value.value, crate::artifact::VerifiedJson::Borrowed(_)) {
            0
        } else {
            r.byte_length as usize
        };
        self.insert(
            key,
            Input::Json(value.clone()),
            document_bytes.saturating_add(value.index_bytes()),
        );
        Ok(value)
    }
    pub(super) fn text(
        &mut self,
        r: &ArtifactRef,
        code: &str,
        message: &str,
    ) -> Result<Arc<String>> {
        let key = Key::Text(r.clone());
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
    #[cfg(test)]
    pub(super) fn set_limit(&mut self, bytes: usize) {
        self.limit = bytes;
        self.entries.clear();
        self.order.clear();
        self.cached_bytes = 0;
    }
    #[cfg(test)]
    pub(super) fn cached_bytes(&self) -> usize {
        self.cached_bytes
    }
}
