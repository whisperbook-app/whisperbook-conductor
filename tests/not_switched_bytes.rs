//! A book that is not switched to character identity keeps the bytes of
//! 1.1.x. The scenario below uses only commands and library calls that main
//! has, including cast mappings the identity rules would refuse. Its record
//! under tests/fixtures/not-switched-main-7940767.json was written by this
//! same file, copied into a `git archive` of main 7940767 (package 1.1.2) and
//! run there with WB_WRITE_MAIN_FIXTURE=<path>. Here the scenario runs again
//! and is compared with that record: every receipt, the observed events, the
//! snapshot, the work view and the stored state row.
//!
//! The stored state row has main's bytes but for its reading, which from
//! 1.4.2 the database keeps apart (src/authority/reading.rs).
//!
//! One difference is known and is not character identity: this branch reports
//! `voice_language_policy` in the snapshot and in the work view (so also in
//! the `request_work` result and event, which are that view) whenever the
//! accepted reading has a book language (conductor.voice_languages.v1).
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::render_key,
    planner::{self, PlanPayload},
    BookCommand, Conductor,
};

const C1: &str = "Marie came in. Hello, said Marie. Fine, said Marie.";
const C2: &str = "Anna came back. Hi, said Anna. Well, said Marie.";
const SENTENCES: [[&str; 3]; 2] = [
    ["Marie came in.", "Hello, said Marie.", "Fine, said Marie."],
    ["Anna came back.", "Hi, said Anna.", "Well, said Marie."],
];
const TEXTS: [&str; 2] = [C1, C2];

