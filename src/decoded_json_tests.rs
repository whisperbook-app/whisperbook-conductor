use super::*;
use crate::artifact::{
    canonical, digest, take_canonical_counts, take_decode_counts, take_read_counts, Store,
};
use serde_json::json;

fn fixture() -> (tempfile::TempDir, Store, ArtifactRef, Value) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let value = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"fr","tag":"Élodie 😀","blocks":[{"block_id":"b","text":"Bonjour."}]});
    let r = store.write_json(&value).unwrap();
    (dir, store, r, value)
}
#[test]
fn warm_decode_still_reads_and_hashes_each_access_and_returns_isolated_values() {
    for limit in [LIMIT, 2048] {
        warm_decode_still_reads_and_hashes_each_access_and_returns_isolated_values_at_limit(limit);
    }
}
fn warm_decode_still_reads_and_hashes_each_access_and_returns_isolated_values_at_limit(
    limit: usize,
) {
    let scope = TestScope::new(limit);
    let (_dir, store, r, expected) = fixture();
    take_read_counts();
    take_decode_counts();
    let mut first = store.json(&r, std::slice::from_ref(&r)).unwrap();
    assert_eq!(scope.has_value(&r), limit == LIMIT);
    first["tag"] = json!("caller mutation");
    assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), expected);
    assert_eq!(take_read_counts().get(&r), Some(&2));
    assert_eq!(
        take_decode_counts().get(&r),
        Some(&if limit == LIMIT { 1 } else { 2 })
    );
    assert!(scope.contains(&r));
    assert!(scope.bytes() <= LIMIT);
    assert_eq!(
        store.json(&r, &[]).unwrap_err().code(),
        "artifact_not_granted"
    );
    std::fs::write(
        store.root().join("objects").join(&r.sha256),
        b"changed after warm cache",
    )
    .unwrap();
    assert_eq!(
        store.json(&r, std::slice::from_ref(&r)).unwrap_err().code(),
        "artifact_integrity"
    );
}
#[test]
fn cached_decode_does_not_hide_missing_alternate_store_or_symlink_target_changes() {
    for limit in [LIMIT, 2048] {
        cached_decode_does_not_hide_missing_alternate_store_or_symlink_target_changes_at_limit(
            limit,
        );
    }
}
fn cached_decode_does_not_hide_missing_alternate_store_or_symlink_target_changes_at_limit(
    limit: usize,
) {
    let scope = TestScope::new(limit);
    let (_dir, store, r, value) = fixture();
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    assert_eq!(scope.has_value(&r), limit == LIMIT);
    let other = tempfile::tempdir().unwrap();
    let alternate = Store::new(other.path());
    assert!(alternate.json(&r, std::slice::from_ref(&r)).is_err());
    alternate.write(&r, &canonical(&value).unwrap()).unwrap();
    assert_eq!(alternate.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    std::fs::write(
        alternate.root().join("objects").join(&r.sha256),
        b"different store content",
    )
    .unwrap();
    assert_eq!(
        alternate
            .json(&r, std::slice::from_ref(&r))
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    #[cfg(unix)]
    {
        let target = other.path().join("symlink-target");
        std::fs::write(&target, canonical(&value).unwrap()).unwrap();
        let path = store.root().join("objects").join(&r.sha256);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            store.json(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );
        std::fs::write(target, b"changed symlink target").unwrap();
        assert_eq!(
            store.json(&r, std::slice::from_ref(&r)).unwrap_err().code(),
            "artifact_integrity"
        );
    }
}
#[test]
fn full_reference_aliases_and_failed_header_or_canonical_checks_never_hit_or_populate() {
    for limit in [LIMIT, 2048] {
        full_reference_aliases_and_failed_header_or_canonical_checks_never_hit_or_populate_at_limit(
            limit,
        );
    }
}
fn full_reference_aliases_and_failed_header_or_canonical_checks_never_hit_or_populate_at_limit(
    limit: usize,
) {
    let scope = TestScope::new(limit);
    let (_dir, store, r, value) = fixture();
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    assert_eq!(scope.has_value(&r), limit == LIMIT);
    let mut alias = r.clone();
    alias.schema_id = "whisperbook.raw_book".into();
    assert_eq!(
        store
            .json(&alias, std::slice::from_ref(&alias))
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    assert!(!scope.contains(&alias));
    let mut length = r.clone();
    length.byte_length += 1;
    assert_eq!(
        store
            .json(&length, std::slice::from_ref(&length))
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    let mut media = r.clone();
    media.media_type = "text/plain".into();
    assert_eq!(
        store
            .json(&media, std::slice::from_ref(&media))
            .unwrap_err()
            .code(),
        "invalid_artifact"
    );
    for wrong_header in [false, true] {
        let mut doc = value.clone();
        if wrong_header {
            doc["schema_version"] = json!(2);
        }
        let mut bytes = canonical(&doc).unwrap();
        if !wrong_header {
            bytes.push(b'\n');
        }
        let mut bad = r.clone();
        bad.sha256 = digest(&bytes);
        bad.byte_length = bytes.len() as u64;
        store.write(&bad, &bytes).unwrap();
        take_decode_counts();
        for _ in 0..2 {
            assert_eq!(
                store
                    .json(&bad, std::slice::from_ref(&bad))
                    .unwrap_err()
                    .code(),
                "artifact_integrity"
            );
        }
        assert_eq!(take_decode_counts().get(&bad), Some(&2));
        assert!(!scope.contains(&bad));
    }
}
#[test]
fn decode_fifo_budget_and_oversize_bypass_preserve_results() {
    let (_dir, store, r, value) = fixture();
    let mut second = value.clone();
    second["tag"] = json!("Autre é");
    let other = store.write_json(&second).unwrap();
    let sizing = TestScope::new(LIMIT);
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    store.json(&other, std::slice::from_ref(&other)).unwrap();
    let budget = sizing
        .cache
        .lock()
        .unwrap()
        .entries
        .values()
        .map(|e| e.bytes)
        .max()
        .unwrap();
    drop(sizing);
    let scope = TestScope::new(budget);
    take_decode_counts();
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    store.json(&other, std::slice::from_ref(&other)).unwrap();
    assert!(!scope.contains(&r));
    assert!(scope.contains(&other));
    assert!(scope.bytes() <= budget);
    assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    assert_eq!(take_decode_counts().get(&r), Some(&2));
    drop(scope);
    let scope = TestScope::new(0);
    take_decode_counts();
    for _ in 0..2 {
        assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    }
    assert_eq!(scope.bytes(), 0);
    assert_eq!(take_decode_counts().get(&r), Some(&2));
}
#[test]
fn poisoned_decode_cache_falls_back_to_verified_uncached_reads() {
    let scope = TestScope::new(LIMIT);
    let (_dir, store, r, value) = fixture();
    let _ = std::panic::catch_unwind(|| {
        let _lock = scope.cache.lock().unwrap();
        panic!("authored cache poison");
    });
    take_decode_counts();
    for _ in 0..2 {
        assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    }
    assert_eq!(take_decode_counts().get(&r), Some(&2));
}

#[test]
fn oversized_dom_retains_only_bounded_canonical_proof_and_reparses_isolated_values() {
    let scope = TestScope::new(2048);
    let (_dir, store, r, value) = fixture();
    take_read_counts();
    take_decode_counts();
    take_canonical_counts();
    for _ in 0..3 {
        let mut returned = store.json(&r, std::slice::from_ref(&r)).unwrap();
        assert_eq!(returned, value);
        returned["tag"] = json!("isolated mutation");
    }
    assert!(scope.contains(&r));
    assert!(!scope.has_value(&r));
    assert!(scope.bytes() <= 2048);
    assert_eq!(take_read_counts()[&r], 3);
    assert_eq!(take_decode_counts()[&r], 3);
    assert_eq!(take_canonical_counts()[&r], 1);
}

#[test]
fn canonical_proof_markers_evict_fifo_and_oversized_keys_bypass() {
    let sizing = TestScope::new(2048);
    let (_dir, store, r, value) = fixture();
    let mut second = value.clone();
    second["tag"] = json!("second marker");
    let other = store.write_json(&second).unwrap();
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    assert!(!sizing.has_value(&r));
    let bytes = sizing.bytes();
    drop(sizing);
    let scope = TestScope::new(bytes);
    take_decode_counts();
    take_canonical_counts();
    store.json(&r, std::slice::from_ref(&r)).unwrap();
    store.json(&other, std::slice::from_ref(&other)).unwrap();
    assert!(!scope.contains(&r));
    assert!(scope.contains(&other));
    assert!(!scope.has_value(&other));
    assert!(scope.bytes() <= bytes);
    assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    assert_eq!(take_decode_counts()[&r], 2);
    assert_eq!(take_canonical_counts()[&r], 2);
    drop(scope);
    let scope = TestScope::new(bytes - 1);
    take_canonical_counts();
    for _ in 0..2 {
        assert_eq!(store.json(&r, std::slice::from_ref(&r)).unwrap(), value);
    }
    assert!(!scope.contains(&r));
    assert_eq!(scope.bytes(), 0);
    assert_eq!(take_canonical_counts()[&r], 2);
}

#[test]
fn scoped_decode_and_read_counters_are_isolated_between_test_threads() {
    let (_dir, store, r, _) = fixture();
    let jobs = (0..2)
        .map(|_| {
            let store = store.clone();
            let r = r.clone();
            std::thread::spawn(move || {
                let _scope = TestScope::new(LIMIT);
                take_read_counts();
                take_decode_counts();
                for _ in 0..2 {
                    store.json(&r, std::slice::from_ref(&r)).unwrap();
                }
                (take_read_counts()[&r], take_decode_counts()[&r])
            })
        })
        .collect::<Vec<_>>();
    for job in jobs {
        assert_eq!(job.join().unwrap(), (2, 1));
    }
}
