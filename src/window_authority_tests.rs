use super::*;
use crate::window_plan::{plan_window, plan_window_with, PlanWindowPayload};

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    refs: Vec<ArtifactRef>,
    payload: PlanWindowPayload,
    source: ArtifactRef,
    serial: u64,
}
impl Fixture {
    fn new(total: usize) -> Self {
        Self::with_gap(total, 1)
    }
    /// `total` narrator sentences of one block, `gap` bytes apart (0: contiguous spans).
    fn with_gap(total: usize, gap: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let mut refs = vec![];
        let pieces = (0..total)
            .map(|i| format!("Élodie {i} 😀."))
            .collect::<Vec<_>>();
        let text = pieces.join(&" ".repeat(gap));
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
            json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored.txt","media_type":"text/plain","language":"fr","content":bytes}),
        );
        let raw = put(
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":bytes,"language":"fr","blocks":[{"block_id":"b","text":text,"source_range":{"start":0,"end":text.len()}}]}),
        );
        let reading = put(
            json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"fr","chapters":[{"chapter_id":"c","title":"Synthetic","block_ids":["b"]}],"blocks":[{"block_id":"b","role":"narration","text":text,"source_ranges":[{"start":0,"end":text.len()}]}],"source_map":[{"block_id":"b","reading_range":{"start":0,"end":text.len()},"raw_block_id":"b","raw_range":{"start":0,"end":text.len()}}]}),
        );
        let mut start = 0;
        let spans=pieces.iter().enumerate().map(|(i,t)|{let row=json!({"span_id":format!("s{i}"),"block_id":"b","kind":"narration","range":{"start":start,"end":start+t.len()}});start+=t.len()+gap;row}).collect::<Vec<_>>();
        let segmentation = put(
            json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c","spans":spans}),
        );
        let cast = put(
            json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":null}),
        );
        let attribution = put(
            json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":(0..total).map(|i|json!({"span_id":format!("s{i}"),"speaker_kind":"narrator","confidence":1,"alternatives":[]})).collect::<Vec<_>>()}),
        );
        let library = put(
            json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"fixture","preset_id":"one","language":"fr","model_assets":[]},{"voice_id":"v2","engine_id":"fixture","preset_id":"two","language":"fr","model_assets":[]}]}),
        );
        let voice_assignment = put(
            json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"voice_library":library,"cast_candidates":cast,"narrator_voice_id":"v1","assignments":[]}),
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
            dir,
            store,
            conductor,
            refs,
            payload,
            source,
            serial: 0,
        };
        f.ok("open_book",json!({"source_snapshot":f.source,"profile":{"profile_id":"fixture","adapter_id":"whisperbook-voice","adapter_version":"1.1.0","model_assets":[],"settings":{}},"input_artifacts":f.refs}));
        f.ok("accept_artifacts",json!({"artifacts":[f.payload.reading_book,f.payload.segmentation,f.payload.attribution,f.payload.voice_assignment],"input_artifacts":f.refs}));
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
    fn inventory(&self) -> Vec<ArtifactRef> {
        let mut refs = self.refs.clone();
        for e in std::fs::read_dir(self.store.root().join("objects")).unwrap() {
            let data = std::fs::read(e.unwrap().path()).unwrap();
            if let Ok(v) = serde_json::from_slice::<Value>(&data) {
                if let Ok(r) = crate::artifact::reference(&v) {
                    if !refs.contains(&r) {
                        refs.push(r);
                    }
                }
            }
        }
        refs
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
    fn passage_fragment(&mut self) -> ArtifactRef {
        let p = self.payload.clone();
        let docs = [
            &p.reading_book,
            &p.segmentation,
            &p.attribution,
            &p.voice_assignment,
        ]
        .map(|r| self.store.json(r, &self.refs).unwrap());
        let out = plan_window_with(&p, &docs[0], &docs[1], &docs[2], &docs[3], true).unwrap();
        let r = self.put(out.script.clone());
        self.put(out.fragment(&r))
    }
    fn adopt(&mut self, r: ArtifactRef) -> CommandReceipt {
        self.ok(
            "adopt_script_fragment",
            json!({"fragment":r,"input_artifacts":self.inventory()}),
        )
    }
    fn page(&self, collection: &str, max_items: usize) -> Value {
        self.conductor
            .page(PageQuery {
                book_id: "book".into(),
                revision: self.state().revision,
                collection: collection.into(),
                chapter_id: None,
                cursor: None,
                anchor_logical_utterance_id: None,
                max_items,
                max_bytes: 131072,
            })
            .unwrap()
    }
    fn restart(&mut self) {
        self.conductor =
            Conductor::open_with_store(self.dir.path().join("book.db"), self.store.clone())
                .unwrap();
    }
    fn prepare_take(&mut self, index: usize) -> ArtifactRef {
        let s = self.state();
        let u = &s.utterances[index];
        let script = windows::effective(&s, u).unwrap().clone();
        let doc = self
            .store
            .json(&script, std::slice::from_ref(&script))
            .unwrap();
        let base = doc["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["utterance_id"] == u.script_utterance_id)
            .unwrap()["range"]["start"]
            .as_u64()
            .unwrap();
        let map=self.put(json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script,"utterance_id":u.script_utterance_id,"engine_text":u.text,"realization_version":"fixture","segments":[{"reading_range":{"start":base,"end":base+u.text.len()as u64},"engine_range":{"start":0,"end":u.text.len()}}]}));
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script,"realized_text_map":map,"utterance_id":u.script_utterance_id,"engine_text":u.text,"voice_id":u.voice_id,"engine_id":u.voice_binding["engine_id"],"preset_id":u.voice_binding["preset_id"],"language":"fr","model_assets":[],"settings":{"sample_rate":16000},"variant_id":u.variant_id});
        let key = render_key(&render, &s.profile).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let render = self.put(render);
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[render],"input_artifacts":self.inventory()}),
        );
        let audio = vec![0u8; 200];
        let ar = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 1,
            sha256: crate::artifact::digest(&audio),
            media_type: "audio/pcm".into(),
            byte_length: 200,
        };
        self.store.write(&ar, &audio).unwrap();
        self.refs.push(ar.clone());
        let take=self.put(json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":ar,"take_id":format!("take-{}",self.serial),"sample_rate":16000,"channels":1,"sample_frames":100,"encoding":"pcm_s16le","variant_id":u.variant_id}));
        self.ok("adopt_take",json!({"logical_utterance_id":u.logical_utterance_id,"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Authored silence tests authority semantics only"},"input_artifacts":self.inventory()}));
        take
    }
}

