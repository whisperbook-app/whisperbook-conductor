//! Chapter slices (cast.chapter_slice.v1) and per-utterance language
//! (reading.block_language.v1). Contract vectors are copied under
//! tests/fixtures/slices-language from whisperbook-contracts 40eee30 (proposed 1.2.0).
use serde_json::{json, Value};
use std::collections::BTreeMap;
use whisperbook_conductor::{
    analysis::{self, AdoptedAnalysis, AnalysisInputs, AnalysisMode},
    artifact::ArtifactRef as Ref,
    artifact::{canonical, digest, key, reference, ArtifactRef, Store},
    planner::{self, PlanFeatures, PlanPayload},
    protocol::{self, Invocation},
    BookCommand, CommandReceipt, Conductor,
};

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/slices-language")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}
fn r(value: &Value) -> Value {
    json!(reference(value).unwrap())
}

#[test]
fn chapter_slice_projection_reproduces_contract_vectors_and_examples() {
    let vectors = fixture("analysis-derivation-keys.json");
    let mut checked = 0;
    for case in vectors["cases"].as_array().unwrap() {
        let book = &vectors["reading_books"][case["reading_book"].as_str().unwrap()];
        for item in case["slices"].as_array().unwrap() {
            let chapter = item["chapter_id"].as_str().unwrap();
            let projected = match (
                item["first_block_id"].as_str(),
                item["last_block_id"].as_str(),
            ) {
                (Some(first), Some(last)) => analysis::excerpt_slice(book, chapter, first, last),
                _ => analysis::chapter_slice(book, chapter),
            }
            .unwrap();
            assert_eq!(projected, item["content"], "{}", case["id"]);
            // Identity is the canonical bytes: digest and length must match.
            assert_eq!(r(&projected), item["ref"], "{}", case["id"]);
            checked += 1;
        }
        let projection = &case["projection"];
        let features =
            serde_json::from_value::<Vec<String>>(projection["required_features"].clone()).unwrap();
        let rebuilt = analysis::derivation_projection(
            case["operation_id"].as_str().unwrap(),
            &projection["payload"],
            &projection["execution_profile"],
            &features,
        );
        assert_eq!(&rebuilt, projection, "{}", case["id"]);
        assert_eq!(
            key(&rebuilt).unwrap(),
            case["derivation_key"],
            "{}",
            case["id"]
        );
    }
    assert_eq!(checked, 16);
    // The worked examples project from the block-language example book.
    let book = fixture("block-language-reading_book.json");
    let slice = analysis::chapter_slice(&book, "ch1").unwrap();
    assert_eq!(slice, fixture("chapter_slice.json"));
    assert_eq!(
        reference(&slice).unwrap().sha256,
        "6729f74a8cda6eee0ba55ebb4e950c487067df77d327b3724ef1dc94d9d74378"
    );
    let excerpt = analysis::excerpt_slice(&book, "ch1", "b4", "b5").unwrap();
    assert_eq!(excerpt, fixture("excerpt-chapter_slice.json"));
    assert_eq!(fixture("segmentation.json")["chapter_slice"], r(&slice));
    assert_eq!(
        fixture("cast.segment.json")["request"]["payload"]["chapter_slice"],
        r(&slice)
    );
    let attribute = &fixture("cast.attribute.json")["request"]["payload"];
    assert_eq!(
        attribute["chapter_slice"],
        r(&analysis::chapter_slice(&book, "ch2").unwrap())
    );
    assert_eq!(attribute["context"], json!([r(&excerpt)]));
}

#[test]
fn planned_requests_reproduce_contract_derivation_keys() {
    let vectors = fixture("analysis-derivation-keys.json");
    let no_load = |_: &Ref| -> whisperbook_conductor::Result<Value> { unreachable!() };
    for case in vectors["cases"].as_array().unwrap() {
        let operation = case["operation_id"].as_str().unwrap();
        if operation == "cast.attribute" {
            continue; // declared excerpts are not produced at this stage; keys checked above
        }
        let book = &vectors["reading_books"][case["reading_book"].as_str().unwrap()];
        let projection = &case["projection"];
        let mode = if projection["required_features"]
            .as_array()
            .unwrap()
            .is_empty()
        {
            AnalysisMode::WholeBook
        } else {
            AnalysisMode::ChapterSlice
        };
        let reading_ref = reference(book).unwrap();
        let mut adopted = BTreeMap::new();
        let plan_with = |adopted: &BTreeMap<String, AdoptedAnalysis>| {
            analysis::plan(&AnalysisInputs {
                mode,
                execution_profile: &projection["execution_profile"],
                reading_ref: &reading_ref,
                reading: book,
                corrections: &[],
                adopted,
                load: &no_load,
            })
            .unwrap()
        };
        let plan = plan_with(&adopted);
        if operation == "cast.mentions" {
            let segment = plan
                .wanted
                .iter()
                .find(|q| {
                    q.request.operation_id == "cast.segment"
                        && q.chapter_id.as_deref() == Some("ch1")
                })
                .unwrap();
            adopted.insert(
                segment.derivation_key.clone(),
                AdoptedAnalysis {
                    operation_id: "cast.segment".into(),
                    chapter_id: Some("ch1".into()),
                    output: serde_json::from_value(projection["payload"]["segmentation"].clone())
                        .unwrap(),
                },
            );
        }
        let plan = plan_with(&adopted);
        let request = plan
            .wanted
            .iter()
            .find(|q| q.request.operation_id == operation && q.chapter_id.as_deref() == Some("ch1"))
            .unwrap();
        assert_eq!(
            request.request.payload, projection["payload"],
            "{}",
            case["id"]
        );
        assert_eq!(
            request.derivation_key, case["derivation_key"],
            "{}",
            case["id"]
        );
    }
}

// ---------------------------------------------------------------- authority fixture

struct Book {
    _dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    source: ArtifactRef,
    raw: ArtifactRef,
    next: u64,
}
/// (block_id, text, extra reading block fields).
type BlockSpec<'a> = (&'a str, &'a str, &'a [(&'a str, Value)]);
type Blocks<'a> = &'a [BlockSpec<'a>];

fn cast_profile() -> Value {
    json!({"profile_id":"rules-en-fr-v1","adapter_id":"whisperbook-cast","adapter_version":"1.0.0","model_assets":[],"settings":{}})
}
fn voice_profile() -> Value {
    json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}})
}
/// A Cast describe document shaped like the real processor's. With `slices`
/// it advertises everything slice mode needs under the revised contract,
/// including `grants.dereferenced.v1`; without it, whole-book version 1 only.
fn cast_capabilities(slices: bool) -> Value {
    let s = |id: &str, v: &[u64]| json!({"schema_id":format!("whisperbook.{id}"),"versions":v});
    let both = &[1, 2][..];
    let one = &[1][..];
    let versions = if slices { both } else { one };
    let mut book_inputs = vec![s("reading_book", one)];
    if slices {
        book_inputs.insert(0, s("chapter_slice", one));
    }
    let features = |analysis: bool| {
        let mut list = vec![];
        if slices && analysis {
            list.push("cast.chapter_slice.v1");
        }
        if slices {
            list.push("grants.dereferenced.v1");
        }
        json!(list)
    };
    let op = |id: &str, mut inputs: Vec<Value>, output: Value| {
        let mut all = book_inputs.clone();
        all.append(&mut inputs);
        json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":all,"output_schema_versions":[output],"features":features(true),"languages":["en","fr"],"media_types":["application/json"],"profiles":[cast_profile()]})
    };
    json!({"wire_version":"1.2.0","adapter_id":"whisperbook-cast","adapter_version":"1.0.0","diagnostic":false,"operations":[
        op("cast.segment", vec![], s("segmentation", versions)),
        op("cast.mentions", vec![s("segmentation", versions)], s("mentions", versions)),
        {"operation_id":"cast.reconcile","operation_versions":[1],"input_schema_versions":[s("mentions", versions)],"output_schema_versions":[s("cast_candidates", one)],"features":features(false),"languages":["en","fr"],"media_types":["application/json"],"profiles":[cast_profile()]},
        op("cast.attribute", vec![s("segmentation", versions), s("mentions", versions), s("cast_candidates", one), s("corrections", one)], s("attribution", versions)),
    ]})
}
/// A Voice describe document whose operations speak `languages`; the pinned
/// profile's entry lists `entry_languages` when given.
fn voice_capabilities(languages: &[&str], entry_languages: Option<&[&str]>) -> Value {
    let mut entry = voice_profile();
    if let Some(list) = entry_languages {
        entry["languages"] = json!(list);
    }
    let op = |id: &str| json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":[],"output_schema_versions":[],"features":["reading.block_language.v1"],"languages":languages,"media_types":["application/json"],"profiles":[entry]});
    json!({"wire_version":"1.2.0","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","diagnostic":false,"operations":[op("voice.prepare"),op("voice.synthesize")]})
}

