//! What this process has verified, so that a later command does not read and
//! hash it again.
//!
//! A command verifies the whole reference closure of what it accepts. For one
//! book that closure is the same on every command (the book's JSON and the
//! speech model's files, about 230 MB on a 2,390-page PDF), and each command
//! read and hashed all of it again. An artifact whose bytes, envelope and whole
//! closure this process has verified is recorded here, with the file it was
//! read from and the references it names. A later verification takes it as
//! verified while that file, and the file of every artifact in its closure, is
//! still the same file.
//!
//! Nothing else is kept: not the bytes, not what an artifact decodes to, and
//! never a grant. Whoever asks says, for every member of a closure, whether the
//! command at hand grants it.
//!
//! "The same file" is the same device, inode, length, modification time and
//! change time of a regular file (never a symlink), read with one `lstat`. A
//! file is recorded only once its last change is [`SETTLED`] old, because a
//! filesystem stamps a file from a clock that ticks: on Linux two writes
//! inside one tick (1 to 10 ms) leave the same times. A change made after a
//! settled file was read carries a later time, so it is always seen.
//!
//! Without fingerprints (not Unix) nothing is recorded and nothing is trusted.
//! A poisoned lock is an empty record: every artifact is verified in full.
use super::ArtifactRef;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The record holds at most this many artifacts, over all stores; the oldest
/// leave first. One that left is verified in full the next time it is met.
const ENTRIES: usize = 16 * 1024;

/// How long a file must have been left unchanged before it is recorded. It has
/// to exceed the granularity of the filesystem's times: a kernel tick (1 to
/// 10 ms) on ext4 and f2fs, less on APFS. Two seconds also cover a filesystem
/// that keeps whole seconds.
pub(super) const SETTLED: Duration = Duration::from_secs(2);

/// What an artifact's file was when its bytes were verified.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct Fingerprint {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}
impl Fingerprint {
    /// No file at all: an unheld pinned model (`Store::absent`). No regular
    /// file has this fingerprint, since its device and inode are never 0.
    pub(crate) const ABSENT: Self = Self {
        dev: 0,
        ino: 0,
        len: 0,
        mtime: (0, 0),
        ctime: (0, 0),
    };
    /// The file's last change is at least [`SETTLED`] before `now` (a time
    /// since the epoch). A time in the future is not settled.
    fn settled(&self, now: Duration) -> bool {
        let nanos =
            |(seconds, nanos): (i64, i64)| i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
        now.as_nanos() as i128 - nanos(self.mtime.max(self.ctime)) >= SETTLED.as_nanos() as i128
    }
}
#[cfg(unix)]
fn fingerprint_of(metadata: &fs::Metadata) -> Option<Fingerprint> {
    use std::os::unix::fs::MetadataExt;
    Some(Fingerprint {
        dev: metadata.dev(),
        ino: metadata.ino(),
        len: metadata.size(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        ctime: (metadata.ctime(), metadata.ctime_nsec()),
    })
}
#[cfg(not(unix))]
fn fingerprint_of(_: &fs::Metadata) -> Option<Fingerprint> {
    None
}
/// The fingerprint of the regular file at `path`. None for a symlink, for
/// anything else that is not a regular file, for a file that cannot be
/// examined, and where there are no fingerprints.
pub(super) fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() {
        return None;
    }
    fingerprint_of(&metadata)
}
/// The fingerprint of the regular file at `path` when its last change is
/// settled. The clock is read before the file is examined, so a change made
/// from here on carries a time later than the fingerprint's.
pub(super) fn settled(path: &Path) -> Option<Fingerprint> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    fingerprint(path).filter(|file| file.settled(now))
}