#[test]
fn windows_arrive_out_of_order_preserve_gaps_restart_and_exact_duplicate_receipts() {
    let mut f = Fixture::new(5);
    let tail = f.fragment(4, 1);
    let r = f.adopt(tail.clone());
    assert_eq!(r.result["accepted_through"], 0);
    assert_eq!(r.result["coverage_complete"], false);
    assert_eq!(f.page("chapters", 64)["items"][0]["ready"], false);
    assert_eq!(
        f.conductor.observe("book", 0).unwrap_err().code(),
        "unsupported_window_reader"
    );
    assert_eq!(
        f.conductor.work("book").unwrap_err().code(),
        "unsupported_window_reader"
    );
    let duplicate = f.adopt(tail);
    assert_eq!(duplicate.result["added_utterance_count"], 0);
    let prefix = f.fragment(0, 2);
    let cmd = f.command(
        "adopt_script_fragment",
        json!({"fragment":prefix,"input_artifacts":f.inventory()}),
    );
    let original = f.conductor.command(cmd.clone()).unwrap();
    let retry = f.conductor.command(cmd).unwrap();
    assert_eq!(
        serde_json::to_value(&original).unwrap(),
        serde_json::to_value(retry).unwrap()
    );
    assert_eq!(original.result["accepted_through"], 2);
    f.restart();
    let work = f.page("work", 64);
    assert_eq!(work["items"].as_array().unwrap().len(), 3);
    let scripts = work["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["payload"]["script"].clone())
        .collect::<Vec<_>>();
    assert_eq!(scripts[0], scripts[1]);
    assert_ne!(scripts[1], scripts[2]);
    let before = serde_json::to_value(f.state()).unwrap();
    let overlap = f.fragment(1, 2);
    let rejected = f.send(
        "adopt_script_fragment",
        json!({"fragment":overlap,"input_artifacts":f.inventory()}),
    );
    assert!(!rejected.accepted);
    assert_eq!(rejected.error.unwrap()["code"], "conflict");
    assert_eq!(serde_json::to_value(f.state()).unwrap(), before);
    let middle = f.fragment(2, 2);
    assert_eq!(f.adopt(middle).result["coverage_complete"], true);
    assert_eq!(
        f.page("utterances", 64)["items"].as_array().unwrap().len(),
        5
    );
}

#[test]
fn window_takes_heard_corrections_and_live_playback_survive_later_windows() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 2);
    f.adopt(first);
    let take = f.prepare_take(0);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    f.ok("set_playback", json!({"intent":"playing"}));
    let playing = f.state().playback.active_take.clone();
    let next = f.fragment(4, 1);
    f.adopt(next);
    assert_eq!(
        f.state().utterances[0].adopted_take.as_ref().unwrap().take,
        take
    );
    assert_eq!(
        serde_json::to_value(f.state().playback.active_take).unwrap(),
        serde_json::to_value(playing).unwrap()
    );
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
    );
    assert!(f.state().utterances[0].heard_complete);
    let s = f.state();
    let u = &s.utterances[0];
    f.ok("correct",json!({"correction":{"correction_id":"edit","logical_target_id":id,"kind":"text","value":"Bonjour.","anchor":{"source_snapshot":f.source,"range":u.range,"quote":u.original_text,"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    assert!(!f.state().utterances[0].heard_complete);
    assert!(!f.state().utterances[0].prior_takes.is_empty());
    let middle = f.fragment(2, 2);
    f.adopt(middle);
    assert_eq!(f.state().utterances[0].text, "Bonjour.");
    f.restart();
    f.ok("undo_correction", json!({"correction_id":"edit"}));
    assert_eq!(
        f.state().utterances[0].adopted_take.as_ref().unwrap().take,
        take
    );
    assert!(f.state().utterances[0].heard_complete);
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    assert_eq!(f.state().utterances[0].voice_id, "v2");
    assert!(!f.state().utterances[0].prior_takes.is_empty());
}

#[test]
fn automatic_playback_stops_inside_chapter_gap_but_explicit_far_seek_is_allowed() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 1);
    let tail = f.fragment(4, 1);
    f.adopt(first);
    f.adopt(tail);
    let a = f.prepare_take(0);
    let b = f.prepare_take(1);
    let first = f.state().utterances[0].logical_utterance_id.clone();
    let last = f.state().utterances[1].logical_utterance_id.clone();
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":first,"take":a,"start_frame":0,"end_frame":100}),
    );
    assert!(f.state().playback.logical_utterance_id.is_none());
    assert_eq!(f.state().pending_chapter_id.as_deref(), Some("c"));
    assert!(f.state().completed_through_chapter_id.is_none());
    f.restart();
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":last,"sample_frame":0}),
    );
    assert!(!f.state().utterances[1].heard_complete);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":last,"take":b,"start_frame":0,"end_frame":100}),
    );
    assert!(f.state().completed_through_chapter_id.is_none());
    assert!(!f.state().utterances[0].heard_ranges.is_empty());
    assert_eq!(
        f.conductor.head("book", &[3], 131072).unwrap()["contiguous_ready_utterances"],
        0
    );
}

/// Has every listed line heard from its first frame to its last, in order.
fn hear_through(f: &mut Fixture, lines: std::ops::Range<usize>) {
    for index in lines {
        let take = f.prepare_take(index);
        let id = f.state().utterances[index].logical_utterance_id.clone();
        f.ok(
            "record_playback",
            json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
        );
    }
}
fn head_says_ended(f: &Fixture) -> Option<Value> {
    f.conductor
        .head("book", &[3], 131072)
        .unwrap()
        .get("playback_ended")
        .cloned()
}

#[test]
fn a_window_book_heard_through_its_last_line_reports_playback_ended_in_the_head() {
    let mut f = Fixture::new(3);
    let whole = f.fragment(0, 3);
    assert_eq!(f.adopt(whole).result["coverage_complete"], true);
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(head_says_ended(&f), None);
    hear_through(&mut f, 0..2);
    assert_eq!(head_says_ended(&f), None, "one line is still to be heard");
    hear_through(&mut f, 2..3);
    assert!(f.state().playback.logical_utterance_id.is_none());
    assert_eq!(head_says_ended(&f), Some(json!(true)));
    f.restart();
    assert_eq!(head_says_ended(&f), Some(json!(true)));
    let first = f.state().utterances[0].logical_utterance_id.clone();
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":first,"sample_frame":0}),
    );
    assert_eq!(head_says_ended(&f), None, "the story is being heard again");
}

#[test]
fn a_window_chapter_with_text_still_to_plan_is_not_at_its_end() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 2);
    f.adopt(first);
    f.ok("set_playback", json!({"intent":"playing"}));
    hear_through(&mut f, 0..2);
    assert!(f.state().playback.logical_utterance_id.is_none());
    assert_eq!(
        head_says_ended(&f),
        None,
        "three more passages have no window yet"
    );
}

#[test]
fn a_window_book_with_a_later_chapter_still_to_come_is_not_at_its_end() {
    let mut f = Fixture::new(3);
    let mut reading = f
        .store
        .json(&f.payload.reading_book, &f.inventory())
        .unwrap();
    reading["chapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"chapter_id":"c2","title":"Second","block_ids":["b2"]}));
    reading["blocks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"block_id":"b2","text":"Élodie 3 😀.","role":"narration","source_ranges":[]}));
    let reading = f.put(reading);
    let mut segmentation = f
        .store
        .json(&f.payload.segmentation, &f.inventory())
        .unwrap();
    segmentation["reading_book"] = json!(reading);
    let segmentation = f.put(segmentation);
    let mut attribution = f
        .store
        .json(&f.payload.attribution, &f.inventory())
        .unwrap();
    attribution["reading_book"] = json!(reading);
    attribution["segmentation"] = json!(segmentation);
    let attribution = f.put(attribution);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading,segmentation,attribution],"input_artifacts":f.inventory()}),
    );
    f.payload.reading_book = reading;
    f.payload.segmentation = segmentation;
    f.payload.attribution = attribution;
    let first_chapter = f.fragment(0, 3);
    assert_eq!(f.adopt(first_chapter).result["coverage_complete"], true);
    f.ok("set_playback", json!({"intent":"playing"}));
    hear_through(&mut f, 0..3);
    assert!(f.state().playback.logical_utterance_id.is_none());
    assert_eq!(f.state().completed_through_chapter_id.as_deref(), Some("c"));
    assert_eq!(
        head_says_ended(&f),
        None,
        "the second chapter has no script yet"
    );
    f.ok("set_chapter_selection", json!({"chapter_ids":["c"]}));
    assert_eq!(
        head_says_ended(&f),
        Some(json!(true)),
        "with the second chapter left out, the first was the last"
    );
}

#[test]
fn bounded_receipt_is_full_cas_replay_and_late_publication_failure_rolls_back() {
    let mut f = Fixture::new(3);
    let c=f.command("set_conditions",json!({"network_allowed":false,"background_allowed":true,"thermal_state":"warm","power_connected":false}));
    let ack = f.conductor.command_bounded(c.clone(), 4096).unwrap();
    let r: ArtifactRef = decode(&ack["receipt_ref"]).unwrap();
    let stored = f.store.json(&r, std::slice::from_ref(&r)).unwrap();
    assert_eq!(
        stored["receipt"],
        serde_json::to_value(f.conductor.command(c.clone()).unwrap()).unwrap()
    );
    assert_eq!(ack, f.conductor.command_bounded(c, 4096).unwrap());
    let before = serde_json::to_value(f.state()).unwrap();
    let mut large=f.command("set_conditions",json!({"network_allowed":true,"background_allowed":true,"thermal_state":"hot","power_connected":true}));
    large.command_id = "é".repeat(5000);
    assert_eq!(
        f.conductor.command_bounded(large, 4096).unwrap_err().code(),
        "resource_exhausted"
    );
    assert_eq!(serde_json::to_value(f.state()).unwrap(), before);
    let blocked = f.dir.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    f.conductor.store = Some(Store::new(blocked));
    let c=f.command("set_conditions",json!({"network_allowed":true,"background_allowed":true,"thermal_state":"hot","power_connected":true}));
    assert!(f.conductor.command_bounded(c, 4096).is_err());
    assert_eq!(serde_json::to_value(f.state()).unwrap(), before);
}

