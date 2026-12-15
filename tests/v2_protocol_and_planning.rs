//! Contracts v2.0 protocol, planning, passage-splitting, pause prosody, window planning,
//! and uniform C ABI (streaming + cooperative cancellation) tests.

use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use whisperbook_conductor::{
    artifact::{ArtifactRef, Store},
    ffi::{
        wb_conductor_call_with_events, wb_conductor_describe, wb_conductor_execute,
        wb_conductor_free,
    },
    protocol,
};
use whisperbook_wire::{
    Event, ExecutionProfile, Invocation, Request, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION,
    WIRE_VERSION,
};

fn write_json(store: &Store, value: &Value) -> ArtifactRef {
    store.write_json(value).expect("write json artifact")
}

fn dummy_ref(store: &Store, schema_id: &str) -> ArtifactRef {
    write_json(
        store,
        &json!({
            "schema_id": schema_id,
            "schema_version": ARTIFACT_SCHEMA_VERSION
        }),
    )
}

fn conductor_profile() -> ExecutionProfile {
    ExecutionProfile {
        profile_id: protocol::PROFILE_ID.into(),
        adapter_id: protocol::ADAPTER_ID.into(),
        adapter_version: protocol::ADAPTER_VERSION.into(),
        model_assets: vec![],
        semantic_settings: serde_json::Map::new(),
        runtime_hints: None,
    }
}

fn make_invocation(operation_id: &str, payload: Value, grants: Vec<ArtifactRef>) -> Invocation {
    Invocation {
        execution_id: "exec-plan-1".into(),
        attempt_id: "att-1".into(),
        request: Request {
            operation_id: operation_id.into(),
            operation_version: OPERATION_VERSION,
            payload,
            input_artifacts: grants,
            required_features: vec![],
            execution_profile: conductor_profile(),
        },
        limits: None,
    }
}

