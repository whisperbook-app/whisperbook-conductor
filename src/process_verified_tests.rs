//! A process verifies an unchanged artifact once. These tests wait for files
//! to settle (`SETTLED`), since only a settled file is recorded: every other
//! test of the crate verifies files it has just written, in full, as before.
//! Where files have no fingerprint nothing is recorded, and there is nothing
//! to test.
#![cfg(unix)]
use super::*;
use crate::{
    artifact::{digest, store_reads, Store, VerificationSession},
    Error,
};
use serde_json::{json, Value};

/// One store holding a small closure of the shape a passage names: JSON over
/// JSON over the source bytes, and a binary model file.
struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    /// Every artifact of the closure, which is also the full grant list.
    members: Vec<ArtifactRef>,
    /// What a command names: the closure's top.
    top: ArtifactRef,
    reading: ArtifactRef,
    raw: ArtifactRef,
    model: ArtifactRef,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let mut members = vec![];
        let mut bytes = |data: &[u8], schema: &str, media: &str| {
            let r = ArtifactRef {
                schema_id: schema.into(),
                schema_version: 1,
                sha256: digest(data),
                media_type: media.into(),
                byte_length: data.len() as u64,
            };
            store.write(&r, data).unwrap();
            members.push(r.clone());
            r
        };
        let text = "Synthetic sentence of the fixture.\n".repeat(64);
        let source = bytes(text.as_bytes(), "whisperbook.source_bytes", "text/plain");
        let model = bytes(
            &[7u8; 4096],
            "whisperbook.model_asset",
            "application/octet-stream",
        );
        let mut put = |value: Value| {
            let r = store.write_json(&value).unwrap();
            members.push(r.clone());
            r
        };
        let snapshot = put(
            json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"content":source}),
        );
        let raw = put(
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":snapshot,"source_text":source,"blocks":[{"block_id":"raw","text":text}]}),
        );
        let reading = put(
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"blocks":[{"block_id":"b","text":text}],"source_map":[]}),
        );
        let segmentation = put(
            json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c","spans":[]}),
        );
        let mentions = put(
            json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading,"segmentation":segmentation,"mentions":[]}),
        );
        let cast = put(
            json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[]}),
        );
        let library = put(
            json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v","model_assets":[model]}]}),
        );
        let top = put(
            json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"voice_library":library,"decisions":[]}),
        );
        Self {
            dir,
            store,
            members,
            top,
            reading,
            raw,
            model,
        }
    }
    fn object(&self, r: &ArtifactRef) -> std::path::PathBuf {
        self.store.root().join("objects").join(&r.sha256)
    }
    fn reads(&self, r: &ArtifactRef) -> usize {
        store_reads(self.store.root(), &r.sha256)
    }
    fn all_reads(&self) -> Vec<usize> {
        self.members.iter().map(|r| self.reads(r)).collect()
    }
    fn recorded(&self, r: &ArtifactRef) -> bool {
        recorded(self.store.root(), r)
    }
    /// One command's verification of what `named` names, under `grants`.
    fn verify_named(&self, named: &ArtifactRef, grants: &[ArtifactRef]) -> Result<(), Error> {
        VerificationSession::new(&self.store, grants, &[]).closure(&json!([named]))
    }
    fn verify(&self, grants: &[ArtifactRef]) -> Result<(), Error> {
        self.verify_named(&self.top, grants)
    }
    /// The same verification with nothing taken from this process's record:
    /// `Store::verify_closure` reads and checks every member.
    fn in_full(&self, named: &ArtifactRef, grants: &[ArtifactRef]) -> Result<(), Error> {
        self.store.verify_closure(&json!([named]), grants)
    }
    fn without(&self, r: &ArtifactRef) -> Vec<ArtifactRef> {
        self.members.iter().filter(|m| *m != r).cloned().collect()
    }
}
/// Waits until every file written so far is settled.
fn settle() {
    std::thread::sleep(SETTLED + Duration::from_millis(150));
}
fn same_error(left: Result<(), Error>, right: Result<(), Error>) -> String {
    let (left, right) = (left.unwrap_err(), right.unwrap_err());
    assert_eq!(left.json(), right.json());
    assert_eq!(left.code(), right.code());
    left.code().to_owned()
}

