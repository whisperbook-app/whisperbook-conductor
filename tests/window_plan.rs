//! Standalone leaf harness: the authority integration owns the public module registration.
pub use whisperbook_conductor::{artifact, passages, planner, Error, Result};
#[path = "../src/window_plan.rs"]
mod window_plan;
use artifact::{canonical, reference};
use serde_json::{json, Value};
use window_plan::{plan_window, PlanWindowPayload, WindowCursor, MAX_SCRIPT_BYTES};

struct Fixture {
    payload: PlanWindowPayload,
    reading: Value,
    segmentation: Value,
    attribution: Value,
    voices: Value,
}
impl Fixture {
    fn new(parts: &[&str]) -> Self {
        let text = parts.concat();
        let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,
            "language":"fr","chapters":[{"chapter_id":"chapter","block_ids":["b"]}],
            "blocks":[{"block_id":"b","text":text}]});
        let reading_ref = reference(&reading).unwrap();
        let mut offset = 0;
        let mut spans: Vec<Value> = parts.iter().enumerate().map(|(i, text)| {
            let start = offset; offset += text.len();
            json!({"span_id":format!("span-{i}"),"block_id":"b","range":{"start":start,"end":offset},"kind":if i%2==0 {"narration"} else {"dialogue"}})
        }).collect();
        spans.reverse();
        let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,
            "reading_book":reading_ref,"chapter_id":"chapter","spans":spans});
        let segmentation_ref = reference(&segmentation).unwrap();
        let cast =
            reference(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1}))
                .unwrap();
        let decisions: Vec<Value> = parts.iter().enumerate().map(|(i,_)| {
            let mut decision = json!({"span_id":format!("span-{i}"),"speaker_kind":match i%3 {0=>"narrator",1=>"candidate",_=>"unknown"}});
            if i%3 == 1 { decision["candidate_id"] = json!("alice"); }
            decision
        }).collect();
        let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,
            "reading_book":reading_ref,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
        let voices = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,
            "cast_candidates":cast,"narrator_voice_id":"narrator-global",
            "assignments":[{"speaker_kind":"candidate","candidate_id":"alice","voice_id":"alice-global"}]});
        let payload = serde_json::from_value(json!({"reading_book":reading_ref,"segmentation":segmentation_ref,
            "attribution":reference(&attribution).unwrap(),"voice_assignment":reference(&voices).unwrap(),"start_ordinal":0})).unwrap();
        Self {
            payload,
            reading,
            segmentation,
            attribution,
            voices,
        }
    }
    fn run(&self, p: &PlanWindowPayload) -> Result<window_plan::WindowOutput> {
        plan_window(
            p,
            &self.reading,
            &self.segmentation,
            &self.attribution,
            &self.voices,
        )
    }
    fn whole(&self) -> Value {
        let mut p = serde_json::to_value(&self.payload).unwrap();
        for field in [
            "start_ordinal",
            "cursor",
            "max_utterances",
            "max_script_bytes",
        ] {
            p.as_object_mut().unwrap().remove(field);
        }
        planner::plan(
            &serde_json::from_value(p).unwrap(),
            &self.reading,
            &self.segmentation,
            &self.attribution,
            &self.voices,
        )
        .unwrap()
    }
}

#[test]
fn windows_concatenate_to_unchanged_legacy_english_french_unicode_utterances() {
    for parts in [
        vec![
            "Hello. ",
            "Alice said, ",
            "‘Good day.’ ",
            "The end. ",
            "Again.",
        ],
        vec![
            "Élève. ",
            "« Bonjour 👩🏽‍🚀 ! » ",
            "Ça va ? ",
            "漢字e\u{301}. ",
            "Fin.",
        ],
    ] {
        let f = Fixture::new(&parts);
        let whole = f.whole();
        let mut p = f.payload.clone();
        p.max_utterances = 2;
        let mut concatenated = Vec::new();
        loop {
            let w = f.run(&p).unwrap();
            let script_ref = reference(&w.script).unwrap();
            let fragment = w.fragment(&script_ref);
            assert_eq!(fragment["script"], json!(script_ref));
            assert_eq!(fragment["inputs"], f.payload.inputs());
            assert_eq!(w.chapter_id, "chapter");
            assert_eq!(w.total_utterances, parts.len() as u64);
            assert!(canonical(&w.script).unwrap().len() <= p.max_script_bytes);
            for field in [
                "reading_book",
                "segmentation",
                "attribution",
                "voice_assignment",
                "chapter_id",
            ] {
                assert_eq!(w.script[field], whole[field]);
            }
            concatenated.extend(w.script["utterances"].as_array().unwrap().clone());
            if let Some(cursor) = w.next_cursor {
                assert_eq!(fragment["status"], "partial");
                assert!(w.end_ordinal > w.start_ordinal);
                p.start_ordinal = None;
                p.cursor = Some(cursor);
            } else {
                assert_eq!(fragment["status"], "final");
                assert!(fragment["next_cursor"].is_null());
                break;
            }
        }
        assert_eq!(json!(concatenated), whole["utterances"]);
    }
}