fn build_rich_chapter_inputs(
    store: &Store,
) -> (
    ArtifactRef,
    ArtifactRef,
    ArtifactRef,
    ArtifactRef,
    ArtifactRef,
) {
    let b0_text = "Chapter One";
    let b1_text =
        "First opening sentence. Second sentence in same block. Third sentence stays merged.";
    let b2_text = "\"Hello,\" Alice said. \"Hi!\" Bob replied.";
    let b3_text = "Quoted verse on the wall.";
    let b4_text = "Bonjour tout le monde.";

    let raw_ref = dummy_ref(store, "whisperbook.raw_book");
    let reading_doc = json!({
        "schema_id": "whisperbook.reading_book",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "raw_book": raw_ref,
        "title": "Prosody Book",
        "language": "en",
        "chapters": [{
            "chapter_id": "ch1",
            "title": "Chapter One",
            "block_ids": ["b0", "b1", "b2", "b3", "b4"]
        }],
        "blocks": [
            {
                "block_id": "b0",
                "role": "heading",
                "text": b0_text,
                "source_ranges": [{"start": 0, "end": b0_text.len()}]
            },
            {
                "block_id": "b1",
                "role": "narration",
                "text": b1_text,
                "source_ranges": [{"start": 100, "end": 100 + b1_text.len()}]
            },
            {
                "block_id": "b2",
                "role": "dialogue",
                "text": b2_text,
                "source_ranges": [{"start": 300, "end": 300 + b2_text.len()}]
            },
            {
                "block_id": "b3",
                "role": "blockquote",
                "text": b3_text,
                "source_ranges": [{"start": 400, "end": 400 + b3_text.len()}]
            },
            {
                "block_id": "b4",
                "role": "narration",
                "text": b4_text,
                "language": "fr",
                "source_ranges": [{"start": 500, "end": 500 + b4_text.len()}]
            }
        ]
    });
    let reading_ref = write_json(store, &reading_doc);
    let slice_ref = dummy_ref(store, "whisperbook.chapter_slice");
    let cast_cands_ref = write_json(
        store,
        &json!({
            "schema_id": "whisperbook.cast_candidates",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "mention_sets": [],
            "candidates": [
                {"candidate_id": "alice", "labels": ["Alice"], "evidence": [], "gender": "female"},
                {"candidate_id": "bob", "labels": ["Bob"], "evidence": [], "gender": "male"}
            ],
            "base_cast": null,
            "storyteller_gender": "unknown"
        }),
    );
    let vl_ref = dummy_ref(store, "whisperbook.voice_library");

    let s1_end = "First opening sentence.".len();
    let s2_start = s1_end + 1;
    let s2_end = s2_start + "Second sentence in same block.".len();
    let s3_start = s2_end + 1;
    let s3_end = b1_text.len();

    let d1_end = "\"Hello,\"".len();
    let d2_start = d1_end + 1;
    let d2_end = d2_start + "Alice said.".len();
    let d3_start = d2_end + 1;
    let d3_end = d3_start + "\"Hi!\"".len();
    let d4_start = d3_end + 1;
    let d4_end = b2_text.len();

    let seg_doc = json!({
        "schema_id": "whisperbook.segmentation",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "chapter_slice": slice_ref,
        "chapter_id": "ch1",
        "spans": [
            {"span_id": "sp0", "block_id": "b0", "range": {"start": 0, "end": b0_text.len()}, "kind": "narration"},
            {"span_id": "sp1", "block_id": "b1", "range": {"start": 0, "end": s1_end}, "kind": "narration"},
            {"span_id": "sp2", "block_id": "b1", "range": {"start": s2_start, "end": s2_end}, "kind": "narration"},
            {"span_id": "sp3", "block_id": "b1", "range": {"start": s3_start, "end": s3_end}, "kind": "narration"},
            {"span_id": "sp4", "block_id": "b2", "range": {"start": 0, "end": d1_end}, "kind": "dialogue"},
            {"span_id": "sp5", "block_id": "b2", "range": {"start": d2_start, "end": d2_end}, "kind": "narration"},
            {"span_id": "sp6", "block_id": "b2", "range": {"start": d3_start, "end": d3_end}, "kind": "dialogue"},
            {"span_id": "sp7", "block_id": "b2", "range": {"start": d4_start, "end": d4_end}, "kind": "narration"},
            {"span_id": "sp8", "block_id": "b3", "range": {"start": 0, "end": b3_text.len()}, "kind": "narration"},
            {"span_id": "sp9", "block_id": "b4", "range": {"start": 0, "end": b4_text.len()}, "kind": "narration"}
        ]
    });
    let seg_ref = write_json(store, &seg_doc);

    let attr_doc = json!({
        "schema_id": "whisperbook.attribution",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "chapter_slice": slice_ref,
        "segmentation": seg_ref,
        "cast_candidates": cast_cands_ref,
        "decisions": [
            {"span_id": "sp0", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp1", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp2", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp3", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp4", "speaker_kind": "candidate", "candidate_id": "alice", "confidence": 0.95},
            {"span_id": "sp5", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp6", "speaker_kind": "candidate", "candidate_id": "bob", "confidence": 0.95},
            {"span_id": "sp7", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp8", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "sp9", "speaker_kind": "narrator", "confidence": 1.0}
        ]
    });
    let attr_ref = write_json(store, &attr_doc);

    let va_doc = json!({
        "schema_id": "whisperbook.voice_assignment",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "cast_candidates": cast_cands_ref,
        "voice_library": vl_ref,
        "narrator_voice_id": "v-narrator",
        "assignments": [
            {"speaker_kind": "candidate", "candidate_id": "alice", "voice_id": "v-alice"},
            {"speaker_kind": "candidate", "candidate_id": "bob", "voice_id": "v-bob"}
        ]
    });
    let va_ref = write_json(store, &va_doc);

    let pron_doc = json!({
        "schema_id": "whisperbook.pronunciation_intents",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "entries": [
            {"intent_id": "p1", "written": "Alice", "ipa": "ˈæl.ɪs", "language": "en", "scope": "book"}
        ]
    });
    let pron_ref = write_json(store, &pron_doc);

    (reading_ref, seg_ref, attr_ref, va_ref, pron_ref)
}

#[test]
fn describe_advertises_v2_conductor_operations() {
    let caps = protocol::describe();
    assert_eq!(caps.wire_version, WIRE_VERSION);
    assert_eq!(caps.adapter_id, "whisperbook-conductor");
    assert_eq!(caps.adapter_version, protocol::ADAPTER_VERSION);
    let ops: Vec<&str> = caps
        .operations
        .iter()
        .map(|o| o.operation_id.as_str())
        .collect();
    assert_eq!(ops, vec!["conductor.plan", "conductor.plan_window"]);
}

#[test]
fn plan_applies_prosody_pauses_block_languages_and_pronunciations() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let (reading_ref, seg_ref, attr_ref, va_ref, pron_ref) = build_rich_chapter_inputs(&store);

    let grants = vec![
        reading_ref.clone(),
        seg_ref.clone(),
        attr_ref.clone(),
        va_ref.clone(),
        pron_ref.clone(),
    ];
    let inv = make_invocation(
        "conductor.plan",
        json!({
            "reading_book": reading_ref,
            "segmentation": seg_ref,
            "attribution": attr_ref,
            "voice_assignment": va_ref,
            "pronunciations": pron_ref
        }),
        grants,
    );
    let events = protocol::execute(&store, &inv);
    let script_ref = match events.last().expect("terminal event") {
        Event::Completed { result, .. } => {
            assert_eq!(result.output_refs.len(), 1);
            result.output_refs[0].clone()
        }
        other => panic!("expected Completed, got {other:?}"),
    };
    let script = store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    assert_eq!(script["schema_id"], "whisperbook.script");
    assert_eq!(script["schema_version"], ARTIFACT_SCHEMA_VERSION);
    assert_eq!(script["pronunciations"], json!(pron_ref));

    let utts = script["utterances"].as_array().unwrap();
    assert_eq!(utts[0]["text"], "Chapter One");
    assert_eq!(utts[0]["pause_after_ms"], 850, "heading gets 850ms pause");

    let last = utts.last().unwrap();
    assert_eq!(last["language"], "fr");
    assert_eq!(
        last["pause_after_ms"], 1000,
        "chapter end gets 1000ms pause"
    );

    let bq = utts
        .iter()
        .find(|u| u["text"] == "Quoted verse on the wall.")
        .unwrap();
    assert_eq!(bq["pause_after_ms"], 800, "blockquote gets 800ms pause");

    let hello = utts.iter().find(|u| u["text"] == "\"Hello,\"").unwrap();
    assert_eq!(hello["candidate_id"], "alice");
}

#[test]
fn plan_keeps_first_spoken_utterance_unmerged_and_splits_oversized_spans() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));

    let b0 = "Fast first line. Second line follows. Third line merges with second.";
    let huge_sentence = "This is a deliberately long narrative sentence meant to exceed the four kilobyte single-utterance cap cleanly. ";
    let b1 = huge_sentence.repeat(55); // ~6050 bytes > 4096 B!
    assert!(b1.len() > 5000);
    let b2 = "\"Wait!\" \"Now!\"";

    let raw_ref = dummy_ref(&store, "whisperbook.raw_book");
    let reading_doc = json!({
        "schema_id": "whisperbook.reading_book",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "raw_book": raw_ref,
        "title": "Split Book",
        "language": "en",
        "chapters": [{
            "chapter_id": "ch1",
            "title": "One",
            "block_ids": ["b0", "b1", "b2"]
        }],
        "blocks": [
            {"block_id": "b0", "role": "narration", "text": b0, "source_ranges": [{"start": 0, "end": b0.len()}]},
            {"block_id": "b1", "role": "narration", "text": b1, "source_ranges": [{"start": 100, "end": 100 + b1.len()}]},
            {"block_id": "b2", "role": "dialogue", "text": b2, "source_ranges": [{"start": 10000, "end": 10000 + b2.len()}]}
        ]
    });
    let reading_ref = write_json(&store, &reading_doc);
    let slice_ref = dummy_ref(&store, "whisperbook.chapter_slice");
    let cast_cands_ref = write_json(
        &store,
        &json!({
            "schema_id": "whisperbook.cast_candidates",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "mention_sets": [],
            "candidates": [
                {"candidate_id": "alice", "labels": ["Alice"], "evidence": [], "gender": "female"},
                {"candidate_id": "bob", "labels": ["Bob"], "evidence": [], "gender": "male"}
            ],
            "base_cast": null,
            "storyteller_gender": "unknown"
        }),
    );
    let vl_ref = dummy_ref(&store, "whisperbook.voice_library");

    let s0_end = "Fast first line.".len();
    let s1_start = s0_end + 1;
    let s1_end = s1_start + "Second line follows.".len();
    let s2_start = s1_end + 1;

    let d0_end = "\"Wait!\"".len();
    let d1_start = d0_end + 1;

    let seg_doc = json!({
        "schema_id": "whisperbook.segmentation",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "chapter_slice": slice_ref,
        "chapter_id": "ch1",
        "spans": [
            {"span_id": "s0", "block_id": "b0", "range": {"start": 0, "end": s0_end}, "kind": "narration"},
            {"span_id": "s1", "block_id": "b0", "range": {"start": s1_start, "end": s1_end}, "kind": "narration"},
            {"span_id": "s2", "block_id": "b0", "range": {"start": s2_start, "end": b0.len()}, "kind": "narration"},
            {"span_id": "s3", "block_id": "b1", "range": {"start": 0, "end": b1.len()}, "kind": "narration"},
            {"span_id": "s4", "block_id": "b2", "range": {"start": 0, "end": d0_end}, "kind": "dialogue"},
            {"span_id": "s5", "block_id": "b2", "range": {"start": d1_start, "end": b2.len()}, "kind": "dialogue"}
        ]
    });
    let seg_ref = write_json(&store, &seg_doc);

    let attr_doc = json!({
        "schema_id": "whisperbook.attribution",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "chapter_slice": slice_ref,
        "segmentation": seg_ref,
        "cast_candidates": cast_cands_ref,
        "decisions": [
            {"span_id": "s0", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "s1", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "s2", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "s3", "speaker_kind": "narrator", "confidence": 1.0},
            {"span_id": "s4", "speaker_kind": "candidate", "candidate_id": "alice", "confidence": 0.9},
            {"span_id": "s5", "speaker_kind": "candidate", "candidate_id": "bob", "confidence": 0.9}
        ]
    });
    let attr_ref = write_json(&store, &attr_doc);

    let va_doc = json!({
        "schema_id": "whisperbook.voice_assignment",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "cast_candidates": cast_cands_ref,
        "voice_library": vl_ref,
        "narrator_voice_id": "v-n",
        "assignments": [
            {"speaker_kind": "candidate", "candidate_id": "alice", "voice_id": "v-a"},
            {"speaker_kind": "candidate", "candidate_id": "bob", "voice_id": "v-b"}
        ]
    });
    let va_ref = write_json(&store, &va_doc);

    let grants = vec![
        reading_ref.clone(),
        seg_ref.clone(),
        attr_ref.clone(),
        va_ref.clone(),
    ];
    let inv = make_invocation(
        "conductor.plan",
        json!({
            "reading_book": reading_ref,
            "segmentation": seg_ref,
            "attribution": attr_ref,
            "voice_assignment": va_ref
        }),
        grants,
    );
    let events = protocol::execute(&store, &inv);
    let script_ref = match events.last().unwrap() {
        Event::Completed { result, .. } => result.output_refs[0].clone(),
        other => panic!("expected Completed, got {other:?}"),
    };
    let script = store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    let utts = script["utterances"].as_array().unwrap();

    // 1. Utterance 0 is kept unmerged for fast TTFA!
    assert_eq!(utts[0]["text"], "Fast first line.");
    assert_eq!(utts[0]["pause_after_ms"], 250);
    // 2. Sentences 2+3 in b0 merge cleanly into utterance 1, followed by paragraph break 450ms!
    assert_eq!(
        utts[1]["text"],
        "Second line follows. Third line merges with second."
    );
    assert_eq!(utts[1]["pause_after_ms"], 450);
    // 3. Oversized 6050-byte span auto-split into >= 2 chunks, EVERY utterance <= 4096 B!
    let b1_utts: Vec<&Value> = utts.iter().filter(|u| u["block_id"] == "b1").collect();
    assert!(
        b1_utts.len() >= 2,
        "6050 B span must split into >= 2 chunks"
    );
    for u in &b1_utts {
        assert!(u["text"].as_str().unwrap().len() <= 4096);
    }
    // 4. Rapid back-and-forth dialogue turn gets 150ms pause!
    let wait_u = utts.iter().find(|u| u["text"] == "\"Wait!\"").unwrap();
    assert_eq!(wait_u["pause_after_ms"], 150);
}