#[test]
fn bounded_pages_reset_cursors_budget_real_final_unicode_row_and_publish_exact_cast() {
    let mut f = Fixture::new(5);
    let a = f.fragment(0, 2);
    f.adopt(a);
    let page = f.page("utterances", 1);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert!(page["has_more"].as_bool().unwrap());
    let cursor: PageCursor = decode(&page["next_cursor"]).unwrap();
    let query = PageQuery {
        book_id: "book".into(),
        revision: f.state().revision,
        collection: "utterances".into(),
        chapter_id: None,
        cursor: Some(cursor),
        anchor_logical_utterance_id: None,
        max_items: 64,
        max_bytes: 4096,
    };
    let last = f.conductor.page(query.clone()).unwrap();
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["has_more"], false);
    f.ok("set_conditions",json!({"network_allowed":false,"background_allowed":true,"thermal_state":"warm","power_connected":false}));
    assert_eq!(
        f.conductor.page(query).unwrap()["reset_reason"],
        "revision_changed"
    );
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    let cast: ArtifactRef = decode(&head["cast_snapshot_ref"]).unwrap();
    assert_eq!(
        f.store.json(&cast, std::slice::from_ref(&cast)).unwrap(),
        cast_snapshot(&f.state())
    );
    let mut s = f.state();
    s.characters.insert(
        "wide".into(),
        Character {
            logical_character_id: "wide".into(),
            aliases: vec!["é".repeat(2100)],
            voice_id: None,
            anchors: vec![],
        },
    );
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&s).unwrap()],
        )
        .unwrap();
    let p = f.page("characters", 64);
    let exact = crate::artifact::canonical(&json!({"ok":true,"result":p}))
        .unwrap()
        .len();
    assert!((4096..=131072).contains(&exact));
    let mut speculative = p.clone();
    speculative["has_more"] = json!(true);
    speculative["next_cursor"] = json!({"book_id":"book","revision":s.revision,"collection":"characters","chapter_id":null,"offset":1});
    assert!(
        crate::artifact::canonical(&json!({"ok":true,"result":speculative}))
            .unwrap()
            .len()
            > exact
    );
    let q = PageQuery {
        book_id: "book".into(),
        revision: s.revision,
        collection: "characters".into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: None,
        max_items: 64,
        max_bytes: exact,
    };
    assert_eq!(f.conductor.page(q).unwrap()["has_more"], false);
}

#[test]
fn malformed_inputs_late_voice_failure_and_changed_basis_leave_current_state_atomic() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 2);
    f.adopt(first);
    let tail = f.fragment(4, 1);
    let before = serde_json::to_value(f.state()).unwrap();
    let mut manifest = f.store.json(&tail, &f.inventory()).unwrap();
    manifest["inputs"]["segmentation"] = json!(f.payload.voice_assignment);
    let bad = f.put(manifest);
    let r = f.send(
        "adopt_script_fragment",
        json!({"fragment":bad,"input_artifacts":f.inventory()}),
    );
    assert!(!r.accepted);
    assert_eq!(r.error.unwrap()["code"], "invalid_input");
    assert_eq!(serde_json::to_value(f.state()).unwrap(), before);
    let mut assignment = f
        .store
        .json(&f.payload.voice_assignment, &f.inventory())
        .unwrap();
    assignment["narrator_voice_id"] = json!("absent");
    let assignment = f.put(assignment);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[assignment],"input_artifacts":f.inventory()}),
    );
    assert_eq!(f.page("utterances", 64)["items"], json!([]));
    let state = serde_json::to_value(f.state()).unwrap();
    let stale = f.send(
        "adopt_script_fragment",
        json!({"fragment":tail,"input_artifacts":f.inventory()}),
    );
    assert!(!stale.accepted);
    assert_eq!(stale.error.unwrap()["code"], "conflict");
    assert_eq!(serde_json::to_value(f.state()).unwrap(), state);
    f.payload.voice_assignment = assignment;
    let bad_voice = f.fragment(2, 2);
    let rejected = f.send(
        "adopt_script_fragment",
        json!({"fragment":bad_voice,"input_artifacts":f.inventory()}),
    );
    assert!(!rejected.accepted);
    assert!(rejected.error.unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("unknown_voice"));
    assert_eq!(serde_json::to_value(f.state()).unwrap(), state);
}

#[test]
fn changed_planning_inputs_reconcile_in_dependency_order_and_retain_historical_takes() {
    for reverse in [false, true] {
        let mut f = Fixture::new(5);
        let initial = f.fragment(0, 2);
        f.adopt(initial);
        let take = f.prepare_take(0);
        let mut segmentation = f
            .store
            .json(&f.payload.segmentation, &f.inventory())
            .unwrap();
        segmentation["spans"][0]["span_id"] = json!("replacement");
        let segmentation = f.put(segmentation);
        let mut attribution = f
            .store
            .json(&f.payload.attribution, &f.inventory())
            .unwrap();
        attribution["segmentation"] = json!(segmentation);
        attribution["decisions"][0]["span_id"] = json!("replacement");
        let attribution = f.put(attribution);
        let artifacts = if reverse {
            vec![attribution.clone(), segmentation.clone()]
        } else {
            vec![segmentation.clone(), attribution.clone()]
        };
        f.ok(
            "accept_artifacts",
            json!({"artifacts":artifacts,"input_artifacts":f.inventory()}),
        );
        assert_eq!(f.page("utterances", 64)["items"], json!([]));
        f.payload.segmentation = segmentation;
        f.payload.attribution = attribution;
        let tail = f.fragment(4, 1);
        f.adopt(tail);
        assert_eq!(
            f.page("utterances", 64)["items"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            f.state().utterances[0].adopted_take.as_ref().unwrap().take,
            take
        );
        let prefix = f.fragment(0, 2);
        f.adopt(prefix);
        assert_eq!(
            f.state().utterances[0].adopted_take.as_ref().unwrap().take,
            take
        );
    }
}

#[test]
fn known_inner_scripts_and_whole_replacements_are_unsupported_and_legacy_oracles_survive() {
    for grants_only in [false, true] {
        let mut f = Fixture::new(3);
        let fragment = f.fragment(0, 1);
        let doc = f.store.json(&fragment, &f.inventory()).unwrap();
        let script: ArtifactRef = decode(&doc["script"]).unwrap();
        if !grants_only {
            f.ok(
                "accept_artifacts",
                json!({"artifacts":[fragment],"input_artifacts":f.inventory()}),
            );
        }
        let r = f.send(
            "accept_artifacts",
            json!({"artifacts":[script],"input_artifacts":f.inventory()}),
        );
        assert!(!r.accepted);
        assert_eq!(r.error.unwrap()["code"], "unsupported");
        f.adopt(fragment);
        let full = f.fragment(0, 3);
        let full_doc = f.store.json(&full, &f.inventory()).unwrap();
        let script: ArtifactRef = decode(&full_doc["script"]).unwrap();
        let r = f.send(
            "accept_artifacts",
            json!({"artifacts":[script],"input_artifacts":f.inventory()}),
        );
        assert!(!r.accepted);
        assert_eq!(r.error.unwrap()["code"], "unsupported");
    }
}

#[test]
fn event_pages_are_bounded_expiry_scope_and_oversized_indivisible_rows_are_explicit() {
    let mut f = Fixture::new(3);
    let mut q = PageQuery {
        book_id: "book".into(),
        revision: f.state().revision,
        collection: "events".into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: None,
        max_items: 1,
        max_bytes: 4096,
    };
    let p = f.conductor.page(q.clone()).unwrap();
    assert_eq!(p["items"].as_array().unwrap().len(), 1);
    assert_eq!(p["has_more"], true);
    let expired: PageCursor = decode(&p["next_cursor"]).unwrap();
    f.ok("compact_events", json!({"through_cursor":2}));
    q.revision = f.state().revision;
    let mut expired = expired;
    expired.revision = q.revision;
    q.cursor = Some(expired);
    assert_eq!(
        f.conductor.page(q.clone()).unwrap()["reset_reason"],
        "events_compacted"
    );
    q.cursor.as_mut().unwrap().book_id = "other".into();
    assert_eq!(f.conductor.page(q).unwrap_err().code(), "invalid_cursor");
    let mut s = f.state();
    s.characters.insert(
        "giant".into(),
        Character {
            logical_character_id: "giant".into(),
            aliases: vec!["😀".repeat(40000)],
            voice_id: None,
            anchors: vec![],
        },
    );
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&s).unwrap()],
        )
        .unwrap();
    let q = PageQuery {
        book_id: "book".into(),
        revision: s.revision,
        collection: "characters".into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: None,
        max_items: 64,
        max_bytes: 131072,
    };
    assert_eq!(
        f.conductor.page(q).unwrap_err().code(),
        "resource_exhausted"
    );
}