#[test]
fn first_and_tail_of_75117_span_shape_are_fixed_size_windows() {
    let parts = vec!["é"; 75_117];
    let f = Fixture::new(&parts);
    for (start, end, count) in [
        (0, 64, 64),
        (75_053, 75_117, 64),
        (75_116, 75_117, 1),
        (75_117, 75_117, 0),
    ] {
        let mut p = f.payload.clone();
        p.start_ordinal = Some(start);
        let w = f.run(&p).unwrap();
        assert_eq!(
            (w.start_ordinal, w.end_ordinal, w.total_utterances),
            (start, end, 75_117)
        );
        assert_eq!(w.script["utterances"].as_array().unwrap().len(), count);
        assert!(canonical(&w.script).unwrap().len() <= MAX_SCRIPT_BYTES);
        assert_eq!(w.next_cursor.is_none(), end == 75_117);
        if count > 0 {
            assert_eq!(w.script["utterances"][0]["range"]["start"], start * 2);
        }
    }
}

#[test]
fn canonical_utf8_byte_limit_can_cut_before_count_limit_without_skipping() {
    let f = Fixture::new(&["Élève 👩🏽‍🚀", "\\\"\n", "third"]);
    let mut one = f.payload.clone();
    one.max_utterances = 1;
    let first = f.run(&one).unwrap();
    let exact = canonical(&first.script).unwrap().len();
    let mut p = f.payload.clone();
    p.max_script_bytes = exact;
    let bounded = f.run(&p).unwrap();
    assert_eq!(bounded.script, first.script);
    assert_eq!(canonical(&bounded.script).unwrap().len(), exact);
    assert_eq!(bounded.next_cursor.as_ref().unwrap().ordinal, 1);
    p.start_ordinal = None;
    p.cursor = bounded.next_cursor;
    p.max_script_bytes = MAX_SCRIPT_BYTES;
    let remaining = f.run(&p).unwrap();
    assert_eq!(remaining.start_ordinal, 1);
    assert_eq!(remaining.script["utterances"][0]["text"], "\\\"\n");
}

#[test]
fn cursor_binds_every_full_semantic_input_ref_and_excludes_limits() {
    let f = Fixture::new(&["first", "second", "third"]);
    let mut p = f.payload.clone();
    p.max_utterances = 1;
    let cursor = f.run(&p).unwrap().next_cursor.unwrap();
    p.start_ordinal = None;
    p.cursor = Some(cursor);
    for field in [
        "reading_book",
        "segmentation",
        "attribution",
        "voice_assignment",
    ] {
        let mut altered = serde_json::to_value(&p).unwrap();
        altered[field]["byte_length"] = json!(altered[field]["byte_length"].as_u64().unwrap() + 1);
        assert_eq!(
            f.run(&serde_json::from_value(altered).unwrap())
                .unwrap_err()
                .code(),
            "stale_window"
        );
    }
    p.max_utterances = 2;
    p.max_script_bytes = MAX_SCRIPT_BYTES - 1;
    let w = f.run(&p).unwrap();
    assert_eq!(w.start_ordinal, 1);
    assert_eq!(w.end_ordinal, 3);
}

#[test]
fn empty_tail_bounds_and_invalid_cursor_have_explicit_results() {
    let f = Fixture::new(&[]);
    let empty = f.run(&f.payload).unwrap();
    assert_eq!(
        (
            empty.start_ordinal,
            empty.end_ordinal,
            empty.total_utterances
        ),
        (0, 0, 0)
    );
    assert!(empty.next_cursor.is_none());
    assert_eq!(empty.script["utterances"], json!([]));
    let mut p = f.payload.clone();
    p.start_ordinal = Some(1);
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_cursor");
    p.start_ordinal = None;
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_cursor");
    p.cursor = Some(WindowCursor {
        plan_key: "bogus".into(),
        ordinal: 0,
    });
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_cursor");
    p.cursor = None;
    p.start_ordinal = Some(0);
    p.max_utterances = 65;
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_window");
    p.max_utterances = 64;
    p.max_script_bytes = MAX_SCRIPT_BYTES + 1;
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_window");
}