struct Run {
    dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    refs: Vec<ArtifactRef>,
    reading: ArtifactRef,
    reading_doc: Value,
    library: ArtifactRef,
    next: u64,
    receipts: Vec<Value>,
}
impl Run {
    fn put(&mut self, value: Value) -> ArtifactRef {
        let r = self.store.write_json(&value).unwrap();
        self.refs.push(r.clone());
        r
    }
    fn revision(&self) -> u64 {
        self.conductor.observe("book", 0).unwrap().snapshot["revision"]
            .as_u64()
            .unwrap()
    }
    fn snap(&self) -> Value {
        self.conductor.observe("book", 0).unwrap().snapshot
    }
    /// Send one command; its receipt is part of the record.
    fn send(&mut self, kind: &str, payload: Value) -> Value {
        self.next += 1;
        let receipt = self
            .conductor
            .command(BookCommand {
                command_id: format!("cmd-{}", self.next),
                book_id: "book".into(),
                expected_revision: if kind == "open_book" {
                    0
                } else {
                    self.revision()
                },
                command_type: kind.into(),
                payload,
            })
            .unwrap();
        let receipt = serde_json::to_value(receipt).unwrap();
        self.receipts.push(receipt.clone());
        receipt
    }
    fn ok(&mut self, kind: &str, payload: Value) -> Value {
        let receipt = self.send(kind, payload);
        assert_eq!(receipt["accepted"], true, "{kind}: {receipt}");
        receipt
    }
    fn accept(&mut self, artifact: &ArtifactRef) {
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[artifact],"input_artifacts":self.refs}),
        );
    }
    fn segmentation(&self, chapter: usize) -> Value {
        let spans = SENTENCES[chapter].iter().enumerate().map(|(i, sentence)| {
            let start = TEXTS[chapter].find(sentence).unwrap();
            json!({"span_id":format!("c{}-s{i}",chapter+1),"block_id":format!("b{}",chapter+1),"range":{"start":start,"end":start+sentence.len()},"kind":if i == 0 {"narration"} else {"dialogue"}})
        }).collect::<Vec<_>>();
        json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":self.reading,"chapter_id":format!("c{}",chapter+1),"spans":spans})
    }
    /// A chapter's mention set: every occurrence of `word`.
    fn mentions(&mut self, chapter: usize, word: &str) -> ArtifactRef {
        let segmentation = self.segmentation(chapter);
        let segmentation = self.put(segmentation);
        let mentions = TEXTS[chapter].match_indices(word).enumerate().map(|(n, (start, _))| json!({"mention_id":format!("{word}-{n}"),"block_id":format!("b{}",chapter+1),"range":{"start":start,"end":start+word.len()},"text":word,"kind":"name"})).collect::<Vec<_>>();
        self.put(json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":self.reading,"segmentation":segmentation,"chapter_id":format!("c{}",chapter+1),"mentions":mentions}))
    }
    fn evidence(set: &ArtifactRef, word: &str, count: usize) -> Vec<Value> {
        (0..count)
            .map(|n| json!({"mentions":set,"mention_id":format!("{word}-{n}")}))
            .collect()
    }
    /// Plan and accept a chapter's Script: its dialogue spoken by `speaker`.
    fn script(&mut self, chapter: usize, cast: &ArtifactRef, speaker: &str) {
        let segmentation = self.segmentation(chapter);
        let segmentation_ref = self.put(segmentation.clone());
        let decisions = segmentation["spans"].as_array().unwrap().iter().map(|s| {
            if s["kind"] == "narration" {
                json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":null,"alternatives":[]})
            } else {
                json!({"span_id":s["span_id"],"speaker_kind":"candidate","candidate_id":speaker,"confidence":null,"alternatives":[]})
            }
        }).collect::<Vec<_>>();
        let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":self.reading,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
        let attribution_ref = self.put(attribution.clone());
        let assignment = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":self.library,"assignments":[{"speaker_kind":"candidate","candidate_id":speaker,"voice_id":"v2"}],"narrator_voice_id":"v1"});
        let assignment_ref = self.put(assignment.clone());
        let payload: PlanPayload = serde_json::from_value(json!({"reading_book":self.reading,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
        let script = planner::plan(
            &payload,
            &self.reading_doc,
            &segmentation,
            &attribution,
            &assignment,
        )
        .unwrap();
        let script = self.put(script);
        self.accept(&script);
    }
    fn utterance(&self, chapter: usize, index: usize) -> Value {
        self.snap()["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["chapter_id"] == format!("c{}", chapter + 1).as_str())
            .nth(index)
            .unwrap()
            .clone()
    }
    /// Prepare and adopt one line: (logical utterance id, take).
    fn adopt_line(&mut self, chapter: usize, index: usize) -> (Value, ArtifactRef) {
        let u = self.utterance(chapter, index);
        let snap = self.snap();
        let script_ref: ArtifactRef =
            serde_json::from_value(snap["script_refs"][format!("c{}", chapter + 1)].clone())
                .unwrap();
        self.refs.push(script_ref.clone());
        let text = u["text"].as_str().unwrap();
        let base = u["range"]["start"].as_u64().unwrap() as usize;
        let map = self.put(json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script_ref,"utterance_id":u["script_utterance_id"],"engine_text":text,"segments":[{"reading_range":{"start":base,"end":base+text.len()},"engine_range":{"start":0,"end":text.len()}}],"realization_version":"test-v1"}));
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script_ref,"realized_text_map":map,"utterance_id":u["script_utterance_id"],"engine_text":text,"voice_id":u["voice_id"],"engine_id":u["voice_binding"]["engine_id"],"preset_id":u["voice_binding"]["preset_id"],"language":u["voice_binding"]["language"],"model_assets":u["voice_binding"]["model_assets"],"settings":{"sample_rate":16000,"rate_wpm":175,"voice_binding_version":"1","engine_state_sha256":"test-fixture-only","profile_hash":"test-fixture-only"},"variant_id":u["variant_id"]});
        let key = render_key(&render, &snap["profile"]).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let render = self.put(render);
        self.accept(&render);
        let audio = vec![0u8; 200];
        let audio_ref = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 1,
            sha256: digest(&audio),
            media_type: "audio/pcm".into(),
            byte_length: 200,
        };
        self.store.write(&audio_ref, &audio).unwrap();
        self.refs.push(audio_ref.clone());
        let take = self.put(json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":audio_ref,"take_id":format!("take-c{}-{index}",chapter+1),"sample_rate":16000,"channels":1,"sample_frames":100,"encoding":"pcm_s16le","variant_id":u["variant_id"]}));
        self.ok("adopt_take", json!({"logical_utterance_id":u["logical_utterance_id"],"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Synthetic fixture tests host policy only"},"input_artifacts":self.refs}));
        (u["logical_utterance_id"].clone(), take)
    }
}