#[test]
fn a_settled_closure_is_read_once_then_only_examined() {
    let f = Fixture::new();
    // Files just written are verified in full every time, and not recorded.
    f.verify(&f.members).unwrap();
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), vec![2; f.members.len()]);
    assert!(f.members.iter().all(|r| !f.recorded(r)));
    settle();
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), vec![3; f.members.len()]);
    assert!(f.members.iter().all(|r| f.recorded(r)));
    // From here no command reads any member again, JSON or binary.
    for _ in 0..8 {
        f.verify(&f.members).unwrap();
        f.verify_named(&f.reading, &f.members).unwrap();
        // A root is always read (it is decoded); its closure is not.
        let mut session =
            VerificationSession::new(&f.store, &f.members, std::slice::from_ref(&f.top));
        session.root(&f.top).unwrap();
    }
    let mut expected = vec![3; f.members.len()];
    *expected.last_mut().unwrap() += 8;
    assert_eq!(f.members.last(), Some(&f.top));
    assert_eq!(f.all_reads(), expected);
}

#[test]
fn a_closure_verified_before_still_needs_every_grant() {
    let f = Fixture::new();
    settle();
    f.verify(&f.members).unwrap();
    for member in &f.members {
        let grants = f.without(member);
        let code = same_error(f.verify(&grants), f.in_full(&f.top, &grants));
        assert_eq!(code, "artifact_not_granted", "{}", member.schema_id);
    }
    assert_eq!(
        f.verify(&[]).unwrap_err().json(),
        f.in_full(&f.top, &[]).unwrap_err().json()
    );
    // A refused command leaves the record as it was: with every grant, the
    // closure still stands without a read.
    let before = f.all_reads();
    assert!(f.members.iter().all(|r| f.recorded(r)));
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), before);
}

#[test]
fn a_file_changed_at_the_same_length_is_detected_and_a_restored_file_verifies_again() {
    let f = Fixture::new();
    settle();
    f.verify(&f.members).unwrap();
    f.verify(&f.members).unwrap();
    for member in [&f.raw, &f.model] {
        let path = f.object(member);
        let original = std::fs::read(&path).unwrap();
        let mut changed = original.clone();
        let last = changed.len() - 2;
        changed[last] ^= 1;
        let before = f.reads(member);
        std::fs::write(&path, &changed).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), member.byte_length);
        let code = same_error(f.verify(&f.members), f.in_full(&f.top, &f.members));
        assert_eq!(code, "artifact_integrity", "{}", member.schema_id);
        // The session read the changed file (and so did the full check).
        assert_eq!(f.reads(member), before + 2);
        assert!(!f.recorded(member));
        // Still wrong on the next command: a failure records nothing.
        assert_eq!(
            f.verify(&f.members).unwrap_err().code(),
            "artifact_integrity"
        );
        // Restored, it is read and verified again, and so on every command
        // until the file has settled.
        std::fs::write(&path, &original).unwrap();
        let before = f.reads(member);
        f.verify(&f.members).unwrap();
        f.verify(&f.members).unwrap();
        assert_eq!(f.reads(member), before + 2);
    }
    settle();
    f.verify(&f.members).unwrap();
    let settled = f.all_reads();
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), settled);
}

#[test]
fn a_replaced_truncated_or_symlinked_file_is_never_taken_as_verified() {
    let f = Fixture::new();
    // Settled copies of the raw book's bytes, to put in its place.
    let original = std::fs::read(f.object(&f.raw)).unwrap();
    let copy = f.dir.path().join("copy");
    let target = f.dir.path().join("target");
    std::fs::write(&copy, &original).unwrap();
    std::fs::write(&target, &original).unwrap();
    settle();
    f.verify(&f.members).unwrap();
    f.verify(&f.members).unwrap();
    let path = f.object(&f.raw);

    // Another file with the same bytes: read and verified, with success.
    let before = f.reads(&f.raw);
    std::fs::rename(&copy, &path).unwrap();
    f.verify(&f.members).unwrap();
    assert_eq!(f.reads(&f.raw), before + 1);

    // Truncated: an integrity error, the one a full verification gives.
    std::fs::write(&path, &original[..original.len() - 1]).unwrap();
    let code = same_error(f.verify(&f.members), f.in_full(&f.top, &f.members));
    assert_eq!(code, "artifact_integrity");

    // A symlink to a settled file with the right bytes is rejected on every
    // command with the same integrity error as a full verification, and never
    // recorded.
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(settled(&target).is_some());
    assert!(fingerprint(&path).is_none() && settled(&path).is_none());
    let before = f.reads(&f.raw);
    for _ in 0..3 {
        let code = same_error(f.verify(&f.members), f.in_full(&f.top, &f.members));
        assert_eq!(code, "artifact_integrity");
    }
    assert_eq!(f.reads(&f.raw), before + 6);
    assert!(!f.recorded(&f.raw));
    // What names the raw book is not taken as verified either.
    assert!(f
        .store
        .verified_before(&f.reading, &BTreeSet::new(), |_| true)
        .is_none());
    // A missing file is the error it was.
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        same_error(f.verify(&f.members), f.in_full(&f.top, &f.members)),
        "artifact_io"
    );
}

