//! Context-free decoded content or canonical-byte proofs. Store::json_shared and
//! Store::json_refs always authorize and hash fresh bytes before consulting this
//! process cache.
use super::{owned_value_bytes, ArtifactRef};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};

const LIMIT: usize = 128 * 1024 * 1024;
struct Entry {
    value: Option<Arc<Value>>,
    bytes: usize,
}
pub(super) enum Hit {
    Decoded(Arc<Value>),
    Canonical,
}
pub(super) struct Cache {
    entries: BTreeMap<ArtifactRef, Entry>,
    order: VecDeque<ArtifactRef>,
    bytes: usize,
    limit: usize,
}
impl Cache {
    fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            limit,
        }
    }
    fn get(&self, r: &ArtifactRef) -> Option<Hit> {
        self.entries.get(r).map(|e| match &e.value {
            Some(value) => Hit::Decoded(value.clone()),
            None => Hit::Canonical,
        })
    }
    fn insert(&mut self, r: ArtifactRef, value: Option<Arc<Value>>) {
        if self.limit == 0 || self.entries.contains_key(&r) {
            return;
        }
        let key_bytes = std::mem::size_of::<ArtifactRef>()
            .saturating_add(r.schema_id.capacity())
            .saturating_add(r.sha256.capacity())
            .saturating_add(r.media_type.capacity())
            .saturating_mul(2)
            .saturating_add(1024);
        if key_bytes > self.limit {
            return;
        }
        let (value, bytes) = match value {
            Some(value) => {
                let owned_bytes = owned_value_bytes(&value).saturating_add(key_bytes);
                if owned_bytes <= self.limit {
                    (Some(value), owned_bytes)
                } else {
                    // Keep only the completed context-free proof, never an oversized DOM.
                    (None, key_bytes)
                }
            }
            None => (None, key_bytes),
        };
        while self.bytes.saturating_add(bytes) > self.limit {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&old) {
                self.bytes -= entry.bytes;
            }
        }
        self.bytes += bytes;
        self.order.push_back(r.clone());
        self.entries.insert(r, Entry { value, bytes });
    }
}
fn process_cache() -> Arc<Mutex<Cache>> {
    static CACHE: OnceLock<Arc<Mutex<Cache>>> = OnceLock::new();
    #[cfg(test)]
    if let Some(cache) = TEST_CACHE.with(|c| c.borrow().clone()) {
        return cache;
    }
    CACHE
        .get_or_init(|| Arc::new(Mutex::new(Cache::new(LIMIT))))
        .clone()
}
pub(super) fn get(r: &ArtifactRef) -> Option<Hit> {
    // A poisoned/unavailable optimization must never change input validity.
    process_cache().lock().ok()?.get(r)
}
pub(super) fn insert(r: ArtifactRef, value: Arc<Value>) {
    if let Ok(mut cache) = process_cache().lock() {
        cache.insert(r, Some(value));
    }
}
/// Record only the proof: these exact bytes are canonical and carry the
/// reference's schema envelope. A decoded value already cached is kept.
pub(super) fn prove(r: ArtifactRef) {
    if let Ok(mut cache) = process_cache().lock() {
        cache.insert(r, None);
    }
}

#[cfg(test)]
thread_local! {
    static TEST_CACHE:std::cell::RefCell<Option<Arc<Mutex<Cache>>>>=const{std::cell::RefCell::new(None)};
}
#[cfg(test)]
pub(crate) struct TestScope {
    previous: Option<Arc<Mutex<Cache>>>,
    cache: Arc<Mutex<Cache>>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
#[cfg(test)]
impl TestScope {
    pub(crate) fn new(limit: usize) -> Self {
        let cache = Arc::new(Mutex::new(Cache::new(limit)));
        let previous = TEST_CACHE.with(|slot| slot.replace(Some(cache.clone())));
        Self {
            previous,
            cache,
            _thread: std::marker::PhantomData,
        }
    }
    pub(crate) fn bytes(&self) -> usize {
        self.cache.lock().unwrap().bytes
    }
    pub(crate) fn contains(&self, r: &ArtifactRef) -> bool {
        self.cache.lock().unwrap().entries.contains_key(r)
    }
    pub(crate) fn has_value(&self, r: &ArtifactRef) -> bool {
        self.cache
            .lock()
            .unwrap()
            .entries
            .get(r)
            .is_some_and(|e| e.value.is_some())
    }
}
#[cfg(test)]
impl Drop for TestScope {
    fn drop(&mut self) {
        TEST_CACHE.with(|slot| slot.replace(self.previous.take()));
    }
}

#[cfg(test)]
#[path = "decoded_json_tests.rs"]
mod tests;
