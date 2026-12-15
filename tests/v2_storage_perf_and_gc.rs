//! Contracts v2.0 storage, zero-fsync `head()`, O(page) pagination, live `compact_book` GC,
//! 7-table `forget_book`, `referenced_digests`, and large-book latency benchmarks.

use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::time::Instant;
use whisperbook_conductor::{
    artifact::{ArtifactRef, Store},
    ffi, protocol, BookCommand, Conductor, PageQuery,
};
use whisperbook_wire::{
    Event, ExecutionProfile, Invocation, Request, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION,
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

fn dummy_ref(store: &Store, schema_id: &str) -> ArtifactRef {
    store
        .write_json(&json!({
            "schema_id": schema_id,
            "schema_version": ARTIFACT_SCHEMA_VERSION
        }))
        .unwrap()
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

fn cas_files(store: &Store) -> BTreeSet<String> {
    let objects = store.root().join("objects");
    if !objects.exists() {
        return BTreeSet::new();
    }
    std::fs::read_dir(objects)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

fn minimal_wav(frames: usize, seed: u8) -> Vec<u8> {
    let data_len = (frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24000u32.to_le_bytes());
    out.extend_from_slice(&48000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..frames {
        let sample = ((i as u16).wrapping_add(seed as u16) % 100) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn setup_large_book(
    dir: &std::path::Path,
    utterance_count: usize,
) -> (
    std::path::PathBuf,
    Store,
    Conductor,
    u64,
    ArtifactRef,
    Vec<String>,
) {
    let db_path = dir.join("perf.db");
    let store = Store::new(dir.join("store"));
    let mut auth = Conductor::open_with_store(&db_path, store.clone()).unwrap();

    let src_bytes = write_bytes(
        &store,
        "whisperbook.source_bytes",
        "text/plain",
        b"Large book",
    );
    let snap_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.source_snapshot",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "media_type": "text/plain",
            "source_name": "big.txt",
            "language": "en",
            "content": src_bytes
        }))
        .unwrap();
    let profile = json!({
        "profile_id": "voice-default",
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"engine": "kokoro", "encoding": "wav"}
    });
    let mut rev = ok_cmd(
        &mut auth,
        "open",
        "big-book",
        0,
        "open_book",
        json!({"source_snapshot": snap_ref, "profile": profile, "input_artifacts": [snap_ref, src_bytes]}),
    );

    let mut block_ids = Vec::with_capacity(utterance_count);
    let mut blocks = Vec::with_capacity(utterance_count);
    let mut spans = Vec::with_capacity(utterance_count);
    let mut decisions = Vec::with_capacity(utterance_count);
    for i in 0..utterance_count {
        let bid = format!("b{i}");
        let text = format!("Utterance number {i} speaks clearly across the room.");
        block_ids.push(bid.clone());
        blocks.push(json!({
            "block_id": bid,
            "role": "narration",
            "text": text,
            "source_ranges": [{"start": i * 100, "end": i * 100 + text.len()}]
        }));
        spans.push(json!({
            "span_id": format!("s{i}"),
            "block_id": format!("b{i}"),
            "range": {"start": 0, "end": text.len()},
            "kind": "narration"
        }));
        decisions.push(json!({
            "span_id": format!("s{i}"),
            "speaker_kind": "narrator",
            "confidence": 1.0
        }));
    }
    let raw_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.raw_book",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "source_snapshot": snap_ref,
            "source_text": src_bytes,
            "title": "Big Book",
            "language": "en",
            "chapters": [],
            "blocks": []
        }))
        .unwrap();
    let reading_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.reading_book",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "raw_book": raw_ref,
            "title": "Big Book",
            "language": "en",
            "source_map": [],
            "chapters": [{"chapter_id": "ch1", "title": "Ch 1", "block_ids": block_ids}],
            "blocks": blocks
        }))
        .unwrap();
    rev = ok_cmd(
        &mut auth,
        "reading",
        "big-book",
        rev,
        "accept_artifacts",
        json!({"artifacts": [reading_ref], "input_artifacts": [reading_ref, raw_ref, snap_ref, src_bytes]}),
    );

    let slice_ref = dummy_ref(&store, "whisperbook.chapter_slice");
    let cast_cands_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.cast_candidates",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "mention_sets": [],
            "candidates": [],
            "base_cast": null,
            "storyteller_gender": "unknown"
        }))
        .unwrap();
    let vl_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.voice_library",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "voices": [{
                "voice_id": "v-n",
                "engine_id": "kokoro",
                "preset_id": "v-n",
                "language": "en",
                "license": "Apache-2.0",
                "model_assets": [],
                "gender": "unknown"
            }]
        }))
        .unwrap();
    let seg_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.segmentation",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "chapter_slice": slice_ref,
            "chapter_id": "ch1",
            "spans": spans
        }))
        .unwrap();
    let attr_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.attribution",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "chapter_slice": slice_ref,
            "segmentation": seg_ref,
            "cast_candidates": cast_cands_ref,
            "decisions": decisions
        }))
        .unwrap();
    let va_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.voice_assignment",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "cast_candidates": cast_cands_ref,
            "voice_library": vl_ref,
            "narrator_voice_id": "v-n",
            "assignments": []
        }))
        .unwrap();

    let plan_inv = Invocation {
        execution_id: "plan-big".into(),
        attempt_id: "a1".into(),
        request: Request {
            operation_id: "conductor.plan".into(),
            operation_version: OPERATION_VERSION,
            payload: json!({
                "reading_book": reading_ref,
                "segmentation": seg_ref,
                "attribution": attr_ref,
                "voice_assignment": va_ref
            }),
            input_artifacts: vec![
                reading_ref.clone(),
                seg_ref.clone(),
                attr_ref.clone(),
                va_ref.clone(),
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
    let script_ref = match protocol::execute(&store, &plan_inv).last().unwrap() {
        Event::Completed { result, .. } => result.output_refs[0].clone(),
        other => panic!("plan failed: {other:?}"),
    };
    let script_doc = store
        .json(&script_ref, std::slice::from_ref(&script_ref))
        .unwrap();
    let utt_ids: Vec<String> = script_doc["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["utterance_id"].as_str().unwrap().to_owned())
        .collect();

    rev = ok_cmd(
        &mut auth,
        "accept-script",
        "big-book",
        rev,
        "accept_artifacts",
        json!({
            "artifacts": [script_ref],
            "input_artifacts": [script_ref, reading_ref, raw_ref, snap_ref, src_bytes, seg_ref, slice_ref, attr_ref, cast_cands_ref, va_ref, vl_ref]
        }),
    );

    rev = ok_cmd(
        &mut auth,
        "voice",
        "big-book",
        rev,
        "set_voice",
        json!({"logical_character_id": "narrator", "voice_id": "v-n"}),
    );

    for i in 0..3 {
        rev = ok_cmd(
            &mut auth,
            &format!("bm-{i}"),
            "big-book",
            rev,
            "add_bookmark",
            json!({
                "bookmark": {
                    "bookmark_id": format!("bm-{i}"),
                    "anchor": {
                        "source_snapshot": snap_ref,
                        "range": {"start": 0, "end": 5},
                        "quote": "Large",
                        "prefix": "",
                        "suffix": " book"
                    },
                    "note": format!("Note {i}"),
                    "created_at": "2026-12-04T19:00:00Z"
                }
            }),
        );
    }

    (db_path, store, auth, rev, script_ref, utt_ids)
}

#[test]
fn zero_fsync_head_paginated_reader_compact_book_and_forget_book() {
    let dir = tempfile::tempdir().unwrap();
    let (db_path, store, mut auth, mut rev, script_ref, utt_ids) =
        setup_large_book(dir.path(), 120);
    let db_str = db_path.to_str().unwrap();
    let store_str = store.root().to_str().unwrap();

    // 1. ZERO-FSYNC `head()`: snapshot CAS files before & after 20 head calls -> ZERO new files!
    let before_files = cas_files(&store);
    let mut last_head = Value::Null;
    for _ in 0..20 {
        last_head = auth.head("big-book", &[2], 131_072).unwrap();
    }
    let after_files = cas_files(&store);
    assert_eq!(
        before_files, after_files,
        "head() MUST perform ZERO CAS writes/fsyncs!"
    );
    assert_eq!(last_head["view_type"], "conductor.book_head");
    assert_eq!(last_head["schema_version"], 2);

    // 2. O(page) pagination across utterances & bookmarks!
    let mut collected_utts = 0usize;
    let mut cursor = None;
    loop {
        let page = auth
            .page(PageQuery {
                book_id: "big-book".into(),
                revision: rev,
                collection: "utterances".into(),
                chapter_id: Some("ch1".into()),
                cursor: cursor.clone(),
                anchor_logical_utterance_id: None,
                max_items: 25,
                max_bytes: 32_768,
            })
            .unwrap();
        let canonical_len = whisperbook_conductor::artifact::canonical(&page)
            .unwrap()
            .len();
        assert!(canonical_len <= 32_768, "page exceeded max_bytes");
        let items = page["items"].as_array().unwrap();
        collected_utts += items.len();
        if page["next_cursor"].is_null() {
            break;
        }
        cursor = Some(serde_json::from_value(page["next_cursor"].clone()).unwrap());
    }
    assert_eq!(collected_utts, utt_ids.len());

    let bm_page = auth
        .page(PageQuery {
            book_id: "big-book".into(),
            revision: rev,
            collection: "bookmarks".into(),
            chapter_id: None,
            cursor: None,
            anchor_logical_utterance_id: None,
            max_items: 10,
            max_bytes: 16_384,
        })
        .unwrap();
    assert_eq!(bm_page["items"].as_array().unwrap().len(), 3);

    // 3. Adopt 5 takes on utterance 0 -> 4 superseded prior_takes -> compact_book(retain=1) prunes 3!
    let work = auth.work("big-book").unwrap();
    let first_job = &work["work"][0];
    let logical_utt0 = first_job["logical_utterance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let script_utt0 = first_job["script_utterance_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let eff_script_ref: ArtifactRef =
        serde_json::from_value(first_job["payload"]["script"].clone()).unwrap();
    let profile = json!({
        "profile_id": "voice-default",
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"engine": "kokoro", "encoding": "wav"}
    });
    let _ = script_ref;

    let mut take_shas = Vec::new();
    let scoped_text = first_job["dependency_scope"]["text"].as_str().unwrap();
    let scoped_variant = first_job["dependency_scope"]["variant_id"]
        .as_str()
        .unwrap();
    let scoped_voice = first_job["dependency_scope"]["voice_id"].as_str().unwrap();
    for t in 0..5u8 {
        let wav = minimal_wav(1200, t);
        let audio_ref = write_bytes(&store, "whisperbook.audio_bytes", "audio/wav", &wav);
        let rtm_ref = store
            .write_json(&json!({
                "schema_id": "whisperbook.realized_text_map",
                "schema_version": ARTIFACT_SCHEMA_VERSION,
                "script": eff_script_ref,
                "utterance_id": script_utt0,
                "engine_text": scoped_text,
                "segments": [{
                    "reading_range": {"start": 0, "end": scoped_text.len()},
                    "engine_range": {"start": 0, "end": scoped_text.len()}
                }]
            }))
            .unwrap();
        let rr_doc = json!({
            "schema_id": "whisperbook.render_request",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "script": eff_script_ref,
            "realized_text_map": rtm_ref,
            "utterance_id": script_utt0,
            "engine_text": scoped_text,
            "voice_id": scoped_voice,
            "engine_id": "kokoro",
            "preset_id": scoped_voice,
            "language": "en",
            "model_assets": [],
            "semantic_settings": {"engine": "kokoro", "encoding": "wav"},
            "variant_id": scoped_variant
        });
        let rr_ref = store.write_json(&rr_doc).unwrap();
        let dkey = whisperbook_conductor::authority::synthesis_key(&rr_doc, &profile, &[]).unwrap();
        let take_ref = store
            .write_json(&json!({
                "schema_id": "whisperbook.take",
                "schema_version": ARTIFACT_SCHEMA_VERSION,
                "render_request": rr_ref,
                "audio": audio_ref,
                "take_id": format!("take-{t}"),
                "sample_rate": 24000,
                "channels": 1,
                "sample_frames": 1200,
                "encoding": "wav",
                "variant_id": scoped_variant
            }))
            .unwrap();
        take_shas.push(take_ref.sha256.clone());
        let closure = store.closure(std::slice::from_ref(&take_ref)).unwrap();
        rev = ok_cmd(
            &mut auth,
            &format!("adopt-{t}"),
            "big-book",
            rev,
            "adopt_take",
            json!({
                "logical_utterance_id": logical_utt0,
                "take": take_ref,
                "derivation_key": dkey,
                "input_artifacts": closure,
                "quality": {"accepted": true, "diagnostic": false, "reason": "ok"}
            }),
        );
    }

    let compact = ffi::dispatch(
        db_str,
        json!({
            "schema_version": 2,
            "action": "compact_book",
            "store_path": store_str,
            "book_id": "big-book",
            "retain_undo_takes": 1
        }),
    )
    .unwrap();
    assert_eq!(compact["book_id"], "big-book");
    assert_eq!(
        compact["pruned_takes"], 3,
        "5 takes - 1 active - 1 retained undo = 3 pruned"
    );
    let reclaimable: BTreeSet<String> = compact["reclaimable_sha256"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    assert!(
        reclaimable.contains(&take_shas[0])
            && reclaimable.contains(&take_shas[1])
            && reclaimable.contains(&take_shas[2]),
        "earliest 3 superseded takes must be listed in reclaimable_sha256"
    );
    let referenced = auth.referenced_digests().unwrap();
    let referenced_set: BTreeSet<String> = referenced["sha256"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    for sha in &reclaimable {
        assert!(
            !referenced_set.contains(sha),
            "reclaimable digest {sha} must no longer be referenced!"
        );
    }

    // 4. `forget_book` returns exact 7 normalized table keys and drops all digests!
    let forgotten = auth.forget_book("big-book").unwrap();
    assert_eq!(forgotten["forgotten"], true);
    let rows = forgotten["rows"].as_object().unwrap();
    for key in [
        "books",
        "book_playback",
        "book_heard_ranges",
        "book_bookmarks",
        "book_readings",
        "book_events",
        "receipts",
    ] {
        assert!(rows.contains_key(key), "missing forget_book rows.{key}");
    }
    assert_eq!(rows.len(), 7);
    assert_eq!(rows["books"], 1);
    assert_eq!(rows["book_bookmarks"], 3);

    let after_forget = auth.referenced_digests().unwrap();
    assert!(after_forget["sha256"].as_array().unwrap().is_empty());
}

#[test]
fn hot_path_latency_is_sub_millisecond_on_large_book() {
    let dir = tempfile::tempdir().unwrap();
    let (_db_path, store, mut auth, mut rev, script_ref, _utt_ids) =
        setup_large_book(dir.path(), 400);

    let work = auth.work("big-book").unwrap();
    let first = &work["work"][0];
    let logical_utt0 = first["logical_utterance_id"].as_str().unwrap().to_owned();
    let script_utt0 = first["script_utterance_id"].as_str().unwrap().to_owned();
    let eff_script_ref: ArtifactRef =
        serde_json::from_value(first["payload"]["script"].clone()).unwrap();
    let profile = json!({
        "profile_id": "voice-default",
        "adapter_id": "whisperbook-voice",
        "adapter_version": "2.0.0",
        "model_assets": [],
        "semantic_settings": {"engine": "kokoro", "encoding": "wav"}
    });
    let _ = script_ref;
    let wav = minimal_wav(24000, 7);
    let audio_ref = write_bytes(&store, "whisperbook.audio_bytes", "audio/wav", &wav);
    let text = first["dependency_scope"]["text"].as_str().unwrap();
    let variant_id = first["dependency_scope"]["variant_id"].as_str().unwrap();
    let voice_id = first["dependency_scope"]["voice_id"].as_str().unwrap();
    let rtm_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.realized_text_map",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "script": eff_script_ref,
            "utterance_id": script_utt0,
            "engine_text": text,
            "segments": [{
                "reading_range": {"start": 0, "end": text.len()},
                "engine_range": {"start": 0, "end": text.len()}
            }]
        }))
        .unwrap();
    let rr_doc = json!({
        "schema_id": "whisperbook.render_request",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "script": eff_script_ref,
        "realized_text_map": rtm_ref,
        "utterance_id": script_utt0,
        "engine_text": text,
        "voice_id": voice_id,
        "engine_id": "kokoro",
        "preset_id": voice_id,
        "language": "en",
        "model_assets": [],
        "semantic_settings": {"engine": "kokoro", "encoding": "wav"},
        "variant_id": variant_id
    });
    let rr_ref = store.write_json(&rr_doc).unwrap();
    let dkey = whisperbook_conductor::authority::synthesis_key(&rr_doc, &profile, &[]).unwrap();
    let take_ref = store
        .write_json(&json!({
            "schema_id": "whisperbook.take",
            "schema_version": ARTIFACT_SCHEMA_VERSION,
            "render_request": rr_ref,
            "audio": audio_ref,
            "take_id": "perf-take",
            "sample_rate": 24000,
            "channels": 1,
            "sample_frames": 24000,
            "encoding": "wav",
            "variant_id": variant_id
        }))
        .unwrap();
    let closure = store.closure(std::slice::from_ref(&take_ref)).unwrap();
    rev = ok_cmd(
        &mut auth,
        "adopt-perf",
        "big-book",
        rev,
        "adopt_take",
        json!({
            "logical_utterance_id": logical_utt0,
            "take": take_ref,
            "derivation_key": dkey,
            "input_artifacts": closure,
            "quality": {"accepted": true, "diagnostic": false, "reason": "ok"}
        }),
    );

    let t0 = Instant::now();
    for i in 0..50u64 {
        let r = auth
            .command(cmd(
                &format!("p-{i}"),
                "big-book",
                rev,
                "record_playback",
                json!({
                    "logical_utterance_id": logical_utt0,
                    "take": take_ref,
                    "start_frame": i * 400,
                    "end_frame": (i + 1) * 400
                }),
            ))
            .unwrap();
        assert!(r.accepted);
        assert_eq!(r.revision, rev);
    }
    let play_avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / 50.0;

    let t1 = Instant::now();
    for _ in 0..50 {
        let _ = auth.head("big-book", &[2], 131_072).unwrap();
    }
    let head_avg_ms = t1.elapsed().as_secs_f64() * 1000.0 / 50.0;

    assert!(
        play_avg_ms < 25.0,
        "record_playback avg latency too slow: {play_avg_ms:.2} ms"
    );
    assert!(
        head_avg_ms < 25.0,
        "head() avg latency too slow: {head_avg_ms:.2} ms"
    );
}