#[test]
fn plan_window_emits_bounded_script_and_fragment_and_cabi_streams_and_cancels() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store");
    let store = Store::new(&store_path);
    let (reading_ref, seg_ref, attr_ref, va_ref, pron_ref) = build_rich_chapter_inputs(&store);

    let grants = vec![
        reading_ref.clone(),
        seg_ref.clone(),
        attr_ref.clone(),
        va_ref.clone(),
        pron_ref.clone(),
    ];
    let inv = make_invocation(
        "conductor.plan_window",
        json!({
            "reading_book": reading_ref,
            "segmentation": seg_ref,
            "attribution": attr_ref,
            "voice_assignment": va_ref,
            "pronunciations": pron_ref,
            "start_ordinal": 0,
            "max_utterances": 3,
            "max_script_bytes": 65536
        }),
        grants,
    );

    unsafe {
        let desc_ptr = wb_conductor_describe();
        let desc: Value = serde_json::from_str(CStr::from_ptr(desc_ptr).to_str().unwrap()).unwrap();
        wb_conductor_free(desc_ptr);
        assert_eq!(desc["wire_version"], WIRE_VERSION);
    }

    static EVENT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static CANCEL_FLAG: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn on_event(ev_json: *const c_char, _user_data: *mut c_void) {
        let s = CStr::from_ptr(ev_json).to_str().unwrap();
        let v: Value = serde_json::from_str(s).unwrap();
        assert!(v.get("sequence").is_some());
        EVENT_COUNT.fetch_add(1, Ordering::SeqCst);
    }
    unsafe extern "C" fn poll_cancel(_user_data: *mut c_void) -> bool {
        CANCEL_FLAG.load(Ordering::SeqCst)
    }

    EVENT_COUNT.store(0, Ordering::SeqCst);
    CANCEL_FLAG.store(false, Ordering::SeqCst);
    let inv_c = CString::new(serde_json::to_string(&inv).unwrap()).unwrap();
    let store_c = CString::new(store_path.to_str().unwrap()).unwrap();

    let events: Vec<Event> = unsafe {
        let ptr = wb_conductor_call_with_events(
            inv_c.as_ptr(),
            store_c.as_ptr(),
            Some(on_event),
            Some(poll_cancel),
            std::ptr::null_mut(),
        );
        let parsed = serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
        wb_conductor_free(ptr);
        parsed
    };
    assert_eq!(EVENT_COUNT.load(Ordering::SeqCst), events.len());
    let outputs = match events.last().unwrap() {
        Event::Completed { result, .. } => &result.output_refs,
        other => panic!("expected Completed, got {other:?}"),
    };
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].schema_id, "whisperbook.script");
    assert_eq!(outputs[1].schema_id, "whisperbook.script_fragment");

    let frag = store.json(&outputs[1], &[outputs[1].clone()]).unwrap();
    let win_script = store.json(&outputs[0], &[outputs[0].clone()]).unwrap();
    assert_eq!(frag["chapter_id"], "ch1");
    assert_eq!(frag["start_ordinal"], 0);
    assert_eq!(frag["end_ordinal"], 3);
    assert_eq!(win_script["utterances"].as_array().unwrap().len(), 3);

    CANCEL_FLAG.store(true, Ordering::SeqCst);
    let cancelled_events: Vec<Event> = unsafe {
        let ptr = wb_conductor_call_with_events(
            inv_c.as_ptr(),
            store_c.as_ptr(),
            None,
            Some(poll_cancel),
            std::ptr::null_mut(),
        );
        let parsed = serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
        wb_conductor_free(ptr);
        parsed
    };
    assert!(
        matches!(cancelled_events.last(), Some(Event::Cancelled { .. })),
        "expected Cancelled event, got {:?}",
        cancelled_events.last()
    );

    let sync_events: Vec<Event> = unsafe {
        let ptr = wb_conductor_execute(inv_c.as_ptr(), store_c.as_ptr());
        let parsed = serde_json::from_str(CStr::from_ptr(ptr).to_str().unwrap()).unwrap();
        wb_conductor_free(ptr);
        parsed
    };
    match sync_events.last().unwrap() {
        Event::Completed { result, .. } => assert_eq!(&result.output_refs, outputs),
        other => panic!("expected Completed, got {other:?}"),
    }
}
