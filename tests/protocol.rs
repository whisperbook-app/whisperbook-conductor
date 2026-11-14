use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{ArtifactRef, Store},
    authority::synthesis_key,
    protocol::{self, ExecutionContext, Invocation},
};

fn fixture(language: &str) -> (tempfile::TempDir, Store, Invocation, Value) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(language);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let grants = manifest["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| serde_json::from_value::<ArtifactRef>(v.clone()).unwrap())
        .collect::<Vec<_>>();
    for r in &grants {
        store
            .write(
                r,
                &std::fs::read(root.join("objects").join(&r.sha256)).unwrap(),
            )
            .unwrap();
    }
    let a = &manifest["artifacts"];
    let invocation=serde_json::from_value(json!({"execution_id":format!("fixture-{language}"),"attempt_id":"1","request":{"operation_id":"conductor.plan","operation_version":1,"payload":{"reading_book":a["reading_book"],"segmentation":a["segmentation"],"attribution":a["attribution"],"voice_assignment":a["voice_assignment"]},"input_artifacts":grants,"required_features":[],"execution_profile":{"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":env!("CARGO_PKG_VERSION"),"model_assets":[],"settings":{}}}})).unwrap();
    (dir, store, invocation, manifest)
}
#[test]
fn published_en_fr_artifacts_plan_without_processor_source_dependencies() {
    for language in ["en", "fr"] {
        let (_dir, store, inv, manifest) = fixture(language);
        let events = protocol::execute(&inv, &store);
        assert_eq!(events.last().unwrap()["type"], "completed", "{events:?}");
        assert_eq!(events[0]["sequence"], 0);
        assert_eq!(events[1]["sequence"], 1);
        let output: ArtifactRef = serde_json::from_value(events[0]["artifact"].clone()).unwrap();
        let script = store.json(&output, std::slice::from_ref(&output)).unwrap();
        assert_eq!(script["utterances"].as_array().unwrap().len(), 1);
        let expected: ArtifactRef =
            serde_json::from_value(manifest["artifacts"]["script"].clone()).unwrap();
        let expected = store
            .json(&expected, std::slice::from_ref(&expected))
            .unwrap();
        assert_eq!(
            script["utterances"][0]["text"],
            expected["utterances"][0]["text"]
        );
    }
}
#[test]
fn grants_features_limits_and_cancellation_have_typed_terminal_events() {
    let (_dir, store, inv, _) = fixture("fr");
    // conductor.plan dereferences its payload references only (wire 1.2.0,
    // docs/payloads.md#dereferenced-references): an ungranted payload reference
    // fails, a reference nested in a granted artifact needs no grant.
    let mut ungranted = inv.clone();
    ungranted
        .request
        .input_artifacts
        .retain(|r| r.schema_id != "whisperbook.voice_assignment");
    let failed = protocol::execute(&ungranted, &store);
    assert_eq!(failed[0]["type"], "failed");
    assert_eq!(failed[0]["error"]["code"], "invalid_input");
    let mut payload_only = inv.clone();
    payload_only
        .request
        .input_artifacts
        .retain(|r| r.schema_id != "whisperbook.source_bytes");
    assert_eq!(
        protocol::execute(&payload_only, &store).last().unwrap()["type"],
        "completed"
    );
    let mut unsupported = inv.clone();
    unsupported
        .request
        .required_features
        .push("model.guaranteed-cast".into());
    assert_eq!(
        protocol::execute(&unsupported, &store)[0]["error"]["code"],
        "unsupported"
    );
    let mut limited = inv.clone();
    limited.limits.max_input_bytes = Some(1);
    assert_eq!(
        protocol::execute(&limited, &store)[0]["error"]["code"],
        "resource_exhausted"
    );
    let context = ExecutionContext::new(&store, Default::default());
    context
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        protocol::execute_with_context(&inv, &context)[0]["type"],
        "cancelled"
    );
}
#[test]
fn published_canonical_derivation_vectors_match() {
    let values: Value =
        serde_json::from_str(include_str!("fixtures/derivation-keys.json")).unwrap();
    for case in values["cases"].as_array().unwrap() {
        let features =
            serde_json::from_value::<Vec<String>>(case["required_features"].clone()).unwrap();
        let actual = synthesis_key(
            &case["render_request_content"],
            &case["execution_profile"],
            &features,
        )
        .unwrap();
        assert_eq!(actual, case["derivation_key"], "{}", case["id"]);
    }
}
#[test]
fn stable_c_json_abi_roundtrip_owns_output() {
    use std::ffi::{CStr, CString};
    let db = CString::new(":memory:").unwrap();
    let request = CString::new(r#"{"schema_version":1,"action":"describe"}"#).unwrap();
    unsafe {
        let result = whisperbook_conductor::ffi::wb_conductor_call(db.as_ptr(), request.as_ptr());
        assert!(!result.is_null());
        let value: Value = serde_json::from_str(CStr::from_ptr(result).to_str().unwrap()).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["result"]["adapter_id"], "whisperbook-conductor");
        whisperbook_conductor::ffi::wb_conductor_free(result);
        whisperbook_conductor::ffi::wb_conductor_free(std::ptr::null_mut());
    }
}
