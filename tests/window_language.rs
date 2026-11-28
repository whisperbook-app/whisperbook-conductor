//! Window planning with version-2 inputs, and the voice language policy in a
//! window book (the contract's docs/script-windows.md: "Version-2 inputs",
//! the additions to "Fragment adoption and gaps", "Voice languages and
//! `read_as`"). The `version_2_inputs` vectors of
//! conformance/script-windows.json are executed against the pure planner
//! through the wire and against the authority through its commands and
//! bounded reads, then the rules the vectors do not model.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use whisperbook_conductor::{
    analysis,
    artifact::{canonical, digest, reference, ArtifactRef, Store},
    authority::PageQuery,
    protocol::{self, Invocation, WINDOW_FEATURE, WINDOW_REQUIRED_FEATURES},
    window_plan::PlanWindowPayload,
    BookCommand, CommandReceipt, Conductor,
};

const SLICES: &str = "cast.chapter_slice.v1";
const LANGUAGE: &str = "reading.block_language.v1";
const FIELDS: [&str; 4] = [
    "reading_book",
    "segmentation",
    "attribution",
    "voice_assignment",
];
const NOT_AVAILABLE: &str = "is not available in a window book";

/// The contract's conformance file: the copy under tests/fixtures (the bytes
/// of contract commit 8ab1674 (whisperbook-contracts feature/passages)), or the contract tree named by WB_CONTRACT_DIR.
fn vectors() -> Value {
    let path = match std::env::var("WB_CONTRACT_DIR") {
        Ok(dir) => std::path::Path::new(&dir).join("conformance/script-windows.json"),
        Err(_) => std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/script-windows.json"),
    };
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}
fn aref(value: &Value) -> ArtifactRef {
    serde_json::from_value(value.clone()).unwrap()
}
fn size(value: &Value) -> usize {
    canonical(value).unwrap().len()
}
fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

