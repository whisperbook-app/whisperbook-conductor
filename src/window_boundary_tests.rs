//! Where Script windows meet cast analysis, Script version 2, the voice
//! language policy and character identity. A window book has the voice
//! language policy, the version-2 inputs of window planning and whole
//! Scripts of either version for chapters without windows; it has no
//! Conductor-planned cast analysis and cannot be switched to character
//! identity. A book without windows keeps those features, and a switched one
//! cannot become a window book; and the compact stored form holds together
//! with bounded acknowledgements.
use super::*;
use crate::window_plan::{plan_window, PlanWindowPayload};

const PIECES: [&str; 4] = [
    "Night fell.",
    "\"Come in,\" said Alice.",
    "The door closed.",
    "\"Thank you,\" said Bob.",
];

struct Book {
    _dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    refs: Vec<ArtifactRef>,
    payload: PlanWindowPayload,
    cast: ArtifactRef,
    serial: u64,
}
impl Book {
    /// An open book with its reading, planning inputs and cast accepted, the
    /// two candidates mapped to `c-alice` and `c-bob`, and no Script yet.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let mut refs = vec![];
        let text = PIECES.join(" ");
        let bytes = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: crate::artifact::digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        store.write(&bytes, text.as_bytes()).unwrap();
        refs.push(bytes.clone());
        let mut put = |v: Value| {
            let r = store.write_json(&v).unwrap();
            refs.push(r.clone());
            r
        };
        let source = put(
            json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored.txt","media_type":"text/plain","language":"en","content":bytes}),
        );
        let raw = put(
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":bytes,"language":"en","blocks":[{"block_id":"b","text":text,"source_range":{"start":0,"end":text.len()}}]}),
        );
        let reading = put(
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c","title":"Synthetic","block_ids":["b"]}],"blocks":[{"block_id":"b","role":"narration","text":text,"source_ranges":[{"start":0,"end":text.len()}]}],"source_map":[{"block_id":"b","reading_range":{"start":0,"end":text.len()},"raw_block_id":"b","raw_range":{"start":0,"end":text.len()}}]}),
        );
        let mut start = 0;
        let spans = PIECES
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let row = json!({"span_id":format!("s{i}"),"block_id":"b","kind":if i % 2 == 0 {"narration"} else {"dialogue"},"range":{"start":start,"end":start+t.len()}});
                start += t.len() + 1;
                row
            })
            .collect::<Vec<_>>();
        let segmentation = put(
            json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c","spans":spans}),
        );
        let cast = put(
            json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":"alice","labels":["Alice"],"evidence":[]},{"candidate_id":"bob","labels":["Bob"],"evidence":[]}],"base_cast":null}),
        );
        let decision = |i: usize, candidate: Option<&str>| {
            let mut d = json!({"span_id":format!("s{i}"),"speaker_kind":"narrator","confidence":1,"alternatives":[]});
            if let Some(candidate) = candidate {
                d["speaker_kind"] = json!("candidate");
                d["candidate_id"] = json!(candidate);
            }
            d
        };
        let attribution = put(
            json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":[decision(0,None),decision(1,Some("alice")),decision(2,None),decision(3,Some("bob"))]}),
        );
        let library = put(
            json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"fixture","preset_id":"one","language":"en","model_assets":[]},{"voice_id":"v2","engine_id":"fixture","preset_id":"two","language":"en","model_assets":[]},{"voice_id":"v3","engine_id":"fixture","preset_id":"three","language":"en","model_assets":[]}]}),
        );
        let voice_assignment = put(
            json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"voice_library":library,"cast_candidates":cast,"narrator_voice_id":"v1","assignments":[{"speaker_kind":"candidate","candidate_id":"alice","voice_id":"v2"},{"speaker_kind":"candidate","candidate_id":"bob","voice_id":"v2"}]}),
        );
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let payload = PlanWindowPayload {
            reading_book: reading,
            segmentation,
            attribution,
            voice_assignment,
            start_ordinal: Some(0),
            cursor: None,
            max_utterances: 64,
            max_script_bytes: 131072,
        };
        let mut f = Self {
            _dir: dir,
            store,
            conductor,
            refs,
            payload,
            cast,
            serial: 0,
        };
        f.ok("open_book",json!({"source_snapshot":source,"profile":{"profile_id":"fixture","adapter_id":"whisperbook-voice","adapter_version":"1.1.0","model_assets":[],"settings":{}},"input_artifacts":f.refs}));
        f.ok("accept_artifacts",json!({"artifacts":[f.payload.reading_book,f.payload.segmentation,f.payload.attribution,f.payload.voice_assignment,f.cast],"input_artifacts":f.refs}));
        let revision = f.state().revision;
        f.ok("accept_cast",json!({"proposal":f.cast,"base_revision":revision,"characters":[{"candidate_id":"alice","logical_character_id":"c-alice","aliases":["Alice"]},{"candidate_id":"bob","logical_character_id":"c-bob","aliases":["Bob"]}]}));
        f
    }
    fn state(&self) -> BookState {
        self.conductor.load("book").unwrap()
    }
    fn put(&mut self, v: Value) -> ArtifactRef {
        let r = self.store.write_json(&v).unwrap();
        self.refs.push(r.clone());
        r
    }
    fn command(&mut self, t: &str, payload: Value) -> BookCommand {
        self.serial += 1;
        BookCommand {
            command_id: format!("cmd{}", self.serial),
            book_id: "book".into(),
            expected_revision: if t == "open_book" {
                0
            } else {
                self.state().revision
            },
            command_type: t.into(),
            payload,
        }
    }
    fn send(&mut self, t: &str, payload: Value) -> CommandReceipt {
        let c = self.command(t, payload);
        self.conductor.command(c).unwrap()
    }
    fn ok(&mut self, t: &str, payload: Value) -> CommandReceipt {
        let r = self.send(t, payload);
        assert!(r.accepted, "{t}: {:?}", r.error);
        r
    }
    /// The command is refused, its error has this wire code and names `needle`,
    /// and the book is as it was.
    fn refused(&mut self, t: &str, payload: Value, code: &str, needle: &str) {
        let before = serde_json::to_value(self.state()).unwrap();
        let r = self.send(t, payload);
        assert!(!r.accepted, "{t} was accepted");
        let error = r.error.unwrap();
        assert_eq!(error["code"], code, "{t}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(needle),
            "{t}: {error}"
        );
        assert_eq!(serde_json::to_value(self.state()).unwrap(), before);
    }
    /// The fragment manifest of `count` utterances from `start`, stored.
    fn fragment(&mut self, start: u64, count: usize) -> ArtifactRef {
        let mut p = self.payload.clone();
        p.start_ordinal = Some(start);
        p.max_utterances = count;
        let docs = [
            &p.reading_book,
            &p.segmentation,
            &p.attribution,
            &p.voice_assignment,
        ]
        .map(|r| self.store.json(r, &self.refs).unwrap());
        let out = plan_window(&p, &docs[0], &docs[1], &docs[2], &docs[3]).unwrap();
        let r = self.put(out.script.clone());
        self.put(out.fragment(&r))
    }
    fn adopt_payload(&mut self, start: u64, count: usize) -> Value {
        let fragment = self.fragment(start, count);
        json!({"fragment":fragment,"input_artifacts":self.refs})
    }
    /// Write an edited copy of the durable state, as an earlier command would have left it.
    fn rewrite(&mut self, edit: impl FnOnce(&mut Value)) {
        let mut state = serde_json::to_value(self.state()).unwrap();
        edit(&mut state);
        self.conductor
            .conn
            .execute(
                "UPDATE books SET state=?1 WHERE book_id='book'",
                [state.to_string()],
            )
            .unwrap();
    }
    /// A second analysis on the current cast, with one candidate nobody accepted yet.
    fn later_cast(&mut self) -> ArtifactRef {
        let base = cast_snapshot(&self.state());
        let base = self.put(base);
        let cast = self.put(
            json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":"carol","labels":["Carol"],"evidence":[]}],"base_cast":base}),
        );
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[cast],"input_artifacts":self.refs}),
        );
        cast
    }
    /// The cast snapshot document that `head` publishes.
    fn published_cast(&self, script_mode: &str) -> Value {
        let head = self.conductor.head("book", &[3], 131072).unwrap();
        assert_eq!(head["script_mode"], script_mode);
        let published: ArtifactRef = decode(&head["cast_snapshot_ref"]).unwrap();
        self.store
            .json(&published, std::slice::from_ref(&published))
            .unwrap()
    }
    fn speaker(&self, index: usize) -> (String, String) {
        let s = self.state();
        (
            s.utterances[index].logical_character_id.clone(),
            s.utterances[index].voice_id.clone(),
        )
    }
}
const NOT_AVAILABLE: &str = "is not available in a window book";

