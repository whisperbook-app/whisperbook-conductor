//! Unified Contracts v2.0 Book Authority integration tests:
//! - Unified script windows + anchored character identity (zero mutual exclusion!)
//! - Chapter-slice Cast analysis preserving `style_ranges`
//! - Single-trip `voice.render` composite work planning with Opus + `inline_timing`
//! - Bit-for-bit `synthesis_key` parity with `whisperbook_wire::synthesis_key`
//! - Supertonic (`supertonic3*`) retry seed derivation
//! - Bookmarks (`add_bookmark`/`remove_bookmark`), `set_playback_speed`, `set_pronunciations`,
//!   `evict_heard_audio`
//! - Hot-path `record_playback` (O(1) table writes, ZERO `books.state_json` rewrite,
//!   ZERO structural revision bump / ZERO conflict with concurrent structural workers!)

use rusqlite::Connection;
use serde_json::{json, Map, Value};
use whisperbook_conductor::{
    artifact::{ArtifactRef, Store},
    protocol, BookCommand, Conductor,
};
use whisperbook_wire::{
    Event, ExecutionProfile, Invocation, Request, SynthesisContext, SynthesisIdentity,
    SynthesisVoiceBinding, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION, WIRE_VERSION,
};

fn cmd(id: &str, book_id: &str, rev: u64, ty: &str, payload: Value) -> BookCommand {
    BookCommand {
        command_id: id.into(),
        book_id: book_id.into(),
        expected_revision: rev,
        command_type: ty.into(),
        payload,
    }
}

fn ok_cmd(
    auth: &mut Conductor,
    id: &str,
    book_id: &str,
    rev: u64,
    ty: &str,
    payload: Value,
) -> u64 {
    let r = auth.command(cmd(id, book_id, rev, ty, payload)).unwrap();
    assert!(r.accepted, "command {id} ({ty}) rejected: {:?}", r.error);
    r.revision
}

fn write_artifact(store: &Store, value: &Value) -> ArtifactRef {
    store.write_json(value).unwrap()
}

fn write_bytes(store: &Store, schema_id: &str, media_type: &str, bytes: &[u8]) -> ArtifactRef {
    let r = ArtifactRef {
        schema_id: schema_id.into(),
        schema_version: ARTIFACT_SCHEMA_VERSION,
        sha256: whisperbook_wire::sha256_hex(bytes),
        media_type: media_type.into(),
        byte_length: bytes.len() as u64,
    };
    store.write(&r, bytes).unwrap();
    r
}

/// Minimal structurally valid Ogg/Opus byte stream (`OggS` + `OpusHead` + `OpusTags`).
fn sample_ogg_opus_bytes() -> Vec<u8> {
    let mut page1 = Vec::new();
    page1.extend_from_slice(b"OggS");
    page1.push(0);
    page1.push(0x02);
    page1.extend_from_slice(&0u64.to_le_bytes());
    page1.extend_from_slice(&1u32.to_le_bytes());
    page1.extend_from_slice(&0u32.to_le_bytes());
    page1.extend_from_slice(&0u32.to_le_bytes());
    page1.push(1);
    page1.push(19);
    page1.extend_from_slice(b"OpusHead");
    page1.push(1);
    page1.push(1);
    page1.extend_from_slice(&312u16.to_le_bytes());
    page1.extend_from_slice(&24000u32.to_le_bytes());
    page1.extend_from_slice(&0i16.to_le_bytes());
    page1.push(0);

    let tags = b"OpusTags\x04\x00\x00\x00test\x00\x00\x00\x00";
    page1.extend_from_slice(b"OggS");
    page1.push(0);
    page1.push(0x00);
    page1.extend_from_slice(&0u64.to_le_bytes());
    page1.extend_from_slice(&1u32.to_le_bytes());
    page1.extend_from_slice(&1u32.to_le_bytes());
    page1.extend_from_slice(&0u32.to_le_bytes());
    page1.push(1);
    page1.push(tags.len() as u8);
    page1.extend_from_slice(tags);

    // Page 3: Opus audio frame (EOS)
    let audio_pkt = [0xFCu8, 0xFF, 0xFE, 0x00];
    page1.extend_from_slice(b"OggS");
    page1.push(0);
    page1.push(0x04); // EOS
    page1.extend_from_slice(&48312u64.to_le_bytes());
    page1.extend_from_slice(&1u32.to_le_bytes());
    page1.extend_from_slice(&2u32.to_le_bytes());
    page1.extend_from_slice(&0u32.to_le_bytes());
    page1.push(1);
    page1.push(audio_pkt.len() as u8);
    page1.extend_from_slice(&audio_pkt);
    page1
}

