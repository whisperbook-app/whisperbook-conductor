use super::*;
use crate::artifact::{canonical, digest, take_read_counts};
use serde_json::json;

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    grants: Vec<ArtifactRef>,
    roots: Vec<ArtifactRef>,
    reading: ArtifactRef,
    source: ArtifactRef,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let mut grants = vec![];
        let text = "Élodie dit : « Bonjour 😀. »\n".repeat(32);
        let source = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        store.write(&source, text.as_bytes()).unwrap();
        grants.push(source.clone());
        let mut put = |value: Value| {
            let r = store.write_json(&value).unwrap();
            grants.push(r.clone());
            r
        };
        let snapshot = put(
            json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"content":source}),
        );
        let raw = put(
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":snapshot,"source_text":source,"blocks":[{"block_id":"raw","text":text,"source_range":{"start":0,"end":text.len()}}]}),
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
        let attribution = put(
            json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":[]}),
        );
        let library =
            put(json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[]}));
        let assignment = put(
            json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"assignments":[]}),
        );
        Self {
            _dir: dir,
            store,
            grants,
            roots: vec![attribution, assignment, segmentation, reading.clone()],
            reading,
            source,
        }
    }
    fn frozen(&self, roots: &[ArtifactRef], grants: &[ArtifactRef]) -> Result<Vec<Value>> {
        roots
            .iter()
            .map(|r| {
                let value = self.store.json(r, grants)?;
                self.store.verify_closure(&value, grants)?;
                Ok(value)
            })
            .collect()
    }
    fn session(&self, roots: &[ArtifactRef], grants: &[ArtifactRef]) -> Result<Vec<Value>> {
        let mut session = VerificationSession::new(&self.store, grants, roots);
        roots.iter().map(|r| session.root(r)).collect()
    }
}

#[test]
fn shared_graph_and_future_roots_match_frozen_bytes_with_one_read_per_full_reference() {
    let f = Fixture::new();
    take_read_counts();
    let expected = f.frozen(&f.roots, &f.grants).unwrap();
    let old = take_read_counts();
    let actual = f.session(&f.roots, &f.grants).unwrap();
    let reads = take_read_counts();
    assert_eq!(
        canonical(&json!(expected)).unwrap(),
        canonical(&json!(actual)).unwrap()
    );
    assert_eq!(reads.len(), f.grants.len());
    assert!(old.values().sum::<usize>() > reads.values().sum());
    for r in &f.grants {
        assert_eq!(reads.get(r), Some(&1), "{}", r.schema_id);
    }
    assert_eq!(old.get(&f.reading), Some(&4));
    assert_eq!(old.get(&f.source), Some(&4));
}

#[test]
fn root_dom_budget_bypasses_or_evicts_without_skipping_verification() {
    let f = Fixture::new();
    let expected = f.frozen(&f.roots, &f.grants).unwrap();
    for limit in [0, 512, 64 * 1024] {
        take_read_counts();
        let mut session = VerificationSession::new(&f.store, &f.grants, &f.roots);
        session.set_limit(limit);
        let mut actual = vec![];
        for root in &f.roots {
            actual.push(session.root(root).unwrap());
            assert!(session.cached_bytes <= limit);
        }
        let reads = take_read_counts();
        assert_eq!(actual, expected);
        assert_eq!(session.cached_bytes, 0);
        assert_eq!(reads.get(&f.source), Some(&1));
        if limit == 0 {
            assert_eq!(reads.get(&f.reading), Some(&2));
        }
    }
}

