//! One command's verified artifact graph. Full-reference keys preserve grant
//! and envelope checks; only future supplied roots may retain a bounded DOM.
use super::{ArtifactRef, Result, Store};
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
}
impl<'a> VerificationSession<'a> {
    pub(crate) fn new(store: &'a Store, grants: &'a [ArtifactRef], roots: &[ArtifactRef]) -> Self {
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
                let value = self.store.json(reference, self.grants)?;
                self.value(&value)?;
                if self.future_roots.contains(reference) {
                    self.cache(reference.clone(), value);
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
    fn cache(&mut self, reference: ArtifactRef, value: Value) {
        let bytes = owned_value_bytes(&value).saturating_add(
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
        self.roots.insert(reference, CachedRoot { value, bytes });
    }
    #[cfg(test)]
    fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.roots.clear();
        self.order.clear();
        self.cached_bytes = 0;
    }
}

fn owned_value_bytes(value: &Value) -> usize {
    let inline = std::mem::size_of::<Value>();
    inline.saturating_add(match value {
        Value::String(text) => text.capacity(),
        Value::Array(values) => values
            .iter()
            .fold(values.capacity().saturating_mul(inline), |size, value| {
                size.saturating_add(owned_value_bytes(value))
            }),
        Value::Object(map) => map.iter().fold(1024usize, |size, (key, value)| {
            // Conservatively cover BTree node slack, key/value ownership and
            // singleton nodes; overcount inline values rather than undercount.
            size.saturating_add(256)
                .saturating_add(key.capacity())
                .saturating_add(owned_value_bytes(value))
        }),
        _ => 0,
    })
}

#[cfg(test)]
#[path = "artifact_verification_tests.rs"]
mod tests;
