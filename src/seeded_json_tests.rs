use super::*;
use serde_json::json;
fn fixture() -> (tempfile::TempDir, Store, ArtifactRef, Value) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let value = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"fr","blocks":[{"block_id":"b","text":"Élodie 😀."}],"source_map":[]});
    let reference = store.write_json(&value).unwrap();
    (dir, store, reference, value)
}
#[test]
fn exact_seed_is_borrowed_only_after_fresh_authorization_hash_and_canonical_proof() {
    for limit in [0, 2048, 128 * 1024 * 1024] {
        let _scope = DecodeCacheScope::new(limit);
        let (_dir, store, r, value) = fixture();
        take_read_counts();
        take_decode_counts();
        take_canonical_counts();
        for _ in 0..2 {
            let checked = store
                .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
                .unwrap();
            assert!(matches!(checked, VerifiedJson::Borrowed(_)));
            assert!(std::ptr::eq(&*checked, &value));
        }
        assert_eq!(take_read_counts()[&r], 2);
        assert!(!take_decode_counts().contains_key(&r));
        assert_eq!(take_canonical_counts()[&r], 2);
        assert_eq!(
            store
                .json_seeded(&r, &[], Some((&r, &value)))
                .err()
                .unwrap()
                .code(),
            "artifact_not_granted"
        );
        std::fs::write(store.root().join("objects").join(&r.sha256), b"corrupt").unwrap();
        assert_eq!(
            store
                .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
                .err()
                .unwrap()
                .code(),
            "artifact_integrity"
        );
    }
}
#[test]
fn stale_or_malformed_seed_falls_back_to_the_same_fresh_bytes_once() {
    let _scope = DecodeCacheScope::new(0);
    let (_dir, store, r, value) = fixture();
    for case in 0..3 {
        let mut stale = value.clone();
        match case {
            0 => stale["blocks"][0]["text"] = json!("stale"),
            1 => stale["schema_version"] = json!(2),
            _ => stale = Value::Null,
        }
        take_read_counts();
        take_decode_counts();
        let checked = store
            .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &stale)))
            .unwrap();
        assert!(matches!(checked, VerifiedJson::Shared(_)));
        assert_eq!(*checked, value);
        assert_eq!(take_read_counts()[&r], 1);
        assert_eq!(take_decode_counts()[&r], 1);
    }
    let mut unrelated = r.clone();
    unrelated.byte_length += 1;
    let checked = store
        .json_seeded(&r, std::slice::from_ref(&r), Some((&unrelated, &value)))
        .unwrap();
    assert!(matches!(checked, VerifiedJson::Shared(_)));
}

#[test]
fn canonical_equivalent_but_differently_typed_numeric_seed_falls_back() {
    let _scope = DecodeCacheScope::new(0);
    let (_dir, store, _, mut value) = fixture();
    value["blocks"][0]["range"] = json!({"start":0,"end":5});
    let r = store.write_json(&value).unwrap();
    let mut seed = value.clone();
    seed["blocks"][0]["range"]["start"] = json!(0.0);
    assert_eq!(canonical(&seed).unwrap(), canonical(&value).unwrap());
    assert!(seed["blocks"][0]["range"]["start"].as_u64().is_none());
    take_read_counts();
    take_decode_counts();
    let checked = store
        .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &seed)))
        .unwrap();
    assert!(matches!(checked, VerifiedJson::Shared(_)));
    assert_eq!(checked["blocks"][0]["range"]["start"].as_u64(), Some(0));
    assert_eq!(take_read_counts()[&r], 1);
    assert_eq!(take_decode_counts()[&r], 1);
    assert!(!seed_numbers_stable(&json!(9_007_199_254_740_992u64)));
}
#[test]
fn seed_never_hides_full_ref_header_canonical_missing_store_or_symlink_failures() {
    let _scope = DecodeCacheScope::new(0);
    let (_dir, store, r, value) = fixture();
    for case in 0..4 {
        let mut bad = r.clone();
        match case {
            0 => bad.schema_id = "whisperbook.raw_book".into(),
            1 => bad.schema_version = 2,
            2 => bad.byte_length += 1,
            _ => bad.media_type = "text/plain".into(),
        }
        let old = store.json(&bad, std::slice::from_ref(&bad)).unwrap_err();
        let new = store
            .json_seeded(&bad, std::slice::from_ref(&bad), Some((&bad, &value)))
            .err()
            .unwrap();
        assert_eq!(old.json(), new.json());
    }
    for wrong_header in [false, true] {
        let mut v = value.clone();
        if wrong_header {
            v["schema_version"] = json!(2);
        }
        let mut bytes = canonical(&v).unwrap();
        if !wrong_header {
            bytes.push(b'\n');
        }
        let mut bad = r.clone();
        bad.sha256 = digest(&bytes);
        bad.byte_length = bytes.len() as u64;
        store.write(&bad, &bytes).unwrap();
        let old = store.json(&bad, std::slice::from_ref(&bad)).unwrap_err();
        let new = store
            .json_seeded(&bad, std::slice::from_ref(&bad), Some((&bad, &value)))
            .err()
            .unwrap();
        assert_eq!(old.json(), new.json());
    }
    let other = tempfile::tempdir().unwrap();
    let alternate = Store::new(other.path());
    assert!(alternate
        .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
        .is_err());
    alternate.write(&r, &canonical(&value).unwrap()).unwrap();
    assert!(matches!(
        alternate
            .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
            .unwrap(),
        VerifiedJson::Borrowed(_)
    ));
    #[cfg(unix)]
    {
        let target = other.path().join("target");
        std::fs::write(&target, canonical(&value).unwrap()).unwrap();
        let path = store.root().join("objects").join(&r.sha256);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&target, path).unwrap();
        let old = store.json(&r, std::slice::from_ref(&r)).unwrap_err();
        let new = store
            .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
            .err()
            .unwrap();
        assert_eq!(new.code(), "artifact_integrity");
        assert_eq!(old.json(), new.json());
        std::fs::write(target, b"changed target").unwrap();
        assert_eq!(
            store
                .json_seeded(&r, std::slice::from_ref(&r), Some((&r, &value)))
                .err()
                .unwrap()
                .code(),
            "artifact_integrity"
        );
    }
}