impl Book {
    /// One raw block per reading block; source text is the blocks joined by newlines.
    fn open(chapters: &[(&str, &[&str])], blocks: Blocks<'_>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let text = blocks.iter().map(|b| b.1).collect::<Vec<_>>().join("\n");
        let source_text = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        store.write(&source_text, text.as_bytes()).unwrap();
        let source = store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"mixed.txt","media_type":"text/plain","language":"fr","content":source_text})).unwrap();
        let mut offset = 0;
        let mut raw_blocks = vec![];
        for (id, text, _) in blocks {
            raw_blocks.push(json!({"block_id":id,"text":text,"source_range":{"start":offset,"end":offset+text.len()}}));
            offset += text.len() + 1;
        }
        let raw = store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":raw_blocks,"language":"fr","coverage":{"status":"complete"}})).unwrap();
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut book = Self {
            _dir: dir,
            store,
            conductor,
            source: source.clone(),
            raw,
            next: 0,
        };
        let grants = book.store.closure(std::slice::from_ref(&source)).unwrap();
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":voice_profile(),"input_artifacts":grants}),
        );
        let reading = book.reading(chapters, blocks);
        book.accept(&reading);
        book
    }
    fn reading(&self, chapters: &[(&str, &[&str])], blocks: Blocks<'_>) -> ArtifactRef {
        let mut offset = 0;
        let mut reading_blocks = vec![];
        let mut map = vec![];
        let mut version = 1;
        for (id, text, extra) in blocks {
            let mut block = json!({"block_id":id,"text":text,"role":"narration","source_ranges":[{"start":offset,"end":offset+text.len()}]});
            for (field, value) in extra.iter() {
                block[*field] = value.clone();
                if *field == "language" || *field == "language_ranges" {
                    version = 2;
                }
            }
            reading_blocks.push(block);
            map.push(json!({"block_id":id,"reading_range":{"start":0,"end":text.len()},"raw_block_id":id,"raw_range":{"start":0,"end":text.len()}}));
            offset += text.len() + 1;
        }
        let chapters = chapters
            .iter()
            .map(|(id, ids)| json!({"chapter_id":id,"title":format!("Title {id}"),"block_ids":ids}))
            .collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.reading_book","schema_version":version,"raw_book":self.raw,"language":"fr","chapters":chapters,"blocks":reading_blocks,"coverage":{"status":"complete"},"source_map":map})).unwrap()
    }
    fn accept(&mut self, artifact: &ArtifactRef) -> CommandReceipt {
        let grants = self.store.closure(std::slice::from_ref(artifact)).unwrap();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[artifact],"input_artifacts":grants}),
        )
    }
    fn revision(&self) -> u64 {
        self.conductor.observe("book", 0).unwrap().snapshot["revision"]
            .as_u64()
            .unwrap()
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        let expected_revision = if kind == "open_book" {
            0
        } else {
            self.revision()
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
    fn work(&self) -> Value {
        self.conductor.work("book").unwrap()
    }
    fn requests(&self) -> Vec<Value> {
        self.work()["analysis"]["requests"]
            .as_array()
            .unwrap()
            .clone()
    }
    /// A deterministic stand-in Cast processor that can read only its grants.
    /// Like the real Cast, reconcile writes `mention_sets` in ascending digest order.
    fn run_cast(&self, item: &Value) -> ArtifactRef {
        let request = &item["request"];
        let grants: Vec<ArtifactRef> =
            serde_json::from_value(request["input_artifacts"].clone()).unwrap();
        let payload = &request["payload"];
        let slice_mode = payload.get("chapter_slice").is_some();
        let (basis_field, version) = if slice_mode {
            ("chapter_slice", 2)
        } else {
            ("reading_book", 1)
        };
        let read = |field: &Value| {
            let r: ArtifactRef = serde_json::from_value(field.clone()).unwrap();
            self.store.json(&r, &grants).unwrap()
        };
        let output = match request["operation_id"].as_str().unwrap() {
            "cast.segment" => {
                let basis = read(&payload[basis_field]);
                let chapter = payload["chapter_id"].as_str().unwrap();
                let blocks = if slice_mode {
                    basis["blocks"].as_array().unwrap().clone()
                } else {
                    let ids = basis["chapters"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|c| c["chapter_id"] == chapter)
                        .unwrap()["block_ids"]
                        .clone();
                    basis["blocks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|b| ids.as_array().unwrap().contains(&b["block_id"]))
                        .cloned()
                        .collect()
                };
                let spans = blocks.iter().map(|b| json!({"span_id":format!("s-{}",b["block_id"].as_str().unwrap()),"block_id":b["block_id"],"range":{"start":0,"end":b["text"].as_str().unwrap().len()},"kind":"narration"})).collect::<Vec<_>>();
                json!({"schema_id":"whisperbook.segmentation","schema_version":version,basis_field:payload[basis_field],"chapter_id":chapter,"spans":spans})
            }
            "cast.mentions" => {
                let segmentation = read(&payload["segmentation"]);
                json!({"schema_id":"whisperbook.mentions","schema_version":version,basis_field:payload[basis_field],"segmentation":payload["segmentation"],"chapter_id":segmentation["chapter_id"],"mentions":[]})
            }
            "cast.reconcile" => {
                let mut sets = payload["mention_sets"].as_array().unwrap().clone();
                for set in &sets {
                    read(set);
                }
                sets.sort_by(|a, b| a["sha256"].as_str().cmp(&b["sha256"].as_str()));
                json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":sets,"candidates":[],"base_cast":null})
            }
            "cast.attribute" => {
                // The dereferenced set includes the candidates' mention sets.
                for set in read(&payload["cast_candidates"])["mention_sets"]
                    .as_array()
                    .unwrap()
                {
                    read(set);
                }
                if let Some(constraints) = payload.get("constraints") {
                    read(constraints);
                }
                let segmentation = read(&payload["segmentation"]);
                let decisions = segmentation["spans"].as_array().unwrap().iter().map(|s| json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":null,"alternatives":[],"evidence":[]})).collect::<Vec<_>>();
                json!({"schema_id":"whisperbook.attribution","schema_version":version,basis_field:payload[basis_field],"segmentation":payload["segmentation"],"cast_candidates":payload["cast_candidates"],"decisions":decisions})
            }
            other => panic!("unexpected {other}"),
        };
        self.store.write_json(&output).unwrap()
    }
    fn adopt(&mut self, request: &Value, output: &ArtifactRef) -> CommandReceipt {
        let grants = self.store.closure(std::slice::from_ref(output)).unwrap();
        self.send(
            "adopt_analysis",
            json!({"operation_id":request["request"]["operation_id"],"derivation_key":request["derivation_key"],"output":output,"input_artifacts":grants}),
        )
    }
    /// Run every wanted analysis to completion; return what was executed.
    fn drain(&mut self) -> Vec<(String, String)> {
        let mut executed = vec![];
        loop {
            let requests = self.requests();
            if requests.is_empty() {
                return executed;
            }
            for request in requests {
                let output = self.run_cast(&request);
                let receipt = self.adopt(&request, &output);
                assert!(receipt.accepted, "{:?}", receipt.error);
                executed.push((
                    request["request"]["operation_id"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                    request["chapter_id"].as_str().unwrap_or("book").to_owned(),
                ));
            }
        }
    }
    fn ready(&self) -> Vec<Value> {
        self.work()["analysis"]["ready"].as_array().unwrap().clone()
    }
}
fn ops(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

const C1: &str = "Il pleuvait sur Rouen.";
const C2: &str = "Le cocher haussa les épaules.";
const C2_EDITED: &str = "Le cocher haussa les épaules, puis sourit.";
const CHAPTERS: &[(&str, &[&str])] = &[("c1", &["b1"]), ("c2", &["b2"])];
fn blocks<'a>(c1: &'a str, c2: &'a str) -> Vec<BlockSpec<'a>> {
    vec![("b1", c1, &[]), ("b2", c2, &[])]
}

#[test]
fn slice_mode_grants_only_slices_and_reuses_unchanged_chapters_across_revisions() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    // One reconcile per chapter prefix belongs to a book switched to character identity.
    book.ok("enable_character_identity", json!({}));
    assert!(
        book.work().get("analysis").is_none(),
        "no Cast processor, no analysis"
    );
    let receipt = book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    assert_eq!(receipt.result["analysis_mode"], "chapter_slice");
    let first = book.requests();
    assert_eq!(first.len(), 2);
    for item in &first {
        // The contract work shape: {chapter_id, derivation_key, request}.
        assert_eq!(
            item.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["chapter_id", "derivation_key", "request"]
        );
        let request = &item["request"];
        assert_eq!(request["operation_id"], "cast.segment");
        assert_eq!(
            request["required_features"],
            json!(["cast.chapter_slice.v1"])
        );
        assert!(request["payload"].get("reading_book").is_none());
        // The slice is the only granted artifact: no reading, raw book or source.
        assert_eq!(
            request["input_artifacts"],
            json!([request["payload"]["chapter_slice"]])
        );
    }
    assert_eq!(
        book.drain(),
        ops(&[
            ("cast.segment", "c1"),
            ("cast.segment", "c2"),
            ("cast.mentions", "c1"),
            ("cast.mentions", "c2"),
            // One reconcile per chapter, over that chapter and the ones before it.
            ("cast.reconcile", "c1"),
            ("cast.reconcile", "c2"),
            ("cast.attribute", "c1"),
            ("cast.attribute", "c2"),
        ])
    );
    let before = book.ready();
    assert_eq!(before.len(), 2);
    let attribute_before = book.work()["analysis"].clone();
    assert!(attribute_before["requests"].as_array().unwrap().is_empty());

    // A new revision whose chapters keep their text: nothing at all to redo.
    let reslice = book.reading(
        CHAPTERS,
        &[
            ("b1", C1, &[]),
            (
                "b2",
                C2,
                &[(
                    "source_ranges",
                    json!([{"start":23,"end":30},{"start":30,"end":53}]),
                )],
            ),
        ],
    );
    book.accept(&reslice);
    assert!(book.requests().is_empty());
    assert_eq!(book.ready(), before);

    // Editing chapter 2 leaves chapter 1 entirely untouched: chapter 1's
    // candidates are reconciled from chapter 1 only (R5), so neither its
    // reconcile nor its attribution key changes and no work is scheduled.
    let edited = book.reading(CHAPTERS, &blocks(C1, C2_EDITED));
    book.accept(&edited);
    let executed = book.drain();
    assert_eq!(
        executed,
        ops(&[
            ("cast.segment", "c2"),
            ("cast.mentions", "c2"),
            ("cast.reconcile", "c2"),
            ("cast.attribute", "c2"),
        ])
    );
    let after = book.ready();
    assert_eq!(after[0], before[0]);
    assert_ne!(after[1]["segmentation"], before[1]["segmentation"]);
    assert_ne!(after[1]["cast_candidates"], before[1]["cast_candidates"]);
}

#[test]
fn slice_mode_edit_inside_a_chapter_schedules_that_chapter() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    book.drain();
    let edited = book.reading(CHAPTERS, &blocks("Il pleuvait sur Rouen, sans répit.", C2));
    book.accept(&edited);
    let requests = book.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["request"]["operation_id"], "cast.segment");
    assert_eq!(requests[0]["chapter_id"], "c1");
    // A language retag inside the chapter is also an edit of that chapter.
    book.drain();
    let tagged = book.reading(
        CHAPTERS,
        &[
            (
                "b1",
                "Il pleuvait sur Rouen, sans répit.",
                &[(
                    "language_ranges",
                    json!([{"range":{"start":0,"end":2},"language":"en"}]),
                )],
            ),
            ("b2", C2, &[]),
        ],
    );
    book.accept(&tagged);
    let requests = book.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["chapter_id"], "c1");
}

#[test]
fn whole_book_mode_is_unchanged_and_still_couples_chapters() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    let receipt = book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(false)}),
    );
    assert_eq!(receipt.result["analysis_mode"], "whole_book");
    let reading = book.conductor.observe("book", 0).unwrap().snapshot["reading_book"].clone();
    for item in book.requests() {
        let request = &item["request"];
        assert_eq!(
            request["payload"],
            json!({"reading_book":reading,"chapter_id":item["chapter_id"]})
        );
        assert_eq!(request["required_features"], json!([]));
        // Without grants.dereferenced.v1 the grants are the full closure.
        let roots: Vec<ArtifactRef> = vec![serde_json::from_value(reading.clone()).unwrap()];
        assert_eq!(
            request["input_artifacts"],
            json!(book.store.closure(&roots).unwrap())
        );
    }
    book.drain();
    // The limitation slices remove: an edit in chapter 2 re-requests chapter 1.
    let edited = book.reading(CHAPTERS, &blocks(C1, C2_EDITED));
    book.accept(&edited);
    let chapters = book
        .requests()
        .iter()
        .map(|q| q["chapter_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(chapters, ["c1", "c2"]);
}

#[test]
fn results_for_other_text_are_stale_and_never_placed() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    let old = book.requests();
    let old_c2 = old
        .iter()
        .find(|q| q["chapter_id"] == "c2")
        .unwrap()
        .clone();
    let late = book.run_cast(&old_c2);
    let edited = book.reading(CHAPTERS, &blocks(C1, C2_EDITED));
    book.accept(&edited);
    // The late result's key is no longer wanted.
    let receipt = book.adopt(&old_c2, &late);
    assert!(!receipt.accepted);
    assert_eq!(receipt.error.unwrap()["code"], "conflict");
    // Presented under the current key, its slice is not the recomputed slice.
    let current = book
        .requests()
        .into_iter()
        .find(|q| q["chapter_id"] == "c2")
        .unwrap();
    let receipt = book.adopt(&current, &late);
    assert!(!receipt.accepted);
    assert!(receipt.error.unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("stale_analysis"));
    // A result for an unchanged chapter is still adopted under its unchanged key,
    // even when it reports an older book revision: the key is the guard.
    let old_c1 = old.iter().find(|q| q["chapter_id"] == "c1").unwrap();
    let output = book.run_cast(old_c1);
    let grants = book.store.closure(std::slice::from_ref(&output)).unwrap();
    let receipt = book
        .conductor
        .command(BookCommand {
            command_id: "late-c1".into(),
            book_id: "book".into(),
            expected_revision: 1,
            command_type: "adopt_analysis".into(),
            payload: json!({"operation_id":"cast.segment","derivation_key":old_c1["derivation_key"],"output":output,"input_artifacts":grants}),
        })
        .unwrap();
    assert!(receipt.accepted, "{:?}", receipt.error);
}

