//! Frozen full observation oracle: the snapshot as it was built before DOMs were moved
//! (1.0.0, with the voice language policy that the chapter-slice branch added before the
//! merge). Its books are not switched to character identity, so nothing of identity is
//! in their state or their snapshot, as in 1.0.0.
use super::*;
fn legacy_snapshot(s: &BookState) -> Result<Value> {
    let mut value = serde_json::to_value(s)?;
    // From 1.4.2 the state does not serialize its reading: the snapshot
    // carries it where the serialized state did.
    value["reading"] = s.reading_tree().map_or(Value::Null, |tree| (*tree).clone());
    value.as_object_mut().unwrap().remove("pending_chapter_id");
    value
        .as_object_mut()
        .unwrap()
        .remove("completed_through_chapter_id");
    value["schema_version"] = json!(2);
    if let Some(policy) = voice_policy(s)? {
        value["voice_language_policy"] = json!(policy);
    }
    value["cast_snapshot"] = cast_snapshot(s);
    value["cast_snapshot_ref"] = json!(crate::artifact::reference(&cast_snapshot(s))?);
    value["readiness"]=json!(s.utterances.iter().map(|u|{
        let take=u.adopted_take.as_ref().filter(|t|t.wanted_key==u.wanted_key && placement_current(s,u));
        json!({"logical_utterance_id":u.logical_utterance_id,"status":if !u.included{"skipped"}else if take.is_some(){"ready"}else{"missing_audio"},"timing_ready":take.is_some_and(|t|t.timing.is_some()),"heard_complete":u.heard_complete,"wanted_key":u.wanted_key,"placement_epoch":u.placement_epoch})
    }).collect::<Vec<_>>());
    let current = s
        .playback
        .logical_utterance_id
        .as_ref()
        .and_then(|id| s.utterances.iter().find(|u| &u.logical_utterance_id == id));
    let available = current.is_some() && s.playback.active_take.is_some()
        || current.is_some_and(|u| {
            u.included
                && placement_current(s, u)
                && u.adopted_take
                    .as_ref()
                    .is_some_and(|t| t.wanted_key == u.wanted_key)
        });
    value["playback"]["can_play"] = json!(s.playback.intent == "playing" && available);
    value["playback"]["finish_current_utterance"] = json!(s
        .playback
        .active_take
        .as_ref()
        .is_some_and(|t| current.is_some_and(|u| t.wanted_key != u.wanted_key)));
    let start = current.and_then(|u| {
        s.utterances
            .iter()
            .position(|v| v.logical_utterance_id == u.logical_utterance_id)
    });
    let mut contiguous = 0;
    if let Some(start) = start {
        let chapters = reading_chapter_ids(s);
        let mut previous_chapter = &s.utterances[start].chapter_id;
        for u in s.utterances.iter().skip(start) {
            if previous_chapter != &u.chapter_id {
                let previous = chapters.iter().position(|id| id == previous_chapter);
                let next = chapters.iter().position(|id| id == &u.chapter_id);
                if previous.zip(next).is_some_and(|(a, b)| {
                    b > a
                        && chapters[a + 1..b]
                            .iter()
                            .any(|id| chapter_waits_for_script(s, id))
                }) {
                    break;
                }
                previous_chapter = &u.chapter_id;
            }
            if !u.included {
                continue;
            }
            if !placement_current(s, u)
                || !u
                    .adopted_take
                    .as_ref()
                    .is_some_and(|t| t.wanted_key == u.wanted_key)
            {
                break;
            }
            contiguous += 1;
        }
    }
    value["contiguous_ready_utterances"] = json!(contiguous);
    Ok(value)
}

