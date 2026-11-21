//! Frozen actor oracle for allocation-only command changes: the command handler as it was
//! before commands applied to their owned state (1.0.1, with the compact stored form and the
//! adopt_analysis revision exemption that the chapter-slice branch added before the merge).
use super::*;
fn legacy_command(authority: &mut Conductor, command: BookCommand) -> Result<CommandReceipt> {
    if command.command_id.is_empty() || command.book_id.is_empty() {
        return Err(Error::domain("invalid_command", "IDs must not be empty"));
    }
    let hash = key(&serde_json::to_value(&command)?)?;
    let store = authority.store.clone();
    let tx = authority
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some((old_hash, old_receipt)) = tx
        .query_row(
            "SELECT command_hash,receipt FROM receipts WHERE command_id=?1",
            [&command.command_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        if old_hash != hash {
            return Err(Error::domain(
                "command_id_conflict",
                "command ID reused with changed payload or expected revision",
            ));
        }
        let mut receipt: CommandReceipt = serde_json::from_str(&old_receipt)?;
        if is_compact(&receipt.result) {
            let raw: String = tx.query_row(
                "SELECT state FROM books WHERE book_id=?1",
                [&command.book_id],
                |r| r.get(0),
            )?;
            expand_stored(&mut receipt.result, &serde_json::from_str(&raw)?)?;
        }
        return Ok(receipt);
    }
    let raw: Option<String> = tx
        .query_row(
            "SELECT state FROM books WHERE book_id=?1",
            [&command.book_id],
            |r| r.get(0),
        )
        .optional()?;
    let existed = raw.is_some();
    let mut state: BookState = raw
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_else(|| BookState::new(&command.book_id));
    // From 1.4.2 the reading is loaded from the store when a command needs it.
    state
        .reading
        .attach(store.as_ref(), tx.path(), &command.book_id);
    let mut candidate = state.clone();
    let outcome = if !existed && command.command_type != "open_book" {
        Err(Error::domain("book_not_found", "open_book is required"))
    } else if !matches!(
        command.command_type.as_str(),
        "adopt_take" | "adopt_analysis"
    ) && command.expected_revision != state.revision
    {
        Err(Error::domain(
            "revision_conflict",
            format!("current revision {}", state.revision),
        ))
    } else {
        apply(&mut candidate, &command, store.as_ref()).and_then(|result| {
            // The compact stored form below relies on this; see `compact_stored`.
            if candidate
                .accepted_artifacts
                .starts_with(&state.accepted_artifacts)
            {
                Ok(result)
            } else {
                Err(Error::domain(
                    "storage_invariant",
                    "accepted_artifacts may only grow",
                ))
            }
        })
    };
    let mut stored_result = Value::Null;
    let (accepted, result, error) = match outcome {
        Ok(mut result) => {
            candidate.revision += 1;
            candidate.event_cursor += 1;
            if command.command_type == "request_work" {
                result["revision"] = json!(candidate.revision);
            }
            state = candidate;
            let event = BookEvent {
                cursor: state.event_cursor,
                revision: state.revision,
                event_type: command.command_type.clone(),
                payload: compact_stored(&command.command_type, &result),
            };
            stored_result = event.payload.clone();
            tx.execute(
                "INSERT INTO book_events(book_id,cursor,event) VALUES(?1,?2,?3)",
                params![
                    state.book_id,
                    state.event_cursor as i64,
                    serde_json::to_string(&event)?
                ],
            )?;
            if state.compacted_through > 0 {
                tx.execute(
                    "DELETE FROM book_events WHERE book_id=?1 AND cursor<=?2",
                    params![state.book_id, state.compacted_through as i64],
                )?;
            }
            tx.execute("INSERT INTO books(book_id,state) VALUES(?1,?2) ON CONFLICT(book_id) DO UPDATE SET state=excluded.state",params![state.book_id,serde_json::to_string(&state)?])?;
            (true, result, None)
        }
        Err(e) => (false, Value::Null, Some(e.json())),
    };
    let receipt = CommandReceipt {
        schema_version: 1,
        command_id: command.command_id,
        book_id: command.book_id,
        accepted,
        revision: state.revision,
        event_cursor: state.event_cursor,
        result,
        error,
    };
    tx.execute(
        "INSERT INTO receipts(command_id,command_hash,receipt) VALUES(?1,?2,?3)",
        params![
            receipt.command_id,
            hash,
            serde_json::to_string(&CommandReceipt {
                result: stored_result,
                ..receipt.clone()
            })?
        ],
    )?;
    tx.commit()?;
    Ok(receipt)
}
fn rows(authority: &Conductor) -> (String, Vec<String>, Vec<(String, String, String)>) {
    let state = authority
        .conn
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let events = authority
        .conn
        .prepare("SELECT event FROM book_events ORDER BY cursor")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    let receipts = authority
        .conn
        .prepare("SELECT command_id,command_hash,receipt FROM receipts ORDER BY command_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    (state, events, receipts)
}

#[test]
fn owned_command_matches_frozen_actor_success_rejection_late_failure_and_replay() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let source_bytes = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: crate::artifact::digest(b"Alpha."),
        media_type: "text/plain".into(),
        byte_length: 6,
    };
    store.write(&source_bytes, b"Alpha.").unwrap();
    let source=store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored.txt","language":"en","media_type":"text/plain","content":source_bytes})).unwrap();
    let raw=store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_bytes,"blocks":[{"block_id":"r0","text":"Alpha.","source_range":{"start":0,"end":6}}]})).unwrap();
    let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c1","title":"One","block_ids":["b0"]}],"blocks":[{"block_id":"b0","text":"Alpha.","role":"narration","source_ranges":[{"start":0,"end":6}]}],"source_map":[{"block_id":"b0","reading_range":{"start":0,"end":6},"raw_block_id":"r0","raw_range":{"start":0,"end":6}}],"coverage":{"status":"partial"},"preserved_extension":{"unicode":"Élodie 😀"}});
    let reading = store.write_json(&reading_doc).unwrap();
    let mut changed = reading_doc.clone();
    changed["blocks"][0]["text"] = json!("Alpha. X");
    let changed_reading = store.write_json(&changed).unwrap();
    let cast=store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":null})).unwrap();
    // Envelope and dependency closure are valid; this fails only after the new
    // reading has already changed local placements and placement history.
    let invalid_script = store
        .write_json(
            &json!({"schema_id":"whisperbook.script","schema_version":1,"reading_book":reading}),
        )
        .unwrap();
    let grants = vec![
        source_bytes.clone(),
        source.clone(),
        raw,
        reading.clone(),
        changed_reading.clone(),
        cast.clone(),
        invalid_script.clone(),
    ];
    let mut seed = BookState::new("book");
    seed.revision = 7;
    seed.event_cursor = 9;
    seed.compacted_through = 3;
    seed.source_snapshot = Some(source.clone());
    seed.source_text = Some(source_bytes);
    seed.reading_book = Some(reading.clone());
    seed.set_reading(reading_doc);
    seed.accepted_artifacts = vec![reading];
    seed.profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
    seed.cast_revision = 2;
    seed.playback.sample_frame = 123;
    seed.characters.insert(
        "alice".into(),
        Character {
            logical_character_id: "alice".into(),
            aliases: vec!["Alice".into()],
            voice_id: Some("v".into()),
            anchors: vec![],
        },
    );
    seed.corrections.push(CorrectionRecord {
        correction: Correction {
            correction_id: "preserved".into(),
            logical_target_id: "old-u".into(),
            kind: "text".into(),
            value: "Alpha.".into(),
            anchor: Anchor {
                source_snapshot: source,
                range: TextRange { start: 0, end: 6 },
                quote: "Alpha.".into(),
                prefix: "".into(),
                suffix: "".into(),
            },
            made_at: "2026-01-01T00:00:00Z".into(),
        },
        placement: Placement {
            status: "attached".into(),
            block_id: Some("b0".into()),
            range: Some(TextRange { start: 0, end: 6 }),
        },
        placement_history: vec![],
        active: false,
    });
    let make = |name| {
        let authority = Conductor::open_with_store(dir.path().join(name), store.clone()).unwrap();
        authority
            .conn
            .execute(
                "INSERT INTO books VALUES(?1,?2)",
                params![seed.book_id, serde_json::to_string(&seed).unwrap()],
            )
            .unwrap();
        authority
            .conn
            .execute(
                "INSERT INTO book_events VALUES(?1,9,?2)",
                params![
                    seed.book_id,
                    serde_json::to_string(&BookEvent {
                        cursor: 9,
                        revision: 7,
                        event_type: "seed".into(),
                        payload: json!({"preserved":true})
                    })
                    .unwrap()
                ],
            )
            .unwrap();
        authority
    };
    let mut legacy = make("legacy.db");
    let mut current = make("current.db");
    let accept = BookCommand {
        command_id: "accept".into(),
        book_id: "book".into(),
        expected_revision: 7,
        command_type: "accept_artifacts".into(),
        payload: json!({"artifacts":[cast],"input_artifacts":grants}),
    };
    let late = BookCommand {
        command_id: "late-failure".into(),
        book_id: "book".into(),
        expected_revision: 8,
        command_type: "accept_artifacts".into(),
        payload: json!({"artifacts":[invalid_script,changed_reading],"input_artifacts":grants}),
    };
    let mut mutated = seed.clone();
    assert!(apply(&mut mutated, &late, Some(&store)).is_err());
    assert_eq!(mutated.reading_book, Some(changed_reading));
    assert_eq!(mutated.corrections[0].placement_history.len(), 1);
    let commands = vec![
        accept.clone(),
        late.clone(),
        late,
        BookCommand {
            command_id: "stale".into(),
            book_id: "book".into(),
            expected_revision: 0,
            command_type: "set_conditions".into(),
            payload: json!({"thermal_state":"normal"}),
        },
        BookCommand {
            command_id: "unsupported".into(),
            book_id: "book".into(),
            expected_revision: 8,
            command_type: "unsupported".into(),
            payload: json!({}),
        },
        BookCommand {
            command_id: "conditions".into(),
            book_id: "book".into(),
            expected_revision: 8,
            command_type: "set_conditions".into(),
            payload: json!({"network_allowed":false,"background_allowed":false,"thermal_state":"normal","power_connected":false}),
        },
        BookCommand {
            command_id: "work".into(),
            book_id: "book".into(),
            expected_revision: 9,
            command_type: "request_work".into(),
            payload: json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":[]}),
        },
        accept,
    ];
    for command in commands {
        let before = rows(&current);
        let command_id = command.command_id.clone();
        let old = legacy_command(&mut legacy, command.clone()).unwrap();
        let new = current.command(command).unwrap();
        assert_eq!(
            new.accepted,
            matches!(command_id.as_str(), "accept" | "conditions" | "work"),
            "{command_id}"
        );
        if command_id == "conditions" {
            assert_eq!(new.revision, 9);
        }
        if command_id == "work" {
            assert_eq!(new.revision, 10);
            assert_eq!(new.result["revision"], 10);
        }
        assert_eq!(
            serde_jcs::to_vec(&old).unwrap(),
            serde_jcs::to_vec(&new).unwrap()
        );
        assert_eq!(rows(&legacy), rows(&current));
        assert_eq!(
            serde_jcs::to_vec(&legacy.observe("book", 0).unwrap()).unwrap(),
            serde_jcs::to_vec(&current.observe("book", 0).unwrap()).unwrap()
        );
        if !new.accepted {
            let after = rows(&current);
            assert_eq!(before.0, after.0);
            assert_eq!(before.1, after.1);
        }
    }
}