#[test]
fn a_window_book_refuses_the_commands_and_artifacts_of_whole_script_features() {
    let mut f = Book::new();
    let whole = f.adopt_payload(0, 4);
    f.ok("adopt_script_fragment", whole);
    for command in [
        "set_cast_processor",
        "adopt_analysis",
        "merge_characters",
        "separate_characters",
        "enable_character_identity",
    ] {
        f.refused(command, json!({}), "unsupported", NOT_AVAILABLE);
    }
    // set_voice_capabilities is valid in a window book: this empty payload is
    // refused for what it lacks, not for the book it is sent to.
    f.refused(
        "set_voice_capabilities",
        json!({}),
        "invalid_input",
        "capabilities",
    );
    let cast = f.later_cast();
    let revision = f.state().revision;
    f.refused(
        "accept_cast",
        json!({"proposal":cast,"base_revision":revision,"characters":[{"candidate_id":"carol","logical_character_id":"c-alice","aliases":[],"confirmed_merge":true}]}),
        "unsupported",
        NOT_AVAILABLE,
    );
    // A version-2 artifact of cast analysis is refused by its reference,
    // before anything is read. (Version 2 of what window planning reads and
    // emits is taken: tests/window_language.rs.)
    let version_2 = f.put(json!({"schema_id":"whisperbook.mentions","schema_version":2}));
    assert_eq!(version_2.schema_version, 2);
    f.refused(
        "accept_artifacts",
        json!({"artifacts":[version_2],"input_artifacts":f.refs}),
        "unsupported",
        NOT_AVAILABLE,
    );
    // Work can require the window feature, the features of 1.1.0 and those a
    // window book has since: slice-bound analysis, the language-tagged
    // reading and the voice language policy. No other later one.
    for feature in &crate::protocol::FEATURES[3..] {
        let payload =
            json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":[feature]});
        if WINDOW_BOOK_FEATURES_AFTER_1_1_0.contains(feature) {
            f.ok("request_work", payload);
        } else {
            f.refused(
                "request_work",
                payload,
                "unsupported",
                "required work features are not implemented",
            );
        }
    }
    let mut features = BOOK_FEATURES_OF_1_1_0.to_vec();
    features.push(crate::protocol::WINDOW_FEATURE);
    let work = f.ok(
        "request_work",
        json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":features}),
    );
    assert_eq!(work.result["work"].as_array().unwrap().len(), 4);
    assert!(work.result.get("analysis").is_none());
    assert!(work.result.get("voice_language_policy").is_none());
    assert!(work.result["work"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item.get("required_features").is_none()));
}
const BOOK_FEATURES_OF_1_1_0: [&str; 3] = [
    "conductor.chapter_selection.v1",
    "conductor.undo_correction.v1",
    "conductor.snapshot.v2",
];
const WINDOW_BOOK_FEATURES_AFTER_1_1_0: [&str; 3] = [
    "cast.chapter_slice.v1",
    "reading.block_language.v1",
    "conductor.voice_languages.v1",
];