#[test]
fn invalidated_current_window_does_not_count_a_later_ready_chapter_as_contiguous() {
    let mut f = Fixture::new(3);
    let first = f.fragment(0, 1);
    f.adopt(first);
    f.prepare_take(0);
    let mut s = f.state();
    let mut later = s.utterances[0].clone();
    later.logical_utterance_id = "later".into();
    later.chapter_id = "c2".into();
    later.block_id = "b2".into();
    let reading = s.reading_tree_mut().unwrap();
    reading["chapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"chapter_id":"c2","title":"Later","block_ids":["b2"]}));
    reading["blocks"].as_array_mut().unwrap().push(
        json!({"block_id":"b2","text":later.original_text,"role":"narration","source_ranges":[]}),
    );
    s.utterances.push(later);
    s.windows
        .as_mut()
        .unwrap()
        .chapters
        .get_mut("c")
        .unwrap()
        .active = false;
    // The altered reading is stored inline, as an earlier version stored a
    // reading: it is not the bytes the store holds for `reading_book`.
    let mut stored = serde_json::to_value(&s).unwrap();
    stored["reading"] = (*s.reading_tree().unwrap()).clone();
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&stored).unwrap()],
        )
        .unwrap();
    assert_eq!(
        f.conductor.head("book", &[3], 131072).unwrap()["contiguous_ready_utterances"],
        0
    );
}

#[test]
fn later_chapter_assignment_and_fragment_preserve_earlier_coverage_and_take() {
    let mut f = Fixture::new(5);
    let mut reading = f
        .store
        .json(&f.payload.reading_book, &f.inventory())
        .unwrap();
    reading["chapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"chapter_id":"c2","title":"Second","block_ids":["b2"]}));
    reading["blocks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"block_id":"b2","text":"Élodie 4 😀.","role":"narration","source_ranges":[]}));
    let reading = f.put(reading);
    let mut segmentation = f
        .store
        .json(&f.payload.segmentation, &f.inventory())
        .unwrap();
    segmentation["reading_book"] = json!(reading);
    let segmentation = f.put(segmentation);
    let mut attribution = f
        .store
        .json(&f.payload.attribution, &f.inventory())
        .unwrap();
    attribution["reading_book"] = json!(reading);
    attribution["segmentation"] = json!(segmentation);
    let attribution = f.put(attribution);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading,segmentation,attribution],"input_artifacts":f.inventory()}),
    );
    f.payload.reading_book = reading.clone();
    f.payload.segmentation = segmentation;
    f.payload.attribution = attribution;
    let first = f.fragment(0, 2);
    f.adopt(first);
    let take = f.prepare_take(0);
    let base_doc = cast_snapshot(&f.state());
    let base = f.put(base_doc);
    let cast=f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":base}));
    let segmentation=f.put(json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c2","spans":[{"span_id":"later","block_id":"b2","kind":"narration","range":{"start":0,"end":"Élodie 4 😀.".len()}}]}));
    let attribution=f.put(json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":[{"span_id":"later","speaker_kind":"narrator","confidence":1,"alternatives":[]}]}));
    let mut voices = f
        .store
        .json(&f.payload.voice_assignment, &f.inventory())
        .unwrap();
    voices["cast_candidates"] = json!(cast);
    let voices = f.put(voices);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[segmentation,attribution,cast,voices],"input_artifacts":f.inventory()}),
    );
    assert!(f.state().windows.as_ref().unwrap().chapters["c"].active);
    assert_eq!(
        f.page("utterances", 64)["items"].as_array().unwrap().len(),
        2
    );
    f.payload.segmentation = segmentation;
    f.payload.attribution = attribution;
    f.payload.voice_assignment = voices;
    let second = f.fragment(0, 1);
    f.adopt(second);
    assert!(f.state().windows.as_ref().unwrap().chapters["c"].active);
    assert_eq!(
        f.state().windows.as_ref().unwrap().chapters["c"].frontier(),
        2
    );
    assert_eq!(
        f.page("utterances", 64)["items"].as_array().unwrap().len(),
        3
    );
    assert_eq!(
        f.state().utterances[0].adopted_take.as_ref().unwrap().take,
        take
    );
}

#[test]
fn bounded_work_keeps_requested_scope_and_rejects_unknown_required_features() {
    let mut f = Fixture::new(3);
    let first = f.fragment(0, 3);
    f.adopt(first);
    let id = f.state().utterances[1].logical_utterance_id.clone();
    f.ok("request_work",json!({"scope":{"chapter_ids":[],"utterance_ids":[id]},"required_features":[crate::protocol::WINDOW_FEATURE]}));
    let work = f.page("work", 64);
    assert_eq!(work["items"].as_array().unwrap().len(), 1);
    assert_eq!(work["items"][0]["logical_utterance_id"], id);
    let before = serde_json::to_value(f.state()).unwrap();
    let r=f.send("request_work",json!({"scope":{"chapter_ids":[],"utterance_ids":[]},"required_features":["conductor.unknown.v9"]}));
    assert!(!r.accepted);
    assert_eq!(r.error.unwrap()["code"], "unsupported");
    assert_eq!(serde_json::to_value(f.state()).unwrap(), before);
}

#[test]
fn head_planning_locator_keeps_exact_gap_after_restart_and_clears_on_seek_or_resume() {
    let mut f = Fixture::new(3);
    let prefix = f.fragment(0, 1);
    let tail = f.fragment(2, 1);
    f.adopt(prefix);
    f.adopt(tail);
    let first = f.prepare_take(0);
    let last = f.prepare_take(1);
    let first_id = f.state().utterances[0].logical_utterance_id.clone();
    let last_id = f.state().utterances[1].logical_utterance_id.clone();
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":first_id,"take":first,"start_frame":0,"end_frame":100}),
    );
    f.restart();
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    assert!(head["playback_locator"].is_null());
    assert_eq!(
        head["planning_locator"],
        json!({"chapter_id":"c","ordinal":1})
    );
    assert_eq!(head["contiguous_ready_utterances"], 0);
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":last_id,"sample_frame":0}),
    );
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    assert!(head["planning_locator"].is_null());
    assert_eq!(head["playback_locator"]["ordinal"], 2);
    assert!(!f.state().utterances[1].heard_complete);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":last_id,"take":last,"start_frame":0,"end_frame":100}),
    );
    f.restart();
    assert_eq!(
        f.conductor.head("book", &[3], 4096).unwrap()["planning_locator"],
        json!({"chapter_id":"c","ordinal":1})
    );
    let gap = f.fragment(1, 1);
    f.adopt(gap);
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    assert!(head["planning_locator"].is_null());
    assert_eq!(head["playback_locator"]["ordinal"], 1);
    assert!(!f.state().utterances[1].heard_complete);
}

#[test]
fn head_planning_locator_reports_selected_pending_legacy_chapter_and_filters_removed_intent() {
    let mut f = Fixture::new(3);
    f.restart();
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    assert_eq!(head["script_mode"], "whole");
    assert_eq!(
        head["planning_locator"],
        json!({"chapter_id":"c","ordinal":0})
    );
    f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    assert!(f.conductor.head("book", &[3], 4096).unwrap()["planning_locator"].is_null());
    f.ok("set_chapter_selection", json!({"chapter_ids":["c"]}));
    let mut s = f.state();
    s.pending_chapter_id = Some("removed".into());
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&s).unwrap()],
        )
        .unwrap();
    assert!(f.conductor.head("book", &[3], 4096).unwrap()["planning_locator"].is_null());
}