struct Entry {
    file: Fingerprint,
    /// The references the artifact names, each one recorded before it.
    names: Box<[Arc<ArtifactRef>]>,
}
/// Verified artifacts by store root and full reference. The same bytes under
/// another schema or media type are another artifact, with its own checks.
struct Verified {
    stores: BTreeMap<Arc<Path>, BTreeMap<Arc<ArtifactRef>, Entry>>,
    order: VecDeque<(Arc<Path>, Arc<ArtifactRef>)>,
}
impl Verified {
    const fn new() -> Self {
        Self {
            stores: BTreeMap::new(),
            order: VecDeque::new(),
        }
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.order.len()
    }
    #[cfg(test)]
    fn contains(&self, root: &Path, artifact: &ArtifactRef) -> bool {
        self.stores
            .get(root)
            .is_some_and(|store| store.contains_key(artifact))
    }
    /// Records `artifact`, verified from `file` with everything it `names`,
    /// and lets the oldest records go beyond `limit`. Its names must be
    /// recorded already, as they are when its whole closure was verified from
    /// settled files; otherwise its closure could not stand anyway, and
    /// nothing is recorded. So a record holds one copy of each reference.
    fn record(
        &mut self,
        root: &Path,
        artifact: &ArtifactRef,
        file: Fingerprint,
        names: &[ArtifactRef],
        limit: usize,
    ) {
        let known = self.stores.get_key_value(root);
        let Some(names) = names
            .iter()
            .map(|name| {
                let (_, store) = known?;
                store.get_key_value(name).map(|(shared, _)| shared.clone())
            })
            .collect::<Option<Box<[_]>>>()
        else {
            return;
        };
        let root: Arc<Path> = match known {
            Some((shared, _)) => shared.clone(),
            None => Arc::from(root),
        };
        let store = self.stores.entry(root.clone()).or_default();
        let key = match store.get_key_value(artifact) {
            Some((shared, _)) => shared.clone(),
            None => Arc::new(artifact.clone()),
        };
        if store.insert(key.clone(), Entry { file, names }).is_none() {
            self.order.push_back((root, key));
        }
        while self.order.len() > limit {
            let Some((root, oldest)) = self.order.pop_front() else {
                break;
            };
            if let Some(store) = self.stores.get_mut(&root) {
                store.remove(&oldest);
                if store.is_empty() {
                    self.stores.remove(&root);
                }
            }
        }
    }
    fn forget(&mut self, root: &Path, artifact: &ArtifactRef) {
        let Some(store) = self.stores.get_mut(root) else {
            return;
        };
        if store.remove(artifact).is_some() {
            self.order
                .retain(|(r, a)| !(**r == *root && **a == *artifact));
        }
        if store.is_empty() {
            self.stores.remove(root);
        }
    }
    #[cfg(test)]
    fn forget_store(&mut self, root: &Path) {
        self.stores.remove(root);
        self.order.retain(|(r, _)| **r != *root);
    }
    /// `artifact` and every artifact its recorded closure reaches, each with
    /// the file it was verified from. A member in `verified` stands (the
    /// caller verified it, with its closure) and is not looked into. None
    /// when a member is not recorded, or is not `allowed`.
    fn closure(
        &self,
        root: &Path,
        artifact: &ArtifactRef,
        verified: &BTreeSet<ArtifactRef>,
        mut allowed: impl FnMut(&ArtifactRef) -> bool,
    ) -> Option<Vec<(Arc<ArtifactRef>, Fingerprint)>> {
        let store = self.stores.get(root)?;
        let mut members = vec![];
        let mut met: BTreeSet<&ArtifactRef> = BTreeSet::new();
        let mut next = vec![artifact];
        while let Some(member) = next.pop() {
            if verified.contains(member) || !met.insert(member) {
                continue;
            }
            let (key, entry) = store.get_key_value(member)?;
            if !allowed(member) {
                return None;
            }
            members.push((key.clone(), entry.file));
            next.extend(entry.names.iter().map(|name| &**name));
        }
        Some(members)
    }
}

static PROCESS: Mutex<Verified> = Mutex::new(Verified::new());

pub(super) fn record(
    root: &Path,
    artifact: &ArtifactRef,
    file: Fingerprint,
    names: &[ArtifactRef],
) {
    if let Ok(mut process) = PROCESS.lock() {
        process.record(root, artifact, file, names, ENTRIES);
    }
}
pub(super) fn forget(root: &Path, artifact: &ArtifactRef) {
    if let Ok(mut process) = PROCESS.lock() {
        process.forget(root, artifact);
    }
}
pub(super) fn closure(
    root: &Path,
    artifact: &ArtifactRef,
    verified: &BTreeSet<ArtifactRef>,
    allowed: impl FnMut(&ArtifactRef) -> bool,
) -> Option<Vec<(Arc<ArtifactRef>, Fingerprint)>> {
    PROCESS
        .lock()
        .ok()?
        .closure(root, artifact, verified, allowed)
}
/// Test only: forgets everything this process verified in one store.
#[cfg(test)]
pub(crate) fn forget_store(root: &Path) {
    PROCESS.lock().unwrap().forget_store(root);
}
/// Test only: this process holds a record of `artifact` in the store at `root`.
#[cfg(test)]
pub(crate) fn recorded(root: &Path, artifact: &ArtifactRef) -> bool {
    PROCESS.lock().unwrap().contains(root, artifact)
}

#[cfg(test)]
#[path = "process_verified_tests.rs"]
mod tests;