/// The scenario: a 1.1.x host with two chapters, a cast accepted by candidate
/// id from two analyses, voices, a speaker correction and its undo, a heard
/// line, a chapter selection, a work request and an event compaction.
fn scenario() -> Run {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let text = TEXTS.join("\n");
    let source_text = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: digest(text.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: text.len() as u64,
    };
    store.write(&source_text, text.as_bytes()).unwrap();
    let conductor = Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
    let mut run = Run {
        dir,
        store,
        conductor,
        refs: vec![source_text.clone()],
        reading: source_text.clone(),
        reading_doc: Value::Null,
        library: source_text.clone(),
        next: 0,
        receipts: vec![],
    };
    let source = run.put(json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"book.txt","media_type":"text/plain","language":"en","content":source_text}));
    let (mut raw_blocks, mut blocks, mut map, mut chapters) = (vec![], vec![], vec![], vec![]);
    let mut offset = 0;
    for (k, text) in TEXTS.iter().enumerate() {
        let id = format!("b{}", k + 1);
        raw_blocks.push(json!({"block_id":id,"text":text,"source_range":{"start":offset,"end":offset+text.len()}}));
        blocks.push(json!({"block_id":id,"text":text,"role":"narration","source_ranges":[{"start":offset,"end":offset+text.len()}]}));
        map.push(json!({"block_id":id,"reading_range":{"start":0,"end":text.len()},"raw_block_id":id,"raw_range":{"start":0,"end":text.len()}}));
        chapters.push(json!({"chapter_id":format!("c{}",k+1),"title":format!("Chapter {}",k+1),"block_ids":[id]}));
        offset += text.len() + 1;
    }
    let raw = run.put(json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":raw_blocks,"language":"en","coverage":{"status":"complete"}}));
    run.reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":chapters,"blocks":blocks,"coverage":{"status":"complete"},"source_map":map});
    run.reading = run.put(run.reading_doc.clone());
    let voices = ["v1", "v2", "v3"].iter().map(|v| json!({"voice_id":v,"engine_id":"test-fixture","preset_id":v,"language":"en","license":"test-only","model_assets":[]})).collect::<Vec<_>>();
    run.library = run
        .put(json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":voices}));
    run.ok("open_book", json!({"source_snapshot":source,"profile":{"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}},"input_artifacts":run.refs}));
    let reading = run.reading.clone();
    run.accept(&reading);

    // The first analysis: Marie in chapter 1, Anna in chapter 2.
    let m1 = run.mentions(0, "Marie");
    let m2 = run.mentions(1, "Anna");
    let first = run.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[m1,m2],"candidates":[{"candidate_id":"marie","labels":["Marie"],"evidence":Run::evidence(&m1,"Marie",3)},{"candidate_id":"anna","labels":["Anna"],"evidence":Run::evidence(&m2,"Anna",2)}],"base_cast":null}));
    run.accept(&first);
    let revision = run.revision();
    run.ok("accept_cast", json!({"proposal":first,"base_revision":revision,"characters":[{"candidate_id":"marie","logical_character_id":"lc-marie","aliases":["Marie"]},{"candidate_id":"anna","logical_character_id":"lc-anna","aliases":["Anna"]}]}));
    run.script(0, &first, "marie");
    run.script(1, &first, "anna");

    // A second analysis, mapped by candidate id in ways the identity rules
    // refuse: a new id for the lines of an accepted character, and an
    // existing id for a candidate that shares no line with it.
    let m3 = run.mentions(1, "Marie");
    let base = run.snap()["cast_snapshot_ref"].clone();
    run.refs.push(serde_json::from_value(base.clone()).unwrap());
    let second = run.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[m1,m3],"candidates":[{"candidate_id":"x","labels":["Marie"],"evidence":Run::evidence(&m1,"Marie",3)},{"candidate_id":"marie-2","labels":["Marie"],"evidence":Run::evidence(&m3,"Marie",1)}],"base_cast":base}));
    run.accept(&second);
    let revision = run.revision();
    run.ok("accept_cast", json!({"proposal":second,"base_revision":revision,"characters":[{"candidate_id":"x","logical_character_id":"someone-else","aliases":["Marie"]},{"candidate_id":"marie-2","logical_character_id":"lc-marie","aliases":["Marie R."]}]}));

    run.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v3"}),
    );
    run.ok(
        "set_voice",
        json!({"logical_character_id":"lc-marie","voice_id":"v3"}),
    );
    // "Well, said Marie." in chapter 2 is Marie's.
    let line = run.utterance(1, 2);
    let start = C1.len() + 1 + C2.find(SENTENCES[1][2]).unwrap();
    let anchor = json!({"source_snapshot":source,"range":{"start":start,"end":start+SENTENCES[1][2].len()},"quote":SENTENCES[1][2],"prefix":"","suffix":""});
    run.ok("correct", json!({"correction":{"correction_id":"speaker-1","logical_target_id":line["logical_utterance_id"],"kind":"speaker","value":"lc-marie","anchor":anchor,"made_at":"2026-01-01T00:00:00Z"}}));

    // The listener hears Marie's first line, then stops.
    let (heard, take) = run.adopt_line(0, 1);
    run.ok(
        "set_listening_position",
        json!({"logical_utterance_id":heard,"sample_frame":0}),
    );
    run.ok("set_playback", json!({"intent":"playing"}));
    run.ok(
        "record_playback",
        json!({"logical_utterance_id":heard,"take":take,"start_frame":0,"end_frame":100}),
    );
    run.ok("set_playback", json!({"intent":"paused"}));
    // A script accepted again after the heard line: the suggestion still applies.
    run.script(0, &second, "x");

    run.ok(
        "request_work",
        json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":[]}),
    );
    run.ok("set_chapter_selection", json!({"chapter_ids":["c1"]}));
    run.ok("undo_correction", json!({"correction_id":"speaker-1"}));
    run.ok("set_chapter_selection", json!({"chapter_ids":["c1","c2"]}));
    // Refusals keep their bytes too.
    let refused = run.send(
        "set_voice",
        json!({"logical_character_id":"nobody","voice_id":"v2"}),
    );
    assert_eq!(refused["accepted"], false);
    run.ok("compact_events", json!({"through_cursor":2}));
    run
}