/// One store holding every authored artifact of the file, version 1 and
/// version 2, and both authored source texts.
struct World {
    dir: tempfile::TempDir,
    store: Store,
    file: Value,
    /// Every stored reference: the grants a host with the whole closure sends.
    all: Vec<ArtifactRef>,
    docs: BTreeMap<String, Value>,
}
impl World {
    fn new() -> Self {
        let file = vectors();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let mut world = Self {
            dir,
            store,
            file: Value::Null,
            all: vec![],
            docs: BTreeMap::new(),
        };
        for (text, expected) in [
            (&file["source_utf8"], &file["source_bytes"]),
            (
                &file["version_2_inputs"]["source_utf8"],
                &file["version_2_inputs"]["source_bytes"],
            ),
        ] {
            let text = text.as_str().unwrap();
            let source = ArtifactRef {
                schema_id: "whisperbook.source_bytes".into(),
                schema_version: 1,
                sha256: digest(text.as_bytes()),
                media_type: "text/plain".into(),
                byte_length: text.len() as u64,
            };
            assert_eq!(json!(source), *expected);
            world.store.write(&source, text.as_bytes()).unwrap();
            world.all.push(source);
        }
        for artifact in file["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .chain(file["version_2_inputs"]["artifacts"].as_array().unwrap())
        {
            world.put(artifact);
        }
        world.file = file;
        world
    }
    fn section(&self) -> &Value {
        &self.file["version_2_inputs"]
    }
    fn put(&mut self, doc: &Value) -> ArtifactRef {
        let r = self.store.write_json(doc).unwrap();
        if !self.all.contains(&r) {
            self.all.push(r.clone());
        }
        self.docs.insert(r.sha256.clone(), doc.clone());
        r
    }
    fn doc(&self, reference: &Value) -> &Value {
        &self.docs[reference["sha256"].as_str().unwrap()]
    }
    fn read(&self, r: &ArtifactRef) -> Value {
        self.store.json(r, std::slice::from_ref(r)).unwrap()
    }
    fn plan(&self, id: &str) -> &Value {
        self.section()["plans"]
            .as_array()
            .unwrap()
            .iter()
            .find(|plan| plan["id"] == id)
            .unwrap_or_else(|| panic!("no plan {id}"))
    }
    /// A window by the name the vectors use: one of this section, or
    /// `version-1-fixture-N`, the Nth window of the version-1 vectors.
    fn window(&self, id: &str) -> Value {
        if let Some(index) = id.strip_prefix("version-1-fixture-") {
            return self.file["windows"][index.parse::<usize>().unwrap()].clone();
        }
        self.section()["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|window| window["id"] == id)
            .unwrap_or_else(|| panic!("no window {id}"))
            .clone()
    }
    /// Store a window's two artifacts, as the planner would have left them.
    fn stored(&mut self, id: &str) -> Value {
        let window = self.window(id);
        assert_eq!(json!(self.put(&window["script"])), window["script_ref"]);
        assert_eq!(json!(self.put(&window["fragment"])), window["fragment_ref"]);
        window
    }
    fn execute(&self, request: &Value) -> Vec<Value> {
        let invocation: Invocation = serde_json::from_value(
            json!({"execution_id":"window-language","attempt_id":"1","request":request}),
        )
        .unwrap();
        protocol::execute(&invocation, &self.store)
    }
    /// Run a request that must complete; its output references and documents.
    fn outputs(&self, request: &Value) -> Vec<(ArtifactRef, Value)> {
        let events = self.execute(request);
        let done = events.last().unwrap();
        assert_eq!(done["type"], "completed", "{events:?}");
        done["result"]["output_refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (aref(r), self.read(&aref(r))))
            .collect()
    }
    /// The wire code of a request that must fail.
    fn refusal(&self, request: &Value) -> String {
        let events = self.execute(request);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["type"], "failed", "{events:?}");
        events[0]["error"]["code"].as_str().unwrap().to_owned()
    }
    /// What conductor.plan emits for four inputs under these input features.
    fn full_plan(&self, inputs: &Value, features: &[String]) -> (ArtifactRef, Value) {
        let features = features
            .iter()
            .filter(|f| *f != WINDOW_FEATURE)
            .collect::<Vec<_>>();
        let grants = FIELDS.map(|field| inputs[field].clone());
        let mut outputs = self.outputs(&json!({"operation_id":"conductor.plan","operation_version":1,
            "payload":inputs,"input_artifacts":grants,"required_features":features,"execution_profile":planner_profile()}));
        assert_eq!(outputs.len(), 1);
        outputs.remove(0)
    }
    /// A plan_window request over four inputs; grants are those four alone.
    fn window_request(&self, inputs: &Value, features: &[String], selector: Value) -> Value {
        let mut payload = inputs.clone();
        for (key, value) in selector.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let grants = FIELDS.map(|field| inputs[field].clone());
        json!({"operation_id":"conductor.plan_window","operation_version":1,"payload":payload,
            "input_artifacts":grants,"required_features":features,"execution_profile":planner_profile()})
    }
    /// Every window from ordinal 0 through the cursors, as (manifest, Script).
    fn walk(&self, inputs: &Value, features: &[String], limits: Value) -> Vec<(Value, Value)> {
        let mut selector = limits.clone();
        selector["start_ordinal"] = json!(0);
        let mut windows = vec![];
        loop {
            let outputs = self.outputs(&self.window_request(inputs, features, selector));
            let (fragment, script) = (outputs[0].1.clone(), outputs[1].1.clone());
            assert_eq!(fragment["script"], json!(outputs[1].0));
            let next = fragment["next_cursor"].clone();
            windows.push((fragment, script));
            if next.is_null() {
                return windows;
            }
            selector = limits.clone();
            selector["cursor"] = next;
        }
    }
}
fn planner_profile() -> Value {
    json!({"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}})
}
fn plan_key(inputs: &Value) -> String {
    let mut payload = inputs.clone();
    payload["start_ordinal"] = json!(0);
    serde_json::from_value::<PlanWindowPayload>(payload)
        .unwrap()
        .plan_key()
        .unwrap()
}
fn utterances(script: &Value) -> Vec<Value> {
    script["utterances"].as_array().unwrap().clone()
}

// ------------------------------------------------------------------ planner

#[test]
fn window_operation_advertises_the_two_input_features_and_both_output_versions() {
    let capabilities = protocol::describe();
    let window = capabilities["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["operation_id"] == "conductor.plan_window")
        .unwrap();
    let features = strings(&window["features"]);
    for token in [WINDOW_FEATURE, SLICES, LANGUAGE] {
        assert!(features.iter().any(|f| f == token), "{token}");
        assert!(WINDOW_REQUIRED_FEATURES.contains(&token));
        for entry in window["profiles"].as_array().unwrap() {
            assert!(strings(&entry["features"]).iter().any(|f| f == token));
        }
    }
    let versions = |list: &str, name: &str| {
        window[list]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["schema_id"] == format!("whisperbook.{name}"))
            .unwrap()["versions"]
            .clone()
    };
    for name in ["reading_book", "segmentation", "attribution"] {
        assert_eq!(versions("input_schema_versions", name), json!([1, 2]));
    }
    assert_eq!(
        versions("input_schema_versions", "voice_assignment"),
        json!([1])
    );
    for name in ["script", "script_fragment"] {
        assert_eq!(versions("output_schema_versions", name), json!([1, 2]));
    }
    assert_eq!(window["operation_versions"], json!([1]));
    assert_eq!(capabilities["adapter_version"], "1.0.0");
}

/// The 4 `plans`: the canonical sequence is what conductor.plan emits from
/// the same inputs under the same input features, the plan key is the
/// unchanged formula over the four references, and the union of windows of
/// every size is that sequence, row for row.
#[test]
fn plans_are_the_conductor_plan_sequence_and_windows_of_any_size_join_to_it() {
    let world = World::new();
    let plans = world.section()["plans"].as_array().unwrap();
    assert_eq!(plans.len(), 4);
    let mut keys = vec![world.file["plan_key"].as_str().unwrap().to_owned()];
    for plan in plans {
        let name = plan["id"].as_str().unwrap();
        let (inputs, features) = (&plan["inputs"], strings(&plan["required_features"]));
        let (whole_ref, whole) = world.full_plan(inputs, &features);
        assert_eq!(whole, plan["whole_script"], "{name}");
        assert_eq!(json!(whole_ref), plan["whole_script_ref"], "{name}");
        assert_eq!(plan_key(inputs), plan["plan_key"], "{name}");
        keys.push(plan_key(inputs));
        // The Script version is the reading_book version, with either analysis version.
        assert_eq!(
            whole["schema_version"], inputs["reading_book"]["schema_version"],
            "{name}"
        );
        let rows = utterances(&whole);
        let total = rows.len() as u64;
        // The single-row size of every ordinal: the smallest byte limit under
        // which each window still makes progress.
        let mut single = 0;
        for count in [1, 3] {
            let windows = world.walk(inputs, &features, json!({"max_utterances":count}));
            let mut joined = vec![];
            for (fragment, script) in &windows {
                assert_eq!(fragment["schema_version"], whole["schema_version"]);
                assert_eq!(script["schema_version"], whole["schema_version"]);
                assert_eq!(fragment["plan_key"], plan["plan_key"]);
                assert_eq!(fragment["total_utterances"], total);
                assert_eq!(fragment["inputs"], *inputs);
                assert!(utterances(script)
                    .iter()
                    .all(|row| row.get("read_as").is_none()));
                if count == 1 {
                    single = single.max(size(script));
                }
                joined.extend(utterances(script));
            }
            assert_eq!(joined, rows, "{name}");
        }
        // Byte-limited windows end wherever the limit falls, also between
        // the parts of a split span; nothing is merged, split or skipped.
        let windows = world.walk(
            inputs,
            &features,
            json!({"max_utterances":64,"max_script_bytes":single}),
        );
        assert!(windows.len() > 1, "{name}");
        let joined = windows
            .iter()
            .flat_map(|(_, script)| utterances(script))
            .collect::<Vec<_>>();
        assert_eq!(joined, rows, "{name}");
        assert!(windows.iter().all(|(_, script)| size(script) <= single));
        if let Some(parts) = plan["split_spans"].as_object().filter(|s| !s.is_empty()) {
            // The split span of the vectors: parts in text order, one
            // language each, only the last carrying the pause.
            assert_eq!(*parts, json!({"t1-0":3}).as_object().unwrap().clone());
            let split = rows
                .iter()
                .filter(|row| row["block_id"] == "c1" && row["range"]["end"].as_u64() <= Some(35))
                .collect::<Vec<_>>();
            assert_eq!(
                split
                    .iter()
                    .map(|row| (
                        row["language"].as_str().unwrap(),
                        row["pause_after_ms"].as_u64().unwrap()
                    ))
                    .collect::<Vec<_>>(),
                [("fr", 0), ("en", 0), ("fr", 250)]
            );
            // Windows of one row end at each boundary inside the split.
            let one = world.walk(inputs, &features, json!({"max_utterances":1}));
            assert!(one.iter().any(|(fragment, script)| {
                fragment["status"] == "partial"
                    && script["utterances"][0]["pause_after_ms"] == 0
                    && script["utterances"][0]["language"] == "en"
            }));
        }
        if let Some(other) = plan["same_rows_as"].as_str() {
            let other = if other == "version-1-fixture" {
                &world.file
            } else {
                world.plan(other)
            };
            assert_eq!(whole["utterances"], other["whole_script"]["utterances"]);
            assert_ne!(plan["plan_key"], other["plan_key"]);
        }
    }
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 5, "different references never share a plan key");
}

/// The 5 `windows` of the section and the 6 of the version-1 vectors: the
/// exact manifest and Script bytes for the request as authored.
#[test]
fn window_vectors_emit_the_exact_manifest_and_script_bytes() {
    let world = World::new();
    let authored = world.section()["windows"].as_array().unwrap();
    assert_eq!(authored.len(), 5);
    let legacy = world.file["windows"].as_array().unwrap();
    assert_eq!(legacy.len(), 6);
    for window in authored.iter().chain(legacy) {
        let name = &window["id"];
        let outputs = world.outputs(&window["request"]);
        assert_eq!(outputs.len(), 2);
        assert_eq!(json!(outputs[0].0), window["fragment_ref"], "{name}");
        assert_eq!(outputs[0].1, window["fragment"], "{name}");
        assert_eq!(json!(outputs[1].0), window["script_ref"], "{name}");
        assert_eq!(outputs[1].1, window["script"], "{name}");
        let version = &window["fragment"]["inputs"]["reading_book"]["schema_version"];
        assert_eq!(
            outputs[0].0.schema_version,
            version.as_u64().unwrap() as u32
        );
        assert_eq!(
            outputs[1].0.schema_version,
            version.as_u64().unwrap() as u32
        );
        // The chapter slice of version-2 analysis is recomputed, never read:
        // the authored grants are the four payload references.
        assert_eq!(
            window["request"]["input_artifacts"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
    // A byte limit falls inside the split span; a version-1 reading with
    // slice-bound analysis keeps a version-1 Script and manifest.
    let limited = world.window("language-2-4-byte-limit");
    assert_eq!(limited["stopped_by"], "max_script_bytes");
    assert_eq!(limited["ends_inside_split_span"], "t1-0");
    let last = &limited["script"]["utterances"][1];
    assert_eq!(
        (&last["language"], &last["pause_after_ms"]),
        (&json!("en"), &json!(0))
    );
    let sliced = world.window("slices-0-2");
    assert_eq!(sliced["fragment"]["schema_version"], 1);
    assert_eq!(sliced["fragment"]["script"]["schema_version"], 1);
    assert_eq!(
        sliced["fragment"]["inputs"]["segmentation"]["schema_version"],
        2
    );
    assert_eq!(
        sliced["fragment"]["inputs"]["attribution"]["schema_version"],
        2
    );
}

/// `redundant_language_token`: the same four version-1 references without
/// and with the language token. conductor.plan emits a Script version 2 under
/// the token; window planning refuses the token, since one plan key would
/// otherwise name two Script versions.
#[test]
fn the_language_token_with_a_version_1_reading_is_invalid_for_window_planning_only() {
    let world = World::new();
    let case = &world.section()["redundant_language_token"];
    let (plain, tagged) = (&case["without_token"], &case["with_token"]);
    assert_eq!(plain["payload"], tagged["payload"]);
    let inputs = json!(FIELDS
        .iter()
        .map(|field| (field.to_string(), plain["payload"][*field].clone()))
        .collect::<BTreeMap<_, _>>());
    assert_eq!(plan_key(&inputs), case["plan_key"]);
    assert_eq!(case["plan_key"], world.file["plan_key"]);
    let outputs = world.outputs(plain);
    assert_eq!(
        json!({"script_version":outputs[1].1["schema_version"],"end_ordinal":outputs[0].1["end_ordinal"]}),
        case["expected_without_token"]
    );
    assert_eq!(case["expected"], "invalid_input");
    assert_eq!(world.refusal(tagged), "invalid_input");
    // The refusal is decided from the request alone, before any byte is read.
    let empty = tempfile::tempdir().unwrap();
    let invocation: Invocation = serde_json::from_value(
        json!({"execution_id":"redundant","attempt_id":"1","request":tagged}),
    )
    .unwrap();
    let events = protocol::execute(&invocation, &Store::new(empty.path()));
    assert_eq!(events[0]["error"]["code"], "invalid_input");
    // conductor.plan has no such rule: the same references under the token.
    let (_, script) = world.full_plan(&inputs, &[LANGUAGE.to_owned()]);
    assert_eq!(script, case["conductor_plan_with_token"]);
    assert_eq!(script["schema_version"], 2);
    // The slice token with version-1 analysis stays valid and changes no byte.
    let mut sliced = plain.clone();
    sliced["required_features"] = json!([WINDOW_FEATURE, SLICES]);
    let with_slices = world.outputs(&sliced);
    assert_eq!(with_slices[0].0, outputs[0].0);
    assert_eq!(with_slices[1].0, outputs[1].0);
}

/// The 7 `planning_rejections` and the negotiation cases a processor that
/// advertises the features can answer.
#[test]
fn planning_rejections_and_negotiation_cases_have_their_typed_outcome() {
    let world = World::new();
    let rejections = world.section()["planning_rejections"].as_array().unwrap();
    assert_eq!(rejections.len(), 7);
    for case in rejections {
        assert_eq!(
            world.refusal(&case["request"]),
            case["expected"].as_str().unwrap(),
            "{}",
            case["id"]
        );
    }
    let cases = world.section()["negotiation_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 9);
    let (mut run, mut skipped) = (0, vec![]);
    for case in cases {
        let name = case["id"].as_str().unwrap();
        // A case about a processor that advertises the window token alone
        // and answers unsupported cannot be asked of this one.
        let window_only = case["capabilities"] == "examples/script-windows/capabilities.json";
        if window_only && case["expected"] == "unsupported" {
            skipped.push(name);
            continue;
        }
        run += 1;
        match case["expected"].as_str().unwrap() {
            "accept" => {
                let outputs = world.outputs(&case["request"]);
                if let Some(index) = case["same_outputs_as_fixture_window"].as_u64() {
                    let window = &world.file["windows"][index as usize];
                    assert_eq!(json!(outputs[0].0), window["fragment_ref"], "{name}");
                    assert_eq!(json!(outputs[1].0), window["script_ref"], "{name}");
                }
            }
            expected => assert_eq!(world.refusal(&case["request"]), expected, "{name}"),
        }
    }
    assert_eq!(run, 7);
    assert_eq!(
        skipped,
        [
            "window-only-processor-refuses-language-reading",
            "window-only-processor-refuses-slice-analysis"
        ]
    );
}

/// A request that requires a feature the window operation does not support
/// still answers unsupported, with version-2 inputs as with version 1.
#[test]
fn a_feature_the_window_operation_lacks_is_still_unsupported() {
    let world = World::new();
    let plan = world.plan("language-slices");
    for extra in [
        "conductor.voice_languages.v1",
        "conductor.cast_analysis.v1",
        "conductor.character_identity.v1",
        "grants.dereferenced.v1",
        "reading.block_language.v2",
    ] {
        let mut features = strings(&plan["required_features"]);
        features.push(extra.into());
        let request = world.window_request(&plan["inputs"], &features, json!({"start_ordinal":0}));
        assert_eq!(world.refusal(&request), "unsupported", "{extra}");
    }
    // A request the schema refuses is invalid_input even when it also names
    // an unsupported feature: the schema comes first.
    let request = world.window_request(
        &plan["inputs"],
        &[
            WINDOW_FEATURE.into(),
            SLICES.into(),
            "unknown.feature".into(),
        ],
        json!({"start_ordinal":0}),
    );
    assert_eq!(world.refusal(&request), "invalid_input");
    // Input versions the operation does not advertise are unsupported.
    let mut inputs = plan["inputs"].clone();
    inputs["voice_assignment"]["schema_version"] = json!(2);
    let request = world.window_request(
        &inputs,
        &strings(&plan["required_features"]),
        json!({"start_ordinal":0}),
    );
    assert_eq!(world.refusal(&request), "unsupported");
}

// ---------------------------------------------------------------- authority

fn voice_profile() -> Value {
    json!({"profile_id":"french-only","adapter_id":"example-voice","adapter_version":"0.2.0","model_assets":[],"settings":{}})
}
/// A Voice describe document whose pinned entry speaks `languages`.
fn voice_capabilities(languages: &Value) -> Value {
    let mut entry = voice_profile();
    entry["languages"] = languages.clone();
    let op = |id: &str| json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":[],"output_schema_versions":[],"features":[LANGUAGE],"languages":["en","fr","de"],"media_types":["application/json"],"profiles":[entry]});
    json!({"wire_version":"1.2.0","adapter_id":"example-voice","adapter_version":"0.2.0","diagnostic":false,"operations":[op("voice.prepare"),op("voice.synthesize")]})
}

struct Book {
    conductor: Conductor,
    id: String,
    revision: u64,
    next: u64,
}
impl Book {
    /// An open book whose accepted planning inputs are `inputs`, with their
    /// cast accepted and every candidate a line names mapped to a character.
    fn open(world: &World, id: &str, inputs: &Value) -> Self {
        let conductor = Conductor::open_with_store(
            world.dir.path().join(format!("{id}.db")),
            world.store.clone(),
        )
        .unwrap();
        let mut book = Self {
            conductor,
            id: id.into(),
            revision: 0,
            next: 0,
        };
        let raw = world.doc(&world.doc(&inputs["reading_book"])["raw_book"]);
        book.ok(
            "open_book",
            json!({"source_snapshot":raw["source_snapshot"],"profile":voice_profile(),"input_artifacts":world.all}),
        );
        let attribution = world.doc(&inputs["attribution"]);
        let cast = &attribution["cast_candidates"];
        let mut artifacts = FIELDS.map(|field| inputs[field].clone()).to_vec();
        artifacts.push(cast.clone());
        book.ok(
            "accept_artifacts",
            json!({"artifacts":artifacts,"input_artifacts":world.all}),
        );
        let mut candidates = attribution["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["candidate_id"].as_str())
            .collect::<Vec<_>>();
        candidates.sort();
        candidates.dedup();
        if !candidates.is_empty() {
            let characters = candidates
                .iter()
                .map(|c| json!({"candidate_id":c,"logical_character_id":format!("c-{c}"),"aliases":[]}))
                .collect::<Vec<_>>();
            book.ok(
                "accept_cast",
                json!({"proposal":cast,"base_revision":book.revision,"characters":characters}),
            );
        }
        book
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        let receipt = self
            .conductor
            .command(BookCommand {
                command_id: format!("{}-{}", self.id, self.next),
                book_id: self.id.clone(),
                expected_revision: self.revision,
                command_type: kind.into(),
                payload,
            })
            .unwrap();
        self.revision = receipt.revision;
        receipt
    }
    fn ok(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        let receipt = self.send(kind, payload);
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
        receipt
    }
    /// The command is refused with this wire code, its message names
    /// `needle`, and nothing the bounded reader shows has changed.
    fn refused(&mut self, kind: &str, payload: Value, code: &str, needle: &str) {
        let before = (self.head(), self.rows("fragments"), self.rows("utterances"));
        let receipt = self.send(kind, payload);
        assert!(!receipt.accepted, "{kind} was accepted");
        let error = receipt.error.unwrap();
        assert_eq!(error["code"], code, "{kind}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(needle),
            "{kind}: {error}"
        );
        assert_eq!(
            (self.head(), self.rows("fragments"), self.rows("utterances")),
            before
        );
    }
    /// Adopt a stored manifest. The grants hold no chapter slice: the slice
    /// of version-2 analysis is recomputed from the accepted reading.
    fn adopt(&mut self, world: &World, fragment: &Value) -> CommandReceipt {
        let grants = world
            .all
            .iter()
            .filter(|r| r.schema_id != "whisperbook.chapter_slice")
            .collect::<Vec<_>>();
        self.send(
            "adopt_script_fragment",
            json!({"fragment":fragment,"input_artifacts":grants}),
        )
    }
    fn head(&self) -> Value {
        self.conductor.head(&self.id, &[3], 131072).unwrap()
    }
    /// Every row of a collection, through its cursors.
    fn rows(&self, collection: &str) -> Vec<Value> {
        let (mut rows, mut cursor) = (vec![], None);
        loop {
            let page = self
                .conductor
                .page(PageQuery {
                    book_id: self.id.clone(),
                    revision: self.revision,
                    collection: collection.into(),
                    chapter_id: None,
                    cursor,
                    anchor_logical_utterance_id: None,
                    max_items: 64,
                    max_bytes: 131072,
                })
                .unwrap();
            assert_eq!(page["reset_required"], false, "{collection}");
            rows.extend(page["items"].as_array().unwrap().iter().cloned());
            if page["has_more"] == false {
                return rows;
            }
            cursor = Some(serde_json::from_value(page["next_cursor"].clone()).unwrap());
        }
    }
    /// (accepted_through, total_utterances, complete) of the one chapter.
    fn coverage(&self) -> (u64, Value, bool) {
        let chapters = self.rows("chapters");
        assert_eq!(chapters.len(), 1);
        let coverage = &chapters[0]["coverage"];
        (
            coverage["accepted_through"].as_u64().unwrap(),
            coverage["total_utterances"].clone(),
            coverage["complete"].as_bool().unwrap(),
        )
    }
    /// The effective Script reference of each covered utterance, by ordinal.
    fn effective(&self) -> BTreeMap<u64, ArtifactRef> {
        self.rows("utterances")
            .iter()
            .map(|row| (row["ordinal"].as_u64().unwrap(), aref(&row["script"])))
            .collect()
    }
    fn record_voice(&mut self, languages: &Value) -> Value {
        self.ok(
            "set_voice_capabilities",
            json!({"capabilities":voice_capabilities(languages)}),
        )
        .result["voice_language_policy"]
            .clone()
    }
}

/// The 9 `adoption_cases`. Seven run through a Conductor; the two that
/// describe a Conductor not advertising a feature on conductor.plan_window
/// run against the rule adoption reads, which this Conductor cannot fail.
#[test]
fn adoption_cases_accept_conflict_or_refuse_as_the_contract_says() {
    let mut world = World::new();
    let cases = world.section()["adoption_cases"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(cases.len(), 9);
    let (mut through_conductor, mut by_rule) = (0, 0);
    for case in &cases {
        let name = case["id"].as_str().unwrap();
        let features = strings(&case["features"]);
        let features = features.iter().map(String::as_str).collect::<Vec<_>>();
        let names = strings(&case["windows"]);
        if case["expected_error"] == "unsupported" {
            // What the manifest needs is exactly what this list lacks, and
            // what this Conductor advertises on the window operation.
            let manifest = &world.window(&names[0])["fragment"];
            let version = |value: &Value| value["schema_version"].as_u64().unwrap() as u32;
            let missing = |advertised: &[&str]| {
                protocol::fragment_feature_missing(
                    version(manifest),
                    version(&manifest["inputs"]["segmentation"]),
                    version(&manifest["inputs"]["attribution"]),
                    advertised,
                )
            };
            let lacking = missing(&features).expect(name);
            assert!(!features.contains(&lacking));
            assert_eq!(missing(&WINDOW_REQUIRED_FEATURES), None);
            assert_eq!(case["expected_added"], json!([]));
            by_rule += 1;
            continue;
        }
        through_conductor += 1;
        assert!(features
            .iter()
            .all(|f| WINDOW_REQUIRED_FEATURES.contains(f)));
        let mut book = Book::open(&world, name, &case["accepted_inputs"]);
        let (mut added, mut error) = (vec![], None);
        for window in &names {
            let window = world.stored(window);
            let fragments = book.rows("fragments");
            let receipt = book.adopt(&world, &window["fragment_ref"]);
            if !receipt.accepted {
                error = Some(receipt.error.unwrap()["code"].clone());
                // A refusal changes no coverage.
                assert_eq!(book.rows("fragments"), fragments, "{name}");
                break;
            }
            let result = &receipt.result;
            assert_eq!(result["fragment"], window["fragment_ref"], "{name}");
            assert_eq!(result["plan_key"], window["fragment"]["plan_key"]);
            added.push(result["added_utterance_count"].clone());
        }
        assert_eq!(
            error.unwrap_or(Value::Null),
            case["expected_error"],
            "{name}"
        );
        assert_eq!(json!(added), case["expected_added"], "{name}");
        let (through, total, complete) = book.coverage();
        assert_eq!(json!(through), case["expected_through"], "{name}");
        assert_eq!(total, case["expected_total"], "{name}");
        assert_eq!(
            json!(complete),
            case["expected_coverage_complete"],
            "{name}"
        );
        // One plan key per chapter, so one manifest version.
        let versions = book
            .rows("fragments")
            .iter()
            .map(|r| r["schema_version"].as_u64().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(versions.len() <= 1, "{name}");
        if !added.is_empty() {
            assert_eq!(book.head()["script_mode"], "windowed");
        }
    }
    assert_eq!((through_conductor, by_rule), (7, 2));
}

/// The 4 `manifest_version_cases`: a manifest whose version is not that of
/// its Script, or whose Script version is not that of its reading_book, is
/// malformed whatever book it is sent to.
#[test]
fn a_manifest_with_unequal_versions_is_malformed() {
    let mut world = World::new();
    let cases = world.section()["manifest_version_cases"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(cases.len(), 4);
    let language = world.plan("language-slices")["inputs"].clone();
    let legacy = world.file["inputs"].clone();
    for (index, case) in cases.iter().enumerate() {
        assert_eq!(case["expected"], "invalid_input");
        assert_eq!(
            json!(world.put(&case["script"])),
            case["fragment"]["script"]
        );
        let fragment = world.put(&case["fragment"]);
        for (book, inputs) in [("language", &language), ("legacy", &legacy)] {
            let mut book = Book::open(&world, &format!("versions-{index}-{book}"), inputs);
            let receipt = book.adopt(&world, &json!(fragment));
            assert!(!receipt.accepted, "{}", case["id"]);
            let error = receipt.error.unwrap();
            assert_eq!(error["code"], "invalid_input", "{}", case["id"]);
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .contains("manifest, Script and reading_book versions must be equal"),
                "{}: {error}",
                case["id"]
            );
            assert_eq!(book.head()["script_mode"], "whole");
        }
    }
}

/// The 6 `voice_cases`: the policy of a window book, `read_as` in the
/// effective Script of each fragment and nowhere else, the count of covered
/// utterances, and voice work planned or withheld.
#[test]
fn voice_cases_set_read_as_per_fragment_and_count_covered_utterances() {
    let mut world = World::new();
    let cases = world.section()["voice_cases"].as_array().unwrap().clone();
    assert_eq!(cases.len(), 6);
    let mut statuses = std::collections::BTreeSet::new();
    for case in &cases {
        let name = case["id"].as_str().unwrap();
        let plan = world.plan(case["plan"].as_str().unwrap()).clone();
        let mut book = Book::open(&world, name, &plan["inputs"]);
        let adopted = strings(&case["adopted"])
            .iter()
            .map(|id| world.stored(id))
            .collect::<Vec<_>>();
        for window in &adopted {
            let receipt = book.adopt(&world, &window["fragment_ref"]);
            assert!(receipt.accepted, "{name}: {:?}", receipt.error);
        }
        let status = case["expected_status"].as_str().unwrap();
        statuses.insert(status.to_owned());
        let head = if case["voice_languages"].is_null() {
            // Nothing recorded: the policy is unverified, sets no read_as
            // and withholds nothing.
            let head = book.head();
            assert_eq!(
                head["voice_language_policy"],
                json!({"status":status,"book_language":"fr","text_languages":["en","fr"],"voice_languages":null,"missing_languages":[],"read_as_by_chapter":{}}),
                "{name}"
            );
            head
        } else {
            let policy = book.record_voice(&case["voice_languages"]);
            let head = book.head();
            assert_eq!(head["voice_language_policy"], policy, "{name}");
            assert_eq!(policy["status"], status, "{name}");
            if let Some(expected) = case.get("expected_policy") {
                assert_eq!(policy, *expected, "{name}");
            }
            assert_eq!(
                policy["read_as_by_chapter"]
                    .as_object()
                    .unwrap()
                    .values()
                    .map(|count| count.as_u64().unwrap())
                    .sum::<u64>(),
                case["expected_read_as"].as_u64().unwrap(),
                "{name}"
            );
            head
        };
        assert_eq!(head["script_mode"], "windowed");
        assert_eq!(head["language"], "fr");
        assert_eq!(head["reading_book"], plan["inputs"]["reading_book"]);
        let (_, _, complete) = book.coverage();
        assert_eq!(
            json!(complete),
            case["expected_coverage_complete"],
            "{name}"
        );
        // The effective Script of each fragment: the authored one where the
        // policy sets read_as, the planner's own Script everywhere else.
        let expected = case["expected_effective"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| (item["window"].as_str().unwrap(), item))
            .collect::<BTreeMap<_, _>>();
        let effective = book.effective();
        let mut read_as = 0;
        for window in &adopted {
            let id = window["id"].as_str().unwrap();
            let fragment = &window["fragment"];
            let ordinals = fragment["start_ordinal"].as_u64().unwrap()
                ..fragment["end_ordinal"].as_u64().unwrap();
            let refs = ordinals
                .map(|ordinal| effective[&ordinal].clone())
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(refs.len(), 1, "{name}: one effective Script per fragment");
            let script_ref = refs.into_iter().next().unwrap();
            let script = world.read(&script_ref);
            read_as += utterances(&script)
                .iter()
                .filter(|row| row.get("read_as").is_some())
                .count() as u64;
            match expected.get(id) {
                Some(item) => {
                    assert_eq!(json!(script_ref), item["script_ref"], "{name} {id}");
                    assert_eq!(script, item["script"], "{name} {id}");
                    assert_ne!(json!(script_ref), window["script_ref"]);
                }
                None => assert_eq!(json!(script_ref), window["script_ref"], "{name} {id}"),
            }
            // The manifest and the Script the planner emitted keep their bytes.
            assert_eq!(world.read(&aref(&window["script_ref"])), window["script"]);
            assert_eq!(
                world.read(&aref(&window["fragment_ref"])),
                window["fragment"]
            );
        }
        assert_eq!(
            read_as,
            case["expected_read_as"].as_u64().unwrap(),
            "{name}"
        );
        let mut manifests = adopted
            .iter()
            .map(|w| {
                (
                    w["fragment"]["start_ordinal"].as_u64().unwrap(),
                    w["fragment_ref"].clone(),
                )
            })
            .collect::<Vec<_>>();
        manifests.sort_by_key(|(start, _)| *start);
        assert_eq!(
            book.rows("fragments"),
            manifests.into_iter().map(|(_, r)| r).collect::<Vec<_>>()
        );
        if let Some(id) = case["effective_exceeds_max_script_bytes"].as_str() {
            // The limit is on the planner's output; read_as may exceed it.
            let window = world.window(id);
            let limit = window["request"]["payload"]["max_script_bytes"]
                .as_u64()
                .unwrap() as usize;
            assert!(size(&window["script"]) <= limit);
            assert!(size(&expected[id]["script"]) > limit);
        }
        // Voice work: one prepare per covered utterance on its effective
        // Script, or nothing while the book language cannot be spoken.
        let work = book.rows("work");
        assert_eq!(head["counts"]["work"], work.len(), "{name}");
        match case["expected_voice_work"].as_str().unwrap() {
            "withheld" => assert!(work.is_empty(), "{name}"),
            "planned" => {
                assert_eq!(work.len(), effective.len(), "{name}");
                for item in &work {
                    assert_eq!(item["operation_id"], "voice.prepare");
                    assert_eq!(item["required_features"], json!([LANGUAGE]));
                    assert!(effective
                        .values()
                        .any(|script| json!(script) == item["payload"]["script"]));
                }
            }
            other => panic!("unknown voice work {other}"),
        }
    }
    assert_eq!(
        statuses.into_iter().collect::<Vec<_>>(),
        ["supported", "unsupported", "unverified"]
    );
}

/// What the vectors leave out of the voice rules: the render language each
/// line is bound to, the count growing with a later adoption, the policy
/// following the pinned profile, and the work page of an unsupported policy.
#[test]
fn a_window_book_follows_the_voice_language_rules_fragment_by_fragment() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let mut book = Book::open(&world, "voice", &plan["inputs"]);
    // Capabilities recorded before the first fragment carry over.
    let policy = book.record_voice(&json!(["fr"]));
    assert_eq!(policy["status"], "supported");
    assert_eq!(policy["read_as_by_chapter"], json!({}));
    assert_eq!(book.head()["script_mode"], "whole");
    let distant = world.stored("language-3-6");
    let receipt = book.adopt(&world, &distant["fragment_ref"]);
    assert!(receipt.accepted, "{:?}", receipt.error);
    let head = book.head();
    assert_eq!(head["script_mode"], "windowed");
    assert_eq!(
        head["voice_language_policy"]["read_as_by_chapter"],
        json!({"chapitre-lettre":1})
    );
    // Each line is bound to its render language: read_as for the English
    // part, the text language for the French ones.
    let rows = book.rows("utterances");
    assert_eq!(
        rows.iter()
            .map(|row| (
                row["ordinal"].as_u64().unwrap(),
                row["utterance"]["voice_binding"]["language"]
                    .as_str()
                    .unwrap()
            ))
            .collect::<Vec<_>>(),
        [(3, "fr"), (4, "fr"), (5, "fr")]
    );
    let effective = world.read(&aref(&rows[0]["script"]));
    assert_eq!(effective["schema_version"], 2);
    assert_eq!(
        utterances(&effective)
            .iter()
            .map(|row| (
                row["language"].as_str().unwrap(),
                row.get("read_as").and_then(Value::as_str)
            ))
            .collect::<Vec<_>>(),
        [("en", Some("fr")), ("fr", None), ("fr", None)]
    );
    let keys = rows
        .iter()
        .map(|row| row["utterance"]["wanted_key"].clone())
        .collect::<Vec<_>>();
    // The count of a chapter that is not completely covered is partial, and
    // grows with a later adoption.
    let tail = world.stored("language-6-8");
    assert!(book.adopt(&world, &tail["fragment_ref"]).accepted);
    assert_eq!(
        book.head()["voice_language_policy"]["read_as_by_chapter"],
        json!({"chapitre-lettre":2})
    );
    assert_eq!(book.coverage(), (0, json!(8), false));
    // A voice that speaks both languages: no read_as, the planner's Scripts
    // again, and the English line wants other audio.
    let policy = book.record_voice(&json!(["EN", "fr"]));
    assert_eq!(policy["status"], "supported");
    assert_eq!(policy["read_as_by_chapter"], json!({"chapitre-lettre":0}));
    let rows = book.rows("utterances");
    assert_eq!(rows[0]["script"], distant["script_ref"]);
    assert_eq!(rows[3]["script"], tail["script_ref"]);
    assert_eq!(rows[0]["utterance"]["voice_binding"]["language"], "en");
    assert_ne!(rows[0]["utterance"]["wanted_key"], keys[0]);
    assert_eq!(rows[1]["utterance"]["wanted_key"], keys[1]);
    // A voice without the book language: nothing is planned, and the work
    // page is empty while the utterances stay covered.
    let policy = book.record_voice(&json!(["en"]));
    assert_eq!(
        policy,
        json!({"status":"unsupported","book_language":"fr","text_languages":["en","fr"],"voice_languages":["en"],"missing_languages":["fr"],"read_as_by_chapter":{}})
    );
    let head = book.head();
    assert_eq!(head["voice_language_policy"], policy);
    assert_eq!(head["counts"]["work"], 0);
    assert_eq!(head["counts"]["utterances"], 5);
    let page = book
        .conductor
        .page(PageQuery {
            book_id: book.id.clone(),
            revision: book.revision,
            collection: "work".into(),
            chapter_id: None,
            cursor: None,
            anchor_logical_utterance_id: None,
            max_items: 64,
            max_bytes: 131072,
        })
        .unwrap();
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["has_more"], false);
    assert_eq!(page["next_cursor"], Value::Null);
    assert_eq!(page["runnable"], true);
    let work = book.ok(
        "request_work",
        json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":[WINDOW_FEATURE,"conductor.voice_languages.v1",LANGUAGE,SLICES]}),
    );
    assert_eq!(work.result["work"], json!([]));
    assert_eq!(work.result["voice_language_policy"], policy);
    // After set_profile the policy is recomputed: capabilities that do not
    // advertise the new profile leave it unverified, and work is planned.
    let mut other = voice_profile();
    other["profile_id"] = json!("another");
    book.ok("set_profile", json!({"profile":other}));
    let head = book.head();
    assert_eq!(head["voice_language_policy"]["status"], "unverified");
    assert_eq!(
        head["voice_language_policy"]["voice_languages"],
        Value::Null
    );
    assert_eq!(head["counts"]["work"], 5);
    assert!(book
        .rows("utterances")
        .iter()
        .all(|row| row["script"] == distant["script_ref"] || row["script"] == tail["script_ref"]));
    // The planner's outputs kept their bytes throughout.
    for window in [&distant, &tail] {
        assert_eq!(world.read(&aref(&window["script_ref"])), window["script"]);
        assert_eq!(
            world.read(&aref(&window["fragment_ref"])),
            window["fragment"]
        );
    }
}

/// A window book over a version-1 reading reports no policy until voice
/// capabilities are recorded, and then has it too, with nothing to read as.
#[test]
fn a_version_1_window_book_reports_the_policy_once_capabilities_are_recorded() {
    let mut world = World::new();
    let inputs = world.file["inputs"].clone();
    let mut book = Book::open(&world, "legacy", &inputs);
    let window = world.stored("version-1-fixture-0");
    assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    let before = book.head();
    assert!(before.get("voice_language_policy").is_none());
    let rows = book.rows("utterances");
    let policy = book.record_voice(&json!(["fr"]));
    assert_eq!(
        policy,
        json!({"status":"supported","book_language":"fr","text_languages":["fr"],"voice_languages":["fr"],"missing_languages":[],"read_as_by_chapter":{"original-chapter":0}})
    );
    let head = book.head();
    assert_eq!(head["voice_language_policy"], policy);
    // Nothing else about the book moved: the same rows, Scripts and keys.
    assert_eq!(book.rows("utterances"), rows);
    assert_eq!(head["counts"], {
        let mut counts = before["counts"].clone();
        counts["events"] = json!(before["counts"]["events"].as_u64().unwrap() + 1);
        counts
    });
    assert!(book
        .rows("work")
        .iter()
        .all(|item| item.get("required_features").is_none()));
    book.record_voice(&json!(["en"]));
    assert_eq!(book.rows("work"), Vec::<Value>::new());
}

/// A version-1 reading with slice-bound analysis, through the authority: the
/// manifest and its Script stay version 1, the slice is recomputed from the
/// accepted reading at adoption, and a reading revision that keeps the
/// chapter keeps the analysis while one that changes it does not.
#[test]
fn slice_bound_analysis_over_a_version_1_reading_adopts_and_follows_the_reading() {
    let mut world = World::new();
    let plan = world.plan("slices-version-1-reading").clone();
    let features = strings(&plan["required_features"]);
    let mut book = Book::open(&world, "slices", &plan["inputs"]);
    let window = world.stored("slices-0-2");
    let receipt = book.adopt(&world, &window["fragment_ref"]);
    assert!(receipt.accepted, "{:?}", receipt.error);
    assert_eq!(receipt.result["accepted_through"], 2);
    assert_eq!(receipt.result["total_utterances"], 6);
    let rows = book.rows("fragments");
    assert_eq!(rows, [window["fragment_ref"].clone()]);
    assert_eq!(rows[0]["schema_version"], 1);
    assert!(book
        .rows("utterances")
        .iter()
        .all(|row| row["script"]["schema_version"] == 1));
    // Another reading revision with the same chapter: the old coverage is
    // invalidated, and the same analysis plans and adopts over it.
    let other = world.plan("slices-other-reading-revision").clone();
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[other["inputs"]["reading_book"]],"input_artifacts":world.all}),
    );
    assert_eq!(book.rows("utterances"), Vec::<Value>::new());
    let stale = book.adopt(&world, &window["fragment_ref"]);
    assert_eq!(stale.error.unwrap()["code"], "conflict");
    let outputs = world.outputs(&world.window_request(
        &other["inputs"],
        &features,
        json!({"start_ordinal":0,"max_utterances":2}),
    ));
    assert_eq!(outputs[1].1["utterances"], window["script"]["utterances"]);
    assert_ne!(outputs[0].1["plan_key"], window["fragment"]["plan_key"]);
    for (_, doc) in &outputs {
        world.put(doc);
    }
    let receipt = book.adopt(&world, &json!(outputs[0].0));
    assert!(receipt.accepted, "{:?}", receipt.error);
    assert_eq!(receipt.result["added_utterance_count"], 2);
    // A reading whose chapter is another slice: planning refuses the same
    // analysis, and a manifest claiming it is malformed.
    let foreign = world.section()["planning_rejections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "slice-does-not-recompute-from-reading")
        .unwrap()["request"]
        .clone();
    assert_eq!(world.refusal(&foreign), "invalid_input");
    let reading = foreign["payload"]["reading_book"].clone();
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[reading],"input_artifacts":world.all}),
    );
    let mut inputs = plan["inputs"].clone();
    inputs["reading_book"] = reading.clone();
    let mut script = window["script"].clone();
    script["reading_book"] = reading.clone();
    let script = world.put(&script);
    let mut manifest = window["fragment"].clone();
    manifest["inputs"] = inputs.clone();
    manifest["plan_key"] = json!(plan_key(&inputs));
    manifest["next_cursor"]["plan_key"] = manifest["plan_key"].clone();
    manifest["script"] = json!(script);
    let manifest = world.put(&manifest);
    let receipt = book.adopt(&world, &json!(manifest));
    let error = receipt.error.unwrap();
    assert_eq!(error["code"], "invalid_input");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("chapter_slice is not the projection of this reading_book's chapter"),
        "{error}"
    );
    assert_eq!(book.rows("fragments"), Vec::<Value>::new());
}

/// A window book takes version 2 of the three planning inputs through
/// accept_artifacts, as a host that runs Cast itself supplies them, and of a
/// manifest. It refuses Conductor-planned cast analysis, character identity,
/// a version-2 artifact of cast analysis, the whole replacement of a window
/// chapter and the inner Script of a known manifest.
#[test]
fn a_window_book_accepts_version_2_planning_inputs_and_refuses_cast_analysis_and_identity() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let features = strings(&plan["required_features"]);
    let mut book = Book::open(&world, "inputs", &plan["inputs"]);
    let window = world.stored("language-0-3");
    assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    assert_eq!(book.head()["script_mode"], "windowed");
    assert_eq!(book.rows("fragments")[0]["schema_version"], 2);

    // Conductor-planned cast analysis and character identity stay refused.
    let cast_profile = json!({"profile_id":"rules","adapter_id":"whisperbook-cast","adapter_version":"1.0.0","model_assets":[],"settings":{}});
    for (command, payload) in [
        (
            "set_cast_processor",
            json!({"profile":cast_profile,"capabilities":{}}),
        ),
        (
            "adopt_analysis",
            json!({"operation_id":"cast.segment","derivation_key":"0".repeat(64),"output":plan["inputs"]["segmentation"],"input_artifacts":[]}),
        ),
        ("enable_character_identity", json!({})),
        (
            "merge_characters",
            json!({"logical_character_id":"c-cand-elise","into_logical_character_id":"c-other"}),
        ),
        (
            "separate_characters",
            json!({"logical_character_ids":["c-cand-elise","c-other"]}),
        ),
    ] {
        book.refused(command, payload, "unsupported", NOT_AVAILABLE);
    }
    let head = book.head();
    assert!(head.get("character_identity").is_none());
    assert_eq!(head["counts"]["analysis_requests"], 0);
    assert_eq!(head["counts"]["analysis_ready"], 0);
    assert_eq!(head["counts"]["identity_proposals"], 0);
    for collection in ["analysis_requests", "analysis_ready", "identity_proposals"] {
        assert_eq!(book.rows(collection), Vec::<Value>::new());
    }
    for feature in [
        "conductor.cast_analysis.v1",
        "conductor.character_identity.v1",
    ] {
        book.refused(
            "request_work",
            json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":[feature]}),
            "unsupported",
            "required work features are not implemented",
        );
    }

    // A version-2 artifact of cast analysis is refused by its reference,
    // before anything is read.
    let mentions = world.put(&json!({"schema_id":"whisperbook.mentions","schema_version":2}));
    book.refused(
        "accept_artifacts",
        json!({"artifacts":[mentions],"input_artifacts":world.all}),
        "unsupported",
        NOT_AVAILABLE,
    );
    // A whole Script cannot replace the window chapter, of either version,
    // and the inner Script of a known manifest is not a whole Script.
    let (whole, _) = world.full_plan(&plan["inputs"], &features);
    assert_eq!(whole.schema_version, 2);
    book.refused(
        "accept_artifacts",
        json!({"artifacts":[whole],"input_artifacts":world.all}),
        "unsupported",
        "whole Script cannot replace window coverage",
    );
    let later = world.stored("language-3-6");
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[later["fragment_ref"]],"input_artifacts":world.all}),
    );
    book.refused(
        "accept_artifacts",
        json!({"artifacts":[later["script_ref"]],"input_artifacts":world.all}),
        "unsupported",
        "adopt the Script fragment manifest instead of its inner Script",
    );

    // A new version-2 reading, with the version-2 analysis of its chapter,
    // is accepted: the old coverage is invalidated and the new plan adopted.
    let mut reading = world.doc(&plan["inputs"]["reading_book"]).clone();
    reading["chapters"][0]["title"] = json!("La lettre, relue");
    let slice = analysis::chapter_slice(&reading, "chapitre-lettre").unwrap();
    let slice = world.put(&slice);
    let reading = world.put(&reading);
    let mut segmentation = world.doc(&plan["inputs"]["segmentation"]).clone();
    segmentation["chapter_slice"] = json!(slice);
    let segmentation = world.put(&segmentation);
    let mut attribution = world.doc(&plan["inputs"]["attribution"]).clone();
    attribution["chapter_slice"] = json!(slice);
    attribution["segmentation"] = json!(segmentation);
    let attribution = world.put(&attribution);
    assert_eq!(
        (
            reading.schema_version,
            segmentation.schema_version,
            attribution.schema_version
        ),
        (2, 2, 2)
    );
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[reading, segmentation, attribution],"input_artifacts":world.all}),
    );
    assert_eq!(book.head()["reading_book"], json!(reading));
    assert_eq!(book.rows("utterances"), Vec::<Value>::new());
    let stale = book.adopt(&world, &window["fragment_ref"]);
    assert_eq!(stale.error.unwrap()["code"], "conflict");
    let inputs = json!({"reading_book":reading,"segmentation":segmentation,"attribution":attribution,"voice_assignment":plan["inputs"]["voice_assignment"]});
    let outputs = world.outputs(&world.window_request(
        &inputs,
        &features,
        json!({"start_ordinal":0,"max_utterances":64}),
    ));
    assert_eq!(outputs[0].0.schema_version, 2);
    assert_eq!(
        outputs[1].1["utterances"],
        plan["whole_script"]["utterances"]
    );
    for (_, doc) in &outputs {
        world.put(doc);
    }
    let receipt = book.adopt(&world, &json!(outputs[0].0));
    assert!(receipt.accepted, "{:?}", receipt.error);
    assert_eq!(receipt.result["coverage_complete"], true);
    assert_eq!(receipt.result["added_utterance_count"], 8);
    // A reading whose block languages are malformed is refused in a window
    // book as in any other.
    let mut bad = world.read(&reading);
    bad["blocks"][2]["language"] = json!("fr");
    let bad = world.put(&bad);
    let receipt = book.send(
        "accept_artifacts",
        json!({"artifacts":[bad],"input_artifacts":world.all}),
    );
    assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
    assert_eq!(book.head()["reading_book"], json!(reading));
}