#[test]
fn head_planning_locator_drops_invalidated_basis_ordinal_and_uses_pending_zero() {
    let mut f = Fixture::new(3);
    let prefix = f.fragment(0, 1);
    let tail = f.fragment(2, 1);
    f.adopt(prefix);
    f.adopt(tail);
    let take = f.prepare_take(0);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
    );
    let mut s = f.state();
    assert_eq!(s.windows.as_ref().unwrap().waiting.as_ref().unwrap().1, 1);
    s.windows
        .as_mut()
        .unwrap()
        .chapters
        .get_mut("c")
        .unwrap()
        .active = false;
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&s).unwrap()],
        )
        .unwrap();
    f.restart();
    assert_eq!(
        f.conductor.head("book", &[3], 4096).unwrap()["planning_locator"],
        json!({"chapter_id":"c","ordinal":0})
    );
    let mut s = f.state();
    s.pending_chapter_id = None;
    f.conductor
        .conn
        .execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [serde_json::to_string(&s).unwrap()],
        )
        .unwrap();
    assert!(f.conductor.head("book", &[3], 4096).unwrap()["planning_locator"].is_null());
}

#[test]
fn head_planning_locator_keeps_gap_after_far_seek_instead_of_prefix_frontier() {
    let mut f = Fixture::new(8);
    let prefix = f.fragment(0, 1);
    let far = f.fragment(4, 1);
    f.adopt(prefix);
    f.adopt(far);
    let take = f.prepare_take(1);
    let id = f.state().utterances[1].logical_utterance_id.clone();
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":id,"sample_frame":0}),
    );
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
    );
    f.restart();
    assert_eq!(
        f.state().windows.as_ref().unwrap().chapters["c"].frontier(),
        1
    );
    let head = f.conductor.head("book", &[3], 4096).unwrap();
    assert!(head["playback_locator"].is_null());
    assert_eq!(
        head["planning_locator"],
        json!({"chapter_id":"c","ordinal":5})
    );
    assert!(!f.state().utterances[0].heard_complete);
}

#[test]
fn accept_artifacts_verifies_shared_planning_graph_once_and_reuses_duplicate_roots() {
    let mut f = Fixture::new(5);
    crate::artifact::take_read_counts();
    let roots = vec![
        f.payload.attribution.clone(),
        f.payload.voice_assignment.clone(),
        f.payload.segmentation.clone(),
        f.payload.attribution.clone(),
    ];
    f.ok(
        "accept_artifacts",
        json!({"artifacts":roots,"input_artifacts":f.inventory()}),
    );
    let reads = crate::artifact::take_read_counts();
    assert!(!reads.is_empty());
    for (r, count) in reads {
        assert_eq!(count, 1, "{}", r.schema_id);
    }
}

#[test]
fn accept_artifacts_late_semantic_failure_preserves_exact_state_receipt_and_replay() {
    let mut f = Fixture::new(5);
    let p:crate::planner::PlanPayload=decode(&json!({"reading_book":f.payload.reading_book,"segmentation":f.payload.segmentation,"attribution":f.payload.attribution,"voice_assignment":f.payload.voice_assignment})).unwrap();
    let docs = [
        &p.reading_book,
        &p.segmentation,
        &p.attribution,
        &p.voice_assignment,
    ]
    .map(|r| f.store.json(r, &f.inventory()).unwrap());
    let script = crate::planner::plan(&p, &docs[0], &docs[1], &docs[2], &docs[3]).unwrap();
    let good = f.put(script.clone());
    let mut bad = script;
    bad["utterances"][0]["voice_id"] = json!("missing");
    let bad = f.put(bad);
    let before = f.state();
    let raw_before = serde_json::to_string(&before).unwrap();
    let cmd = f.command(
        "accept_artifacts",
        json!({"artifacts":[good,bad],"input_artifacts":f.inventory()}),
    );
    let receipt = f.conductor.command(cmd.clone()).unwrap();
    assert!(!receipt.accepted);
    assert_eq!(serde_json::to_string(&f.state()).unwrap(), raw_before);
    let expected = CommandReceipt {
        schema_version: 1,
        command_id: cmd.command_id.clone(),
        book_id: cmd.book_id.clone(),
        accepted: false,
        revision: before.revision,
        event_cursor: before.event_cursor,
        result: Value::Null,
        error: Some(
            Error::domain(
                "unknown_voice",
                "voice ID must select one immutable library entry",
            )
            .json(),
        ),
    };
    assert_eq!(
        serde_json::to_string(&receipt).unwrap(),
        serde_json::to_string(&expected).unwrap()
    );
    crate::artifact::take_read_counts();
    assert_eq!(
        serde_json::to_string(&f.conductor.command(cmd).unwrap()).unwrap(),
        serde_json::to_string(&receipt).unwrap()
    );
    assert!(crate::artifact::take_read_counts().is_empty());
    let source = f.state().source_text.unwrap();
    std::fs::write(
        f.store.root().join("objects").join(&source.sha256),
        b"mutated shared dependency",
    )
    .unwrap();
    let before = serde_json::to_string(&f.state()).unwrap();
    let rejected = f.send(
        "accept_artifacts",
        json!({"artifacts":[f.payload.segmentation],"input_artifacts":f.inventory()}),
    );
    assert!(!rejected.accepted);
    assert_eq!(rejected.error.unwrap()["code"], "integrity_failure");
    assert_eq!(serde_json::to_string(&f.state()).unwrap(), before);
}

#[test]
fn nonanchored_page_bytes_match_frozen_core_1_1_2() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    f.adopt(fragment);
    let first = f.page("utterances", 1);
    let full = f.page("utterances", 64);
    let stale = f
        .conductor
        .page(PageQuery {
            book_id: "book".into(),
            revision: f.state().revision - 1,
            collection: "utterances".into(),
            chapter_id: None,
            cursor: None,
            anchor_logical_utterance_id: None,
            max_items: 64,
            max_bytes: 131072,
        })
        .unwrap();
    for (value, expected) in [first, full, stale].into_iter().zip([
        "dd4725d2209115f4bbf596cafab6df7576c3f09abf846c6b87c271b3cf3e2241",
        "b944710f002a202ebbab3187dcfedded1bcfa8a9250716aa028c6aefaa8c9c80",
        "62eb02d562c29da740d8973966f35acd8cbc754d55919edde16a8fc4ec3f7b48",
    ]) {
        assert_eq!(
            crate::artifact::digest(
                &crate::artifact::canonical(&json!({"ok":true,"result":value})).unwrap()
            ),
            expected
        );
    }
}

fn anchor_query(f: &Fixture, id: &str) -> PageQuery {
    PageQuery {
        book_id: "book".into(),
        revision: f.state().revision,
        collection: "utterances".into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: Some(id.into()),
        max_items: 64,
        max_bytes: 131072,
    }
}

#[test]
fn anchored_page_returns_exact_current_row_across_gaps_and_resumes_with_normal_cursor() {
    let mut f = Fixture::new(8);
    let prefix = f.fragment(0, 2);
    let far = f.fragment(5, 2);
    f.adopt(prefix);
    f.adopt(far);
    let id = f.state().utterances[2].logical_utterance_id.clone();
    let mut q = anchor_query(&f, &id);
    q.max_items = 1;
    let first = f.conductor.page(q.clone()).unwrap();
    assert_eq!(first["items"][0]["utterance"]["logical_utterance_id"], id);
    assert_eq!(first["items"][0]["ordinal"], 5);
    assert_eq!(
        first["resolved_cursor"],
        json!({"book_id":"book","revision":q.revision,"collection":"utterances","chapter_id":null,"offset":2})
    );
    assert_eq!(first["next_cursor"]["offset"], 3);
    q.anchor_logical_utterance_id = None;
    q.cursor = Some(decode(&first["next_cursor"]).unwrap());
    let next = f.conductor.page(q).unwrap();
    assert_eq!(next["items"][0]["ordinal"], 6);
    assert!(next.get("resolved_cursor").is_none());
    assert_eq!(next["has_more"], false);
    f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    let page = f.conductor.page(anchor_query(&f, &id)).unwrap();
    assert_eq!(page["items"][0]["utterance"]["included"], false);
    assert_eq!(page["resolved_cursor"]["offset"], 2);
}