#[test]
fn oversized_next_utterance_and_envelope_fail_without_empty_partial_progress() {
    let giant = "é".repeat(MAX_SCRIPT_BYTES);
    let f = Fixture::new(&[&giant]);
    assert_eq!(f.run(&f.payload).unwrap_err().code(), "resource_exhausted");
    let mut p = f.payload.clone();
    p.max_script_bytes = 1;
    assert_eq!(f.run(&p).unwrap_err().code(), "resource_exhausted");
    let f = Fixture::new(&["small", &giant]);
    let first = f.run(&f.payload).unwrap();
    assert_eq!(first.end_ordinal, 1);
    let mut p = f.payload.clone();
    p.start_ordinal = None;
    p.cursor = first.next_cursor;
    assert_eq!(f.run(&p).unwrap_err().code(), "resource_exhausted");
}

#[test]
fn validates_unselected_spans_instead_of_hiding_invalid_tail() {
    let mut f = Fixture::new(&["first", "second"]);
    f.attribution["decisions"].as_array_mut().unwrap().pop();
    let mut p = f.payload.clone();
    p.max_utterances = 1;
    assert_eq!(f.run(&p).unwrap_err().code(), "incomplete_attribution");
    let mut f = Fixture::new(&["é", "next"]);
    f.segmentation["spans"][0]["range"]["start"] = json!(1);
    assert_eq!(f.run(&f.payload).unwrap_err().code(), "invalid_range");
}

#[test]
fn selector_forms_reject_explicit_null_and_mutually_present_controls() {
    let f = Fixture::new(&["text"]);
    for field in ["start_ordinal", "cursor"] {
        let mut value = serde_json::to_value(&f.payload).unwrap();
        value[field] = Value::Null;
        assert!(serde_json::from_value::<PlanWindowPayload>(value).is_err());
    }
    let mut p = f.payload.clone();
    p.cursor = Some(WindowCursor {
        plan_key: p.plan_key().unwrap(),
        ordinal: 0,
    });
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_cursor");
}

#[test]
fn chapter_block_order_precedes_input_span_order_and_preserves_global_voice_refs() {
    let mut f = Fixture::new(&["A", "B"]);
    f.reading["chapters"][0]["block_ids"] = json!(["second", "first"]);
    f.reading["blocks"] = json!([
        {"block_id":"first","text":"A"},
        {"block_id":"second","text":"B"}
    ]);
    f.payload.reading_book = reference(&f.reading).unwrap();
    f.segmentation["reading_book"] = json!(f.payload.reading_book);
    f.segmentation["spans"] = json!([
        {"span_id":"span-0","block_id":"first","range":{"start":0,"end":1},"kind":"narration"},
        {"span_id":"span-1","block_id":"second","range":{"start":0,"end":1},"kind":"dialogue"}
    ]);
    f.payload.segmentation = reference(&f.segmentation).unwrap();
    f.attribution["reading_book"] = json!(f.payload.reading_book);
    f.attribution["segmentation"] = json!(f.payload.segmentation);
    f.payload.attribution = reference(&f.attribution).unwrap();
    let whole = f.whole();
    let mut p = f.payload.clone();
    p.max_utterances = 1;
    let first = f.run(&p).unwrap();
    assert_eq!(first.script["utterances"][0], whole["utterances"][0]);
    assert_eq!(first.script["utterances"][0]["text"], "B");
    assert_eq!(first.script["utterances"][0]["voice_id"], "alice-global");
    p.start_ordinal = None;
    p.cursor = first.next_cursor;
    let last = f.run(&p).unwrap();
    assert_eq!(last.script["utterances"][0], whole["utterances"][1]);
    assert_eq!(last.script["utterances"][0]["text"], "A");
    assert_eq!(
        last.script["voice_assignment"],
        first.script["voice_assignment"]
    );
}