/// A text correction in a version-2 window book keeps the block languages of
/// the projected reading and the language of the corrected line.
#[test]
fn a_text_correction_in_a_version_2_window_book_keeps_the_languages() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let mut book = Book::open(&world, "correction", &plan["inputs"]);
    let window = world.stored("language-3-6");
    assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    book.record_voice(&json!(["fr"]));
    let rows = book.rows("utterances");
    let line = &rows[0]["utterance"];
    assert_eq!(line["text"], "Dear Élise, come home soon.");
    // The quote in the source: block c1 starts at source byte 49.
    let range = json!({"start":49 + 3,"end":49 + 31});
    book.ok("correct", json!({"correction":{"correction_id":"shorter","logical_target_id":line["logical_utterance_id"],"kind":"text","value":"Dear Élise, come home.","anchor":{"source_snapshot":book.head()["source_snapshot"],"range":range,"quote":line["text"],"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    let rows = book.rows("utterances");
    assert_eq!(rows[0]["utterance"]["text"], "Dear Élise, come home.");
    let effective = world.read(&aref(&rows[0]["script"]));
    let row = &effective["utterances"][0];
    assert_eq!(row["text"], "Dear Élise, come home.");
    assert_eq!(
        (&row["language"], &row["read_as"]),
        (&json!("en"), &json!("fr"))
    );
    assert_eq!(row["range"], json!({"start":3,"end":26}));
    // The projected reading shortens the English range with the text.
    let projected = world.read(&aref(&effective["reading_book"]));
    assert_eq!(projected["schema_version"], 2);
    assert_eq!(projected["projection_of"], plan["inputs"]["reading_book"]);
    let block = &projected["blocks"][1];
    assert_eq!(
        block["text"],
        "« Dear Élise, come home. » Sa voix tremblait."
    );
    assert_eq!(
        block["language_ranges"],
        json!([{"range":{"start":3,"end":26},"language":"en"}])
    );
    assert_eq!(
        reference(&window["script"]).unwrap(),
        aref(&window["script_ref"])
    );
}

/// Voice work on a version-2 fragment: `voice.prepare` names the effective
/// Script of the fragment, and the prepared render is bound only in the
/// render language of its line, `read_as` when the policy sets it.
#[test]
fn a_version_2_fragment_is_prepared_on_its_effective_script_in_its_render_language() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let mut book = Book::open(&world, "prepare", &plan["inputs"]);
    book.record_voice(&json!(["fr"]));
    let window = world.stored("language-3-6");
    assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    let row = book.rows("utterances")[0].clone();
    let line = row["utterance"].clone();
    assert_eq!(line["text"], "Dear Élise, come home soon.");
    assert_ne!(row["script"], window["script_ref"]);
    let work = book.rows("work");
    let item = work
        .iter()
        .find(|item| item["logical_utterance_id"] == line["logical_utterance_id"])
        .unwrap();
    assert_eq!(item["operation_id"], "voice.prepare");
    assert_eq!(
        item["payload"],
        json!({"script":row["script"],"utterance_id":line["script_utterance_id"]})
    );
    assert_eq!(item["required_features"], json!([LANGUAGE]));
    // The Conductor wrote the effective Script; the host grants it to Voice.
    world.all.push(aref(&row["script"]));
    // A render request as Voice would prepare it, on `script` in `language`.
    let render = |world: &mut World, script: &Value, language: &str| {
        let text = line["text"].as_str().unwrap();
        let start = world.read(&aref(script))["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["utterance_id"] == line["script_utterance_id"])
            .unwrap()["range"]["start"]
            .as_u64()
            .unwrap() as usize;
        let map = world.put(&json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script,"utterance_id":line["script_utterance_id"],"engine_text":text,"realization_version":"fixture","segments":[{"reading_range":{"start":start,"end":start+text.len()},"engine_range":{"start":0,"end":text.len()}}]}));
        let binding = &line["voice_binding"];
        world.put(&json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script,"realized_text_map":map,"utterance_id":line["script_utterance_id"],"engine_text":text,"voice_id":line["voice_id"],"engine_id":binding["engine_id"],"preset_id":binding["preset_id"],"language":language,"model_assets":binding["model_assets"],"settings":{"sample_rate":16000},"variant_id":line["variant_id"]}))
    };
    // The text language is not the render language under this policy, and
    // the planner's Script is not the Script to prepare.
    for (script, language) in [(&row["script"], "en"), (&window["script_ref"], "fr")] {
        let request = render(&mut world, script, language);
        let receipt = book.send(
            "accept_artifacts",
            json!({"artifacts":[request],"input_artifacts":world.all}),
        );
        let error = receipt.error.unwrap();
        assert_eq!(error["code"], "conflict", "{language}: {error}");
    }
    let request = render(&mut world, &row["script"], "fr");
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[request],"input_artifacts":world.all}),
    );
    let work = book.rows("work");
    let item = work
        .iter()
        .find(|item| item["logical_utterance_id"] == line["logical_utterance_id"])
        .unwrap();
    assert_eq!(item["operation_id"], "voice.synthesize");
    assert_eq!(item["payload"], json!({"render_request":request}));
    assert!(item.get("required_features").is_none());
}