#[test]
fn anchored_page_cursor_uses_requested_chapter_filter_instead_of_global_or_canonical_offset() {
    let mut f = Fixture::new(5);
    let mut reading = f
        .store
        .json(&f.payload.reading_book, &f.inventory())
        .unwrap();
    let last = "Élodie 4 😀.";
    let start = reading["blocks"][0]["text"]
        .as_str()
        .unwrap()
        .rfind(last)
        .unwrap();
    reading["chapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"chapter_id":"c2","title":"Later","block_ids":["b2"]}));
    reading["blocks"].as_array_mut().unwrap().push(json!({"block_id":"b2","text":last,"role":"narration","source_ranges":[{"start":start,"end":start+last.len()}]}));
    reading["source_map"].as_array_mut().unwrap().push(json!({"block_id":"b2","reading_range":{"start":0,"end":last.len()},"raw_block_id":"b","raw_range":{"start":start,"end":start+last.len()}}));
    let reading = f.put(reading);
    let mut segmentation = f
        .store
        .json(&f.payload.segmentation, &f.inventory())
        .unwrap();
    segmentation["reading_book"] = json!(reading);
    let segmentation = f.put(segmentation);
    let mut attribution = f
        .store
        .json(&f.payload.attribution, &f.inventory())
        .unwrap();
    attribution["reading_book"] = json!(reading);
    attribution["segmentation"] = json!(segmentation);
    let cast = attribution["cast_candidates"].clone();
    let attribution = f.put(attribution);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading,segmentation,attribution],"input_artifacts":f.inventory()}),
    );
    f.payload.reading_book = reading.clone();
    f.payload.segmentation = segmentation;
    f.payload.attribution = attribution;
    let first = f.fragment(0, 2);
    f.adopt(first);
    let segmentation=f.put(json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c2","spans":[{"span_id":"later","block_id":"b2","range":{"start":0,"end":last.len()},"kind":"narration"}]}));
    let attribution=f.put(json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":[{"span_id":"later","speaker_kind":"narrator","confidence":1,"alternatives":[]}]}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[segmentation,attribution],"input_artifacts":f.inventory()}),
    );
    f.payload.segmentation = segmentation;
    f.payload.attribution = attribution;
    let second = f.fragment(0, 1);
    f.adopt(second);
    let id = f.state().utterances[2].logical_utterance_id.clone();
    let q = anchor_query(&f, &id);
    assert_eq!(
        f.conductor.page(q.clone()).unwrap()["resolved_cursor"]["offset"],
        2
    );
    let mut filtered = q.clone();
    filtered.chapter_id = Some("c2".into());
    let result = f.conductor.page(filtered).unwrap();
    assert_eq!(result["resolved_cursor"]["offset"], 0);
    assert_eq!(result["resolved_cursor"]["chapter_id"], "c2");
    assert_eq!(result["items"][0]["ordinal"], 0);
    let mut outside = q;
    outside.chapter_id = Some("c".into());
    let reset = f.conductor.page(outside).unwrap();
    assert_eq!(reset["reset_reason"], "anchor_missing");
    assert!(reset.get("resolved_cursor").is_none());
}

#[test]
fn anchored_page_missing_obsolete_crossbook_and_stale_revision_are_explicit_resets() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 2);
    f.adopt(fragment);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    let mut missing = anchor_query(&f, "not-present");
    let reset = f.conductor.page(missing.clone()).unwrap();
    assert_eq!(reset["reset_reason"], "anchor_missing");
    assert_eq!(reset["items"], json!([]));
    assert_eq!(reset["has_more"], false);
    assert!(reset["next_cursor"].is_null());
    assert!(reset.get("resolved_cursor").is_none());
    missing.revision -= 1;
    let reset = f.conductor.page(missing).unwrap();
    assert_eq!(reset["reset_reason"], "revision_changed");
    assert!(reset.get("resolved_cursor").is_none());
    let profile = f.state().profile;
    let receipt=f.conductor.command(BookCommand{command_id:"other-book-open".into(),book_id:"other".into(),expected_revision:0,command_type:"open_book".into(),payload:json!({"source_snapshot":f.source,"profile":profile,"input_artifacts":f.inventory()})}).unwrap();
    assert!(receipt.accepted);
    let mut other = anchor_query(&f, &id);
    other.book_id = "other".into();
    other.revision = receipt.revision;
    assert_eq!(
        f.conductor.page(other).unwrap()["reset_reason"],
        "anchor_missing"
    );
    let mut reading = f
        .store
        .json(&f.payload.reading_book, &f.inventory())
        .unwrap();
    reading["chapters"][0]["title"] = json!("Explicit new basis");
    let reading = f.put(reading);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading],"input_artifacts":f.inventory()}),
    );
    assert_eq!(
        f.conductor.page(anchor_query(&f, &id)).unwrap()["reset_reason"],
        "anchor_missing"
    );
}

#[test]
fn anchored_page_rejects_wrong_collection_cursor_empty_null_and_unknown_scope() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 1);
    f.adopt(fragment);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    let q = anchor_query(&f, &id);
    let mut wrong = q.clone();
    wrong.collection = "readiness".into();
    assert_eq!(f.conductor.page(wrong).unwrap_err().code(), "invalid_page");
    let mut both = q.clone();
    both.cursor = Some(PageCursor {
        book_id: "book".into(),
        revision: q.revision,
        collection: "utterances".into(),
        chapter_id: None,
        offset: 0,
    });
    assert_eq!(f.conductor.page(both).unwrap_err().code(), "invalid_page");
    let mut empty = q.clone();
    empty.anchor_logical_utterance_id = Some(String::new());
    assert_eq!(f.conductor.page(empty).unwrap_err().code(), "invalid_page");
    let mut unknown = q;
    unknown.book_id = "missing-book".into();
    assert_eq!(
        f.conductor.page(unknown).unwrap_err().code(),
        "book_not_found"
    );
    let request = json!({"schema_version":1,"action":"page","book_id":"book","revision":f.state().revision,"collection":"utterances","anchor_logical_utterance_id":null});
    assert_eq!(
        crate::ffi::dispatch(f.dir.path().join("book.db").to_str().unwrap(), request)
            .unwrap_err()
            .code(),
        "invalid_json"
    );
}

#[test]
fn anchored_page_full_utf8_budget_includes_resolved_cursor_and_keeps_indivisible_row() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    f.adopt(fragment);
    let take = f.prepare_take(0);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    f.ok("set_alternatives",json!({"logical_utterance_id":id,"alternatives":[{"take":take,"derivation_key":"1".repeat(64),"quality":{"accepted":true,"diagnostic":false,"reason":"é".repeat(2200)}}]}));
    let normal = f.page("utterances", 1);
    let normal_bytes = crate::artifact::canonical(&json!({"ok":true,"result":normal}))
        .unwrap()
        .len();
    assert!((4096..131072).contains(&normal_bytes));
    let mut q = anchor_query(&f, &id);
    q.max_items = 1;
    let anchored = f.conductor.page(q.clone()).unwrap();
    let anchored_bytes = crate::artifact::canonical(&json!({"ok":true,"result":anchored}))
        .unwrap()
        .len();
    assert!(anchored_bytes > normal_bytes);
    q.max_bytes = normal_bytes;
    assert_eq!(
        f.conductor.page(q.clone()).unwrap_err().code(),
        "resource_exhausted"
    );
    q.max_bytes = anchored_bytes;
    let exact = f.conductor.page(q).unwrap();
    assert_eq!(exact["items"].as_array().unwrap().len(), 1);
    assert_eq!(exact["items"][0], normal["items"][0]);
    assert!(exact.get("resolved_cursor").is_some());
}