#[test]
fn the_record_is_by_store_and_by_full_reference() {
    let (a, b) = (Fixture::new(), Fixture::new());
    assert_eq!(a.members, b.members);
    settle();
    a.verify(&a.members).unwrap();
    a.verify(&a.members).unwrap();
    assert_eq!(a.all_reads(), vec![1; a.members.len()]);
    // The same artifacts in another store are that store's to verify.
    assert!(b.members.iter().all(|r| !b.recorded(r)));
    b.verify(&b.members).unwrap();
    assert_eq!(b.all_reads(), vec![1; b.members.len()]);
    assert_eq!(a.all_reads(), vec![1; a.members.len()]);

    // The recorded reading's bytes under another schema: the envelope check a
    // full verification makes still fails.
    let mut alias = a.reading.clone();
    alias.schema_id = "whisperbook.raw_book".into();
    let mut grants = a.members.clone();
    grants.push(alias.clone());
    assert!(!a.recorded(&alias));
    let code = same_error(a.verify_named(&alias, &grants), a.in_full(&alias, &grants));
    assert_eq!(code, "artifact_integrity");
    // Under another media type they are other bytes to read, not this record.
    let mut binary = a.reading.clone();
    binary.media_type = "application/octet-stream".into();
    grants.push(binary.clone());
    let before = a.reads(&a.reading);
    a.verify_named(&binary, &grants).unwrap();
    assert_eq!(a.reads(&a.reading), before + 1);
    // And another length is not these bytes.
    let mut longer = a.reading.clone();
    longer.byte_length += 1;
    grants.push(longer.clone());
    let code = same_error(
        a.verify_named(&longer, &grants),
        a.in_full(&longer, &grants),
    );
    assert_eq!(code, "artifact_integrity");
}

#[test]
fn forgetting_a_store_makes_its_next_verification_a_full_one() {
    let f = Fixture::new();
    settle();
    f.verify(&f.members).unwrap();
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), vec![1; f.members.len()]);
    forget_store(f.store.root());
    assert!(f.members.iter().all(|r| !f.recorded(r)));
    f.verify(&f.members).unwrap();
    assert_eq!(f.all_reads(), vec![2; f.members.len()]);
    // One member forgotten: it and what names it are verified in full, and
    // what it names still stands.
    forget(f.store.root(), &f.reading);
    f.verify(&f.members).unwrap();
    assert_eq!(f.reads(&f.reading), 3);
    assert_eq!(f.reads(&f.raw), 2);
    assert_eq!(f.reads(&f.model), 2);
    assert_eq!(f.reads(&f.top), 3);
}

fn file(ino: u64) -> Fingerprint {
    Fingerprint {
        dev: 1,
        ino,
        len: 1,
        mtime: (10, 0),
        ctime: (10, 0),
    }
}
fn reference(i: usize) -> ArtifactRef {
    ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: format!("{i:064x}"),
        media_type: "text/plain".into(),
        byte_length: 1,
    }
}

#[test]
fn the_record_is_bounded_and_its_oldest_leave_first() {
    let (one, two) = (Path::new("/store-one"), Path::new("/store-two"));
    let mut verified = Verified::new();
    for i in 0..6 {
        verified.record(one, &reference(i), file(i as u64), &[], 4);
    }
    verified.record(two, &reference(0), file(9), &[], 4);
    assert_eq!(verified.len(), 4);
    for i in 0..3 {
        assert!(!verified.contains(one, &reference(i)));
    }
    for i in 3..6 {
        assert!(verified.contains(one, &reference(i)));
    }
    assert!(verified.contains(two, &reference(0)));
    // Recording an artifact again keeps one record of it, at its old place.
    verified.record(one, &reference(3), file(33), &[], 4);
    assert_eq!(verified.len(), 4);
    verified.record(two, &reference(1), file(10), &[], 4);
    assert!(!verified.contains(one, &reference(3)));
    // A store with nothing left is dropped.
    for i in 2..6 {
        verified.record(two, &reference(i), file(i as u64), &[], 4);
    }
    assert_eq!(verified.len(), 4);
    assert!(!verified.stores.contains_key(one));
    verified.forget(two, &reference(5));
    assert_eq!(verified.len(), 3);
    verified.forget_store(two);
    assert_eq!(verified.len(), 0);
    assert!(verified.stores.is_empty());

    // The process's own bound.
    let mut verified = Verified::new();
    for i in 0..ENTRIES + 3 {
        verified.record(one, &reference(i), file(i as u64), &[], ENTRIES);
    }
    assert_eq!(verified.len(), ENTRIES);
    assert_eq!(verified.stores[one].len(), ENTRIES);
    assert!(!verified.contains(one, &reference(2)));
    assert!(verified.contains(one, &reference(3)));
}

