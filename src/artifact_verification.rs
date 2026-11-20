//! One command's verified artifact graph. Full-reference keys preserve grant
//! and envelope checks; only future supplied roots may retain a bounded DOM.
//! Every other referenced JSON artifact is checked from its bytes
//! (`Store::json_refs`): it is never decoded into a `Value`, and only the list
//! of references it names stays alive while those are checked in turn.
use super::{owned_value_bytes, refs_in, ArtifactRef, Result, Store};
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
        for reference in refs_in(value) {
            self.reference(&reference?)?;
        }
        Ok(())
    }
    fn reference(&mut self, reference: &ArtifactRef) -> Result<()> {
        if self.verified.contains(reference) || self.visiting.contains(reference) {
            return Ok(());
        }
        self.visiting.insert(reference.clone());
        let outcome: Result<()> = (|| {
            if reference.media_type != "application/json" {
                self.store.read(reference, self.grants)?;
            } else if self.future_roots.contains(reference) {
                // `root` will return this one decoded: decode it once, here.
                let value = self.store.json_seeded(reference, self.grants, self.seed)?;
                self.value(&value)?;
                self.cache(reference.clone(), &value);
            } else {
                for nested in self.store.json_refs(reference, self.grants)? {
                    self.reference(&nested?)?;
                }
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