/// The stored rows: the state, the events (cursor, event) and the receipts
/// (command id, command hash, receipt).
type Rows = (String, Vec<(i64, String)>, Vec<(String, String, String)>);
fn rows(run: &Run) -> Rows {
    let db = rusqlite::Connection::open(run.dir.path().join("book.db")).unwrap();
    let state = db
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let events = db
        .prepare("SELECT cursor,event FROM book_events ORDER BY cursor")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let receipts = db
        .prepare("SELECT command_id,command_hash,receipt FROM receipts ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    (state, events, receipts)
}

/// Without `voice_language_policy`, which is asserted to be what this branch adds.
fn without_policy(mut view: Value) -> Value {
    let policy = view
        .as_object_mut()
        .unwrap()
        .remove("voice_language_policy");
    assert_eq!(
        policy,
        Some(
            json!({"status":"unverified","book_language":"en","text_languages":["en"],"voice_languages":null,"missing_languages":[],"read_as_by_chapter":{}})
        )
    );
    view
}

#[test]
fn a_book_that_is_not_switched_keeps_the_bytes_of_main() {
    let mut run = scenario();
    // Events 1 and 2 are compacted: observe from there.
    let observation = run.conductor.observe("book", 2).unwrap();
    assert!(!observation.reset_required);
    let snapshot = observation.snapshot.clone();
    let events = serde_json::to_value(&observation.events).unwrap();
    let work = run.conductor.work("book").unwrap();
    let (state_row, event_rows, receipt_rows) = rows(&run);

    if let Ok(path) = std::env::var("WB_WRITE_MAIN_FIXTURE") {
        // Run in a checkout of main: write the record. Main does not advertise
        // conductor.character_identity.v1 and refuses its commands as unadvertised.
        let enable = run.send("enable_character_identity", json!({}));
        let merge = run.send(
            "merge_characters",
            json!({"logical_character_id":"lc-anna","into_logical_character_id":"lc-marie"}),
        );
        let record = json!({"written_by":format!("whisperbook-conductor {}",env!("CARGO_PKG_VERSION")),"receipts":run.receipts[..run.receipts.len()-2],"events":events,"snapshot":snapshot,"work":work,"state_row":state_row,"event_rows":event_rows,"receipt_rows":receipt_rows,"unadvertised":{"enable_character_identity":enable,"merge_characters":merge}});
        std::fs::write(path, serde_json::to_string_pretty(&record).unwrap() + "\n").unwrap();
        return;
    }

    let record = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/not-switched-main-7940767.json");
    let main: Value = serde_json::from_str(&std::fs::read_to_string(record).unwrap()).unwrap();
    assert_eq!(main["written_by"], "whisperbook-conductor 1.1.2");
    let bytes = |v: &Value| serde_json::to_string(v).unwrap();
    // Every receipt, accepted or refused, and every observed event. The
    // request_work result and event are the work view, policy included.
    let mut receipts = run.receipts.clone();
    let mut events = events;
    let mut work_views = 0;
    for receipt in receipts
        .iter_mut()
        .filter(|r| r["result"].get("work").is_some())
    {
        receipt["result"] = without_policy(receipt["result"].clone());
        work_views += 1;
    }
    for event in events
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|e| e["type"] == "request_work")
    {
        event["payload"] = without_policy(event["payload"].clone());
        work_views += 1;
    }
    assert_eq!(work_views, 2);
    assert_eq!(bytes(&json!(receipts)), bytes(&main["receipts"]));
    assert_eq!(bytes(&events), bytes(&main["events"]));
    // The snapshot and the work view, but for the voice language policy.
    assert!(snapshot.get("character_identity").is_none());
    assert!(snapshot.get("identity_proposals").is_none());
    assert_eq!(
        bytes(&without_policy(snapshot.clone())),
        bytes(&main["snapshot"])
    );
    assert_eq!(bytes(&without_policy(work.clone())), bytes(&main["work"]));
    // The stored state has main's bytes: nothing of identity is written. But
    // for the reading: from 1.4.2 the state leaves it out, and the database
    // keeps it once, apart (`book_readings`), as the accepted reading's
    // canonical bytes.
    let theirs = main["state_row"].as_str().unwrap();
    let main_state: Value = serde_json::from_str(theirs).unwrap();
    let inline = format!(
        ",\"reading\":{}",
        serde_json::to_string(&main_state["reading"]).unwrap()
    );
    assert!(theirs.contains(&inline));
    assert_eq!(state_row, theirs.replacen(&inline, "", 1));
    let (sha256, reading): (String, Vec<u8>) =
        rusqlite::Connection::open(run.dir.path().join("book.db"))
            .unwrap()
            .query_row(
                "SELECT sha256,reading FROM book_readings WHERE book_id='book'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
    assert_eq!(json!(sha256), main_state["reading_book"]["sha256"]);
    assert_eq!(reading, serde_jcs::to_vec(&main_state["reading"]).unwrap());
    // Stored events and receipts are main's, except that this branch stores
    // the accept_artifacts list as its length (the compact stored form), and
    // for the policy in the stored request_work view.
    let compact = |row: &str, theirs: &Value, field: &str| {
        let mut mine: Value = serde_json::from_str(row).unwrap();
        let theirs: Value = serde_json::from_str(theirs.as_str().unwrap()).unwrap();
        if mine[field].get("work").is_some() {
            mine[field] = without_policy(mine[field].clone());
            return mine == theirs;
        }
        row.contains("\"$prefix\"") && theirs[field]["accepted_artifacts"].is_array()
    };
    let main_events = main["event_rows"].as_array().unwrap();
    assert_eq!(event_rows.len(), main_events.len());
    for ((cursor, event), theirs) in event_rows.iter().zip(main_events) {
        assert_eq!(json!(cursor), theirs[0]);
        assert!(
            json!(event) == theirs[1] || compact(event, &theirs[1], "payload"),
            "event {cursor}"
        );
    }
    let main_receipts = main["receipt_rows"].as_array().unwrap();
    for ((id, hash, receipt), theirs) in receipt_rows.iter().zip(main_receipts) {
        assert_eq!(
            (json!(id), json!(hash)),
            (theirs[0].clone(), theirs[1].clone())
        );
        assert!(
            json!(receipt) == theirs[2] || compact(receipt, &theirs[2], "result"),
            "receipt {id}"
        );
    }

    // A database written by main opens, and its book is not switched.
    let path = run.dir.path().join("main.db");
    drop(Conductor::open_with_store(&path, run.store.clone()).unwrap());
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute(
            "INSERT INTO books(book_id,state) VALUES('book',?1)",
            [main["state_row"].as_str().unwrap()],
        )
        .unwrap();
        for row in main_events {
            db.execute(
                "INSERT INTO book_events(book_id,cursor,event) VALUES('book',?1,?2)",
                rusqlite::params![row[0].as_i64().unwrap(), row[1].as_str().unwrap()],
            )
            .unwrap();
        }
        for row in main_receipts {
            db.execute(
                "INSERT INTO receipts(command_id,command_hash,receipt) VALUES(?1,?2,?3)",
                rusqlite::params![
                    row[0].as_str().unwrap(),
                    row[1].as_str().unwrap(),
                    row[2].as_str().unwrap()
                ],
            )
            .unwrap();
        }
    }
    let mut opened = Conductor::open_with_store(&path, run.store.clone()).unwrap();
    let reopened = opened.observe("book", 2).unwrap();
    assert_eq!(
        bytes(&without_policy(reopened.snapshot)),
        bytes(&main["snapshot"])
    );
    // Main's stored events are returned as main stored them.
    assert_eq!(
        bytes(&serde_json::to_value(&reopened.events).unwrap()),
        bytes(&main["events"])
    );
    let head = opened.head("book", &[3], 131072).unwrap();
    assert!(head.get("character_identity").is_none());
    assert_eq!(head["counts"]["identity_proposals"], 0);
    // It keeps the earlier rules, and its cast (two characters with the same
    // lines) cannot be converted: the switch is refused and nothing changes.
    let revision = head["revision"].as_u64().unwrap();
    let mut command = |id: &str, kind: &str, payload: Value, revision: u64| {
        opened
            .command(BookCommand {
                command_id: id.into(),
                book_id: "book".into(),
                expected_revision: revision,
                command_type: kind.into(),
                payload,
            })
            .unwrap()
    };
    let merge = command(
        "after-1",
        "merge_characters",
        json!({"logical_character_id":"lc-anna","into_logical_character_id":"lc-marie"}),
        revision,
    );
    assert_eq!(merge.error.unwrap()["code"], "unsupported");
    let enable = command("after-2", "enable_character_identity", json!({}), revision);
    let error = enable.error.unwrap();
    assert_eq!(error["code"], "conflict");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("cast_not_convertible: the anchors of lc-marie hold those of someone-else"));
    let conditions = command(
        "after-3",
        "set_conditions",
        json!({"network_allowed":false,"background_allowed":true,"thermal_state":"warm","power_connected":true}),
        revision,
    );
    assert!(conditions.accepted);
    let stored: String = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!stored.contains("character_identity") && !stored.contains("\"identity\""));

    // What a Conductor without the token answers (book case
    // `conductor-without-the-token`, which this Conductor cannot play): main
    // refused both commands as unsupported, and recorded no event.
    for kind in ["enable_character_identity", "merge_characters"] {
        let receipt = &main["unadvertised"][kind];
        assert_eq!(receipt["accepted"], false);
        assert_eq!(receipt["error"]["code"], "unsupported");
        assert_eq!(
            receipt["event_cursor"],
            main["receipts"].as_array().unwrap().last().unwrap()["event_cursor"]
        );
    }
}