#[test]
fn a_closure_stands_only_with_every_member_recorded_and_allowed() {
    let root = Path::new("/store");
    let none = BTreeSet::new();
    let (leaf, middle, top) = (reference(1), reference(2), reference(3));
    let mut verified = Verified::new();
    let members = |verified: &Verified, known: &BTreeSet<ArtifactRef>| {
        verified.closure(root, &top, known, |_| true).map(|found| {
            found
                .into_iter()
                .map(|(member, file)| ((*member).clone(), file.ino))
                .collect::<BTreeSet<_>>()
        })
    };
    // Recorded bottom-up, as a verification completes. An artifact that
    // names one not recorded is not recorded: its closure could not stand.
    verified.record(root, &middle, file(2), std::slice::from_ref(&leaf), 8);
    assert_eq!(verified.len(), 0);
    assert!(verified.stores.is_empty());
    verified.record(root, &leaf, file(1), &[], 8);
    verified.record(root, &top, file(3), &[middle.clone(), leaf.clone()], 8);
    assert!(!verified.contains(root, &top));
    verified.record(root, &middle, file(2), std::slice::from_ref(&leaf), 8);
    assert_eq!(members(&verified, &none), None);
    verified.record(root, &top, file(3), &[middle.clone(), leaf.clone()], 8);
    assert_eq!(
        members(&verified, &none),
        Some(BTreeSet::from([
            (leaf.clone(), 1),
            (middle.clone(), 2),
            (top.clone(), 3)
        ]))
    );
    // Another store has no record of them.
    assert!(verified
        .closure(Path::new("/other"), &top, &none, |_| true)
        .is_none());
    // One member not allowed refuses the whole closure.
    for refused in [&leaf, &middle, &top] {
        assert!(verified
            .closure(root, &top, &none, |member| member != refused)
            .is_none());
    }
    // What the caller verified itself is not looked into, nor asked about.
    let known = BTreeSet::from([middle.clone()]);
    let mut asked = vec![];
    let found = verified
        .closure(root, &top, &known, |member| {
            asked.push(member.clone());
            true
        })
        .unwrap();
    assert_eq!(found.len(), 2);
    assert!(!asked.contains(&middle));
    drop(found);
    // Each reference is held once, however many records name it.
    let shared = verified.stores[root].get_key_value(&leaf).unwrap().0;
    assert_eq!(Arc::strong_count(shared), 4);
    // A member that left the record takes with it every closure it is in.
    verified.forget(root, &leaf);
    assert_eq!(members(&verified, &none), None);
    assert_eq!(
        members(&verified, &BTreeSet::from([leaf.clone()])).map(|found| found.len()),
        Some(2)
    );
}

#[test]
fn a_file_is_settled_when_its_last_change_is_two_seconds_old() {
    let at = |mtime: (i64, i64), ctime: (i64, i64)| Fingerprint {
        mtime,
        ctime,
        ..file(1)
    };
    let now = Duration::new(1_000, 500);
    assert!(at((998, 500), (998, 500)).settled(now));
    assert!(at((1, 0), (998, 500)).settled(now));
    // Either time inside the last two seconds, now, or ahead of the clock.
    assert!(!at((998, 501), (1, 0)).settled(now));
    assert!(!at((1, 0), (998, 501)).settled(now));
    assert!(!at((1_000, 500), (1_000, 500)).settled(now));
    assert!(!at((2_000, 0), (1, 0)).settled(now));
    assert!(!at((1, 0), (2_000, 0)).settled(now));
    assert_eq!(SETTLED, Duration::from_secs(2));

    // A file just written is not settled; it is once it has been left alone.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"bytes").unwrap();
    assert!(fingerprint(&path).is_some());
    assert!(settled(&path).is_none());
    assert!(fingerprint(dir.path()).is_none());
    assert!(fingerprint(&dir.path().join("absent")).is_none());
    settle();
    assert_eq!(settled(&path), fingerprint(&path));
    assert!(settled(&path).is_some());
}