#[test]
fn deselecting_a_pinned_window_take_reports_finish_current_without_changing_render_identity() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    f.adopt(fragment);
    let take = f.prepare_take(0);
    let id = f.state().utterances[0].logical_utterance_id.clone();
    f.ok("set_playback", json!({"intent":"playing"}));
    let before = f.state();
    let sounding = serde_json::to_value(&before.playback.active_take).unwrap();
    assert!(!sounding.is_null());
    assert_eq!(
        f.conductor.head("book", &[3], 4096).unwrap()["playback"]["finish_current_utterance"],
        false
    );
    f.ok("set_chapter_selection", json!({"chapter_ids":["c"]}));
    assert_eq!(
        f.conductor.head("book", &[3], 4096).unwrap()["playback"]["finish_current_utterance"],
        false
    );
    let receipt = f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    let after = f.state();
    assert_eq!(receipt.result["finish_current_utterance"], true);
    assert!(!after.utterances[0].included);
    assert_eq!(
        after.utterances[0].wanted_key,
        before.utterances[0].wanted_key
    );
    assert_eq!(
        after.utterances[0].render_request,
        before.utterances[0].render_request
    );
    assert_eq!(
        serde_json::to_value(&after.playback.active_take).unwrap(),
        sounding
    );
    let playback = f.conductor.head("book", &[3], 4096).unwrap()["playback"].clone();
    assert_eq!(playback["finish_current_utterance"],true,"Pinned excluded current take must be allowed to finish even when its wanted key is unchanged");
    assert_eq!(playback["can_play"], true);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(
        f.conductor.head("book", &[3], 4096).unwrap()["playback"]["finish_current_utterance"],
        false
    );
}

fn fixture_timing(f: &mut Fixture, take: &ArtifactRef) -> ArtifactRef {
    let doc = f.store.json(take, &f.inventory()).unwrap();
    let render: ArtifactRef = decode(&doc["render_request"]).unwrap();
    let request = f.store.json(&render, &f.inventory()).unwrap();
    f.put(json!({"schema_id":"whisperbook.timing","schema_version":1,"take":take,"audio":doc["audio"],"render_request":render,"sample_rate":16000,"method":"authored-fixture","confidence":1,"granularity":"sentence","intervals":[{"text_range":{"start":0,"end":request["engine_text"].as_str().unwrap().len()},"start_frame":0,"end_frame":100}]}))
}

#[test]
fn sixty_four_utterance_adoption_and_rebuild_reuse_verified_voice_metadata() {
    let mut f = Fixture::new(64);
    let fragment = f.fragment(0, 64);
    let assignment = f.payload.voice_assignment.clone();
    let library: ArtifactRef =
        decode(&f.store.json(&assignment, &f.inventory()).unwrap()["voice_library"]).unwrap();
    let _cache = crate::artifact::DecodeCacheScope::new(128 * 1024 * 1024);
    crate::artifact::take_read_counts();
    crate::artifact::take_decode_counts();
    f.adopt(fragment);
    let reads = crate::artifact::take_read_counts();
    let decodes = crate::artifact::take_decode_counts();
    assert_eq!(f.state().utterances.len(), 64);
    assert_eq!(reads.get(&assignment), Some(&2));
    assert_eq!(reads.get(&library), Some(&2));
    assert_eq!(decodes.get(&assignment), Some(&1));
    assert_eq!(decodes.get(&library), Some(&1));
}

#[test]
fn take_and_timing_share_dependency_proof_without_eager_timing_validation() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    f.adopt(fragment);
    let take = f.prepare_take(0);
    let timing = fixture_timing(&mut f, &take);
    let s = f.state();
    let u = &s.utterances[0];
    let source = s.source_text.clone().unwrap();
    let _cache = crate::artifact::DecodeCacheScope::new(128 * 1024 * 1024);
    crate::artifact::take_read_counts();
    f.ok("adopt_take",json!({"logical_utterance_id":u.logical_utterance_id,"take":take,"derivation_key":u.wanted_key,"timing":timing,"quality":{"accepted":true,"diagnostic":false,"reason":"Authored timing fixture"},"input_artifacts":f.inventory()}));
    assert_eq!(crate::artifact::take_read_counts().get(&source), Some(&1));
    assert_eq!(
        f.state().utterances[0]
            .adopted_take
            .as_ref()
            .unwrap()
            .timing
            .as_ref(),
        Some(&timing)
    );
    std::fs::remove_file(f.store.root().join("objects").join(&timing.sha256)).unwrap();
    let mut invalid = f.store.json(&take, &f.inventory()).unwrap();
    invalid["encoding"] = json!("invalid-encoding");
    let invalid = f.put(invalid);
    let state = f.state();
    let id = state.utterances[0].logical_utterance_id.clone();
    let key = state.utterances[0].wanted_key.clone();
    let before = serde_json::to_string(&state).unwrap();
    for (candidate, wanted, expected, detail) in [
        (invalid, key.clone(), "invalid_input", "unknown variant"),
        (take.clone(), "0".repeat(64), "conflict", "stale_wanted_key"),
        (take, key, "unavailable", "No such file"),
    ] {
        let r=f.send("adopt_take",json!({"logical_utterance_id":id,"take":candidate,"derivation_key":wanted,"timing":timing,"quality":{"accepted":true,"diagnostic":false,"reason":"Authored dual-failure order"},"input_artifacts":f.inventory()}));
        assert!(!r.accepted);
        let error = r.error.unwrap();
        assert_eq!(error["code"], expected);
        assert!(
            error["message"].as_str().unwrap().contains(detail),
            "{error}"
        );
        assert_eq!(serde_json::to_string(&f.state()).unwrap(), before);
    }
}