fn sample_voice_capabilities(engine_name: &str) -> Value {
    let profile = json!({
        "profile_id": "voice-default",
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {
            "engine": engine_name,
            "encoding": "opus"
        },
        "languages": ["en", "fr"],
        "features": ["voice.render", "voice.inline_timing", "audio.opus"]
    });
    let sv = |id: &str| json!({"schema_id": format!("whisperbook.{id}"), "versions": [2]});
    json!({
        "wire_version": WIRE_VERSION,
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "transport": "in_process",
        "diagnostic": false,
        "operations": [
            {
                "operation_id": "voice.render",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("script"), sv("pronunciation_intents")],
                "output_schema_versions": [sv("render_request"), sv("realized_text_map"), sv("take"), sv("audio_bytes")],
                "features": ["voice.render", "voice.inline_timing", "audio.opus"],
                "languages": ["en", "fr"],
                "media_types": ["application/json", "audio/ogg"],
                "profiles": [profile]
            },
            {
                "operation_id": "voice.prepare",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("script")],
                "output_schema_versions": [sv("render_request"), sv("realized_text_map")],
                "features": [],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            },
            {
                "operation_id": "voice.synthesize",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("render_request")],
                "output_schema_versions": [sv("take"), sv("audio_bytes")],
                "features": ["audio.opus"],
                "languages": ["en", "fr"],
                "media_types": ["application/json", "audio/ogg"],
                "profiles": [profile]
            },
            {
                "operation_id": "voice.timing",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("realized_text_map"), sv("take"), sv("audio_bytes")],
                "output_schema_versions": [sv("timing")],
                "features": [],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            }
        ]
    })
}

fn sample_cast_capabilities() -> Value {
    let profile = json!({
        "profile_id": "cast-default",
        "adapter_id": "whisperbook-cast",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"mode": "rules"},
        "languages": ["en", "fr"],
        "features": ["cast.chapter_slice"]
    });
    let sv = |id: &str| json!({"schema_id": format!("whisperbook.{id}"), "versions": [2]});
    json!({
        "wire_version": WIRE_VERSION,
        "adapter_id": "whisperbook-cast",
        "adapter_version": "2.0.0",
        "transport": "in_process",
        "diagnostic": false,
        "operations": [
            {
                "operation_id": "cast.segment",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("chapter_slice")],
                "output_schema_versions": [sv("segmentation")],
                "features": ["cast.chapter_slice"],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            },
            {
                "operation_id": "cast.mentions",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("chapter_slice"), sv("segmentation")],
                "output_schema_versions": [sv("mentions")],
                "features": ["cast.chapter_slice"],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            },
            {
                "operation_id": "cast.reconcile",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("chapter_slice"), sv("mentions")],
                "output_schema_versions": [sv("cast_candidates")],
                "features": ["cast.chapter_slice"],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            },
            {
                "operation_id": "cast.attribute",
                "operation_versions": [OPERATION_VERSION],
                "input_schema_versions": [sv("chapter_slice"), sv("segmentation"), sv("cast_candidates")],
                "output_schema_versions": [sv("attribution")],
                "features": ["cast.chapter_slice"],
                "languages": ["en", "fr"],
                "media_types": ["application/json"],
                "profiles": [profile]
            }
        ]
    })
}