/// set_voice in a version-2 window book changes the voice of a speaker's
/// covered lines and leaves each line its own render language.
#[test]
fn set_voice_in_a_version_2_window_book_keeps_each_line_s_render_language() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let mut book = Book::open(&world, "set-voice", &plan["inputs"]);
    for id in ["language-0-3", "language-3-6"] {
        let window = world.stored(id);
        assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    }
    let languages = |book: &Book| {
        book.rows("utterances")
            .iter()
            .map(|row| {
                (
                    row["utterance"]["voice_id"].as_str().unwrap().to_owned(),
                    row["utterance"]["voice_binding"]["language"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let pair = |voice: &str, language: &str| (voice.to_owned(), language.to_owned());
    // No capabilities recorded: each line is bound to its text language.
    assert_eq!(
        languages(&book),
        [
            pair("fr-authored", "fr"),
            pair("fr-authored", "fr"),
            pair("fr-elise", "fr"),
            pair("fr-elise", "en"),
            pair("fr-elise", "fr"),
            pair("fr-authored", "fr"),
        ]
    );
    let voiced = book.ok(
        "set_voice",
        json!({"logical_character_id":"c-cand-elise","voice_id":"fr-authored"}),
    );
    assert_eq!(
        voiced.result["affected_utterance_ids"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        languages(&book)[2..5],
        [
            pair("fr-authored", "fr"),
            pair("fr-authored", "en"),
            pair("fr-authored", "fr")
        ]
    );
    // Under a French-only voice the English line is read in French, in the
    // listener's voice, and its effective Script says both.
    book.record_voice(&json!(["fr"]));
    assert_eq!(languages(&book)[3], pair("fr-authored", "fr"));
    let rows = book.rows("utterances");
    let effective = world.read(&aref(&rows[3]["script"]));
    assert_eq!(
        effective["utterances"][0],
        json!({"utterance_id":rows[3]["utterance"]["script_utterance_id"],"block_id":"c1","range":{"start":3,"end":31},"text":"Dear Élise, come home soon.","speaker_kind":"candidate","candidate_id":"cand-elise","voice_id":"fr-authored","pause_after_ms":0,"language":"en","read_as":"fr"})
    );
    book.ok(
        "set_voice",
        json!({"logical_character_id":"c-cand-elise","voice_id":"fr-elise"}),
    );
    assert_eq!(languages(&book)[3], pair("fr-elise", "fr"));
}

/// A window book holds whole Scripts for chapters without windows, by the
/// legacy rules, of version 2 as of version 1; `read_as` and its count
/// follow each chapter's own Script or fragments, in either order.
#[test]
fn a_window_book_holds_a_whole_version_2_script_for_a_chapter_without_windows() {
    let mut world = World::new();
    let plan = world.plan("language-slices").clone();
    let features = strings(&plan["required_features"]);
    // The authored reading cut into two chapters: the letter, and its end.
    let chapters = [("lettre", ["c0", "c1"]), ("fin", ["c2", "c3"])];
    let mut reading = world.doc(&plan["inputs"]["reading_book"]).clone();
    reading["chapters"] = json!(chapters
        .iter()
        .map(|(id, blocks)| json!({"chapter_id":id,"title":id,"block_ids":blocks}))
        .collect::<Vec<_>>());
    let reading_ref = world.put(&reading);
    let authored_spans = world.doc(&plan["inputs"]["segmentation"])["spans"].clone();
    let authored = world.doc(&plan["inputs"]["attribution"]).clone();
    let mut inputs = BTreeMap::new();
    for (chapter, blocks) in chapters {
        let slice = world.put(&analysis::chapter_slice(&reading, chapter).unwrap());
        let spans = authored_spans
            .as_array()
            .unwrap()
            .iter()
            .filter(|span| blocks.contains(&span["block_id"].as_str().unwrap()))
            .cloned()
            .collect::<Vec<_>>();
        let decisions = authored["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| spans.iter().any(|span| span["span_id"] == d["span_id"]))
            .cloned()
            .collect::<Vec<_>>();
        let segmentation = world.put(&json!({"schema_id":"whisperbook.segmentation","schema_version":2,"chapter_slice":slice,"chapter_id":chapter,"spans":spans}));
        let attribution = world.put(&json!({"schema_id":"whisperbook.attribution","schema_version":2,"chapter_slice":slice,"segmentation":segmentation,"cast_candidates":authored["cast_candidates"],"decisions":decisions}));
        inputs.insert(
            chapter,
            json!({"reading_book":reading_ref,"segmentation":segmentation,"attribution":attribution,"voice_assignment":plan["inputs"]["voice_assignment"]}),
        );
    }
    let (whole_ref, whole) = world.full_plan(&inputs["fin"], &features);
    assert_eq!(whole_ref.schema_version, 2);
    assert_eq!(
        utterances(&whole)
            .iter()
            .map(|row| row["language"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["en", "fr"]
    );
    let windows = world.walk(&inputs["lettre"], &features, json!({"max_utterances":3}));
    assert_eq!(windows.len(), 2);
    let manifests = windows
        .iter()
        .map(|(fragment, script)| {
            world.put(script);
            world.put(fragment)
        })
        .collect::<Vec<_>>();
    world.all.push(whole_ref.clone());
    for windows_first in [true, false] {
        let name = if windows_first {
            "windows-then-whole"
        } else {
            "whole-then-windows"
        };
        let mut book = Book::open(&world, name, &inputs["lettre"]);
        book.ok(
            "accept_artifacts",
            json!({"artifacts":[inputs["fin"]["segmentation"], inputs["fin"]["attribution"]],"input_artifacts":world.all}),
        );
        book.record_voice(&json!(["fr"]));
        let accept_whole = |book: &mut Book| {
            book.ok(
                "accept_artifacts",
                json!({"artifacts":[whole_ref],"input_artifacts":world.all}),
            )
        };
        if windows_first {
            assert!(book.adopt(&world, &json!(manifests[0])).accepted);
            assert_eq!(book.head()["script_mode"], "windowed");
            accept_whole(&mut book);
        } else {
            accept_whole(&mut book);
            assert_eq!(book.head()["script_mode"], "whole");
            let receipt = book.adopt(&world, &json!(manifests[0]));
            assert!(receipt.accepted, "{name}: {:?}", receipt.error);
        }
        let head = book.head();
        assert_eq!(head["script_mode"], "windowed", "{name}");
        // The first window holds French lines only; the whole Script has
        // the English line of the letter's end.
        assert_eq!(
            head["voice_language_policy"]["read_as_by_chapter"],
            json!({"fin":1,"lettre":0}),
            "{name}"
        );
        assert!(book.adopt(&world, &json!(manifests[1])).accepted);
        assert_eq!(
            book.head()["voice_language_policy"]["read_as_by_chapter"],
            json!({"fin":1,"lettre":1}),
            "{name}"
        );
        let coverage = book
            .rows("chapters")
            .iter()
            .map(|row| {
                (
                    row["chapter_id"].as_str().unwrap().to_owned(),
                    row["coverage"]["plan_key"].is_null(),
                    row["coverage"]["complete"].as_bool().unwrap(),
                    row["coverage"]["total_utterances"].as_u64().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            coverage,
            [
                ("lettre".to_owned(), false, true, 6),
                ("fin".to_owned(), true, true, 2)
            ],
            "{name}"
        );
        // Each line names its own effective Script: its fragment's, or the
        // whole Script of its chapter, each with read_as where it applies.
        let rows = book.rows("utterances");
        assert_eq!(rows.len(), 8);
        let read_as = rows
            .iter()
            .map(|row| {
                let script = world.read(&aref(&row["script"]));
                assert_eq!(script["schema_version"], 2);
                let id = &row["utterance"]["script_utterance_id"];
                let line = utterances(&script)
                    .into_iter()
                    .find(|u| u["utterance_id"] == *id)
                    .unwrap();
                (
                    row["utterance"]["chapter_id"].as_str().unwrap().to_owned(),
                    line["language"].as_str().unwrap().to_owned(),
                    line.get("read_as")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    row["utterance"]["voice_binding"]["language"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect::<Vec<_>>();
        let line = |chapter: &str, language: &str, read_as: Option<&str>| {
            (
                chapter.to_owned(),
                language.to_owned(),
                read_as.map(str::to_owned),
                "fr".to_owned(),
            )
        };
        assert_eq!(
            read_as,
            [
                line("lettre", "fr", None),
                line("lettre", "fr", None),
                line("lettre", "fr", None),
                line("lettre", "en", Some("fr")),
                line("lettre", "fr", None),
                line("lettre", "fr", None),
                line("fin", "en", Some("fr")),
                line("fin", "fr", None),
            ],
            "{name}"
        );
        assert_ne!(rows[6]["script"], json!(whole_ref));
        assert_eq!(world.read(&whole_ref), whole);
        let work = book.rows("work");
        assert_eq!(work.len(), 8);
        assert!(work
            .iter()
            .all(|item| item["required_features"] == json!([LANGUAGE])));
        // A whole Script cannot replace the chapter that has windows, and a
        // window cannot be adopted into the chapter that has a whole Script.
        let (letter, _) = world.full_plan(&inputs["lettre"], &features);
        book.refused(
            "accept_artifacts",
            json!({"artifacts":[letter],"input_artifacts":world.all}),
            "unsupported",
            "whole Script cannot replace window coverage",
        );
        let outputs = world.outputs(&world.window_request(
            &inputs["fin"],
            &features,
            json!({"start_ordinal":0}),
        ));
        let mut grants = world.all.clone();
        grants.extend([outputs[0].0.clone(), outputs[1].0.clone()]);
        let receipt = book.send(
            "adopt_script_fragment",
            json!({"fragment":outputs[0].0,"input_artifacts":grants}),
        );
        assert_eq!(receipt.error.unwrap()["code"], "conflict", "{name}");
    }
}

// ------------------------------------------------- contract round 7 vectors

/// The four accepted inputs, the conductor.plan Script and its reference of a
/// plan of the section, or of the version-1 vectors (`version-1-fixture`).
fn book_inputs(world: &World, name: &str) -> (Value, Value, Value) {
    let source = if name == "version-1-fixture" {
        &world.file
    } else {
        world.plan(name)
    };
    (
        source["inputs"].clone(),
        source["whole_script"].clone(),
        source["whole_script_ref"].clone(),
    )
}

/// The 11 `policy_cases`: what `head.voice_language_policy` is for a window
/// book and for a whole-Script book. Under `supported` every chapter with an
/// accepted Script or current fragments has an entry, zero included;
/// capabilities recorded before the first fragment do not block it; a window
/// book over a version-1 reading reports the policy only once capabilities
/// are recorded, over a version-2 reading always.
#[test]
fn policy_cases_report_the_policy_of_each_kind_of_book_with_zero_entries() {
    let mut world = World::new();
    let cases = world.section()["policy_cases"]["cases"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(cases.len(), 11);
    let (mut zero_window, mut zero_whole, mut silent, mut before) = (0, 0, 0, 0);
    for case in &cases {
        let name = case["id"].as_str().unwrap();
        let (inputs, whole, whole_ref) = book_inputs(&world, case["inputs"].as_str().unwrap());
        let mut book = Book::open(&world, name, &inputs);
        let voices = &case["voice_languages"];
        let windowed = match case["book"].as_str().unwrap() {
            "window" => {
                if case["recorded"] == "before_first_fragment" {
                    before += 1;
                    book.record_voice(voices);
                    assert_eq!(book.head()["script_mode"], "whole", "{name}");
                }
                for id in strings(&case["adopted"]) {
                    let window = world.stored(&id);
                    let receipt = book.adopt(&world, &window["fragment_ref"]);
                    assert!(receipt.accepted, "{name}: {:?}", receipt.error);
                }
                if case["recorded"] == "after_adoption" {
                    book.record_voice(voices);
                }
                assert_eq!(case["recorded"].is_null(), voices.is_null(), "{name}");
                true
            }
            "whole_script" => {
                let script = world.put(&whole);
                assert_eq!(json!(script), whole_ref, "{name}");
                book.ok(
                    "accept_artifacts",
                    json!({"artifacts":[script],"input_artifacts":world.all}),
                );
                if !voices.is_null() {
                    book.record_voice(voices);
                }
                false
            }
            other => panic!("unknown book {other}"),
        };
        let head = book.head();
        assert_eq!(
            head["script_mode"],
            if windowed { "windowed" } else { "whole" },
            "{name}"
        );
        let expected = &case["expected_head_policy"];
        match head.get("voice_language_policy") {
            None => {
                assert!(expected.is_null(), "{name}: the head carries no policy");
                silent += 1;
            }
            Some(policy) => {
                assert_eq!(policy, expected, "{name}");
                let zero = policy["read_as_by_chapter"]
                    .as_object()
                    .unwrap()
                    .values()
                    .any(|count| count == 0);
                zero_window += usize::from(zero && windowed);
                zero_whole += usize::from(zero && !windowed);
            }
        }
    }
    assert_eq!((zero_window, zero_whole, silent, before), (3, 2, 1, 2));
}

/// The 8 `request_work` cases: a window book accepts the tokens of the
/// features it has, and refuses any other without changing anything.
#[test]
fn request_work_cases_accept_the_tokens_a_window_book_has() {
    let mut world = World::new();
    let requested = world.section()["request_work"].clone();
    let (inputs, _, _) = book_inputs(&world, requested["book"]["inputs"].as_str().unwrap());
    let mut book = Book::open(&world, "request-work", &inputs);
    for id in strings(&requested["book"]["adopted"]) {
        let window = world.stored(&id);
        assert!(book.adopt(&world, &window["fragment_ref"]).accepted);
    }
    assert_eq!(book.head()["script_mode"], "windowed");
    let cases = requested["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 8);
    for case in cases {
        let payload = json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":case["required_features"]});
        match case["expected"].as_str().unwrap() {
            "accept" => {
                let receipt = book.send("request_work", payload);
                assert!(receipt.accepted, "{}: {:?}", case["id"], receipt.error);
            }
            "unsupported" => book.refused(
                "request_work",
                payload,
                "unsupported",
                "required work features are not implemented",
            ),
            other => panic!("unknown outcome {other}"),
        }
    }
}

/// The 4 `adoption_order` cases: a manifest that fails several checks is
/// refused for its versions first, then for the state of the book, then for
/// its content.
#[test]
fn adoption_order_cases_decide_the_state_of_the_book_before_the_content() {
    let mut world = World::new();
    let ordered = world.section()["adoption_order"].clone();
    let wrong = &ordered["wrong_plan_key"];
    world.stored(wrong["window"].as_str().unwrap());
    assert_eq!(json!(world.put(&wrong["fragment"])), wrong["fragment_ref"]);
    let mut manifests =
        BTreeMap::from([("wrong_plan_key".to_owned(), wrong["fragment_ref"].clone())]);
    for case in world.section()["manifest_version_cases"]
        .as_array()
        .unwrap()
        .clone()
    {
        world.put(&case["script"]);
        let fragment = world.put(&case["fragment"]);
        manifests.insert(case["id"].as_str().unwrap().to_owned(), json!(fragment));
    }
    let cases = ordered["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 4);
    for case in cases {
        let name = case["id"].as_str().unwrap();
        let (inputs, _, _) = book_inputs(&world, case["inputs"].as_str().unwrap());
        let mut book = Book::open(&world, name, &inputs);
        for id in strings(&case["adopted"]) {
            let window = world.stored(&id);
            assert!(
                book.adopt(&world, &window["fragment_ref"]).accepted,
                "{name}"
            );
        }
        let before = (book.rows("fragments"), book.rows("utterances"));
        let receipt = book.adopt(&world, &manifests[case["manifest"].as_str().unwrap()]);
        assert!(!receipt.accepted, "{name}");
        let error = receipt.error.unwrap();
        assert_eq!(error["code"], case["expected"], "{name}: {error}");
        // The refusal is the one the order names.
        let needle = match case["decided_by"].as_str().unwrap() {
            "versions" => "manifest, Script and reading_book versions must be equal",
            "book" if case["adopted"].as_array().unwrap().is_empty() => {
                "fragment reading is no longer accepted"
            }
            "book" => "a different plan cannot replace current coverage",
            "content" => "manifest and Script are not the exact canonical interval",
            other => panic!("unknown stage {other}"),
        };
        assert!(
            error["message"].as_str().unwrap().contains(needle),
            "{name}: {error}"
        );
        assert_eq!((book.rows("fragments"), book.rows("utterances")), before);
    }
}

/// The 2 `slice_mismatch` cases: a chapter slice that does not recompute is
/// invalid_input naming dependency_mismatch, in planning and at adoption.
#[test]
fn slice_mismatch_cases_name_dependency_mismatch_in_planning_and_adoption() {
    let mut world = World::new();
    let mismatch = world.section()["slice_mismatch"].clone();
    let names = mismatch["names"].as_str().unwrap();
    assert_eq!(names, "dependency_mismatch");
    let cases = mismatch["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for case in cases {
        let error = match case["stage"].as_str().unwrap() {
            "planning" => {
                let request = world.section()["planning_rejections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|rejection| rejection["id"] == case["planning_rejection"])
                    .unwrap()["request"]
                    .clone();
                let events = world.execute(&request);
                assert_eq!(events.len(), 1, "{events:?}");
                assert_eq!(events[0]["type"], "failed");
                events[0]["error"].clone()
            }
            "adoption" => {
                assert_eq!(json!(world.put(&case["script"])), case["script_ref"]);
                assert_eq!(json!(world.put(&case["fragment"])), case["fragment_ref"]);
                // The book accepts exactly the inputs the manifest names:
                // its basis is not stale.
                let mut book = Book::open(&world, "slice-mismatch", &case["accepted_inputs"]);
                let receipt = book.adopt(&world, &case["fragment_ref"]);
                assert!(!receipt.accepted);
                assert_eq!(book.head()["script_mode"], "whole");
                receipt.error.unwrap()
            }
            other => panic!("unknown stage {other}"),
        };
        assert_eq!(error["code"], case["expected"], "{error}");
        assert!(
            error["message"].as_str().unwrap().contains(names),
            "{error}"
        );
    }
}

#[test]
fn passage_vectors_are_the_conductor_plan_and_every_window_sequence() {
    let world = World::new();
    let cases = world.file["passages"]["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 2);
    for case in cases {
        let name = &case["id"];
        let features = strings(&case["required_features"]);
        let (whole_ref, whole) = world.full_plan(&case["inputs"], &features);
        assert_eq!(whole, case["whole_script"], "{name}");
        assert_eq!(json!(whole_ref), case["whole_script_ref"], "{name}");
        let total = whole["utterances"].as_array().unwrap().len();
        for size in 1..=total {
            let windows = world.walk(&case["inputs"], &features, json!({"max_utterances":size}));
            let joined: Vec<Value> = windows
                .iter()
                .flat_map(|(_, script)| script["utterances"].as_array().unwrap().clone())
                .collect();
            assert_eq!(json!(joined), whole["utterances"], "{name} size {size}");
            assert!(
                windows
                    .iter()
                    .all(|(f, _)| f["plan_key"] == case["plan_key"]),
                "{name}"
            );
        }
    }
}