#[test]
fn future_root_fifo_eviction_reloads_only_root_bytes_and_preserves_the_graph_proof() {
    let f = Fixture::new();
    let expected = f.frozen(&f.roots, &f.grants).unwrap();
    let mut sizing = VerificationSession::new(&f.store, &f.grants, &f.roots);
    sizing.root(&f.roots[0]).unwrap();
    assert_eq!(sizing.roots.len(), 2);
    // Each retained future root fits alone, but their combined owned DOM/key
    // cost does not. This forces eviction rather than an oversized bypass.
    let budget = sizing
        .roots
        .values()
        .map(|entry| entry.bytes)
        .max()
        .unwrap();
    assert!(sizing.cached_bytes > budget);
    drop(sizing);
    take_read_counts();
    let mut session = VerificationSession::new(&f.store, &f.grants, &f.roots);
    session.set_limit(budget);
    let mut actual = vec![session.root(&f.roots[0]).unwrap()];
    assert_eq!(session.roots.len(), 1);
    assert!(!session.roots.contains_key(&f.reading));
    assert!(session.roots.contains_key(&f.roots[2]));
    assert!(session.cached_bytes <= budget);
    for root in f.roots.iter().skip(1) {
        actual.push(session.root(root).unwrap());
        assert!(session.cached_bytes <= budget);
    }
    assert_eq!(actual, expected);
    assert_eq!(session.cached_bytes, 0);
    let reads = take_read_counts();
    assert_eq!(reads.get(&f.reading), Some(&2));
    assert_eq!(reads.get(&f.roots[2]), Some(&1));
    assert_eq!(reads.get(&f.source), Some(&1));
}

#[test]
fn shared_corruption_full_reference_aliases_and_missing_grants_keep_frozen_errors() {
    let mut f = Fixture::new();
    let path = f.store.root().join("objects").join(&f.source.sha256);
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"corrupt shared source").unwrap();
    assert_eq!(
        f.frozen(&f.roots, &f.grants).unwrap_err().code(),
        "artifact_integrity"
    );
    assert_eq!(
        f.session(&f.roots, &f.grants).unwrap_err().code(),
        "artifact_integrity"
    );
    std::fs::write(path, original).unwrap();
    let mut alias = f.reading.clone();
    alias.schema_id = "whisperbook.raw_book".into();
    let parent=f.store.write_json(&json!({"schema_id":"whisperbook.attribution","schema_version":1,"a_checked_reading":f.reading,"z_alias":alias})).unwrap();
    f.grants.extend([parent.clone(), alias.clone()]);
    assert_eq!(
        f.frozen(std::slice::from_ref(&parent), &f.grants)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    assert_eq!(
        f.session(std::slice::from_ref(&parent), &f.grants)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    let missing = f
        .grants
        .iter()
        .filter(|r| **r != alias)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        f.frozen(std::slice::from_ref(&parent), &missing)
            .unwrap_err()
            .code(),
        "artifact_not_granted"
    );
    assert_eq!(
        f.session(std::slice::from_ref(&parent), &missing)
            .unwrap_err()
            .code(),
        "artifact_not_granted"
    );
}