#[test]
fn only_speaker_corrections_reach_attribution_placed_by_span_id() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    book.drain();
    let start = C1.len() + 1;
    let source = book.source.clone();
    let anchor = |from: usize, to: usize| json!({"source_snapshot":source,"range":{"start":start+from,"end":start+to},"quote":&C2[from..to],"prefix":"","suffix":""});
    // Text and inclusion corrections are the Conductor's own business: Cast
    // cannot use them, so nothing is sent and no attribution is replanned.
    for (id, kind, value) in [
        ("corr-text", "text", "cocher"),
        ("corr-skip", "inclusion", "skip"),
    ] {
        book.ok(
            "correct",
            json!({"correction":{"correction_id":id,"logical_target_id":"lu-any","kind":kind,"value":value,"anchor":anchor(3, 9),"made_at":"2026-11-14T00:00:00Z"}}),
        );
        assert!(book.requests().is_empty(), "{kind} correction reached Cast");
    }
    // A speaker correction reaches only its chapter's attribution, targeted
    // at the span that contains it.
    let speaker = json!({"correction_id":"corr-speaker","logical_target_id":"lu-any","kind":"speaker","value":"narrator","anchor":anchor(0, 9),"made_at":"2026-11-14T00:00:00Z"});
    book.ok("correct", json!({"correction":speaker}));
    let requests = book.requests();
    assert_eq!(requests.len(), 1, "only chapter 2's attribution changes");
    let item = &requests[0];
    let request = &item["request"];
    assert_eq!(request["operation_id"], "cast.attribute");
    assert_eq!(item["chapter_id"], "c2");
    let constraints: ArtifactRef =
        serde_json::from_value(request["payload"]["constraints"].clone()).unwrap();
    let doc = book
        .store
        .json(&constraints, std::slice::from_ref(&constraints))
        .unwrap();
    let mut expected = speaker.clone();
    expected["logical_target_id"] = json!("s-b2");
    assert_eq!(doc["corrections"], json!([expected]));
    // Dereferenced grants: the payload and the candidates' mention sets, never
    // the source snapshot an anchor names nor another chapter's slice.
    let grants: Vec<ArtifactRef> =
        serde_json::from_value(request["input_artifacts"].clone()).unwrap();
    assert!(!grants.contains(&book.source));
    assert_eq!(
        grants
            .iter()
            .filter(|g| g.schema_id == "whisperbook.chapter_slice")
            .collect::<Vec<_>>(),
        [
            &serde_json::from_value::<ArtifactRef>(request["payload"]["chapter_slice"].clone())
                .unwrap()
        ]
    );
    assert_eq!(
        grants
            .iter()
            .filter(|g| g.schema_id == "whisperbook.mentions")
            .count(),
        2
    );
    // The stand-in Cast runs it with exactly those grants.
    let output = book.run_cast(item);
    assert!(book.adopt(item, &output).accepted);
}