fn r(schema: &str) -> ArtifactRef {
    ArtifactRef {
        schema_id: format!("whisperbook.{schema}"),
        schema_version: 1,
        sha256: "a".repeat(64),
        media_type: "application/json".into(),
        byte_length: 1,
    }
}
fn take(wanted: &str) -> AdoptedTake {
    AdoptedTake {
        take: r("take"),
        audio: r("audio"),
        timing: Some(r("timing")),
        wanted_key: wanted.into(),
        sample_frames: 100,
        sample_rate: 24000,
        channels: 1,
        semantic_text_sha256: "b".repeat(64),
    }
}
fn state(variant: usize) -> BookState {
    let mut s = BookState::new("synthetic");
    s.revision = 7;
    s.event_cursor = 9;
    s.compacted_through = 3;
    s.source_snapshot = Some(r("source_snapshot"));
    s.source_text = Some(r("source_text"));
    s.reading_book = Some(r("reading_book"));
    s.accepted_artifacts = vec![r("reading_book"), r("script")];
    let mut deep = json!({"null":null,"bool":true,"integer":18446744073709551615u64,"unicode":"Élodie 😀\u{0000}","array":[1,2.5,"value"]});
    for depth in 0..24 {
        deep = json!({"depth":depth,"unrecognized_metadata":deep});
    }
    let texts = ["Alpha.", "Élodie 😀.\u{0000}", "Gamma."];
    s.set_reading(
        json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"fr","raw_book":r("raw_book"),"chapters":[{"chapter_id":"c1","title":"One","block_ids":["b0","b1"]},{"chapter_id":"c2","title":"Deux","block_ids":["b2"]}],"blocks":texts.iter().enumerate().map(|(i,text)|json!({"block_id":format!("b{i}"),"text":text,"role":"narration","source_ranges":[{"start":0,"end":text.len()}]})).collect::<Vec<_>>(),"source_map":[],"coverage":{"status":"partial"},"deep_extension":deep}),
    );
    s.profile = json!({"adapter_id":"voice-fixture","adapter_version":"1.0.0","settings":{"nested":[null,true,3]}});
    s.cast_proposal = Some(r("cast_candidates"));
    s.cast_revision = 2;
    s.candidate_proposals
        .insert("candidate".into(), r("cast_candidates"));
    s.candidate_bindings
        .insert("candidate".into(), "alice".into());
    s.characters.insert(
        "alice".into(),
        Character {
            logical_character_id: "alice".into(),
            aliases: vec!["Alice".into(), "Élodie".into()],
            voice_id: Some("voice".into()),
            anchors: vec![Anchor {
                source_snapshot: r("source_snapshot"),
                range: TextRange { start: 0, end: 6 },
                quote: "Alpha.".into(),
                prefix: "".into(),
                suffix: " Élodie".into(),
            }],
        },
    );
    let script = json!({"schema_id":"whisperbook.script","schema_version":1,"reading_book":r("reading_book"),"chapter_id":"c1","utterances":[{"text":"Alpha.","unknown_extension":{"preserved":[null,"😀"]}}]});
    s.script = Some(script.clone());
    s.script_ref = Some(r("script"));
    s.scripts.insert("c1".into(), script);
    s.scripts.insert(
        "c2".into(),
        json!({"chapter_id":"c2","unknown_field":[1,2,3]}),
    );
    s.script_refs.insert("c1".into(), r("script"));
    s.script_refs.insert("c2".into(), r("script"));
    for (i, text) in texts.iter().enumerate() {
        s.utterances.push(Utterance {
            logical_utterance_id: format!("u{i}"),
            script_utterance_id: format!("script-u{i}"),
            chapter_id: if i == 2 { "c2" } else { "c1" }.into(),
            block_id: format!("b{i}"),
            range: TextRange {
                start: 0,
                end: text.len(),
            },
            original_text: text.to_string(),
            text: text.to_string(),
            logical_character_id: "alice".into(),
            voice_id: "voice".into(),
            voice_binding: json!({"engine":"fixture","nested":["Élodie",null]}),
            included: i != 1,
            variant_id: "0".into(),
            wanted_key: format!("wanted{i}"),
            semantic_key: format!("semantic{i}"),
            render_request: None,
            placement_epoch: 1,
            adopted_take: if i == 0 { Some(take("wanted0")) } else { None },
            prior_takes: vec![take("prior")],
            alternatives: vec![json!({"candidate_id":"other","confidence":0.25})],
            heard_ranges: BTreeMap::from([("take".into(), vec![[0, 10]])]),
            heard_complete: i == 0,
        });
    }
    s.playback = Playback {
        intent: "playing".into(),
        logical_utterance_id: Some("u0".into()),
        sample_frame: 7,
        active_take: Some(take("wanted0")),
    };
    s.pending_chapter_id = Some("c2".into());
    s.completed_through_chapter_id = Some("c1".into());
    s.chapter_selection = Some(vec!["c1".into(), "c2".into()]);
    if variant == 1 {
        s.utterances[0].wanted_key = "replacement".into();
    }
    if variant == 2 {
        s.utterances[0].original_text = "stale placement".into();
        s.playback.active_take = None;
    }
    if variant == 3 {
        s.playback.logical_utterance_id = None;
        s.playback.intent = "paused".into();
    }
    s
}