#[test]
fn canonical_header_failure_and_new_session_after_mutation_are_not_cached() {
    let mut f = Fixture::new();
    f.session(&f.roots, &f.grants).unwrap();
    let original = f.store.json(&f.reading, &f.grants).unwrap();
    let mut bytes = canonical(&original).unwrap();
    bytes.push(b'\n');
    let mut noncanonical = f.reading.clone();
    noncanonical.sha256 = digest(&bytes);
    noncanonical.byte_length = bytes.len() as u64;
    f.store.write(&noncanonical, &bytes).unwrap();
    let parent=f.store.write_json(&json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":noncanonical})).unwrap();
    f.grants.extend([parent.clone(), noncanonical]);
    assert_eq!(
        f.frozen(std::slice::from_ref(&parent), &f.grants)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    assert_eq!(
        f.session(std::slice::from_ref(&parent), &f.grants)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    std::fs::write(
        f.store.root().join("objects").join(&f.source.sha256),
        b"changed after completed command",
    )
    .unwrap();
    assert_eq!(
        f.session(&f.roots, &f.grants).unwrap_err().code(),
        "artifact_integrity"
    );
}

#[test]
fn exact_reading_seed_still_verifies_every_transitive_grant_and_fresh_dependency_byte() {
    let _scope = crate::artifact::DecodeCacheScope::new(0);
    let f = Fixture::new();
    let reading = f.store.json(&f.reading, &f.grants).unwrap();
    let roots = &f.roots[..1];
    take_read_counts();
    crate::artifact::take_decode_counts();
    let mut session =
        VerificationSession::seeded(&f.store, &f.grants, roots, Some((&f.reading, &reading)));
    session.root(&roots[0]).unwrap();
    assert_eq!(take_read_counts()[&f.reading], 1);
    assert!(!crate::artifact::take_decode_counts().contains_key(&f.reading));
    drop(session);
    let grants = f
        .grants
        .iter()
        .filter(|r| *r != &f.source)
        .cloned()
        .collect::<Vec<_>>();
    let old = f.session(roots, &grants).unwrap_err();
    let new = VerificationSession::seeded(&f.store, &grants, roots, Some((&f.reading, &reading)))
        .root(&roots[0])
        .unwrap_err();
    assert_eq!(old.json(), new.json());
    assert_eq!(new.code(), "artifact_not_granted");
    std::fs::write(
        f.store.root().join("objects").join(&f.source.sha256),
        b"corrupt transitive source",
    )
    .unwrap();
    let old = f.session(roots, &f.grants).unwrap_err();
    let new = VerificationSession::seeded(&f.store, &f.grants, roots, Some((&f.reading, &reading)))
        .root(&roots[0])
        .unwrap_err();
    assert_eq!(old.json(), new.json());
    assert_eq!(new.code(), "artifact_integrity");
}

#[test]
fn dependencies_that_are_not_roots_are_scanned_never_decoded() {
    let _scope = crate::artifact::DecodeCacheScope::new(0);
    let f = Fixture::new();
    let roots = &f.roots[..1];
    let closure = f.store.closure(roots).unwrap();
    crate::artifact::take_decode_counts();
    crate::artifact::take_scan_counts();
    f.session(roots, &f.grants).unwrap();
    let decoded = crate::artifact::take_decode_counts();
    let scanned = crate::artifact::take_scan_counts();
    assert_eq!(decoded.keys().collect::<Vec<_>>(), vec![&roots[0]]);
    let json = closure
        .iter()
        .filter(|r| r.media_type == "application/json" && !roots.contains(r))
        .collect::<Vec<_>>();
    assert!(json.len() >= 5);
    for r in json {
        assert_eq!(scanned.get(r), Some(&1), "{}", r.schema_id);
    }
}

/// A reference met while it is still being verified has not seen its closure
/// completed below whatever names it: that one is verified for the command,
/// and not recorded for later commands.
#[cfg(unix)]
#[test]
fn what_names_a_reference_still_being_verified_is_not_recorded_for_later_commands() {
    use super::super::process_verified::recorded;
    let f = Fixture::new();
    let segmentation = &f.roots[2];
    // Only settled files are recorded.
    std::thread::sleep(std::time::Duration::from_millis(2150));
    let mut session = VerificationSession::new(&f.store, &f.grants, &[]);
    session.visiting.insert(f.reading.clone());
    session.closure(&json!([segmentation])).unwrap();
    assert_eq!(session.unfinished, 1);
    assert!(session.verified.contains(segmentation));
    assert!(!recorded(f.store.root(), segmentation));
    assert!(!recorded(f.store.root(), &f.reading));
    drop(session);
    // Verified with its whole closure, it is recorded, and so is the closure.
    let mut session = VerificationSession::new(&f.store, &f.grants, &[]);
    session.closure(&json!([segmentation])).unwrap();
    assert_eq!(session.unfinished, 0);
    for r in [segmentation, &f.reading, &f.source] {
        assert!(recorded(f.store.root(), r), "{}", r.schema_id);
    }
    // The next command reads none of it.
    take_read_counts();
    VerificationSession::new(&f.store, &f.grants, &[])
        .closure(&json!([segmentation]))
        .unwrap();
    assert!(take_read_counts().is_empty());
}

#[test]
fn a_file_that_cannot_be_examined_is_not_absent() {
    // `objects` is a regular file: every object path fails with ENOTDIR, not
    // NotFound. A pinned, granted model is then read (and fails), never taken.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("objects"), b"not a directory").unwrap();
    let store = Store::new(dir.path());
    let model = ArtifactRef {
        schema_id: "whisperbook.model_asset".into(),
        schema_version: 1,
        sha256: digest(b"model"),
        media_type: "application/octet-stream".into(),
        byte_length: 5,
    };
    assert!(store.holds(&model));
    let grants = [model.clone()];
    let mut session = VerificationSession::new(&store, &grants, &[]).with_pinned_models(&grants);
    assert_eq!(
        session.closure(&json!(model)).unwrap_err().code(),
        "artifact_io"
    );
}