#[test]
fn a_book_that_uses_a_whole_script_feature_cannot_adopt_a_fragment() {
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 3] = [
        ("cast analysis", |s| {
            s["cast_processor"] = json!({"profile":{},"capabilities":{}})
        }),
        (
            "character identity",
            |s| {
                s["identity"]["redirects"] = json!([{"from_logical_character_id":"c-bob","to_logical_character_id":"c-alice"}])
            },
        ),
        ("character identity", |s| {
            s["identity"]["derived"]["lc-000000000000000000000000"] =
                json!({"instances":[],"labels":[]})
        }),
    ];
    for (feature, edit) in edits {
        let mut f = Book::new();
        f.rewrite(edit);
        let payload = f.adopt_payload(0, 4);
        f.refused("adopt_script_fragment", payload, "unsupported", feature);
        assert!(f.state().windows.is_none());
    }
    // A book switched to character identity is refused its first fragment:
    // it stays a whole-Script book, and switched.
    let mut f = Book::new();
    let switched = f.ok("enable_character_identity", json!({}));
    assert_eq!(switched.result, json!({"changed":true}));
    let payload = f.adopt_payload(0, 4);
    f.refused(
        "adopt_script_fragment",
        payload,
        "unsupported",
        "switched to character identity",
    );
    assert!(f.state().windows.is_none());
    assert!(f.state().character_identity);
    // Without any of them the same fragment is adopted.
    let mut f = Book::new();
    let payload = f.adopt_payload(0, 4);
    let adopted = f.ok("adopt_script_fragment", payload);
    assert_eq!(adopted.result["coverage_complete"], true);
    // Recorded voice capabilities are not one of them: a window book has the
    // voice language policy, so the book adopts and keeps what was recorded.
    // Nor is a whole Script of version 2 in another chapter, which a window
    // book holds by the legacy rules (tests/window_language.rs).
    let mut f = Book::new();
    f.rewrite(|s| s["voice_capabilities"] = json!({}));
    let payload = f.adopt_payload(0, 4);
    let adopted = f.ok("adopt_script_fragment", payload);
    assert_eq!(adopted.result["coverage_complete"], true);
    assert!(f.state().windows.is_some());
    assert_eq!(f.state().voice_capabilities, Some(json!({})));
}

