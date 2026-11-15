//! Wire 1.2.0 conformance tables (whisperbook-contracts 40eee30), copied under
//! tests/fixtures/slices-language and run against the pure decision modules.
//! Refreshed from 3b203b9 (round 3), where they changed: cast.attribute.json,
//! dereferenced-grants.json, read-as-script.json and segmentation.json.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use whisperbook_conductor::{
    analysis::{analysis_mode, AnalysisMode},
    artifact::{reference, ArtifactRef},
    capabilities::{language_matches, Capabilities, Honours, Operation},
    grants::dereferenced_set,
    language::{project_block, voice_language_policy, voice_languages},
    planner::TextRange,
};

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/slices-language")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}
fn editing_case(id: &str) -> Value {
    fixture("conductor-editing.json")["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("{id}"))["instance"]
        .clone()
}

#[test]
fn language_projection_vectors() {
    let vectors = fixture("language-projection.json");
    let book_language = vectors["book_language"].as_str().unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 13);
    for case in cases {
        let edits = case["edits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    serde_json::from_value::<TextRange>(e["range"].clone()).unwrap(),
                    e["replacement"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<Vec<_>>();
        let projected = project_block(book_language, &case["block"], &edits).unwrap();
        assert_eq!(projected, case["expected"], "{}", case["id"]);
    }
}

#[test]
fn capability_profile_vectors() {
    let vectors = fixture("capability-profiles.json");
    for case in vectors["tag_cases"].as_array().unwrap() {
        let advertised: Vec<String> = serde_json::from_value(case["advertised"].clone()).unwrap();
        assert_eq!(
            language_matches(case["requested"].as_str().unwrap(), &advertised),
            case["expected"] == "match",
            "{}",
            case["id"]
        );
    }
    let caps = Capabilities::parse(&vectors["capabilities"]).unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let op = caps
            .operation(case["operation_id"].as_str().unwrap())
            .unwrap();
        let outcome = match op.entry(&case["profile"]) {
            None => "unsupported",
            Some(entry) => {
                if let Some(language) = case["language"].as_str() {
                    if language_matches(language, op.entry_languages(entry)) {
                        "accept"
                    } else {
                        "unsupported"
                    }
                } else {
                    match Operation::honours(entry, case["required_feature"].as_str().unwrap()) {
                        Honours::Yes => "accept",
                        Honours::No => "unsupported",
                        Honours::NotInferable => "not_inferable",
                    }
                }
            }
        };
        assert_eq!(outcome, case["expected"], "{}", case["id"]);
    }
}

#[test]
fn dereferenced_grant_vectors() {
    let vectors = fixture("dereferenced-grants.json");
    let artifacts: BTreeMap<String, Value> = vectors["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (reference(a).unwrap().sha256, a.clone()))
        .collect();
    let load = |r: &ArtifactRef| {
        artifacts.get(&r.sha256).cloned().ok_or_else(|| {
            whisperbook_conductor::Error::domain("artifact_not_granted", r.sha256.clone())
        })
    };
    let no_closure =
        |_: &[ArtifactRef]| -> whisperbook_conductor::Result<Vec<ArtifactRef>> { unreachable!() };
    for case in vectors["cases"].as_array().unwrap() {
        let request = &case["request"];
        let mut actual = dereferenced_set(
            request["operation_id"].as_str().unwrap(),
            &request["payload"],
            &load,
            &no_closure,
        )
        .unwrap();
        let mut expected: Vec<ArtifactRef> =
            serde_json::from_value(request["input_artifacts"].clone()).unwrap();
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected, "{}", case["id"]);
    }
}

#[test]
fn conductor_editing_examples_follow_from_their_inputs() {
    // set_cast_processor: the example processor gives the example mode.
    let command = editing_case("set_cast_processor");
    let profile = &command["payload"]["profile"];
    let caps = Capabilities::parse(&command["payload"]["capabilities"]).unwrap();
    let decision = analysis_mode(&caps, profile, 2);
    assert_eq!(
        json!({"analysis_mode":decision.mode}),
        editing_case("set_cast_processor-result")
    );
    // The same processor without slices or reading_book 2, for a version-2
    // reading: exactly the example's missing input versions.
    let mut legacy = command["payload"]["capabilities"].clone();
    for op in legacy["operations"].as_array_mut().unwrap() {
        op["features"] = json!([]);
        for input in op["input_schema_versions"].as_array_mut().unwrap() {
            if input["schema_id"] == "whisperbook.reading_book" {
                input["versions"] = json!([1]);
            }
        }
    }
    let decision = analysis_mode(&Capabilities::parse(&legacy).unwrap(), profile, 2);
    assert_eq!(decision.mode, AnalysisMode::Unavailable);
    assert_eq!(
        json!(decision.missing_input_versions),
        editing_case("work-analysis-unavailable")["analysis"]["missing_input_versions"]
    );
    assert_eq!(
        analysis_mode(&Capabilities::parse(&legacy).unwrap(), profile, 1).mode,
        AnalysisMode::WholeBook
    );

    // set_voice_capabilities: the French-only entry of the example Voice, the
    // block-language reading and the read-as Script give the example policy.
    let voice = editing_case("set_voice_capabilities")["payload"]["capabilities"].clone();
    let french_only = json!({"profile_id":"french-only","adapter_id":"example-voice","adapter_version":"0.2.0","model_assets":[],"settings":{}});
    let languages = voice_languages(&voice, &french_only).unwrap();
    assert_eq!(languages, ["fr"]);
    let reading = fixture("block-language-reading_book.json");
    let mut script = fixture("read-as-script.json");
    assert_eq!(script["reading_book"], json!(reference(&reading).unwrap()));
    for u in script["utterances"].as_array_mut().unwrap() {
        u.as_object_mut().unwrap().remove("read_as");
    }
    let scripts = BTreeMap::from([("ch1".to_owned(), script)]);
    let policy = voice_language_policy(&reading, Some(&languages), &scripts).unwrap();
    assert_eq!(
        json!({"voice_language_policy":policy}),
        editing_case("set_voice_capabilities-result")
    );
    assert_eq!(
        json!(policy),
        editing_case("snapshot-v2-voice-language-policy")["voice_language_policy"]
    );
    let english = voice_language_policy(&reading, Some(&["en".to_owned()]), &scripts).unwrap();
    assert_eq!(
        json!(english),
        editing_case("work-voice-book-language-unsupported")["voice_language_policy"]
    );
}