// ---------------------------------------------------------------- language

const MIXED: &str = "« Good evening, Madam », dit l’inconnu.";
fn language_blocks() -> Vec<BlockSpec<'static>> {
    // Leak is fine in tests: static slices of JSON values for the fixture table.
    let mixed: &'static [(&'static str, Value)] = Box::leak(Box::new([(
        "language_ranges",
        json!([{"range":{"start":0,"end":25},"language":"en"}]),
    )]));
    let english: &'static [(&'static str, Value)] =
        Box::leak(Box::new([("language", json!("en"))]));
    vec![
        ("b1", "Le train entra en gare.", &[]),
        ("b2", MIXED, mixed),
        ("b3", "Is this the train to Calais?", english),
    ]
}
const LANGUAGE_CHAPTERS: &[(&str, &[&str])] = &[("c1", &["b1", "b2", "b3"])];

/// Plan chapter c1 of the accepted reading with one span per block.
fn plan_language_script(book: &mut Book, features: &[&str]) -> ArtifactRef {
    let snap = book.conductor.observe("book", 0).unwrap().snapshot;
    let reading_ref: ArtifactRef = serde_json::from_value(snap["reading_book"].clone()).unwrap();
    let reading = snap["reading"].clone();
    let in_c1 = reading["chapters"][0]["block_ids"].clone();
    let spans = reading["blocks"].as_array().unwrap().iter().filter(|b| in_c1.as_array().unwrap().contains(&b["block_id"])).map(|b| json!({"span_id":format!("s-{}",b["block_id"].as_str().unwrap()),"block_id":b["block_id"],"range":{"start":0,"end":b["text"].as_str().unwrap().len()},"kind":"narration"})).collect::<Vec<_>>();
    let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading_ref,"chapter_id":"c1","spans":spans});
    let segmentation_ref = book.store.write_json(&segmentation).unwrap();
    let cast = book.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":null})).unwrap();
    let decisions = spans.iter().map(|s| json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":null,"alternatives":[],"evidence":[]})).collect::<Vec<_>>();
    let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading_ref,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
    let attribution_ref = book.store.write_json(&attribution).unwrap();
    let library = book.store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"neural","preset_id":"f1","language":"fr","license":"test-only","model_assets":[]}]})).unwrap();
    let assignment_ref = book.store.write_json(&json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"assignments":[],"narrator_voice_id":"v1"})).unwrap();
    let payload = json!({"reading_book":reading_ref,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref});
    let roots: Vec<ArtifactRef> = serde_json::from_value(json!([
        reading_ref,
        segmentation_ref,
        attribution_ref,
        assignment_ref
    ]))
    .unwrap();
    let grants = book.store.closure(&roots).unwrap();
    let invocation: Invocation = serde_json::from_value(json!({"execution_id":"plan","attempt_id":"1","request":{"operation_id":"conductor.plan","operation_version":1,"payload":payload,"input_artifacts":grants,"required_features":features,"execution_profile":{"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}}}})).unwrap();
    let events = protocol::execute(&invocation, &book.store);
    assert_eq!(events.last().unwrap()["type"], "completed", "{events:?}");
    serde_json::from_value(events[0]["artifact"].clone()).unwrap()
}

#[test]
fn script_v2_splits_spans_at_language_boundaries_without_losing_bytes() {
    let mut book = Book::open(LANGUAGE_CHAPTERS, &language_blocks());
    let script_ref = plan_language_script(&mut book, &["reading.block_language.v1"]);
    assert_eq!(script_ref.schema_version, 2);
    let script = book
        .store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    let utterances = script["utterances"].as_array().unwrap();
    let summary = utterances
        .iter()
        .map(|u| {
            (
                u["block_id"].as_str().unwrap(),
                u["text"].as_str().unwrap(),
                u["language"].as_str().unwrap(),
                u["pause_after_ms"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            ("b1", "Le train entra en gare.", "fr", 250),
            ("b2", "« Good evening, Madam »", "en", 0),
            ("b2", ", dit l’inconnu.", "fr", 250),
            ("b3", "Is this the train to Calais?", "en", 250),
        ]
    );
    assert_eq!(format!("{}{}", summary[1].1, summary[2].1), MIXED);
    // Unsplit spans keep the version-1 identity of their span placement.
    let v1_id = |span: &str, block: &str, end: usize| {
        let id =
            key(&json!({"chapter":"c1","span":span,"block":block,"range":{"start":0,"end":end}}))
                .unwrap();
        format!("u-{}", &id[..24])
    };
    assert_eq!(utterances[0]["utterance_id"], v1_id("s-b1", "b1", 23));
    assert_eq!(utterances[3]["utterance_id"], v1_id("s-b3", "b3", 28));
    assert_ne!(utterances[1]["utterance_id"], utterances[2]["utterance_id"]);

    // The accepted script binds the voice to speak each utterance's language.
    book.accept(&script_ref);
    let snap = book.conductor.observe("book", 0).unwrap().snapshot;
    let languages = snap["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["voice_binding"]["language"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(languages, ["fr", "en", "fr", "en"]);

    // A text correction inside the English range keeps the projected reading's
    // language ranges consistent with the replaced text.
    let start = "Le train entra en gare.\n".len() + "« Good evening, ".len();
    book.ok("correct", json!({"correction":{"correction_id":"madame","logical_target_id":snap["utterances"][1]["logical_utterance_id"],"kind":"text","value":"Madame","anchor":{"source_snapshot":book.source,"range":{"start":start,"end":start+5},"quote":"Madam","prefix":"","suffix":""},"made_at":"2026-11-14T00:00:00Z"}}));
    let snap = book.conductor.observe("book", 0).unwrap().snapshot;
    let effective: ArtifactRef = serde_json::from_value(snap["script_refs"]["c1"].clone()).unwrap();
    let effective = book
        .store
        .json(&effective, std::slice::from_ref(&effective))
        .unwrap();
    assert_eq!(
        effective["utterances"][1]["text"],
        "« Good evening, Madame »"
    );
    assert_eq!(effective["utterances"][1]["language"], "en");
    let projection: ArtifactRef =
        serde_json::from_value(effective["reading_book"].clone()).unwrap();
    assert_eq!(projection.schema_version, 2);
    let projection = book
        .store
        .json(&projection, std::slice::from_ref(&projection))
        .unwrap();
    assert_eq!(
        projection["blocks"][1]["language_ranges"],
        json!([{"range":{"start":0,"end":26},"language":"en"}])
    );
    whisperbook_conductor::language::validate_reading(&projection).unwrap();
}

#[test]
fn plan_without_language_feature_emits_v1_and_rejects_v2_inputs() {
    let mut plain = Book::open(CHAPTERS, &blocks(C1, C2));
    let script_ref = plan_language_script(&mut plain, &[]);
    assert_eq!(script_ref.schema_version, 1);
    let script = plain
        .store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    assert!(script["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u.get("language").is_none()));
    // A version-2 reading is refused unless the request negotiates the feature.
    let tagged = Book::open(LANGUAGE_CHAPTERS, &language_blocks());
    let snap = tagged.conductor.observe("book", 0).unwrap().snapshot;
    let reading = snap["reading"].clone();
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":snap["reading_book"],"segmentation":snap["reading_book"],"attribution":snap["reading_book"],"voice_assignment":snap["reading_book"]})).unwrap();
    let error = planner::plan(&payload, &reading, &json!({}), &json!({}), &json!({})).unwrap_err();
    assert_eq!(error.code(), "invalid_artifact");
}

#[test]
fn script_v2_language_must_match_the_accepted_reading() {
    let mut book = Book::open(LANGUAGE_CHAPTERS, &language_blocks());
    let script_ref = plan_language_script(&mut book, &["reading.block_language.v1"]);
    let mut script = book
        .store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    script["utterances"][1]["language"] = json!("fr");
    let forged = book.store.write_json(&script).unwrap();
    let grants = book.store.closure(std::slice::from_ref(&forged)).unwrap();
    let receipt = book.send(
        "accept_artifacts",
        json!({"artifacts":[forged],"input_artifacts":grants}),
    );
    assert!(!receipt.accepted);
    assert!(receipt.error.unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("invalid_script"));
}

/// Effective Script of chapter c1, voice-binding languages and voice work.
fn voice_view(book: &Book) -> (Value, Vec<String>, Value) {
    let snap = book.conductor.observe("book", 0).unwrap().snapshot;
    let script: ArtifactRef = serde_json::from_value(snap["script_refs"]["c1"].clone()).unwrap();
    let script = book
        .store
        .json(&script, std::slice::from_ref(&script))
        .unwrap();
    let bindings = snap["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["voice_binding"]["language"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        snap["voice_language_policy"],
        book.work()["voice_language_policy"]
    );
    (script, bindings, book.work())
}

#[test]
fn a_passage_the_book_voice_cannot_speak_is_read_in_the_book_language() {
    let mut book = Book::open(LANGUAGE_CHAPTERS, &language_blocks());
    let script = plan_language_script(&mut book, &["reading.block_language.v1"]);
    book.accept(&script);
    let (effective, bindings, work) = voice_view(&book);
    let policy = &work["voice_language_policy"];
    assert_eq!(
        *policy,
        json!({"status":"unverified","book_language":"fr","text_languages":["en","fr"],"voice_languages":null,"missing_languages":[],"read_as_by_chapter":{}})
    );
    assert_eq!(bindings, ["fr", "en", "fr", "en"]);
    assert!(effective["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u.get("read_as").is_none()));
    let items = work["work"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    // Every voice.prepare of a version-2 Script names the feature it needs.
    assert!(items.iter().all(|w| w["operation_id"] == "voice.prepare"
        && w["required_features"] == json!(["reading.block_language.v1"])));
    let unverified_keys = items
        .iter()
        .map(|w| w["wanted_key"].clone())
        .collect::<Vec<_>>();

    // The pinned entry speaks French only, although its operations list both:
    // English passages are read in French, nothing is withheld.
    let receipt = book.ok(
        "set_voice_capabilities",
        json!({"capabilities":voice_capabilities(&["en","fr"], Some(&["fr"]))}),
    );
    assert_eq!(
        receipt.result["voice_language_policy"],
        json!({"status":"supported","book_language":"fr","text_languages":["en","fr"],"voice_languages":["fr"],"missing_languages":[],"read_as_by_chapter":{"c1":2}})
    );
    let (effective, bindings, work) = voice_view(&book);
    assert_eq!(bindings, ["fr", "fr", "fr", "fr"]);
    let read_as = effective["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["language"].as_str().unwrap(),
                u.get("read_as").and_then(Value::as_str),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        read_as,
        [
            ("fr", None),
            ("en", Some("fr")),
            ("fr", None),
            ("en", Some("fr"))
        ]
    );
    // The accepted base Script, like any conductor.plan output, has no read_as.
    let base = &book.conductor.observe("book", 0).unwrap().snapshot["scripts"]["c1"];
    assert!(base["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u.get("read_as").is_none()));
    let items = work["work"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    // The render language is part of the wanted identity: only read_as passages change.
    let keys = items
        .iter()
        .map(|w| w["wanted_key"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        keys.iter().filter(|k| unverified_keys.contains(k)).count(),
        2
    );

    // A voice without the book language: no fallback, all voice work withheld.
    book.ok(
        "set_voice_capabilities",
        json!({"capabilities":voice_capabilities(&["en","fr"], Some(&["en"]))}),
    );
    let (effective, bindings, work) = voice_view(&book);
    assert_eq!(
        work["voice_language_policy"],
        json!({"status":"unsupported","book_language":"fr","text_languages":["en","fr"],"voice_languages":["en"],"missing_languages":["fr"],"read_as_by_chapter":{}})
    );
    assert!(work["work"].as_array().unwrap().is_empty());
    assert_eq!(bindings, ["fr", "en", "fr", "en"]);
    assert!(effective["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|u| u.get("read_as").is_none()));

    // A voice speaking both languages reads each passage in its own language.
    book.ok(
        "set_voice_capabilities",
        json!({"capabilities":voice_capabilities(&["en","fr"], None)}),
    );
    let (_, bindings, work) = voice_view(&book);
    assert_eq!(work["voice_language_policy"]["status"], "supported");
    assert_eq!(
        work["voice_language_policy"]["read_as_by_chapter"],
        json!({"c1":0})
    );
    assert_eq!(bindings, ["fr", "en", "fr", "en"]);
    assert_eq!(work["work"].as_array().unwrap().len(), 4);

    // Capabilities of another adapter version, or one not advertising the
    // pinned profile on both operations, are rejected, not reported unverified.
    let mut other_version = voice_capabilities(&["fr"], None);
    other_version["adapter_version"] = json!("9.9.9");
    let mut prepare_only = voice_capabilities(&["fr"], None);
    prepare_only["operations"][1]["profiles"][0]["profile_id"] = json!("other");
    for (name, capabilities) in [
        ("adapter version", other_version),
        ("synthesize entry", prepare_only),
        ("not a describe document", json!({"operations":[]})),
    ] {
        let receipt = book.send(
            "set_voice_capabilities",
            json!({"capabilities":capabilities}),
        );
        assert!(!receipt.accepted, "{name}");
        assert_eq!(receipt.error.unwrap()["code"], "invalid_input", "{name}");
    }
    // set_profile to a profile the recorded document does not advertise: unverified.
    let mut other = voice_profile();
    other["profile_id"] = json!("other-profile");
    book.ok("set_profile", json!({"profile":other}));
    let (_, bindings, work) = voice_view(&book);
    assert_eq!(work["voice_language_policy"]["status"], "unverified");
    assert_eq!(bindings, ["fr", "en", "fr", "en"]);
}

#[test]
fn read_as_reproduces_the_contract_example() {
    // The read-as example Script is planned for a French-only voice profile.
    let example = fixture("read-as-script.json");
    let rule = whisperbook_conductor::language::ReadAs {
        book_language: "fr".into(),
        voice_languages: vec!["fr".into()],
    };
    let mut base = example.clone();
    for u in base["utterances"].as_array_mut().unwrap() {
        u.as_object_mut().unwrap().remove("read_as");
    }
    for (planned, expected) in base["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .zip(example["utterances"].as_array().unwrap())
    {
        assert_eq!(
            whisperbook_conductor::language::utterance_read_as(&base, planned, Some(&rule)),
            expected["read_as"].as_str(),
            "{planned}"
        );
    }
}

#[test]
fn slice_bound_analysis_plans_through_the_wire_and_rejects_foreign_slices() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    book.drain();
    let ready = book.ready();
    let snap = book.conductor.observe("book", 0).unwrap().snapshot;
    let reading = snap["reading"].clone();
    let library = book.store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"neural","preset_id":"f1","language":"fr","license":"test-only","model_assets":[]}]})).unwrap();
    let assignment = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":ready[1]["cast_candidates"],"voice_library":library,"assignments":[],"narrator_voice_id":"v1"});
    let assignment_ref = book.store.write_json(&assignment).unwrap();
    let payload = json!({"reading_book":snap["reading_book"],"segmentation":ready[1]["segmentation"],"attribution":ready[1]["attribution"],"voice_assignment":assignment_ref});
    let roots: Vec<ArtifactRef> = serde_json::from_value(json!([
        payload["reading_book"],
        payload["segmentation"],
        payload["attribution"],
        payload["voice_assignment"]
    ]))
    .unwrap();
    let grants = book.store.closure(&roots).unwrap();
    let invoke = |features: Value| {
        let invocation: Invocation = serde_json::from_value(json!({"execution_id":"plan","attempt_id":"1","request":{"operation_id":"conductor.plan","operation_version":1,"payload":payload,"input_artifacts":grants,"required_features":features,"execution_profile":{"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":"1.0.0","model_assets":[],"settings":{}}}})).unwrap();
        protocol::execute(&invocation, &book.store)
    };
    // Version-2 analysis needs the negotiated feature.
    assert_eq!(invoke(json!([]))[0]["type"], "failed");
    let events = invoke(json!(["cast.chapter_slice.v1"]));
    assert_eq!(events.last().unwrap()["type"], "completed", "{events:?}");
    let script_ref: ArtifactRef = serde_json::from_value(events[0]["artifact"].clone()).unwrap();
    book.accept(&script_ref);
    assert_eq!(
        book.conductor.observe("book", 0).unwrap().snapshot["utterances"][0]["text"],
        C2
    );

    // Point 4 at plan time: a segmentation naming another text's slice is stale.
    let read = |v: &Value| {
        let r: ArtifactRef = serde_json::from_value(v.clone()).unwrap();
        book.store.json(&r, std::slice::from_ref(&r)).unwrap()
    };
    let segmentation = read(&ready[1]["segmentation"]);
    let attribution = read(&ready[1]["attribution"]);
    let plan_payload: PlanPayload = serde_json::from_value(payload.clone()).unwrap();
    let features = PlanFeatures {
        chapter_slice: true,
        block_language: false,
        passages: false,
    };
    planner::plan_with(
        &plan_payload,
        &reading,
        &segmentation,
        &attribution,
        &assignment,
        features,
    )
    .unwrap();
    let mut edited = reading.clone();
    edited["blocks"][1]["text"] = json!(C2_EDITED);
    let error = planner::plan_with(
        &plan_payload,
        &edited,
        &segmentation,
        &attribution,
        &assignment,
        features,
    )
    .unwrap_err();
    assert_eq!(error.code(), "stale_analysis");
}

#[test]
fn version_one_planning_is_byte_identical_to_the_previous_release() {
    // Digests of planner::plan output on the published EN/FR fixtures, produced
    // by the code at commit dae2502 before either feature existed.
    for (language, expected) in [
        (
            "en",
            include_str!("fixtures/slices-language/v1-script-en.sha256"),
        ),
        (
            "fr",
            include_str!("fixtures/slices-language/v1-script-fr.sha256"),
        ),
    ] {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(language);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
        let load = |name: &str| -> Value {
            let r: ArtifactRef =
                serde_json::from_value(manifest["artifacts"][name].clone()).unwrap();
            serde_json::from_slice(&std::fs::read(root.join("objects").join(&r.sha256)).unwrap())
                .unwrap()
        };
        let a = &manifest["artifacts"];
        let payload: PlanPayload = serde_json::from_value(json!({"reading_book":a["reading_book"],"segmentation":a["segmentation"],"attribution":a["attribution"],"voice_assignment":a["voice_assignment"]})).unwrap();
        let script = planner::plan(
            &payload,
            &load("reading_book"),
            &load("segmentation"),
            &load("attribution"),
            &load("voice_assignment"),
        )
        .unwrap();
        assert_eq!(
            digest(&canonical(&script).unwrap()),
            expected.trim(),
            "{language}"
        );
    }
}

// ------------------------------------------------------------------------
// The features above do not depend on character identity: a book that is not
// switched keeps them, with one book-wide reconcile, and the bounded reader
// shows what `work` and the snapshot show.

fn head(book: &Book) -> Value {
    book.conductor.head("book", &[3], 131072).unwrap()
}
/// Every row of a collection, read two rows per page through its cursors.
fn page_rows(book: &Book, collection: &str, chapter: Option<&str>) -> Vec<Value> {
    let (mut rows, mut cursor) = (vec![], None);
    loop {
        let page = book
            .conductor
            .page(whisperbook_conductor::authority::PageQuery {
                book_id: "book".into(),
                revision: book.revision(),
                collection: collection.into(),
                chapter_id: chapter.map(str::to_owned),
                cursor,
                anchor_logical_utterance_id: None,
                max_items: 2,
                max_bytes: 131072,
            })
            .unwrap();
        assert_eq!(page["reset_required"], false, "{collection}");
        if collection == "work" {
            assert_eq!(page["runnable"], book.work()["runnable"]);
        }
        rows.extend(page["items"].as_array().unwrap().iter().cloned());
        if page["has_more"] == false {
            return rows;
        }
        cursor = Some(serde_json::from_value(page["next_cursor"].clone()).unwrap());
    }
}
/// Run and adopt the one pending request of `operation` for `chapter`
/// (None: the book-wide reconcile); returns the request.
fn run_one(book: &mut Book, operation: &str, chapter: Option<&str>) -> Value {
    let request = book
        .requests()
        .into_iter()
        .find(|r| r["request"]["operation_id"] == operation && r["chapter_id"] == json!(chapter))
        .unwrap_or_else(|| panic!("{operation} {chapter:?} is not pending"));
    let output = book.run_cast(&request);
    let receipt = book.adopt(&request, &output);
    assert!(receipt.accepted, "{:?}", receipt.error);
    request
}
fn pending(book: &Book) -> Vec<(String, Value)> {
    book.requests()
        .iter()
        .map(|r| {
            (
                r["request"]["operation_id"].as_str().unwrap().to_owned(),
                r["chapter_id"].clone(),
            )
        })
        .collect()
}
fn op(operation: &str, chapter: Option<&str>) -> (String, Value) {
    (operation.to_owned(), json!(chapter))
}

/// docs/conductor-api.md#cast-analysis: a book that is not switched has one
/// book-wide reconcile (`chapter_id` null) over every chapter's mention set
/// once all exist, and every chapter is attributed against it. A switched
/// book has one reconcile per chapter prefix. Switching changes the wanted
/// keys from the next work view on; a result adopted for a key that is still
/// wanted stays adopted, and no result is converted.
#[test]
fn reconcile_is_book_wide_until_the_book_is_switched() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    run_one(&mut book, "cast.segment", Some("c1"));
    run_one(&mut book, "cast.mentions", Some("c1"));
    // Chapter 1 is analysed, chapter 2 is not: no reconcile yet.
    assert_eq!(pending(&book), [op("cast.segment", Some("c2"))]);
    run_one(&mut book, "cast.segment", Some("c2"));
    let m2 = run_one(&mut book, "cast.mentions", Some("c2"));
    // One reconcile, for the book, over both mention sets in reading order.
    assert_eq!(pending(&book), [op("cast.reconcile", None)]);
    let reconcile = book.requests()[0].clone();
    let sets = reconcile["request"]["payload"]["mention_sets"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[1]["schema_id"], "whisperbook.mentions");
    assert_eq!(m2["chapter_id"], "c2");
    let whole = run_one(&mut book, "cast.reconcile", None);
    // Every chapter is attributed against that one result.
    assert_eq!(
        pending(&book),
        [
            op("cast.attribute", Some("c1")),
            op("cast.attribute", Some("c2"))
        ]
    );
    let candidates = book
        .requests()
        .iter()
        .map(|r| r["request"]["payload"]["cast_candidates"].clone())
        .collect::<Vec<_>>();
    assert_eq!(candidates[0], candidates[1]);
    let book_wide_c1 = book.requests()[0].clone();
    let attributed_c2 = run_one(&mut book, "cast.attribute", Some("c2"));
    assert_eq!(book.ready().len(), 1);
    assert_eq!(book.ready()[0]["chapter_id"], "c2");

    // Switched: chapter 1 now wants the reconcile of its own prefix. The
    // book-wide result has the key of chapter 2's prefix (the same mention
    // sets), so it stays adopted, and so does chapter 2's attribution.
    book.ok("enable_character_identity", json!({}));
    assert_eq!(pending(&book), [op("cast.reconcile", Some("c1"))]);
    assert_eq!(book.ready().len(), 1);
    assert_eq!(book.ready()[0]["chapter_id"], "c2");
    assert_eq!(
        book.ready()[0]["cast_candidates"],
        attributed_c2["request"]["payload"]["cast_candidates"]
    );
    let prefix = book.requests()[0].clone();
    assert_eq!(
        prefix["request"]["payload"]["mention_sets"],
        json!([sets[0]])
    );
    assert_ne!(prefix["derivation_key"], whole["derivation_key"]);
    // Chapter 1's attribution against the book-wide candidates is no longer wanted.
    let output = book.run_cast(&book_wide_c1);
    let stale = book.adopt(&book_wide_c1, &output);
    assert!(!stale.accepted);
    assert_eq!(stale.error.unwrap()["code"], "conflict");
    run_one(&mut book, "cast.reconcile", Some("c1"));
    assert_eq!(pending(&book), [op("cast.attribute", Some("c1"))]);
    assert_ne!(
        book.requests()[0]["derivation_key"],
        book_wide_c1["derivation_key"]
    );
    run_one(&mut book, "cast.attribute", Some("c1"));
    assert!(book.requests().is_empty());
    assert_eq!(
        book.ready()
            .iter()
            .map(|r| r["chapter_id"].clone())
            .collect::<Vec<_>>(),
        ["c1", "c2"]
    );

    // From the start: a book that is not switched runs one reconcile, a
    // switched book one per chapter.
    for switched in [false, true] {
        let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
        if switched {
            book.ok("enable_character_identity", json!({}));
        }
        book.ok(
            "set_cast_processor",
            json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
        );
        let reconciles = book
            .drain()
            .into_iter()
            .filter(|(operation, _)| operation == "cast.reconcile")
            .map(|(_, chapter)| chapter)
            .collect::<Vec<_>>();
        if switched {
            assert_eq!(reconciles, ["c1", "c2"]);
        } else {
            assert_eq!(reconciles, ["book"]);
        }
        assert_eq!(book.ready().len(), 2);
    }
}

/// The bounded reader's analysis pages are the rows of the work view's
/// `analysis.requests` and `analysis.ready`, and head counts them.
#[test]
fn analysis_pages_and_head_counts_are_those_of_the_work_view() {
    let mut book = Book::open(CHAPTERS, &blocks(C1, C2));
    // No Cast processor: nothing planned, empty pages.
    assert_eq!(head(&book)["counts"]["analysis_requests"], 0);
    assert!(page_rows(&book, "analysis_requests", None).is_empty());
    assert!(page_rows(&book, "analysis_ready", None).is_empty());
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    let check = |book: &Book| {
        let work = book.work();
        let (requests, ready) = (
            work["analysis"]["requests"].as_array().unwrap(),
            work["analysis"]["ready"].as_array().unwrap(),
        );
        assert_eq!(&page_rows(book, "analysis_requests", None), requests);
        assert_eq!(&page_rows(book, "analysis_ready", None), ready);
        let counts = head(book)["counts"].clone();
        assert_eq!(counts["analysis_requests"], requests.len());
        assert_eq!(counts["analysis_ready"], ready.len());
        // A chapter filter keeps that chapter's rows; the book-wide reconcile names none.
        for chapter in ["c1", "c2"] {
            let of = |rows: &[Value]| {
                rows.iter()
                    .filter(|r| r["chapter_id"] == chapter)
                    .cloned()
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                page_rows(book, "analysis_requests", Some(chapter)),
                of(requests)
            );
            assert_eq!(page_rows(book, "analysis_ready", Some(chapter)), of(ready));
        }
        (requests.len(), ready.len())
    };
    // Two segment requests, each complete with its grants.
    assert_eq!(check(&book), (2, 0));
    assert!(page_rows(&book, "analysis_requests", None)
        .iter()
        .all(|r| r["request"]["input_artifacts"]
            == json!([r["request"]["payload"]["chapter_slice"]])));
    for (operation, chapter) in [
        ("cast.segment", Some("c1")),
        ("cast.mentions", Some("c1")),
        ("cast.segment", Some("c2")),
        ("cast.mentions", Some("c2")),
    ] {
        run_one(&mut book, operation, chapter);
        check(&book);
    }
    // The book-wide reconcile is a row of the unfiltered page only.
    assert_eq!(check(&book), (1, 0));
    assert_eq!(
        page_rows(&book, "analysis_requests", None)[0]["chapter_id"],
        Value::Null
    );
    run_one(&mut book, "cast.reconcile", None);
    assert_eq!(check(&book), (2, 0));
    run_one(&mut book, "cast.attribute", Some("c1"));
    assert_eq!(check(&book), (1, 1));
    run_one(&mut book, "cast.attribute", Some("c2"));
    assert_eq!(check(&book), (0, 2));
}

/// An indivisible row that cannot fit the byte budget is `resource_exhausted`,
/// never cut: the book-wide reconcile of twelve chapters names twelve mention
/// sets twice (payload and grants) and exceeds the smallest budget.
#[test]
fn an_analysis_request_larger_than_the_budget_is_refused_whole() {
    let ids = (1..=12)
        .map(|i| (format!("c{i}"), format!("b{i}")))
        .collect::<Vec<_>>();
    let lists = ids.iter().map(|(_, b)| [b.as_str()]).collect::<Vec<_>>();
    let chapters = ids
        .iter()
        .zip(&lists)
        .map(|((c, _), list)| (c.as_str(), &list[..]))
        .collect::<Vec<_>>();
    let blocks = ids
        .iter()
        .map(|(_, b)| -> BlockSpec { (b.as_str(), C1, &[]) })
        .collect::<Vec<_>>();
    let mut book = Book::open(&chapters, &blocks);
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(true)}),
    );
    loop {
        let requests = book.requests();
        if requests[0]["request"]["operation_id"] == "cast.reconcile" {
            assert_eq!(requests.len(), 1);
            break;
        }
        for request in requests {
            let output = book.run_cast(&request);
            assert!(book.adopt(&request, &output).accepted);
        }
    }
    let query = |max_bytes: usize| whisperbook_conductor::authority::PageQuery {
        book_id: "book".into(),
        revision: book.revision(),
        collection: "analysis_requests".into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: None,
        max_items: 64,
        max_bytes,
    };
    let refused = book.conductor.page(query(4096)).unwrap_err();
    assert_eq!(refused.code(), "resource_exhausted");
    let page = book.conductor.page(query(131072)).unwrap();
    assert_eq!(page["items"], book.work()["analysis"]["requests"]);
    assert_eq!(page["items"][0]["chapter_id"], Value::Null);
    assert_eq!(head(&book)["counts"]["analysis_requests"], 1);
}

/// `page(work)` is `work` for a book without windows: the same rows in the
/// same order, with `required_features` for a version-2 Script, and nothing
/// while the voice language policy withholds voice work. `head` reports the
/// policy. None of this needs the book to be switched.
#[test]
fn page_work_is_work_for_a_version_2_script_and_under_a_withholding_policy() {
    for switched in [false, true] {
        let mut book = Book::open(LANGUAGE_CHAPTERS, &language_blocks());
        if switched {
            book.ok("enable_character_identity", json!({}));
        }
        let script = plan_language_script(&mut book, &["reading.block_language.v1"]);
        assert_eq!(script.schema_version, 2);
        book.accept(&script);
        let check = |book: &Book, status: &str, rows: usize| {
            let work = book.work();
            let items = work["work"].as_array().unwrap();
            assert_eq!(items.len(), rows, "{status}");
            assert_eq!(&page_rows(book, "work", None), items, "{status}");
            assert_eq!(&page_rows(book, "work", Some("c1")), items, "{status}");
            let head = head(book);
            assert_eq!(head["counts"]["work"], rows, "{status}");
            assert_eq!(head["voice_language_policy"], work["voice_language_policy"]);
            assert_eq!(head["voice_language_policy"]["status"], status);
            assert_eq!(head.get("character_identity").is_some(), switched);
            assert_eq!(head["script_mode"], "whole");
        };
        // Unverified: every voice.prepare of the version-2 Script names its feature.
        check(&book, "unverified", 4);
        assert!(page_rows(&book, "work", None)
            .iter()
            .all(|w| w["required_features"] == json!(["reading.block_language.v1"])));
        // Supported, with passages read in the book language.
        book.ok(
            "set_voice_capabilities",
            json!({"capabilities":voice_capabilities(&["en","fr"], Some(&["fr"]))}),
        );
        check(&book, "supported", 4);
        // The voice cannot speak the book language: voice work is withheld.
        book.ok(
            "set_voice_capabilities",
            json!({"capabilities":voice_capabilities(&["en"], None)}),
        );
        check(&book, "unsupported", 0);
        // The snapshot of a book that is not switched carries the policy and
        // nothing of identity.
        let snap = book.conductor.observe("book", 0).unwrap().snapshot;
        assert_eq!(snap["voice_language_policy"]["status"], "unsupported");
        assert_eq!(snap.get("character_identity").is_some(), switched);
        assert_eq!(snap.get("identity_proposals").is_some(), switched);
    }
}