#[test]
fn unified_v2_book_lifecycle_windows_identity_opus_render_and_hot_playback() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("conductor.db");
    let store = Store::new(dir.path().join("store"));
    let mut auth = Conductor::open_with_store(&db_path, store.clone()).unwrap();

    // 1. Source snapshot + open_book (anchored character identity built-in!).
    let b0_text = "Alice whispered softly. \"Wait for me,\" she called.";
    let source_bytes_ref = write_bytes(
        &store,
        "whisperbook.source_bytes",
        "text/plain",
        b0_text.as_bytes(),
    );
    let snap_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.source_snapshot",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "media_type": "text/plain",
            "source_name": "story.txt",
            "language": "en",
            "content": source_bytes_ref
        }),
    );
    let voice_profile = json!({
        "profile_id": "voice-default",
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"engine": "supertonic3", "encoding": "opus"}
    });
    let mut rev = ok_cmd(
        &mut auth,
        "c1",
        "book-1",
        0,
        "open_book",
        json!({
            "source_snapshot": snap_ref,
            "profile": voice_profile,
            "input_artifacts": [snap_ref, source_bytes_ref]
        }),
    );

    // 2. Accept reading_book v2 WITH style_ranges!
    let raw_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.raw_book",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "source_snapshot": snap_ref,
            "source_text": source_bytes_ref,
            "title": "Story",
            "language": "en",
            "chapters": [],
            "blocks": [{
                "block_id": "rb0",
                "text": b0_text,
                "source_range": {"start": 0, "end": b0_text.len()}
            }]
        }),
    );
    let reading_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.reading_book",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "raw_book": raw_ref,
            "title": "Story",
            "language": "en",
            "source_map": [{
                "raw_block_id": "rb0",
                "raw_range": {"start": 0, "end": b0_text.len()},
                "block_id": "b0",
                "reading_range": {"start": 0, "end": b0_text.len()}
            }],
            "chapters": [{
                "chapter_id": "ch1",
                "title": "Chapter 1",
                "block_ids": ["b0"]
            }],
            "blocks": [{
                "block_id": "b0",
                "role": "narration",
                "text": b0_text,
                "style_ranges": [{"range": {"start": 0, "end": 5}, "style": "italic"}],
                "source_ranges": [{"start": 0, "end": b0_text.len()}]
            }]
        }),
    );
    rev = ok_cmd(
        &mut auth,
        "c2",
        "book-1",
        rev,
        "accept_artifacts",
        json!({"artifacts": [reading_ref], "input_artifacts": [reading_ref, raw_ref, snap_ref, source_bytes_ref]}),
    );

    // 3. Configure voice capabilities (with voice.render!) & cast processor.
    rev = ok_cmd(
        &mut auth,
        "c3",
        "book-1",
        rev,
        "set_voice_capabilities",
        json!({"capabilities": sample_voice_capabilities("supertonic3")}),
    );

    let cast_caps = sample_cast_capabilities();
    let cast_profile = json!({
        "profile_id": "cast-default",
        "adapter_id": "whisperbook-cast",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"mode": "rules"}
    });
    rev = ok_cmd(
        &mut auth,
        "c4",
        "book-1",
        rev,
        "set_cast_processor",
        json!({"profile": cast_profile, "capabilities": cast_caps}),
    );

    // Verify work().analysis.requests emits cast.segment on whisperbook.chapter_slice v2 preserving style_ranges!
    let work = auth.work("book-1").unwrap();
    let seg_req = work["analysis"]["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["request"]["operation_id"] == "cast.segment")
        .expect("cast.segment analysis request");
    let slice_ref: ArtifactRef =
        serde_json::from_value(seg_req["request"]["payload"]["chapter_slice"].clone()).unwrap();
    let slice_doc = store
        .json(&slice_ref, std::slice::from_ref(&slice_ref))
        .unwrap();
    assert_eq!(slice_doc["schema_id"], "whisperbook.chapter_slice");
    assert_eq!(slice_doc["blocks"][0]["style_ranges"][0]["style"], "italic");

    // 4. Produce a v2 script_fragment via conductor.plan_window AND adopt it TOGETHER with
    //    anchored character identity (proving zero mutual exclusion!).
    let s0_end = "Alice whispered softly.".len();
    let s1_start = s0_end + 1;
    let s1_end = s1_start + "\"Wait for me,\"".len();
    let s2_start = s1_end + 1;
    let seg_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.segmentation",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "chapter_slice": slice_ref,
            "chapter_id": "ch1",
            "spans": [
                {"span_id": "s0", "block_id": "b0", "range": {"start": 0, "end": s0_end}, "kind": "narration"},
                {"span_id": "s1", "block_id": "b0", "range": {"start": s1_start, "end": s1_end}, "kind": "dialogue"},
                {"span_id": "s2", "block_id": "b0", "range": {"start": s2_start, "end": b0_text.len()}, "kind": "narration"}
            ]
        }),
    );
    let mentions_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.mentions",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "chapter_slice": slice_ref,
            "segmentation": seg_ref,
            "chapter_id": "ch1",
            "mentions": [{
                "mention_id": "m-alice",
                "block_id": "b0",
                "range": {"start": 0, "end": 5},
                "text": "Alice",
                "kind": "name"
            }]
        }),
    );
    let proposal_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.cast_candidates",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "mention_sets": [mentions_ref],
            "candidates": [{
                "candidate_id": "cand-alice",
                "labels": ["Alice"],
                "gender": "female",
                "evidence": [{
                    "mentions": mentions_ref,
                    "mention_id": "m-alice"
                }]
            }],
            "base_cast": null,
            "storyteller_gender": "unknown"
        }),
    );
    let attr_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.attribution",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "chapter_slice": slice_ref,
            "segmentation": seg_ref,
            "cast_candidates": proposal_ref,
            "decisions": [
                {"span_id": "s0", "speaker_kind": "narrator", "confidence": 1.0},
                {"span_id": "s1", "speaker_kind": "candidate", "candidate_id": "cand-alice", "confidence": 0.96},
                {"span_id": "s2", "speaker_kind": "narrator", "confidence": 1.0}
            ]
        }),
    );

    // Accept cast proposal artifact first, then accept_cast (anchored character identity!)
    rev = ok_cmd(
        &mut auth,
        "c4b",
        "book-1",
        rev,
        "accept_artifacts",
        json!({
            "artifacts": [proposal_ref],
            "input_artifacts": [proposal_ref, mentions_ref, seg_ref, slice_ref]
        }),
    );
    rev = ok_cmd(
        &mut auth,
        "c5",
        "book-1",
        rev,
        "accept_cast",
        json!({
            "proposal": proposal_ref,
            "base_revision": rev,
            "characters": [{
                "candidate_id": "cand-alice",
                "logical_character_id": "char-alice",
                "aliases": ["Alice"]
            }]
        }),
    );

    // Assign voices for narrator and char-alice.
    rev = ok_cmd(
        &mut auth,
        "c6",
        "book-1",
        rev,
        "set_voice",
        json!({"logical_character_id": "narrator", "voice_id": "v-narrator"}),
    );
    rev = ok_cmd(
        &mut auth,
        "c7",
        "book-1",
        rev,
        "set_voice",
        json!({"logical_character_id": "char-alice", "voice_id": "v-alice"}),
    );

    // Set pronunciations, playback speed, and a bookmark!
    let pron_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.pronunciation_intents",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "entries": [{"intent_id": "p1", "written": "Alice", "ipa": "ˈæl.ɪs", "language": "en", "scope": "book"}]
        }),
    );
    rev = ok_cmd(
        &mut auth,
        "c8",
        "book-1",
        rev,
        "set_pronunciations",
        json!({"pronunciations": pron_ref}),
    );
    rev = ok_cmd(
        &mut auth,
        "c9",
        "book-1",
        rev,
        "set_playback_speed",
        json!({"playback_speed": 1.25}),
    );
    rev = ok_cmd(
        &mut auth,
        "c10",
        "book-1",
        rev,
        "add_bookmark",
        json!({
            "bookmark": {
                "bookmark_id": "bm-1",
                "anchor": {
                    "source_snapshot": snap_ref,
                    "range": {"start": 0, "end": 5},
                    "quote": "Alice",
                    "prefix": "",
                    "suffix": " whispered"
                },
                "note": "Opening whisper",
                "created_at": "2026-12-04T19:00:00Z"
            }
        }),
    );

    // Run conductor.plan_window using the accepted cast_snapshot!
    let obs = auth.observe("book-1", 0).unwrap();
    let cast_ref: ArtifactRef =
        serde_json::from_value(obs.snapshot["cast_snapshot_ref"].clone()).unwrap();
    let vl_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.voice_library",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "voices": [
                {
                    "voice_id": "v-narrator",
                    "engine_id": "supertonic3",
                    "preset_id": "v-narrator",
                    "language": "en",
                    "license": "MIT",
                    "model_assets": [],
                    "gender": "unknown"
                },
                {
                    "voice_id": "v-alice",
                    "engine_id": "supertonic3",
                    "preset_id": "v-alice",
                    "language": "en",
                    "license": "MIT",
                    "model_assets": [],
                    "gender": "female"
                }
            ]
        }),
    );
    let va_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.voice_assignment",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "cast_candidates": proposal_ref,
            "voice_library": vl_ref,
            "narrator_voice_id": "v-narrator",
            "assignments": [
                {"speaker_kind": "candidate", "candidate_id": "cand-alice", "voice_id": "v-alice"}
            ]
        }),
    );
    let plan_inv = Invocation {
        execution_id: "exec-win".into(),
        attempt_id: "att-1".into(),
        request: Request {
            operation_id: "conductor.plan_window".into(),
            operation_version: OPERATION_VERSION,
            payload: json!({
                "reading_book": reading_ref,
                "segmentation": seg_ref,
                "attribution": attr_ref,
                "voice_assignment": va_ref,
                "accepted_cast": cast_ref,
                "pronunciations": pron_ref,
                "start_ordinal": 0,
                "max_utterances": 16,
                "max_script_bytes": 65536
            }),
            input_artifacts: vec![
                reading_ref.clone(),
                seg_ref.clone(),
                attr_ref.clone(),
                va_ref.clone(),
                cast_ref.clone(),
                pron_ref.clone(),
            ],
            required_features: vec![],
            execution_profile: ExecutionProfile {
                profile_id: protocol::PROFILE_ID.into(),
                adapter_id: protocol::ADAPTER_ID.into(),
                adapter_version: protocol::ADAPTER_VERSION.into(),
                model_assets: vec![],
                semantic_settings: Map::new(),
                runtime_hints: None,
            },
        },
        limits: None,
    };
    let plan_events = protocol::execute(&store, &plan_inv);
    let (script_ref, frag_ref) = match plan_events.last().unwrap() {
        Event::Completed { result, .. } => {
            (result.output_refs[0].clone(), result.output_refs[1].clone())
        }
        other => panic!("plan_window failed: {other:?}"),
    };

    // Adopt the script fragment into our book WITH active anchored character identity!
    rev = ok_cmd(
        &mut auth,
        "c11",
        "book-1",
        rev,
        "adopt_script_fragment",
        json!({
            "fragment": frag_ref,
            "input_artifacts": [frag_ref, script_ref, reading_ref, raw_ref, snap_ref, source_bytes_ref, seg_ref, slice_ref, mentions_ref, attr_ref, proposal_ref, va_ref, vl_ref, cast_ref, pron_ref]
        }),
    );

    // 5. Verify work().work emits SINGLE-TRIP `voice.render` (not prepare+synthesize+timing!)
    //    AND verify synthesis_key parity with `whisperbook_wire::synthesis_key`!
    let work = auth.work("book-1").unwrap();
    let render_job = work["work"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["operation_id"] == "voice.render")
        .expect("expected single-trip voice.render work item");
    let utt0_id = render_job["logical_utterance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let script_utt0_id = render_job["script_utterance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wanted_key = render_job["wanted_key"].as_str().unwrap().to_owned();
    assert_eq!(wanted_key.len(), 64);

    let script_doc = store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    let utt0 = script_doc["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["utterance_id"] == script_utt0_id)
        .unwrap();
    let synth_identity = SynthesisIdentity {
        operation_id: "voice.synthesize".into(),
        operation_version: OPERATION_VERSION,
        engine_text: utt0["text"].as_str().unwrap().to_owned(),
        language: utt0["language"].as_str().unwrap().to_owned(),
        voice_binding: SynthesisVoiceBinding {
            engine_id: "supertonic3".into(),
            preset_id: "v-narrator".into(),
            model_assets: vec![],
        },
        execution_profile: serde_json::from_value::<ExecutionProfile>(voice_profile.clone())
            .unwrap()
            .to_semantic(),
        output_settings: serde_json::from_value(json!({"encoding": "opus"})).unwrap(),
        pronunciation_digest: Some(pron_ref.sha256.clone()),
        context: vec![SynthesisContext {
            text: script_doc["utterances"][1]["text"]
                .as_str()
                .unwrap()
                .to_owned(),
            position: whisperbook_wire::ContextPosition::After,
            language: "en".into(),
        }],
        variant_id: "default".into(),
        required_features: vec![],
    };
    let wire_synth_key = whisperbook_wire::synthesis_key(&synth_identity).unwrap();
    let sample_render_doc = json!({
        "engine_text": utt0["text"],
        "language": utt0["language"],
        "engine_id": "supertonic3",
        "preset_id": "v-narrator",
        "model_assets": [],
        "semantic_settings": {"encoding": "opus"},
        "pronunciations": pron_ref,
        "context": [{
            "text": script_doc["utterances"][1]["text"],
            "position": "after",
            "language": "en"
        }],
        "variant_id": "default"
    });
    let conductor_synth_key =
        whisperbook_conductor::authority::synthesis_key(&sample_render_doc, &voice_profile, &[])
            .unwrap();
    assert_eq!(
        conductor_synth_key, wire_synth_key,
        "Conductor synthesis_key MUST match whisperbook_wire::synthesis_key bit-for-bit!"
    );

    // 6. Adopt an Opus take WITH inline_timing — verify immediate playability (ZERO voice.timing job)!
    let eff_script_ref: ArtifactRef =
        serde_json::from_value(render_job["payload"]["script"].clone()).unwrap();
    let rtm_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.realized_text_map",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "script": eff_script_ref,
            "utterance_id": script_utt0_id,
            "engine_text": utt0["text"],
            "segments": [{
                "reading_range": {"start": 0, "end": utt0["text"].as_str().unwrap().len()},
                "engine_range": {"start": 0, "end": utt0["text"].as_str().unwrap().len()}
            }]
        }),
    );
    let rr_doc = json!({
        "schema_id": "whisperbook.render_request",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "script": eff_script_ref,
        "realized_text_map": rtm_ref,
        "utterance_id": script_utt0_id,
        "engine_text": utt0["text"],
        "voice_id": "v-narrator",
        "engine_id": "supertonic3",
        "preset_id": "v-narrator",
        "language": "en",
        "model_assets": [],
        "semantic_settings": {"engine": "supertonic3", "encoding": "opus"},
        "pronunciations": pron_ref,
        "variant_id": render_job["dependency_scope"]["variant_id"]
    });
    let rr_ref = write_artifact(&store, &rr_doc);
    let realized_key =
        whisperbook_conductor::authority::synthesis_key(&rr_doc, &voice_profile, &[]).unwrap();
    let opus_bytes = sample_ogg_opus_bytes();
    let audio_ref = write_bytes(&store, "whisperbook.audio_bytes", "audio/ogg", &opus_bytes);
    let take_ref = write_artifact(
        &store,
        &json!({
            "schema_id": "whisperbook.take",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "render_request": rr_ref,
            "audio": audio_ref,
            "take_id": "take-opus-1",
            "sample_rate": 48000,
            "channels": 1,
            "sample_frames": 48000,
            "encoding": "opus",
            "pre_skip_frames": 312,
            "loudness_lufs": -16.0,
            "variant_id": render_job["dependency_scope"]["variant_id"],
            "inline_timing": {
                "method": "duration_proportional",
                "confidence": 0.9,
                "granularity": "word",
                "intervals": [
                    {"text_range": {"start": 0, "end": 5}, "start_frame": 0, "end_frame": 16000},
                    {"text_range": {"start": 6, "end": 15}, "start_frame": 16000, "end_frame": 32000},
                    {"text_range": {"start": 16, "end": 23}, "start_frame": 32000, "end_frame": 48000}
                ]
            }
        }),
    );
    let take_closure = store.closure(std::slice::from_ref(&take_ref)).unwrap();
    rev = ok_cmd(
        &mut auth,
        "c12",
        "book-1",
        rev,
        "adopt_take",
        json!({
            "logical_utterance_id": utt0_id,
            "take": take_ref,
            "derivation_key": realized_key,
            "input_artifacts": take_closure,
            "quality": {"accepted": true, "diagnostic": false, "reason": "ok"}
        }),
    );

    // Verify ZERO timing work for utt0 AND playback is ready!
    let obs_ready = auth.observe("book-1", 0).unwrap();
    let r_utt0 = obs_ready.snapshot["readiness"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["logical_utterance_id"] == utt0_id)
        .expect("readiness entry for utt0");
    assert_eq!(
        r_utt0["timing_ready"], true,
        "inline_timing must immediately set timing_ready = true"
    );

    // 7. HOT-PATH `record_playback`:
    //    Verify ZERO `books.state_json` rewrite, ZERO structural revision bump,
    //    AND zero conflict with a concurrent structural command holding `rev`!
    let conn = Connection::open(&db_path).unwrap();
    let state_before: String = conn
        .query_row(
            "SELECT state_json FROM books WHERE book_id = 'book-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    for step in 0..20u64 {
        let start = step * 2000;
        let end = start + 2000;
        let rec = auth
            .command(cmd(
                &format!("play-{step}"),
                "book-1",
                rev,
                "record_playback",
                json!({
                    "logical_utterance_id": utt0_id,
                    "take": take_ref,
                    "start_frame": start,
                    "end_frame": end
                }),
            ))
            .unwrap();
        assert!(rec.accepted);
        assert_eq!(
            rec.revision, rev,
            "hot record_playback must NOT bump structural revision!"
        );
    }

    let state_after: String = conn
        .query_row(
            "SELECT state_json FROM books WHERE book_id = 'book-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        state_before, state_after,
        "hot record_playback must NOT rewrite books.state_json!"
    );

    let obs_play = auth.observe("book-1", 0).unwrap();
    assert!(obs_play
        .events
        .iter()
        .any(|e| e.event_type == "record_playback" && e.event_kind == "playback"));
    assert_eq!(obs_play.snapshot["playback"]["playback_speed"], 1.25);
    assert_eq!(obs_play.snapshot["bookmarks"].as_array().unwrap().len(), 1);

    // Concurrent structural worker holding original `rev` STILL succeeds!
    let r_struct = auth
        .command(cmd(
            "c-concurrent-bookmark",
            "book-1",
            rev,
            "remove_bookmark",
            json!({"bookmark_id": "bm-1"}),
        ))
        .unwrap();
    assert!(r_struct.accepted);
    assert_eq!(r_struct.revision, rev + 1);
    rev = r_struct.revision;

    // 8. Test Supertonic retry seed derivation (`correct` kind="regenerate")!
    let r_regen = auth
        .command(cmd(
            "c-regen",
            "book-1",
            rev,
            "correct",
            json!({
                "correction": {
                    "correction_id": "corr-regen-1",
                    "logical_target_id": utt0_id,
                    "kind": "regenerate",
                    "value": "retry-1",
                    "anchor": {
                        "source_snapshot": snap_ref,
                        "range": {"start": 0, "end": s0_end},
                        "quote": "Alice whispered softly.",
                        "prefix": "",
                        "suffix": ""
                    },
                    "made_at": "2026-12-04T19:05:00Z"
                }
            }),
        ))
        .unwrap();
    assert!(r_regen.accepted);
    rev = r_regen.revision;

    let work_regen = auth.work("book-1").unwrap();
    let retry_job = work_regen["work"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["logical_utterance_id"] == utt0_id)
        .expect("regenerated voice work item");
    assert_ne!(
        retry_job["wanted_key"].as_str().unwrap(),
        wanted_key,
        "supertonic3 regenerate MUST derive a distinct wanted_key/seed"
    );
    assert!(
        retry_job["execution_profile"]["semantic_settings"]
            .get("seed")
            .and_then(Value::as_u64)
            .is_some(),
        "supertonic3 regenerate MUST inject deterministic seed into semantic_settings"
    );

    // 9. Test `evict_heard_audio`!
    let r_evict = auth
        .command(cmd(
            "c-evict",
            "book-1",
            rev,
            "evict_heard_audio",
            json!({"chapter_ids": ["ch1"]}),
        ))
        .unwrap();
    assert!(r_evict.accepted);
}
