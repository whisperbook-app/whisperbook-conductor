use super::*;
use crate::artifact::{digest, take_read_counts};

fn fixture(language: &str) -> (tempfile::TempDir, Store, Invocation) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(language);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let grants: Vec<ArtifactRef> = manifest["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| serde_json::from_value(v.clone()).unwrap())
        .collect();
    for r in &grants {
        store
            .write(
                r,
                &std::fs::read(root.join("objects").join(&r.sha256)).unwrap(),
            )
            .unwrap();
    }
    let a = &manifest["artifacts"];
    let inv=serde_json::from_value(json!({"execution_id":"authored-grant-fixture","attempt_id":"1","request":{"operation_id":"conductor.plan_window","operation_version":1,"payload":{"reading_book":a["reading_book"],"segmentation":a["segmentation"],"attribution":a["attribution"],"voice_assignment":a["voice_assignment"],"start_ordinal":0,"max_utterances":1},"input_artifacts":grants,"required_features":[WINDOW_FEATURE],"execution_profile":{"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}}}})).unwrap();
    (dir, store, inv)
}
fn direct(inv: &Invocation) -> Invocation {
    let mut inv = inv.clone();
    inv.request.input_artifacts = [
        "reading_book",
        "segmentation",
        "attribution",
        "voice_assignment",
    ]
    .into_iter()
    .map(|field| serde_json::from_value(inv.request.payload[field].clone()).unwrap())
    .collect();
    inv
}
fn success(events: &[Value]) {
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[2]["type"], "completed", "{events:?}");
}
fn failure(events: &[Value], code: &str) {
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["type"], "failed");
    assert_eq!(events[0]["error"]["code"], code, "{events:?}");
}

#[test]
fn dereferenced_window_reads_exactly_four_inputs_once_with_identical_output_bytes() {
    for language in ["en", "fr"] {
        let (_dir, store, full) = fixture(language);
        take_read_counts();
        let expected = execute(&full, &store);
        success(&expected);
        let full_counts = take_read_counts();
        let direct = direct(&full);
        take_read_counts();
        let actual = execute(&direct, &store);
        let counts = take_read_counts();
        success(&actual);
        assert_eq!(
            actual[2]["result"]["output_refs"],
            expected[2]["result"]["output_refs"]
        );
        assert_eq!(counts.len(), 4);
        for r in &direct.request.input_artifacts {
            assert_eq!(counts.get(r), Some(&1), "{} read count", r.schema_id);
            assert_eq!(
                full_counts.get(r),
                Some(&1),
                "{} full grant-set read count",
                r.schema_id
            );
        }
        assert_eq!(full_counts.len(), 4);
        let mut legacy = full.clone();
        legacy.request.operation_id = "conductor.plan".into();
        legacy.request.required_features.clear();
        for field in ["start_ordinal", "max_utterances"] {
            legacy
                .request
                .payload
                .as_object_mut()
                .unwrap()
                .remove(field);
        }
        take_read_counts();
        let legacy_events = execute(&legacy, &store);
        assert_eq!(legacy_events[1]["type"], "completed");
        let legacy_counts = take_read_counts();
        assert!(legacy_counts.len() > 4);
        for r in &direct.request.input_artifacts {
            assert_eq!(legacy_counts.get(r), Some(&2));
        }
        let transitive = full
            .request
            .input_artifacts
            .iter()
            .find(|r| r.schema_id == "whisperbook.source_bytes")
            .unwrap();
        std::fs::write(
            store.root().join("objects").join(&transitive.sha256),
            b"corrupt unused transitive bytes",
        )
        .unwrap();
        success(&execute(&direct, &store));
        success(&execute(&full, &store));
        failure(&execute(&legacy, &store), "integrity_failure");
        std::fs::remove_file(store.root().join("objects").join(&transitive.sha256)).unwrap();
        success(&execute(&direct, &store));
        success(&execute(&full, &store));
        failure(&execute(&legacy, &store), "unavailable");
    }
}

#[test]
fn dereferenced_grants_remain_full_reference_scoped_and_reject_corrupt_direct_bytes() {
    let (_dir, store, full) = fixture("fr");
    let inv = direct(&full);
    for r in &inv.request.input_artifacts {
        let mut missing = inv.clone();
        missing.request.input_artifacts.retain(|a| a != r);
        failure(&execute(&missing, &store), "invalid_input");
        let path = store.root().join("objects").join(&r.sha256);
        let original = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"corrupt direct bytes").unwrap();
        failure(&execute(&inv, &store), "integrity_failure");
        std::fs::write(path, original).unwrap();
    }
    let mut alias = inv.clone();
    alias.request.input_artifacts[0].byte_length += 1;
    failure(&execute(&alias, &store), "invalid_input");
}

#[test]
fn dereferenced_direct_headers_and_noncanonical_bytes_are_verified_before_planning() {
    let (_dir, store, full) = fixture("en");
    let inv = direct(&full);
    for noncanonical in [false, true] {
        let mut bad = inv.clone();
        let original = &inv.request.input_artifacts[0];
        let mut doc = store
            .json(original, std::slice::from_ref(original))
            .unwrap();
        let bytes = if noncanonical {
            let mut bytes = canonical(&doc).unwrap();
            bytes.push(b'\n');
            bytes
        } else {
            doc["schema_id"] = json!("whisperbook.raw_book");
            canonical(&doc).unwrap()
        };
        let mut reference = original.clone();
        reference.sha256 = digest(&bytes);
        reference.byte_length = bytes.len() as u64;
        store.write(&reference, &bytes).unwrap();
        bad.request.payload["reading_book"] = json!(reference);
        bad.request.input_artifacts[0] = reference;
        failure(&execute(&bad, &store), "integrity_failure");
    }
    let mut unsupported = inv.clone();
    unsupported
        .request
        .required_features
        .push("grants.dereferenced.v2".into());
    failure(&execute(&unsupported, &store), "unsupported");
    let mut selector = inv.clone();
    selector
        .request
        .required_features
        .push(DEREFERENCED_FEATURE.into());
    failure(&execute(&selector, &store), "unsupported");
    let mut legacy = inv.clone();
    legacy.request.operation_id = "conductor.plan".into();
    legacy.request.required_features = vec![DEREFERENCED_FEATURE.into()];
    failure(&execute(&legacy, &store), "unsupported");
}

#[test]
fn dereferenced_window_still_validates_the_unselected_input_semantics() {
    let (_dir, store, full) = fixture("en");
    let mut inv = direct(&full);
    let segment_ref: ArtifactRef =
        serde_json::from_value(inv.request.payload["segmentation"].clone()).unwrap();
    let mut segmentation = store
        .json(&segment_ref, &inv.request.input_artifacts)
        .unwrap();
    let mut bad_span = segmentation["spans"][0].clone();
    bad_span["span_id"] = json!("invalid-tail");
    bad_span["block_id"] = json!("missing-block");
    segmentation["spans"].as_array_mut().unwrap().push(bad_span);
    let segmentation = store.write_json(&segmentation).unwrap();
    let attr_ref: ArtifactRef =
        serde_json::from_value(inv.request.payload["attribution"].clone()).unwrap();
    let mut attribution = store.json(&attr_ref, &inv.request.input_artifacts).unwrap();
    attribution["segmentation"] = json!(segmentation);
    let mut decision = attribution["decisions"][0].clone();
    decision["span_id"] = json!("invalid-tail");
    attribution["decisions"]
        .as_array_mut()
        .unwrap()
        .push(decision);
    let attribution = store.write_json(&attribution).unwrap();
    inv.request.payload["segmentation"] = json!(segmentation);
    inv.request.payload["attribution"] = json!(attribution);
    inv.request.input_artifacts[1] = segmentation;
    inv.request.input_artifacts[2] = attribution;
    failure(&execute(&inv, &store), "invalid_input");
}

#[test]
fn warm_decoded_inputs_do_not_bypass_cancellation() {
    let _cache = crate::artifact::DecodeCacheScope::new(128 * 1024 * 1024);
    let (_dir, store, full) = fixture("en");
    success(&execute(&full, &store));
    crate::artifact::take_read_counts();
    let context = ExecutionContext::new(&store, Default::default());
    context
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let events = execute_with_context(&full, &context);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "cancelled");
    assert!(crate::artifact::take_read_counts().is_empty());
}
