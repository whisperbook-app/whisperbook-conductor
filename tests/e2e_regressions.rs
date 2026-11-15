//! Regressions found by the handoff end-to-end run against the real Document,
//! Cast and Voice processors (rune-whisperbook integration/handoff-e2e,
//! results.md M1-M8). tests/fixtures/e2e-handoff holds the exact bytes those
//! processors wrote and the describe documents they returned; see run.json.
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    BookCommand, CommandReceipt, Conductor,
};

fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2e-handoff")
}
fn r(v: &Value) -> ArtifactRef {
    serde_json::from_value(v.clone()).unwrap()
}
/// The Request inside a work item. Reading the pre-1.2.0 flat item too lets
/// these tests fail on the blocker itself, not on the item shape, before the fix.
fn req(item: &Value) -> &Value {
    item.get("request").unwrap_or(item)
}

struct Real {
    _dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    run: Value,
    next: u64,
}
impl Real {
    /// A book opened over the real captured source with the real reading accepted.
    fn open() -> Self {
        let run: Value =
            serde_json::from_slice(&std::fs::read(root().join("run.json")).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        for entry in std::fs::read_dir(root().join("objects")).unwrap() {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            let reference = match serde_json::from_slice::<Value>(&bytes) {
                Ok(doc) => {
                    json!({"schema_id":doc["schema_id"],"schema_version":doc["schema_version"],"sha256":digest(&bytes),"media_type":"application/json","byte_length":bytes.len()})
                }
                Err(_) => {
                    json!({"schema_id":"whisperbook.source_bytes","schema_version":1,"sha256":digest(&bytes),"media_type":"text/plain","byte_length":bytes.len()})
                }
            };
            store.write(&r(&reference), &bytes).unwrap();
        }
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut book = Self {
            _dir: dir,
            store,
            conductor,
            run,
            next: 0,
        };
        let source = r(&book.run["artifacts"]["source_snapshot"]);
        let grants = book.store.closure(std::slice::from_ref(&source)).unwrap();
        let profile = book.run["voice_profile"].clone();
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
        );
        // Character identity is switched on per book: the recorded run is of a switched book.
        book.ok("enable_character_identity", json!({}));
        let reading = r(&book.run["artifacts"]["reading_book"]);
        book.accept(&[reading]);
        book
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        let expected_revision = if kind == "open_book" {
            0
        } else {
            self.conductor.observe("book", 0).unwrap().snapshot["revision"]
                .as_u64()
                .unwrap()
        };
        self.conductor
            .command(BookCommand {
                command_id: format!("cmd-{}", self.next),
                book_id: "book".into(),
                expected_revision,
                command_type: kind.into(),
                payload,
            })
            .unwrap()
    }
    fn ok(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        let receipt = self.send(kind, payload);
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
        receipt
    }
    fn accept(&mut self, artifacts: &[ArtifactRef]) -> CommandReceipt {
        let grants = self.store.closure(artifacts).unwrap();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":artifacts,"input_artifacts":grants}),
        )
    }
    fn snapshot(&self) -> Value {
        self.conductor.observe("book", 0).unwrap().snapshot
    }
    fn work(&self) -> Value {
        self.conductor.work("book").unwrap()
    }
    fn requests(&self) -> Vec<Value> {
        self.work()["analysis"]["requests"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn adopt(&mut self, operation: &str, key: &Value, output: &Value) -> CommandReceipt {
        let grants = self.store.closure(&[r(output)]).unwrap();
        self.send(
            "adopt_analysis",
            json!({"operation_id":operation,"derivation_key":key,"output":output,"input_artifacts":grants}),
        )
    }
    /// The real Cast run for a planned request, found by its derivation key.
    fn real_run(&self, key: &Value) -> Value {
        self.run["analysis_runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["derivation_key"] == *key)
            .unwrap_or_else(|| panic!("no real Cast run has key {key}"))
            .clone()
    }
    /// Pin the Cast describe document the revised contract asks for (see
    /// `revised_cast_describe`), then adopt the real segment and mentions
    /// results, which the Conductor plans under the very keys of the real run.
    fn analyse_to_reconcile(&mut self) {
        let profile = self.run["cast_profile"].clone();
        let receipt = self.ok(
            "set_cast_processor",
            json!({"profile":profile,"capabilities":revised_cast_describe(&self.run)}),
        );
        assert_eq!(receipt.result["analysis_mode"], "chapter_slice");
        for operation in ["cast.segment", "cast.mentions"] {
            let requests = self.requests();
            assert_eq!(requests.len(), 2);
            for item in requests {
                assert_eq!(req(&item)["operation_id"], operation);
                let run = self.real_run(&item["derivation_key"]);
                assert_eq!(run["chapter_id"], item["chapter_id"]);
                let receipt = self.adopt(operation, &item["derivation_key"], &run["output"]);
                assert!(receipt.accepted, "{:?}", receipt.error);
            }
        }
    }
    /// The real Cast output for a planned reconcile of the chapters up to and
    /// including the request's chapter. The run holds the book-wide one, which
    /// is the last chapter's prefix (or, with `request_order`, the run's host
    /// rewrite of it: same set, mention_sets in request order). The real rules
    /// never group across chapters, so a shorter prefix's output is that output
    /// restricted to the prefix's mention sets, written as Cast writes it.
    fn reconcile_output(&self, item: &Value, request_order: bool) -> Value {
        let key = &item["derivation_key"];
        if let Some(run) = self.run["analysis_runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["derivation_key"] == *key)
        {
            return if request_order {
                self.run["artifacts"]["cast_candidates_request_order"].clone()
            } else {
                run["output"].clone()
            };
        }
        let full = r(&self.run["artifacts"]["cast_candidates"]);
        let mut doc = self.store.json(&full, std::slice::from_ref(&full)).unwrap();
        let mut sets = req(item)["payload"]["mention_sets"]
            .as_array()
            .unwrap()
            .clone();
        sets.sort_by(|a, b| a["sha256"].as_str().cmp(&b["sha256"].as_str()));
        doc["candidates"] = json!(doc["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .all(|e| sets.contains(&e["mentions"])))
            .cloned()
            .collect::<Vec<_>>());
        doc["mention_sets"] = json!(sets);
        json!(self.store.write_json(&doc).unwrap())
    }
    /// Adopt the reconcile of every chapter prefix (R5: chapter N's attribution
    /// uses candidates reconciled from chapters 1..=N only).
    fn reconcile(&mut self, request_order: bool) {
        let requests = self.requests();
        assert_eq!(requests.len(), 2, "one reconcile per chapter prefix");
        for item in requests {
            assert_eq!(req(&item)["operation_id"], "cast.reconcile");
            let output = self.reconcile_output(&item, request_order);
            let receipt = self.adopt("cast.reconcile", &item["derivation_key"], &output);
            assert!(receipt.accepted, "{:?}", receipt.error);
        }
    }
    /// The run's own accept_cast: chapter-1 and chapter-2 candidates of each
    /// name mapped onto one character. Their lines do not overlap, so this is
    /// a merge, which the rules allow only when the listener confirmed it (R3).
    fn accept_real_cast(&mut self, confirmed: bool) -> CommandReceipt {
        let candidates = r(&self.run["artifacts"]["cast_candidates"]);
        self.accept(std::slice::from_ref(&candidates));
        let revision = self.snapshot()["revision"].clone();
        let mut characters = self.run["accept_cast_characters"].clone();
        let mut seen = std::collections::BTreeSet::new();
        for binding in characters.as_array_mut().unwrap() {
            let id = binding["logical_character_id"].as_str().unwrap().to_owned();
            if !seen.insert(id) && confirmed {
                binding["confirmed_merge"] = json!(true);
            }
        }
        self.send(
            "accept_cast",
            json!({"proposal":candidates,"base_revision":revision,"characters":characters}),
        )
    }
}

/// The real cf04690 Cast describe, plus what the revised contract requires of
/// a Cast that analyses slices: cast.attribute reads the version-2 mention
/// sets it dereferences, and the operations accept dereferenced grants.
fn revised_cast_describe(run: &Value) -> Value {
    let mut caps = run["cast_capabilities"].clone();
    for op in caps["operations"].as_array_mut().unwrap() {
        if op["operation_id"] == "cast.describe" {
            continue;
        }
        op["features"]
            .as_array_mut()
            .unwrap()
            .push(json!("grants.dereferenced.v1"));
        if op["operation_id"] == "cast.attribute" {
            op["input_schema_versions"]
                .as_array_mut()
                .unwrap()
                .push(json!({"schema_id":"whisperbook.mentions","versions":[1,2]}));
        }
    }
    caps
}

/// M4: the real Cast advertises reading_book version 1 only and its attribute
/// does not read version-2 mention sets. Given the real version-2 reading the
/// Conductor used to plan requests Cast cannot read; now it plans none.
#[test]
fn real_cast_describe_cannot_read_the_version_2_reading_so_nothing_is_planned() {
    let mut book = Real::open();
    let profile = book.run["cast_profile"].clone();
    let real = book.run["cast_capabilities"].clone();
    let mut no_slices = real.clone();
    for op in no_slices["operations"].as_array_mut().unwrap() {
        op["features"]
            .as_array_mut()
            .unwrap()
            .retain(|f| f != "cast.chapter_slice.v1");
    }
    for capabilities in [real, no_slices] {
        let receipt = book.ok(
            "set_cast_processor",
            json!({"profile":profile,"capabilities":capabilities}),
        );
        assert_eq!(receipt.result["analysis_mode"], "unavailable");
        let analysis = book.work()["analysis"].clone();
        assert_eq!(analysis["mode"], "unavailable");
        assert_eq!(analysis["requests"], json!([]));
        assert_eq!(analysis["ready"], json!([]));
        assert_eq!(
            analysis["missing_input_versions"],
            json!([
                {"operation_id":"cast.segment","schema_id":"whisperbook.reading_book","version":2},
                {"operation_id":"cast.mentions","schema_id":"whisperbook.reading_book","version":2},
                {"operation_id":"cast.attribute","schema_id":"whisperbook.reading_book","version":2}
            ])
        );
    }
    // A describe document that does not advertise the pinned profile is refused.
    let mut other = profile.clone();
    other["profile_id"] = json!("not-advertised");
    let receipt = book.send(
        "set_cast_processor",
        json!({"profile":other,"capabilities":book.run["cast_capabilities"]}),
    );
    assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
}

/// M1: the real cast.reconcile output lists mention_sets in ascending digest
/// order, not the request's chapter order; it used to be refused every time.
#[test]
fn real_reconcile_output_is_adopted_comparing_mention_sets_as_a_set() {
    let mut book = Real::open();
    book.analyse_to_reconcile();
    // One reconcile per chapter prefix; the last is the real run's book-wide one.
    let requests = book.requests();
    assert_eq!(
        requests
            .iter()
            .map(|q| q["chapter_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["chapter-1", "chapter-2"]
    );
    let item = requests[1].clone();
    let run = book.real_run(&item["derivation_key"]);
    let output = book
        .store
        .json(&r(&run["output"]), &[r(&run["output"])])
        .unwrap();
    let requested = &req(&item)["payload"]["mention_sets"];
    assert_ne!(&output["mention_sets"], requested, "the real order differs");
    let mut reversed = requested.as_array().unwrap().clone();
    reversed.reverse();
    assert_eq!(output["mention_sets"], json!(reversed));
    book.reconcile(false);
    // Attribution is planned on the real candidates, granted the payload and
    // the mention sets it dereferences: no reading_book, raw_book or source.
    // Chapter 1 uses candidates reconciled from chapter 1 only (R5).
    let requests = book.requests();
    assert_eq!(requests.len(), 2);
    for (index, item) in requests.iter().enumerate() {
        let request = req(item);
        assert_eq!(request["operation_id"], "cast.attribute");
        let candidates = r(&request["payload"]["cast_candidates"]);
        let doc = book
            .store
            .json(&candidates, std::slice::from_ref(&candidates))
            .unwrap();
        assert_eq!(doc["mention_sets"].as_array().unwrap().len(), index + 1);
        if index == 1 {
            assert_eq!(request["payload"]["cast_candidates"], run["output"]);
        }
        assert!(request["payload"].get("constraints").is_none());
        let grants: Vec<ArtifactRef> =
            serde_json::from_value(request["input_artifacts"].clone()).unwrap();
        let mut kinds = grants
            .iter()
            .map(|g| g.schema_id.as_str())
            .collect::<Vec<_>>();
        kinds.sort();
        let mut expected = vec![
            "whisperbook.cast_candidates",
            "whisperbook.chapter_slice",
            "whisperbook.segmentation",
        ];
        expected.extend(std::iter::repeat_n("whisperbook.mentions", index + 1));
        expected.sort();
        assert_eq!(kinds, expected);
    }
}

/// M2: accept_cast read `mentions.reading_book`, which version-2 mentions do
/// not have, so no slice-mode candidate could be accepted.
#[test]
fn accept_cast_binds_real_slice_candidates_through_slice_recomputation() {
    let mut book = Real::open();
    // The run mapped each name's chapter-1 and chapter-2 candidates onto one
    // character without saying the listener confirmed it: a silent merge (R3).
    let before = book.snapshot();
    let refused = book.accept_real_cast(false);
    assert!(!refused.accepted);
    let error = refused.error.unwrap();
    assert_eq!(error["code"], "invalid_input");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("unconfirmed_merge"));
    assert_eq!(book.snapshot()["characters"], before["characters"]);
    let receipt = book.accept_real_cast(true);
    assert!(receipt.accepted, "{:?}", receipt.error);
    let source = std::fs::read(
        root().join("objects").join(
            book.run["artifacts"]["source_bytes"]["sha256"]
                .as_str()
                .unwrap(),
        ),
    )
    .unwrap();
    let source = String::from_utf8(source).unwrap();
    let characters = book.snapshot()["characters"].clone();
    let anchors = |id: &str| characters[id]["anchors"].as_array().unwrap().clone();
    let chapter_two = source.find("Chapitre 2").unwrap();
    for (id, name) in [("char-marie", "Marie"), ("char-pierre", "Pierre")] {
        let list = anchors(id);
        // Evidence from both chapters' mentions, each a verified source quote.
        assert!(list
            .iter()
            .any(|a| a["range"]["start"].as_u64().unwrap() < chapter_two as u64));
        assert!(list
            .iter()
            .any(|a| a["range"]["start"].as_u64().unwrap() > chapter_two as u64));
        for anchor in &list {
            let (start, end) = (
                anchor["range"]["start"].as_u64().unwrap() as usize,
                anchor["range"]["end"].as_u64().unwrap() as usize,
            );
            assert_eq!(anchor["quote"], &source[start..end]);
            assert_eq!(anchor["quote"], name);
        }
    }

    // Against a reading whose chapter 2 no longer projects to the slice the
    // chapter-2 mentions name, that evidence gives no anchor and is never
    // re-placed; chapter-1 evidence still resolves.
    let mut stale = Real::open();
    let mut reading = stale.snapshot()["reading"].clone();
    reading["chapters"][1]["title"] = json!("Chapitre deux");
    let retitled = stale.store.write_json(&reading).unwrap();
    stale.accept(&[retitled]);
    let receipt = stale.accept_real_cast(true);
    assert!(receipt.accepted, "{:?}", receipt.error);
    let characters = stale.snapshot()["characters"].clone();
    for id in ["char-marie", "char-pierre"] {
        let list = characters[id]["anchors"].as_array().unwrap();
        assert!(!list.is_empty());
        assert!(list
            .iter()
            .all(|a| a["range"]["start"].as_u64().unwrap() < chapter_two as u64));
        assert!(list.len() < anchors(id).len());
    }
}

/// M5: every attached correction, text corrections included, used to be sent
/// to Cast, which supports speaker constraints only, and the constraints
/// dragged the source snapshot into a chapter-sized grant list.
#[test]
fn only_speaker_corrections_reach_real_attribution_requests_by_span_id() {
    let mut book = Real::open();
    book.analyse_to_reconcile();
    // The run's own M1 workaround, so this test isolates the constraints defect.
    book.reconcile(true);
    let keys = |book: &Real| {
        book.requests()
            .iter()
            .map(|q| (q["chapter_id"].clone(), q["derivation_key"].clone()))
            .collect::<Vec<_>>()
    };
    let before = keys(&book);
    // The real run's text correction in chapter 2 (`quai` -> `port`).
    let text = book.run["text_correction"].clone();
    book.ok("correct", json!({"correction":text}));
    assert_eq!(
        keys(&book),
        before,
        "a text correction changes no Cast request"
    );

    // A speaker correction inside chapter 2's real span `— Très peu,`
    // (no Script is accepted yet, so no accepted character is needed).
    let source = std::fs::read(
        root().join("objects").join(
            book.run["artifacts"]["source_bytes"]["sha256"]
                .as_str()
                .unwrap(),
        ),
    )
    .unwrap();
    let source = String::from_utf8(source).unwrap();
    let start = source.find("Très peu").unwrap();
    let end = start + "Très peu".len();
    let speaker = json!({"correction_id":"pierre-says","logical_target_id":"lu-any","kind":"speaker","value":"narrator","anchor":{"source_snapshot":book.run["artifacts"]["source_snapshot"],"range":{"start":start,"end":end},"quote":"Très peu","prefix":"","suffix":""},"made_at":"2026-11-14T11:00:00Z"});
    book.ok("correct", json!({"correction":speaker}));
    let after = keys(&book);
    assert_eq!(after[0], before[0], "chapter 1 is untouched");
    assert_eq!(after[1].0, "chapter-2");
    assert_eq!(
        req(&book.requests()[1])["payload"]["cast_candidates"],
        book.run["artifacts"]["cast_candidates_request_order"]
    );
    assert_ne!(after[1].1, before[1].1);
    let item = book.requests()[1].clone();
    let request = req(&item);
    let constraints = r(&request["payload"]["constraints"]);
    let doc = book
        .store
        .json(&constraints, std::slice::from_ref(&constraints))
        .unwrap();
    let mut expected = speaker.clone();
    expected["logical_target_id"] = json!("span-b10a6c0ad5cd20859b269195");
    assert_eq!(doc["corrections"], json!([expected]));
    let grants: Vec<ArtifactRef> =
        serde_json::from_value(request["input_artifacts"].clone()).unwrap();
    for absent in [
        "source_snapshot",
        "source_bytes",
        "reading_book",
        "raw_book",
    ] {
        assert!(
            !grants
                .iter()
                .any(|g| g.schema_id == format!("whisperbook.{absent}")),
            "{absent} granted"
        );
    }
    assert_eq!(
        grants
            .iter()
            .filter(|g| g.schema_id == "whisperbook.chapter_slice")
            .count(),
        1
    );
}

/// M7, M8: the real Voice describe lists languages per operation; with a
/// French-only pinned entry, English passages of the real Script are read in
/// French. Every voice.prepare of a version-2 Script names its feature.
#[test]
fn real_scripts_follow_the_pinned_voice_entry_languages() {
    let mut book = Real::open();
    assert!(book.accept_real_cast(true).accepted);
    let scripts = [
        r(&book.run["scripts"]["chapter-1"]),
        r(&book.run["scripts"]["chapter-2"]),
    ];
    book.accept(&scripts);
    let describe = book.run["voice_capabilities"].clone();
    let receipt = book.ok("set_voice_capabilities", json!({"capabilities":describe}));
    let policy = &receipt.result["voice_language_policy"];
    assert_eq!(policy["status"], "supported");
    assert_eq!(policy["voice_languages"], json!(["en", "fr"]));
    assert_eq!(
        policy["read_as_by_chapter"],
        json!({"chapter-1":0,"chapter-2":0})
    );
    let work = book.work();
    let items = work["work"].as_array().unwrap();
    assert!(!items.is_empty());
    for item in items {
        assert_eq!(item["operation_id"], "voice.prepare");
        assert_eq!(
            item["required_features"],
            json!(["reading.block_language.v1"])
        );
    }
    let english = book.snapshot()["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["voice_binding"]["language"] == "en")
        .count();
    assert_eq!(english, 3);

    // The same describe, its pinned diagnostic-v1 1.1.0 entry restricted to French.
    let mut french = book.run["voice_capabilities"].clone();
    let pinned = book.run["voice_profile"].clone();
    for op in french["operations"].as_array_mut().unwrap() {
        for entry in op["profiles"].as_array_mut().unwrap() {
            if *entry == pinned {
                entry["languages"] = json!(["fr"]);
            }
        }
    }
    let receipt = book.ok("set_voice_capabilities", json!({"capabilities":french}));
    let policy = &receipt.result["voice_language_policy"];
    assert_eq!(policy["status"], "supported");
    assert_eq!(policy["voice_languages"], json!(["fr"]));
    assert_eq!(
        policy["read_as_by_chapter"],
        json!({"chapter-1":2,"chapter-2":1})
    );
    let snapshot = book.snapshot();
    assert!(snapshot["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u["voice_binding"]["language"] == "fr"));
    let effective = r(&snapshot["script_refs"]["chapter-1"]);
    let effective = book
        .store
        .json(&effective, std::slice::from_ref(&effective))
        .unwrap();
    for u in effective["utterances"].as_array().unwrap() {
        let expected = (u["language"] == "en").then_some("fr");
        assert_eq!(u.get("read_as").and_then(Value::as_str), expected, "{u}");
    }
    assert_eq!(book.work()["work"].as_array().unwrap().len(), items.len());
}