#[test]
fn a_window_book_binds_and_voices_speakers_by_candidate_id_without_identity_rules() {
    // Without windows, in a book switched to character identity, the identity
    // rules hold: a candidate that shares no anchored line with an accepted
    // character maps onto it only when confirmed.
    let mut whole = Book::new();
    whole.ok("enable_character_identity", json!({}));
    let cast = whole.later_cast();
    let revision = whole.state().revision;
    let mapping = |cast: &ArtifactRef, revision: u64| json!({"proposal":cast,"base_revision":revision,"characters":[{"candidate_id":"carol","logical_character_id":"c-alice","aliases":["Carol"]}]});
    whole.refused(
        "accept_cast",
        mapping(&cast, revision),
        "invalid_input",
        "unconfirmed_merge",
    );
    // Its cast snapshot binds each candidate of one analysis, and head publishes it.
    assert_eq!(whole.state().identity.bindings.len(), 2);
    assert_eq!(whole.published_cast("whole"), cast_snapshot(&whole.state()));

    let mut f = Book::new();
    let all = f.adopt_payload(0, 4);
    f.ok("adopt_script_fragment", all);
    assert_eq!(f.speaker(0), ("narrator".into(), "v1".into()));
    assert_eq!(f.speaker(1), ("c-alice".into(), "v2".into()));
    assert_eq!(f.speaker(3), ("c-bob".into(), "v2".into()));
    let identity = serde_json::to_value(&f.state().identity).unwrap();

    // The same mapping is accepted by candidate id, as in 1.1.0.
    let cast = f.later_cast();
    let revision = f.state().revision;
    let accepted = f.ok("accept_cast", mapping(&cast, revision));
    let s = f.state();
    assert_eq!(s.candidate_bindings["carol"], "c-alice");
    assert_eq!(
        s.characters["c-alice"].aliases,
        vec!["Alice".to_string(), "Carol".to_string()]
    );
    let snapshot = cast_snapshot(&s);
    assert_eq!(accepted.result["cast_snapshot"], snapshot);
    assert_eq!(
        snapshot["bindings"],
        json!([
            {"candidate_id":"alice","logical_character_id":"c-alice","cast_candidates":f.cast},
            {"candidate_id":"bob","logical_character_id":"c-bob","cast_candidates":f.cast},
            {"candidate_id":"carol","logical_character_id":"c-alice","cast_candidates":cast},
        ])
    );
    assert_eq!(snapshot["redirects"], json!([]));
    // head publishes exactly that document.
    assert_eq!(f.published_cast("windowed"), snapshot);

    // A voice is set for the lines of exactly that speaker.
    let voiced = f.ok(
        "set_voice",
        json!({"logical_character_id":"c-alice","voice_id":"v3"}),
    );
    let alice = f.state().utterances[1].logical_utterance_id.clone();
    assert_eq!(voiced.result["affected_utterance_ids"], json!([alice]));
    assert_eq!(f.speaker(1), ("c-alice".into(), "v3".into()));
    assert_eq!(f.speaker(3), ("c-bob".into(), "v2".into()));
    f.refused(
        "set_voice",
        json!({"logical_character_id":"lc-000000000000000000000000","voice_id":"v3"}),
        "invalid_input",
        "unknown_character",
    );
    // A speaker correction names an accepted character and takes its voice.
    let s = f.state();
    let line = &s.utterances[3];
    let source = s.source_snapshot.clone().unwrap();
    let start = PIECES[..3].iter().map(|p| p.len() + 1).sum::<usize>();
    let anchor = json!({"source_snapshot":source,"range":{"start":start,"end":start+PIECES[3].len()},"quote":PIECES[3],"prefix":"","suffix":""});
    f.ok("correct",json!({"correction":{"correction_id":"speaker","logical_target_id":line.logical_utterance_id,"kind":"speaker","value":"c-alice","anchor":anchor,"made_at":"2026-01-01T00:00:00Z"}}));
    assert_eq!(f.speaker(3), ("c-alice".into(), "v3".into()));
    // None of this touched the identity register.
    assert_eq!(serde_json::to_value(&f.state().identity).unwrap(), identity);
}