#[test]
fn no_text_projection_avoids_reading_clone_but_preserves_validation_and_effective_refs() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    f.adopt(fragment);
    let reading = (*f.state().reading_tree().unwrap()).clone();
    take_reading_projection_clones();
    f.prepare_take(0);
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    assert_eq!(take_reading_projection_clones(), 0);
    assert_eq!(f.state().reading_tree().as_deref(), Some(&reading));
    let s = f.state();
    let script = windows::effective(&s, &s.utterances[0]).unwrap();
    assert_eq!(
        f.store.json(script, std::slice::from_ref(script)).unwrap()["reading_book"],
        json!(f.payload.reading_book)
    );
    let u = &s.utterances[0];
    f.ok("correct",json!({"correction":{"correction_id":"text-projection","logical_target_id":u.logical_utterance_id,"kind":"text","value":"Changé.","anchor":{"source_snapshot":f.source,"range":u.range,"quote":u.original_text,"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    assert_eq!(take_reading_projection_clones(), 1);
    assert_eq!(f.state().reading_tree().as_deref(), Some(&reading));
    let mut broken = f.state();
    broken.corrections.clear();
    broken.reading_tree_mut().unwrap()["blocks"][0]["block_id"] = Value::Null;
    assert_eq!(
        refresh_script(&mut broken, Some(&f.store))
            .unwrap_err()
            .code(),
        "invalid_artifact"
    );
}

#[test]
fn fragment_and_script_take_registration_reuse_reading_only_after_fresh_byte_proof() {
    let mut f = Fixture::new(3);
    let fragment = f.fragment(0, 3);
    let _cache = crate::artifact::DecodeCacheScope::new(0);
    let r = f.payload.reading_book.clone();
    crate::artifact::take_read_counts();
    crate::artifact::take_decode_counts();
    f.adopt(fragment.clone());
    // From 1.4.2 the stored state holds no tree of the reading: planning the
    // window decodes it once, the tree its verification checked and keeps.
    assert_eq!(crate::artifact::take_read_counts()[&r], 1);
    assert_eq!(crate::artifact::take_decode_counts()[&r], 1);
    crate::artifact::take_read_counts();
    crate::artifact::take_decode_counts();
    f.prepare_take(0);
    assert_eq!(crate::artifact::take_read_counts()[&r], 2);
    assert!(!crate::artifact::take_decode_counts().contains_key(&r));
    let before = serde_json::to_string(&f.state()).unwrap();
    std::fs::write(f.store.root().join("objects").join(&r.sha256), b"corrupt").unwrap();
    let command = f.command(
        "adopt_script_fragment",
        json!({"fragment":fragment,"input_artifacts":f.inventory()}),
    );
    let receipt = f.conductor.command(command.clone()).unwrap();
    assert!(!receipt.accepted);
    assert_eq!(receipt.error.as_ref().unwrap()["code"], "integrity_failure");
    assert_eq!(serde_json::to_string(&f.state()).unwrap(), before);
    assert_eq!(
        crate::artifact::canonical(
            &serde_json::to_value(f.conductor.command(command).unwrap()).unwrap()
        )
        .unwrap(),
        crate::artifact::canonical(&serde_json::to_value(receipt).unwrap()).unwrap()
    );
}

/// A host registers each passage's render request before adopting its take. That
/// acceptance changes nothing the overlays are built from, so it must not rebuild them:
/// rebuilding touches every line of the book, and made each command grow with it.
#[test]
fn accepting_only_a_render_request_does_not_rebuild_the_overlays() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 3);
    f.adopt(first);
    take_overlay_rebuilds();
    f.prepare_take(0);
    f.prepare_take(1);
    assert_eq!(take_overlay_rebuilds(), 0);
}

/// Two books given the same commands, one through the full rebuild on every render-only
/// acceptance as before: the same state and the same stored receipts after each step.
#[test]
fn a_render_only_acceptance_leaves_the_same_state_and_receipts_as_a_full_rebuild() {
    fn receipts(f: &Fixture) -> Vec<(String, String)> {
        let db = rusqlite::Connection::open(f.dir.path().join("book.db")).unwrap();
        let mut rows = db
            .prepare("SELECT command_id, receipt FROM receipts ORDER BY command_id")
            .unwrap();
        rows.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    }
    fn step(fast: &mut Fixture, full: &mut Fixture, label: &str, run: impl Fn(&mut Fixture)) {
        set_full_render_accept(false);
        run(fast);
        set_full_render_accept(true);
        run(full);
        set_full_render_accept(false);
        assert_eq!(
            serde_json::to_value(fast.state()).unwrap(),
            serde_json::to_value(full.state()).unwrap(),
            "state after {label}"
        );
        assert_eq!(receipts(fast), receipts(full), "receipts after {label}");
    }
    let mut fast = Fixture::new(5);
    let mut full = Fixture::new(5);
    step(&mut fast, &mut full, "a first window", |f| {
        let first = f.fragment(0, 3);
        f.adopt(first);
    });
    step(&mut fast, &mut full, "a take", |f| {
        f.prepare_take(0);
    });
    step(&mut fast, &mut full, "playing", |f| {
        f.ok("set_playback", json!({"intent":"playing"}));
    });
    step(&mut fast, &mut full, "a second take", |f| {
        f.prepare_take(1);
    });
    step(&mut fast, &mut full, "a line heard", |f| {
        let s = f.state();
        let u = &s.utterances[0];
        let take = u.adopted_take.as_ref().unwrap().take.clone();
        f.ok(
            "record_playback",
            json!({"logical_utterance_id":u.logical_utterance_id,"take":take,"start_frame":0,"end_frame":100}),
        );
    });
    step(&mut fast, &mut full, "a correction", |f| {
        let s = f.state();
        let u = &s.utterances[0];
        f.ok("correct",json!({"correction":{"correction_id":"edit","logical_target_id":u.logical_utterance_id,"kind":"text","value":"Bonjour.","anchor":{"source_snapshot":f.source,"range":u.range,"quote":u.original_text,"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    });
    step(&mut fast, &mut full, "a take of the corrected line", |f| {
        f.prepare_take(0);
    });
    step(&mut fast, &mut full, "a later window", |f| {
        let next = f.fragment(3, 2);
        f.adopt(next);
    });
    step(&mut fast, &mut full, "a take in it", |f| {
        f.prepare_take(3);
    });
    step(
        &mut fast,
        &mut full,
        "a restart and an undone correction",
        |f| {
            f.restart();
            f.ok("undo_correction", json!({"correction_id":"edit"}));
        },
    );
    step(&mut fast, &mut full, "a take after the undo", |f| {
        f.prepare_take(2);
    });
    step(&mut fast, &mut full, "another voice", |f| {
        f.ok(
            "set_voice",
            json!({"logical_character_id":"narrator","voice_id":"v2"}),
        );
    });
    step(&mut fast, &mut full, "a take in the new voice", |f| {
        f.prepare_take(1);
    });
}

/// Heads and pages of an unchanged book decode its stored state once. Each one decoded the
/// whole book again: about nine times per prepared passage, most of the loop's time on a
/// phone (whisperbook-speaker-model, phase 4, step 3b).
#[test]
fn reads_of_an_unchanged_book_decode_its_state_once() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 3);
    f.adopt(first);
    forget_decoded_states();
    take_state_decodes();
    let head = f.conductor.head("book", &[3], 131072).unwrap();
    let query = |collection: &str| PageQuery {
        book_id: "book".into(),
        revision: head["revision"].as_u64().unwrap(),
        collection: collection.into(),
        chapter_id: None,
        cursor: None,
        anchor_logical_utterance_id: None,
        max_items: 2,
        max_bytes: 131072,
    };
    let work = f.conductor.page(query("work")).unwrap();
    let utterances = f.conductor.page(query("utterances")).unwrap();
    assert_eq!(f.conductor.head("book", &[3], 131072).unwrap(), head);
    assert_eq!(take_state_decodes(), 1);
    // The same answers as from a state decoded for each read.
    forget_decoded_states();
    assert_eq!(f.conductor.page(query("work")).unwrap(), work);
    forget_decoded_states();
    assert_eq!(f.conductor.page(query("utterances")).unwrap(), utterances);
}

/// A command keeps the state it stored, so the reads after it decode nothing; a changed
/// row is never answered from a kept state.
#[test]
fn a_command_keeps_the_state_it_stored_and_a_changed_row_is_decoded() {
    let mut f = Fixture::new(5);
    let first = f.fragment(0, 3);
    f.adopt(first);
    f.prepare_take(0);
    take_state_decodes();
    let head = f.conductor.head("book", &[3], 131072).unwrap();
    assert_eq!(take_state_decodes(), 0);
    assert_eq!(head["revision"], json!(f.state().revision));
    take_state_decodes();
    // Another connection changes the row: the next read decodes it and sees the change.
    let mut other =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    let mut c = f.command("set_playback", json!({"intent":"playing"}));
    c.expected_revision = head["revision"].as_u64().unwrap();
    assert!(other.command(c).unwrap().accepted);
    let after = f.conductor.head("book", &[3], 131072).unwrap();
    assert_eq!(
        after["revision"].as_u64(),
        Some(head["revision"].as_u64().unwrap() + 1)
    );
    assert_eq!(after["playback"]["intent"], json!("playing"));
}

#[test]
fn window_fragment_accepts_unheld_pinned_model() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let data = [7u8; 64];
    let model = ArtifactRef {
        schema_id: "whisperbook.model_asset".into(),
        schema_version: 1,
        sha256: crate::artifact::digest(&data),
        media_type: "application/octet-stream".into(),
        byte_length: 64,
    };
    let manifest = json!({"voice":{"model_assets":[model]}});
    let grants = [model.clone()];
    let verify = |pinned: &[ArtifactRef]| {
        windows::verified_inputs(&store, &manifest, &grants, &BTreeSet::new(), None, pinned)
    };
    // Absent and not pinned: refused as ever. Absent and pinned: accepted.
    assert_eq!(verify(&[]).unwrap_err().code(), "artifact_io");
    assert!(verify(std::slice::from_ref(&model)).is_ok());
    // Present, it is checked: a wrong byte is refused though it is pinned.
    store.write(&model, &data).unwrap();
    std::fs::write(store.root().join("objects").join(&model.sha256), [8u8; 64]).unwrap();
    assert_eq!(
        verify(std::slice::from_ref(&model)).unwrap_err().code(),
        "artifact_integrity"
    );
}

#[test]
fn a_passage_window_is_adopted_with_one_line_per_passage() {
    let mut f = Fixture::with_gap(4, 0);
    let r = f.passage_fragment();
    f.adopt(r);
    let s = f.state();
    assert_eq!(s.utterances.len(), 1);
    assert_eq!(s.utterances[0].range.start, 0);
    assert_eq!(
        s.utterances[0].range.end,
        (0..4)
            .map(|i| format!("Élodie {i} 😀.").len())
            .sum::<usize>()
    );
}
