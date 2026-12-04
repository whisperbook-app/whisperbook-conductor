//! One command's verified artifact graph. Full-reference keys preserve grant
//! and envelope checks; only future supplied roots may retain a bounded DOM.
//! Every other referenced JSON artifact is checked from its bytes
//! (`Store::json_refs`): it is never decoded into a `Value`, and only the list
//! of references it names stays alive while those are checked in turn.
//!
//! A reference this process verified before, with its whole closure, from
//! files that are still the same files is not read again
//! (src/process_verified.rs). The command's grants are checked for every
//! member of that closure, as a full verification checks them, and a closure
//! with a member this command does not grant is verified in full, which gives
//! that verification's error. A root of the command is always read: it is
//! decoded for its caller.
use super::{owned_value_bytes, refs_in, ArtifactRef, Fingerprint, Result, Store};
use serde_json::Value;
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

const ROOT_CACHE_BYTES: usize = 128 * 1024 * 1024;
struct CachedRoot {
    value: Value,
    bytes: usize,
}
pub(crate) struct VerificationSession<'a> {
    store: &'a Store,
    grants: &'a [ArtifactRef],
    /// `grants` as a set, built when a closure verified before is first met.
    granted: OnceCell<BTreeSet<&'a ArtifactRef>>,
    future_roots: BTreeSet<ArtifactRef>,
    visiting: BTreeSet<ArtifactRef>,
    verified: BTreeSet<ArtifactRef>,
    /// References met while still being verified. What names one has not seen
    /// its whole closure verified, and is not recorded for later commands.
    unfinished: usize,
    roots: BTreeMap<ArtifactRef, CachedRoot>,
    order: VecDeque<ArtifactRef>,
    cached_bytes: usize,
    limit: usize,
    seed: Option<(&'a ArtifactRef, &'a Value)>,
    /// The model files of the book's pinned profile: one of them that is
    /// granted and absent is accepted on its pin (`Store::unheld_pinned_model`).
    pinned: &'a [ArtifactRef],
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
            granted: OnceCell::new(),
            future_roots: roots.iter().cloned().collect(),
            visiting: BTreeSet::new(),
            verified: BTreeSet::new(),
            unfinished: 0,
            roots: BTreeMap::new(),
            order: VecDeque::new(),
            cached_bytes: 0,
            limit: ROOT_CACHE_BYTES,
            seed,
            pinned: &[],
        }
    }
    pub(crate) fn with_pinned_models(mut self, pinned: &'a [ArtifactRef]) -> Self {
        self.pinned = pinned;
        self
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
        let pending = !self.verified.contains(reference);
        let file = pending.then(|| self.store.settled(reference)).flatten();
        let value = self.store.json(reference, self.grants)?;
        if pending {
            self.visiting.insert(reference.clone());
            let unfinished = self.unfinished;
            let outcome = self.value(&value);
            self.visiting.remove(reference);
            let names = outcome?;
            self.completed(reference, file, unfinished, &names);
        }
        self.future_roots.remove(reference);
        Ok(value)
    }
    pub(crate) fn closure(&mut self, value: &Value) -> Result<()> {
        self.value(value).map(|_| ())
    }
    /// Verifies every reference `value` names, and returns them.
    fn value(&mut self, value: &Value) -> Result<Vec<ArtifactRef>> {
        let mut names = vec![];
        for reference in refs_in(value) {
            let reference = reference?;
            self.reference(&reference)?;
            names.push(reference);
        }
        Ok(names)
    }
    fn reference(&mut self, reference: &ArtifactRef) -> Result<()> {
        if self.verified.contains(reference) {
            return Ok(());
        }
        if self.visiting.contains(reference) {
            self.unfinished += 1;
            return Ok(());
        }
        if self.verified_before(reference) {
            return Ok(());
        }
        self.visiting.insert(reference.clone());
        let unfinished = self.unfinished;
        let unheld = self
            .store
            .unheld_pinned_model(reference, self.grants, self.pinned);
        let file = if unheld {
            self.store.absent(reference)
        } else {
            self.store.settled(reference)
        };
        let outcome: Result<Vec<ArtifactRef>> = (|| {
            if reference.media_type != "application/json" {
                if !unheld {
                    self.store.verify_bytes(reference, self.grants)?;
                }
                Ok(vec![])
            } else if self.future_roots.contains(reference) {
                // `root` will return this one decoded: decode it once, here.
                let value = self.store.json_seeded(reference, self.grants, self.seed)?;
                let names = self.value(&value)?;
                self.cache(reference.clone(), &value);
                Ok(names)
            } else {
                let mut names = vec![];
                for nested in self.store.json_refs(reference, self.grants)? {
                    let nested = nested?;
                    self.reference(&nested)?;
                    names.push(nested);
                }
                Ok(names)
            }
        })();
        self.visiting.remove(reference);
        let names = outcome?;
        self.completed(reference, file, unfinished, &names);
        Ok(())
    }
    /// `reference` is verified for this command: its bytes, and the closure of
    /// every reference in `names`, which are all it names. It is recorded for
    /// later commands when its file was settled before the read (`file`) and
    /// nothing below it was met unfinished.
    fn completed(
        &mut self,
        reference: &ArtifactRef,
        file: Option<Fingerprint>,
        unfinished: usize,
        names: &[ArtifactRef],
    ) {
        self.verified.insert(reference.clone());
        if let Some(file) = file.filter(|_| unfinished == self.unfinished) {
            self.store.record_verified(reference, file, names);
        }
    }
    /// `reference` and its whole closure stand verified without a read: this
    /// process verified them before, their files are unchanged, and this
    /// command grants every one of them. A closure that holds a root of this
    /// command is not taken so, since a root is read to be decoded.
    fn verified_before(&mut self, reference: &ArtifactRef) -> bool {
        let (grants, granted, roots) = (self.grants, &self.granted, &self.future_roots);
        let Some(members) = self
            .store
            .verified_before(reference, &self.verified, |member| {
                !roots.contains(member)
                    && granted
                        .get_or_init(|| grants.iter().collect())
                        .contains(member)
            })
        else {
            return false;
        };
        // A member recorded without a file stands only as a pinned model
        // that is still not held: otherwise verify in full for the error.
        // (Its file is still absent: `verified_before` just compared it.)
        let (store, grants, pinned) = (self.store, self.grants, self.pinned);
        if members
            .iter()
            .any(|(m, absent)| *absent && !store.unheld_pinned_model(m, grants, pinned))
        {
            return false;
        }
        self.verified.extend(members.into_iter().map(|(m, _)| m));
        true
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