/// A language-tagged reading with slice-bound analysis: several blocks, tags
/// on a block and inside blocks, multibyte text, spans in reverse order.
fn language_fixture() -> Fixture {
    use whisperbook_conductor::analysis::chapter_slice;
    let blocks = json!([
        {"block_id":"a","text":"Élise lut : « Dear Élise, come home. » Puis : « Bis bald ! » Fin.",
            "language_ranges":[{"range":{"start":16,"end":38},"language":"en"},{"range":{"start":54,"end":64},"language":"de"}]},
        {"block_id":"b","text":"Yours, Tom 😀.","language":"en"},
        {"block_id":"c","text":"Elle replia la page. The end.",
            "language_ranges":[{"range":{"start":21,"end":29},"language":"en"}]}
    ]);
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":2,
        "language":"fr","chapters":[{"chapter_id":"chapter","title":"Lettre","block_ids":["a","b","c"]}],
        "blocks":blocks});
    let slice = reference(&chapter_slice(&reading, "chapter").unwrap()).unwrap();
    // One span over all of block a (five language runs), block b whole, and
    // block c cut inside its French run, away from the language boundary.
    let length = |id: &str| {
        reading["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["block_id"] == id)
            .unwrap()["text"]
            .as_str()
            .unwrap()
            .len()
    };
    let spans = json!([
        {"span_id":"c-1","block_id":"c","range":{"start":5,"end":length("c")},"kind":"narration"},
        {"span_id":"c-0","block_id":"c","range":{"start":0,"end":5},"kind":"narration"},
        {"span_id":"b-0","block_id":"b","range":{"start":0,"end":length("b")},"kind":"dialogue"},
        {"span_id":"a-0","block_id":"a","range":{"start":0,"end":length("a")},"kind":"dialogue"}
    ]);
    let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":2,
        "chapter_slice":slice,"chapter_id":"chapter","spans":spans});
    let cast =
        reference(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1})).unwrap();
    let decisions = json!([
        {"span_id":"a-0","speaker_kind":"candidate","candidate_id":"alice"},
        {"span_id":"b-0","speaker_kind":"unknown"},
        {"span_id":"c-0","speaker_kind":"narrator"},
        {"span_id":"c-1","speaker_kind":"narrator"}
    ]);
    let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":2,
        "chapter_slice":slice,"segmentation":reference(&segmentation).unwrap(),
        "cast_candidates":cast,"decisions":decisions});
    let voices = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,
        "cast_candidates":cast,"narrator_voice_id":"narrator-global",
        "assignments":[{"speaker_kind":"candidate","candidate_id":"alice","voice_id":"alice-global"}]});
    let payload = serde_json::from_value(json!({"reading_book":reference(&reading).unwrap(),
        "segmentation":reference(&segmentation).unwrap(),"attribution":reference(&attribution).unwrap(),
        "voice_assignment":reference(&voices).unwrap(),"start_ordinal":0}))
    .unwrap();
    Fixture {
        payload,
        reading,
        segmentation,
        attribution,
        voices,
    }
}
impl Fixture {
    /// conductor.plan over the same inputs under both input features.
    fn whole_version_2(&self) -> Value {
        let mut p = serde_json::to_value(&self.payload).unwrap();
        for field in [
            "start_ordinal",
            "cursor",
            "max_utterances",
            "max_script_bytes",
        ] {
            p.as_object_mut().unwrap().remove(field);
        }
        planner::plan_with(
            &serde_json::from_value(p).unwrap(),
            &self.reading,
            &self.segmentation,
            &self.attribution,
            &self.voices,
            planner::PlanFeatures {
                chapter_slice: true,
                block_language: true,
                passages: false,
            },
        )
        .unwrap()
    }
}

