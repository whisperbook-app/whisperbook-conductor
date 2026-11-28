use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{canonical, ArtifactRef, Store},
    protocol::{
        self, ExecutionContext, Invocation, DEREFERENCED_FEATURE, UTTERANCE_ANCHOR_FEATURE,
        WINDOW_FEATURE,
    },
};

fn fixture(language: &str) -> (tempfile::TempDir, Store, Invocation, u64) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(language);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let mut grants: Vec<ArtifactRef> = manifest["artifacts"]
        .as_object()
        .unwrap()
        .values()
        .map(|value| serde_json::from_value(value.clone()).unwrap())
        .collect();
    for r in &grants {
        store
            .write(
                r,
                &std::fs::read(root.join("objects").join(&r.sha256)).unwrap(),
            )
            .unwrap();
    }
    let artifacts = &manifest["artifacts"];
    let read = |field: &str| {
        store
            .json(
                &serde_json::from_value(artifacts[field].clone()).unwrap(),
                &grants,
            )
            .unwrap()
    };
    let reading = read("reading_book");
    let mut segmentation = read("segmentation");
    let mut attribution = read("attribution");
    let original_span = segmentation["spans"][0].clone();
    let original_decision = attribution["decisions"][0].clone();
    let block = reading["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["block_id"] == original_span["block_id"])
        .unwrap();
    let text = block["text"].as_str().unwrap();
    let start = original_span["range"]["start"].as_u64().unwrap() as usize;
    let end = original_span["range"]["end"].as_u64().unwrap() as usize;
    let mut decisions = Vec::new();
    let spans: Vec<Value> = text[start..end]
        .char_indices()
        .enumerate()
        .map(|(i, (offset, character))| {
            let id = format!("window-span-{i}");
            let mut decision = original_decision.clone();
            decision["span_id"] = json!(id);
            decisions.push(decision);
            let mut span = original_span.clone();
            span["span_id"] = json!(id);
            span["range"] = json!({"start":start+offset,"end":start+offset+character.len_utf8()});
            span
        })
        .collect();
    let total = spans.len() as u64;
    segmentation["spans"] = json!(spans);
    let segmentation_ref = store.write_json(&segmentation).unwrap();
    attribution["segmentation"] = json!(segmentation_ref);
    attribution["decisions"] = json!(decisions);
    let attribution_ref = store.write_json(&attribution).unwrap();
    grants.extend([segmentation_ref.clone(), attribution_ref.clone()]);
    let invocation = serde_json::from_value(json!({"execution_id":format!("window-{language}"),"attempt_id":"1",
        "request":{"operation_id":"conductor.plan_window","operation_version":1,
            "payload":{"reading_book":artifacts["reading_book"],"segmentation":segmentation_ref,
                "attribution":attribution_ref,"voice_assignment":artifacts["voice_assignment"],"start_ordinal":0,"max_utterances":3},
            "input_artifacts":grants,"required_features":[WINDOW_FEATURE],
            "execution_profile":{"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}}}})).unwrap();
    (dir, store, invocation, total)
}
fn output(store: &Store, events: &[Value]) -> (Value, Value) {
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[2]["type"], "completed", "{events:?}");
    for (i, event) in events.iter().enumerate() {
        assert_eq!(event["sequence"], i);
    }
    let refs: Vec<ArtifactRef> =
        serde_json::from_value(events[2]["result"]["output_refs"].clone()).unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0].schema_id, "whisperbook.script_fragment");
    assert_eq!(refs[1].schema_id, "whisperbook.script");
    assert_eq!(events[0]["artifact"], json!(refs[0]));
    assert_eq!(events[1]["artifact"], json!(refs[1]));
    let fragment = store.json(&refs[0], &refs).unwrap();
    let script = store.json(&refs[1], &refs).unwrap();
    assert_eq!(fragment["script"], json!(refs[1]));
    (fragment, script)
}

#[test]
fn advertised_window_operation_preserves_legacy_profile_and_execution_identity() {
    let capabilities = protocol::describe();
    assert_eq!(capabilities["wire_version"], "1.2.0");
    assert_eq!(capabilities["adapter_version"], "1.0.0");
    let operations = capabilities["operations"].as_array().unwrap();
    let old = operations
        .iter()
        .find(|op| op["operation_id"] == "conductor.plan")
        .unwrap();
    let new = operations
        .iter()
        .find(|op| op["operation_id"] == "conductor.plan_window")
        .unwrap();
    let profile = json!({"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}});
    assert_eq!(old["profiles"], json!([profile]));
    assert!(old["features"]
        .as_array()
        .unwrap()
        .contains(&json!(WINDOW_FEATURE)));
    assert!(old["features"]
        .as_array()
        .unwrap()
        .contains(&json!(UTTERANCE_ANCHOR_FEATURE)));
    // The window operation also advertises the two input features, on the
    // operation and on its profile entry, version 2 of the inputs they
    // admit, and both versions of its two outputs.
    let window_features = json!([
        WINDOW_FEATURE,
        "cast.chapter_slice.v1",
        "reading.block_language.v1",
        "conductor.passages.v1",
        DEREFERENCED_FEATURE
    ]);
    let mut new_profile = profile;
    new_profile["features"] = window_features.clone();
    assert_eq!(new["profiles"], json!([new_profile]));
    assert_eq!(new["features"], window_features);
    assert!(!old["features"]
        .as_array()
        .unwrap()
        .contains(&json!(DEREFERENCED_FEATURE)));
    assert_eq!(
        new["output_schema_versions"],
        json!([
            {"schema_id":"whisperbook.script_fragment","versions":[1,2]},
            {"schema_id":"whisperbook.script","versions":[1,2]}
        ])
    );
    assert_eq!(
        new["input_schema_versions"],
        json!([
            {"schema_id":"whisperbook.reading_book","versions":[1,2]},
            {"schema_id":"whisperbook.segmentation","versions":[1,2]},
            {"schema_id":"whisperbook.attribution","versions":[1,2]},
            {"schema_id":"whisperbook.voice_assignment","versions":[1]}
        ])
    );
}

#[test]
fn wire_windows_have_durable_artifacts_fixed_coverage_and_exact_legacy_rows() {
    for language in ["en", "fr"] {
        let (_dir, store, mut inv, total) = fixture(language);
        let mut full = inv.clone();
        full.request.operation_id = "conductor.plan".into();
        full.request.required_features.clear();
        for field in ["start_ordinal", "max_utterances"] {
            full.request.payload.as_object_mut().unwrap().remove(field);
        }
        let legacy = protocol::execute(&full, &store);
        let legacy_ref: ArtifactRef =
            serde_json::from_value(legacy[0]["artifact"].clone()).unwrap();
        let whole = store
            .json(&legacy_ref, std::slice::from_ref(&legacy_ref))
            .unwrap();
        let mut all = Vec::new();
        loop {
            let events = protocol::execute(&inv, &store);
            let (fragment, script) = output(&store, &events);
            assert!(canonical(&script).unwrap().len() <= 131072);
            assert_eq!(script["schema_version"], 1);
            all.extend(script["utterances"].as_array().unwrap().clone());
            assert_eq!(
                events[2]["result"]["implementation_provenance"]["adapter_version"],
                "1.0.0"
            );
            assert_eq!(events[2]["result"]["coverage"]["status"], "partial");
            if fragment["status"] == "final" {
                break;
            }
            inv.request
                .payload
                .as_object_mut()
                .unwrap()
                .remove("start_ordinal");
            inv.request.payload["cursor"] = fragment["next_cursor"].clone();
        }
        assert_eq!(json!(all), whole["utterances"]);
        inv.request
            .payload
            .as_object_mut()
            .unwrap()
            .remove("cursor");
        inv.request.payload["start_ordinal"] = json!(0);
        inv.request.payload["max_utterances"] = json!(64);
        let events = protocol::execute(&inv, &store);
        let (fragment, _) = output(&store, &events);
        assert_eq!(events[2]["result"]["coverage"]["status"], "complete");
        assert_eq!(fragment["end_ordinal"], total);
        inv.request.payload["start_ordinal"] = json!(total);
        let events = protocol::execute(&inv, &store);
        let (fragment, script) = output(&store, &events);
        assert_eq!(fragment["status"], "final");
        assert_eq!(script["utterances"], json!([]));
        assert_eq!(events[2]["result"]["coverage"]["status"], "partial");
    }
}

#[test]
fn window_feature_profile_version_and_closed_payload_errors_are_typed_before_reads() {
    let (_dir, store, inv, _) = fixture("en");
    let mut cases = Vec::new();
    let mut bad = inv.clone();
    bad.request.required_features.clear();
    cases.push((bad, "invalid_input"));
    let mut bad = inv.clone();
    bad.request.required_features.push("unknown.feature".into());
    cases.push((bad, "unsupported"));
    let mut bad = inv.clone();
    bad.request.operation_version = 2;
    cases.push((bad, "unsupported"));
    let mut bad = inv.clone();
    bad.request.execution_profile.adapter_version = "1.1.0".into();
    cases.push((bad, "unsupported"));
    let mut bad = inv.clone();
    bad.request
        .execution_profile
        .settings
        .insert("ignored".into(), json!(true));
    cases.push((bad, "unsupported"));
    let mut bad = inv.clone();
    bad.request.payload["accepted_cast"] = json!(null);
    cases.push((bad, "invalid_input"));
    // A version-2 reading_book without reading.block_language.v1 breaks the
    // request schema: invalid_input, before any feature is negotiated.
    let mut bad = inv.clone();
    bad.request.payload["reading_book"]["schema_version"] = json!(2);
    cases.push((bad, "invalid_input"));
    // Versions the operation does not advertise stay unsupported.
    let mut bad = inv.clone();
    bad.request.payload["reading_book"]["schema_version"] = json!(3);
    cases.push((bad, "unsupported"));
    let mut bad = inv.clone();
    bad.request.payload["voice_assignment"]["schema_version"] = json!(2);
    cases.push((bad, "unsupported"));
    for (bad, expected) in cases {
        let missing = tempfile::tempdir().unwrap();
        let empty_store = Store::new(missing.path());
        let events = protocol::execute(&bad, &empty_store);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "failed");
        assert_eq!(events[0]["error"]["code"], expected, "{events:?}");
    }
    let mut legacy = inv.clone();
    legacy.request.operation_id = "conductor.plan".into();
    assert_eq!(
        protocol::execute(&legacy, &store)[0]["error"]["code"],
        "unsupported"
    );
    let mut anchor_feature = inv.clone();
    anchor_feature
        .request
        .required_features
        .push(UTTERANCE_ANCHOR_FEATURE.into());
    assert_eq!(
        protocol::execute(&anchor_feature, &store)[0]["error"]["code"],
        "unsupported"
    );
    anchor_feature.request.operation_id = "conductor.plan".into();
    anchor_feature.request.required_features = vec![UTTERANCE_ANCHOR_FEATURE.into()];
    assert_eq!(
        protocol::execute(&anchor_feature, &store)[0]["error"]["code"],
        "unsupported"
    );
}

#[test]
fn window_grants_cursor_limits_and_cancellation_return_one_terminal_failure() {
    let (_dir, store, inv, total) = fixture("fr");
    let mut cases = Vec::new();
    let mut bad = inv.clone();
    bad.request
        .input_artifacts
        .retain(|r| r.schema_id != "whisperbook.attribution");
    cases.push((bad, "invalid_input"));
    let mut bad = inv.clone();
    bad.request.payload["start_ordinal"] = json!(total + 1);
    cases.push((bad, "invalid_input"));
    let mut bad = inv.clone();
    bad.request.payload["max_script_bytes"] = json!(1);
    cases.push((bad, "resource_exhausted"));
    let mut bad = inv.clone();
    bad.limits.max_output_bytes = Some(1);
    cases.push((bad, "resource_exhausted"));
    let mut bad = inv.clone();
    bad.limits.max_input_bytes = Some(1);
    cases.push((bad, "resource_exhausted"));
    let mut bad = inv.clone();
    bad.limits.max_memory_bytes = Some(100000);
    cases.push((bad, "unsupported"));
    let events = protocol::execute(&inv, &store);
    let (fragment, _) = output(&store, &events);
    let mut bad = inv.clone();
    bad.request
        .payload
        .as_object_mut()
        .unwrap()
        .remove("start_ordinal");
    bad.request.payload["cursor"] = fragment["next_cursor"].clone();
    bad.request.payload["cursor"]["plan_key"] = json!("0".repeat(64));
    cases.push((bad, "conflict"));
    for (bad, expected) in cases {
        let events = protocol::execute(&bad, &store);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["type"], "failed");
        assert_eq!(events[0]["error"]["code"], expected, "{events:?}");
    }
    let context = ExecutionContext::new(&store, Default::default());
    context
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let events = protocol::execute_with_context(&inv, &context);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "cancelled");
}

#[test]
fn the_passages_feature_is_advertised_and_merges_one_speakers_spans_on_the_wire() {
    let capabilities = protocol::describe();
    for operation in ["conductor.plan", "conductor.plan_window"] {
        let op = capabilities["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["operation_id"] == operation)
            .unwrap();
        assert!(
            op["features"]
                .as_array()
                .unwrap()
                .contains(&json!("conductor.passages.v1")),
            "{operation}"
        );
    }
    let (_dir, store, mut inv, total) = fixture("en");
    assert!(total > 1);
    inv.request
        .required_features
        .push("conductor.passages.v1".into());
    let (fragment, script) = output(&store, &protocol::execute(&inv, &store));
    let utterances = script["utterances"].as_array().unwrap();
    // One speaker's one-character spans: passages of up to 400 bytes, not one per character.
    assert!(
        fragment["total_utterances"].as_u64().unwrap() < total,
        "{fragment}"
    );
    for pair in utterances.windows(2) {
        assert_eq!(pair[0]["range"]["end"], pair[1]["range"]["start"]);
    }
    assert!(utterances
        .iter()
        .all(|u| u["text"].as_str().unwrap().len() <= 400));
    let p: whisperbook_conductor::window_plan::PlanWindowPayload =
        serde_json::from_value(inv.request.payload.clone()).unwrap();
    assert_eq!(fragment["plan_key"], json!(p.plan_key_with(true).unwrap()));
}