#[test]
fn compact_stored_receipts_and_bounded_acknowledgements_hold_together() {
    for windowed in [false, true] {
        let mut f = Book::new();
        if windowed {
            let all = f.adopt_payload(0, 4);
            f.ok("adopt_script_fragment", all);
        }
        let extra = f.put(json!({"schema_id":"whisperbook.note","schema_version":1,"n":1}));
        let command = f.command(
            "accept_artifacts",
            json!({"artifacts":[extra],"input_artifacts":f.refs}),
        );
        let ack = f
            .conductor
            .command_bounded(command.clone(), 131072)
            .unwrap();
        assert_eq!(ack["accepted"], true);
        let accepted = f.state().accepted_artifacts.clone();
        // The receipt artifact is the complete receipt.
        let receipt_ref: ArtifactRef = decode(&ack["receipt_ref"]).unwrap();
        let published = f
            .store
            .json(&receipt_ref, std::slice::from_ref(&receipt_ref))
            .unwrap();
        assert_eq!(
            published["receipt"]["result"]["accepted_artifacts"],
            json!(accepted)
        );
        // The stored receipt and event carry the compact form.
        let stored = |f: &Book, sql: &str| -> Value {
            let raw: String = f.conductor.conn.query_row(sql, [], |r| r.get(0)).unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let compact = json!({"$prefix":accepted.len()});
        let receipt_sql = format!(
            "SELECT receipt FROM receipts WHERE command_id='{}'",
            command.command_id
        );
        assert_eq!(
            stored(&f, &receipt_sql)["result"]["accepted_artifacts"],
            compact
        );
        let cursor = ack["event_cursor"].as_u64().unwrap();
        let event_sql = format!("SELECT event FROM book_events WHERE cursor={cursor}");
        assert_eq!(
            stored(&f, &event_sql)["payload"]["accepted_artifacts"],
            compact
        );
        // The list grows; the earlier reply does not.
        let later = f.put(json!({"schema_id":"whisperbook.note","schema_version":1,"n":2}));
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[later],"input_artifacts":f.refs}),
        );
        assert_eq!(f.state().accepted_artifacts.len(), accepted.len() + 1);
        // A replay expands the stored form: the same receipt, the same artifact.
        let replay = f.conductor.command(command.clone()).unwrap();
        assert_eq!(serde_json::to_value(&replay).unwrap(), published["receipt"]);
        assert_eq!(f.conductor.command_bounded(command, 131072).unwrap(), ack);
        // A page of events carries the complete event.
        let page = f
            .conductor
            .page(PageQuery {
                book_id: "book".into(),
                revision: f.state().revision,
                collection: "events".into(),
                chapter_id: None,
                cursor: None,
                anchor_logical_utterance_id: None,
                max_items: 64,
                max_bytes: 131072,
            })
            .unwrap();
        let event = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["cursor"] == cursor)
            .unwrap();
        assert_eq!(event["payload"]["accepted_artifacts"], json!(accepted));
    }
}

#[test]
fn a_window_book_takes_a_cast_proposal_with_genders() {
    // cast_candidates version 2 (cast.candidate_gender.v1) is the proposal a host
    // accepts characters from, in a window book as in any other; the genders are
    // stored, not read.
    let mut f = Book::new();
    let whole = f.adopt_payload(0, 4);
    f.ok("adopt_script_fragment", whole);
    assert!(f.state().windows.is_some());
    let base = cast_snapshot(&f.state());
    let base = f.put(base);
    let cast = f.put(
        json!({"schema_id":"whisperbook.cast_candidates","schema_version":2,"mention_sets":[],"candidates":[{"candidate_id":"carol","labels":["Carol"],"evidence":[],"gender":"female"}],"base_cast":base,"storyteller_gender":"male"}),
    );
    assert_eq!(cast.schema_version, 2);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[cast],"input_artifacts":f.refs}),
    );
    let revision = f.state().revision;
    f.ok("accept_cast",json!({"proposal":cast,"base_revision":revision,"characters":[{"candidate_id":"carol","logical_character_id":"c-carol","aliases":["Carol"]}]}));
    let s = f.state();
    assert_eq!(s.candidate_bindings["carol"], "c-carol");
    assert_eq!(
        cast_snapshot(&s)["bindings"][2]["cast_candidates"],
        json!(cast)
    );
    // Version 3 is still no version at all.
    let version_3 = ArtifactRef {
        schema_version: 3,
        ..cast.clone()
    };
    assert!(!windows::accepts(&version_3));
    assert!(version_3.validate().is_err());
}