#[test]
fn full_observation_and_c_boundary_match_frozen_bytes_for_every_cursor_case() {
    use std::ffi::{CStr, CString};
    for variant in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.db");
        let conductor = Conductor::open(&path).unwrap();
        let s = state(variant);
        // Stored as an earlier version stored it, the reading inline: these
        // states name no reading the (absent) store holds.
        let mut stored = serde_json::to_value(&s).unwrap();
        stored["reading"] = s.reading_tree().map_or(Value::Null, |tree| (*tree).clone());
        let persisted = serde_json::to_string(&stored).unwrap();
        conductor
            .conn
            .execute(
                "INSERT INTO books VALUES(?1,?2)",
                params![s.book_id, persisted],
            )
            .unwrap();
        let events:Vec<_>=[4,7,9].into_iter().map(|cursor|BookEvent {cursor,revision:cursor,event_type:format!("event-{cursor}"),payload:json!({"unicode":"Élodie 😀","deep":{"preserved":[null,true,7]},"cursor":cursor})}).collect();
        for event in &events {
            conductor
                .conn
                .execute(
                    "INSERT INTO book_events VALUES(?1,?2,?3)",
                    params![
                        s.book_id,
                        event.cursor as i64,
                        serde_json::to_string(event).unwrap()
                    ],
                )
                .unwrap();
        }
        for cursor in [0, 3, 4, 8, 9, 10] {
            let reset = cursor < s.compacted_through || cursor > s.event_cursor;
            let expected = Observation {
                schema_version: 1,
                snapshot: legacy_snapshot(&s).unwrap(),
                events: if reset {
                    vec![]
                } else {
                    events
                        .iter()
                        .filter(|e| e.cursor > cursor)
                        .cloned()
                        .collect()
                },
                cursor: s.event_cursor,
                reset_required: reset,
            };
            let expected_value = serde_json::to_value(&expected).unwrap();
            let actual = conductor.observe("synthetic", cursor).unwrap();
            assert_eq!(
                serde_jcs::to_vec(&actual).unwrap(),
                serde_jcs::to_vec(&expected).unwrap(),
                "variant={variant} cursor={cursor}"
            );
            let request = json!({"schema_version":1,"action":"observe","book_id":"synthetic","cursor":cursor});
            let dispatched = crate::ffi::dispatch(path.to_str().unwrap(), request.clone()).unwrap();
            assert_eq!(
                serde_jcs::to_vec(&dispatched).unwrap(),
                serde_jcs::to_vec(&expected_value).unwrap()
            );
            let db = CString::new(path.to_str().unwrap()).unwrap();
            let req = CString::new(request.to_string()).unwrap();
            unsafe {
                let pointer = crate::ffi::wb_conductor_call(db.as_ptr(), req.as_ptr());
                assert!(!pointer.is_null());
                let actual_bytes = CStr::from_ptr(pointer).to_bytes();
                let expected_response = json!({"ok":true,"result":expected_value});
                assert_eq!(
                    actual_bytes,
                    serde_json::to_vec(&expected_response).unwrap()
                );
                crate::ffi::wb_conductor_free(pointer);
            }
        }
        let after: String = conductor
            .conn
            .query_row(
                "SELECT state FROM books WHERE book_id=?1",
                [&s.book_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(after, persisted);
    }
}