#[test]
fn version_2_windows_of_every_size_and_byte_limit_join_to_the_conductor_plan_sequence() {
    let f = language_fixture();
    let whole = f.whole_version_2();
    assert_eq!(whole["schema_version"], 2);
    let rows = whole["utterances"].as_array().unwrap();
    // Block a splits into five parts, block c's second span into two.
    assert_eq!(rows.len(), 5 + 1 + 1 + 2);
    assert_eq!(
        rows.iter()
            .map(|row| (
                row["language"].as_str().unwrap(),
                row["pause_after_ms"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        [
            ("fr", 0),
            ("en", 0),
            ("fr", 0),
            ("de", 0),
            ("fr", 250),
            ("en", 250),
            ("fr", 250),
            ("fr", 0),
            ("en", 250)
        ]
    );
    let single = (0..rows.len())
        .map(|start| {
            let mut p = f.payload.clone();
            p.start_ordinal = Some(start as u64);
            p.max_utterances = 1;
            canonical(&f.run(&p).unwrap().script).unwrap().len()
        })
        .collect::<Vec<_>>();
    let largest = *single.iter().max().unwrap();
    for (count, bytes) in [
        (1, MAX_SCRIPT_BYTES),
        (2, MAX_SCRIPT_BYTES),
        (4, MAX_SCRIPT_BYTES),
        (64, MAX_SCRIPT_BYTES),
        (64, largest),
        (64, largest + 150),
    ] {
        let mut p = f.payload.clone();
        p.max_utterances = count;
        p.max_script_bytes = bytes;
        let mut joined = vec![];
        loop {
            let w = f.run(&p).unwrap();
            assert_eq!(w.script["schema_version"], 2);
            assert_eq!(w.total_utterances, rows.len() as u64);
            assert!(canonical(&w.script).unwrap().len() <= bytes);
            let script_ref = reference(&w.script).unwrap();
            let fragment = w.fragment(&script_ref);
            assert_eq!(fragment["schema_version"], 2);
            assert_eq!(fragment["script"]["schema_version"], 2);
            assert_eq!(fragment["plan_key"], f.payload.plan_key().unwrap());
            for field in [
                "reading_book",
                "segmentation",
                "attribution",
                "voice_assignment",
                "chapter_id",
            ] {
                assert_eq!(w.script[field], whole[field]);
            }
            joined.extend(w.script["utterances"].as_array().unwrap().clone());
            match w.next_cursor {
                Some(cursor) => {
                    p.start_ordinal = None;
                    p.cursor = Some(cursor);
                }
                None => break,
            }
        }
        assert_eq!(&joined, rows, "{count} utterances, {bytes} bytes");
    }
    // A limit one byte short of a part inside the split is not met by
    // splitting that part further or skipping it.
    let mut p = f.payload.clone();
    p.start_ordinal = Some(1);
    p.max_script_bytes = single[1] - 1;
    assert_eq!(f.run(&p).unwrap_err().code(), "resource_exhausted");
}

#[test]
fn version_2_inputs_are_bound_by_their_references_and_recomputed_slice() {
    let f = language_fixture();
    // A slice that is not the projection of this reading's chapter.
    let mut other = f.reading.clone();
    other["chapters"][0]["title"] = json!("Autre");
    let mut p = f.payload.clone();
    p.reading_book = reference(&other).unwrap();
    assert_eq!(
        plan_window(&p, &other, &f.segmentation, &f.attribution, &f.voices)
            .unwrap_err()
            .code(),
        "dependency_mismatch"
    );
    // A version-2 analysis that also names a reading_book is not one.
    let mut both = f.segmentation.clone();
    both["reading_book"] = json!(f.payload.reading_book);
    let mut p = f.payload.clone();
    p.segmentation = reference(&both).unwrap();
    let mut attribution = f.attribution.clone();
    attribution["segmentation"] = json!(p.segmentation);
    p.attribution = reference(&attribution).unwrap();
    assert_eq!(
        plan_window(&p, &f.reading, &both, &attribution, &f.voices)
            .unwrap_err()
            .code(),
        "dependency_mismatch"
    );
    // The document has the version its reference names.
    let mut p = f.payload.clone();
    p.reading_book.schema_version = 1;
    assert_eq!(f.run(&p).unwrap_err().code(), "invalid_artifact");
    // A version-1 reading with the same slice-bound analysis: a Script and a
    // manifest of version 1, one row per span, no language.
    let mut reading = f.reading.clone();
    reading["schema_version"] = json!(1);
    for block in reading["blocks"].as_array_mut().unwrap() {
        let block = block.as_object_mut().unwrap();
        block.remove("language");
        block.remove("language_ranges");
    }
    let slice =
        reference(&whisperbook_conductor::analysis::chapter_slice(&reading, "chapter").unwrap())
            .unwrap();
    let mut segmentation = f.segmentation.clone();
    segmentation["chapter_slice"] = json!(slice);
    let mut attribution = f.attribution.clone();
    attribution["chapter_slice"] = json!(slice);
    attribution["segmentation"] = json!(reference(&segmentation).unwrap());
    let mut p = f.payload.clone();
    p.reading_book = reference(&reading).unwrap();
    p.segmentation = reference(&segmentation).unwrap();
    p.attribution = reference(&attribution).unwrap();
    let w = plan_window(&p, &reading, &segmentation, &attribution, &f.voices).unwrap();
    assert_eq!(w.script["schema_version"], 1);
    assert_eq!(
        w.fragment(&reference(&w.script).unwrap())["schema_version"],
        1
    );
    let rows = w.script["utterances"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows
        .iter()
        .all(|row| row.get("language").is_none() && row["pause_after_ms"] == 250));
    let mut whole_payload = serde_json::to_value(&p).unwrap();
    whole_payload
        .as_object_mut()
        .unwrap()
        .remove("start_ordinal");
    whole_payload
        .as_object_mut()
        .unwrap()
        .remove("max_utterances");
    whole_payload
        .as_object_mut()
        .unwrap()
        .remove("max_script_bytes");
    let whole = planner::plan_with(
        &serde_json::from_value(whole_payload).unwrap(),
        &reading,
        &segmentation,
        &attribution,
        &f.voices,
        planner::PlanFeatures {
            chapter_slice: true,
            block_language: false,
            passages: false,
        },
    )
    .unwrap();
    assert_eq!(w.script, whole);
}
