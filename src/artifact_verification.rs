//! One command's verified artifact graph. Full-reference keys preserve grant
//! and envelope checks; only future supplied roots may retain a bounded DOM.
use super::{owned_value_bytes, ArtifactRef, Result, Store};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const ROOT_CACHE_BYTES: usize = 128 * 1024 * 1024;
struct CachedRoot {
    value: Value,
    bytes: usize,
}
pub(crate) struct VerificationSession<'a> {
    store: &'a Store,
    grants: &'a [ArtifactRef],
    future_roots: BTreeSet<ArtifactRef>,
    visiting: BTreeSet<ArtifactRef>,
    verified: BTreeSet<ArtifactRef>,
    roots: BTreeMap<ArtifactRef, CachedRoot>,
    order: VecDeque<ArtifactRef>,
    cached_bytes: usize,
    limit: usize,
    seed: Option<(&'a ArtifactRef, &'a Value)>,
}
impl<'a> VerificationSession<'a> {
    #[cfg(test)]
    pub(crate) fn new(store: &'a Store, grants: &'a [ArtifactRef], roots: &[ArtifactRef]) -> Self {
        Self::seeded(store, grants, roots, None)
    }
    pub(crate) fn seeded(
        store: &'a Store,
        grants: &'a [ArtifactRef],
        roots: &[ArtifactRef],
        seed: Option<(&'a ArtifactRef, &'a Value)>,
    ) -> Self {
        Self {
            store,
            grants,
            future_roots: roots.iter().cloned().collect(),
            visiting: BTreeSet::new(),
            verified: BTreeSet::new(),
            roots: BTreeMap::new(),
            order: VecDeque::new(),
            cached_bytes: 0,
            limit: ROOT_CACHE_BYTES,
            seed,
        }
    }
    pub(crate) fn root(&mut self, reference: &ArtifactRef) -> Result<Value> {
        if let Some(cached) = self.roots.remove(reference) {
            self.cached_bytes -= cached.bytes;
            self.order.retain(|r| r != reference);
            self.future_roots.remove(reference);
            return Ok(cached.value);
        }
        // A cache bypass/eviction rechecks the exact root bytes. The already
        // completed dependency graph remains verified within this command.
        let value = self.store.json(reference, self.grants)?;
        if !self.verified.contains(reference) {
            self.visiting.insert(reference.clone());
            let outcome = self.value(&value);
            self.visiting.remove(reference);
            outcome?;
            self.verified.insert(reference.clone());
        }
        self.future_roots.remove(reference);
        Ok(value)
    }
    pub(crate) fn closure(&mut self, value: &Value) -> Result<()> {
        self.value(value)
    }
    fn value(&mut self, value: &Value) -> Result<()> {
        match value {
            Value::Object(map) if map.contains_key("sha256") && map.contains_key("schema_id") => {
                let reference: ArtifactRef = serde_json::from_value(value.clone())?;
                self.reference(&reference)?;
            }
            Value::Object(map) => {
                for value in map.values() {
                    self.value(value)?;
                }
            }
            Value::Array(values) => {
                for value in values {
                    self.value(value)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn reference(&mut self, reference: &ArtifactRef) -> Result<()> {
        if self.verified.contains(reference) || self.visiting.contains(reference) {
            return Ok(());
        }
        self.visiting.insert(reference.clone());
        let outcome: Result<()> = (|| {
            if reference.media_type == "application/json" {
                let value = self.store.json_seeded(reference, self.grants, self.seed)?;
                self.value(&value)?;
                if self.future_roots.contains(reference) {
                    self.cache(reference.clone(), &value);
                }
            } else {
                self.store.read(reference, self.grants)?;
            }
            Ok(())
        })();
        self.visiting.remove(reference);
        outcome?;
        self.verified.insert(reference.clone());
        Ok(())
    }
    fn cache(&mut self, reference: ArtifactRef, value: &Value) {
        let bytes = owned_value_bytes(value).saturating_add(
            2 * (std::mem::size_of::<ArtifactRef>()
                + reference.schema_id.capacity()
                + reference.sha256.capacity()
                + reference.media_type.capacity())
                + 1024,
        );
        if bytes > self.limit {
            return;
        }
        while self.cached_bytes.saturating_add(bytes) > self.limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.roots.remove(&oldest) {
                self.cached_bytes -= old.bytes;
            }
        }
        self.cached_bytes += bytes;
        self.order.push_back(reference.clone());
        self.roots.insert(
            reference,
            CachedRoot {
                value: value.clone(),
                bytes,
            },
        );
    }
    #[cfg(test)]
    fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.roots.clear();
        self.order.clear();
        self.cached_bytes = 0;
    }
}

#[cfg(test)]
#[path = "artifact_verification_tests.rs"]
mod tests;
