//! Character identity through the Conductor's commands: derived candidates
//! until heard (R2), listener-only merges (R3), proposals withheld until
//! reached (R5), description-scoped speakers (R6), heard voices that never
//! change by themselves (R7), and a database from before these rules.
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::render_key,
    planner::{self, PlanPayload},
    BookCommand, CommandReceipt, Conductor,
};

/// Chapter blocks: a narration sentence, then dialogue sentences.
const BLOCKS: [(&str, &str, &[&str]); 5] = [
    (
        "c1",
        "Marie came in. Hello, said Marie. Fine, said Marie.",
        &["Marie came in.", "Hello, said Marie.", "Fine, said Marie."],
    ),
    (
        "c2",
        "Marie came back. Hi, said Marie.",
        &["Marie came back.", "Hi, said Marie."],
    ),
    (
        "c3",
        "The waiter bowed. Soup, said the waiter.",
        &["The waiter bowed.", "Soup, said the waiter."],
    ),
    (
        "c4",
        "Marie sat down. Yes, said Marie.",
        &["Marie sat down.", "Yes, said Marie."],
    ),
    (
        "c5",
        "She waited. Yes, she said. Fine, said Anna.",
        &["She waited.", "Yes, she said.", "Fine, said Anna."],
    ),
];
/// Source offset of the `nth` occurrence of `word` in a chapter's block.
fn source_offset(chapter: &str, word: &str, nth: usize) -> usize {
    let mut offset = 0;
    for (id, text, _) in BLOCKS {
        if id == chapter {
            return offset + find(chapter, word, nth).0;
        }
        offset += text.len() + 1;
    }
    unreachable!()
}

/// (candidate id, labels, evidence as (mention set, mention id)).
type CandidateSpec<'a> = (&'a str, &'a [&'a str], Vec<(ArtifactRef, String)>);

struct Book {
    dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    reading: ArtifactRef,
    reading_doc: Value,
    library: ArtifactRef,
    next: u64,
}
fn profile() -> Value {
    json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}})
}
fn block_id(chapter: &str) -> String {
    format!("b{}", &chapter[1..])
}
fn block_text(chapter: &str) -> &'static str {
    BLOCKS.iter().find(|b| b.0 == chapter).unwrap().1
}
/// Byte range of the `nth` occurrence of `word` in a chapter's block.
fn find(chapter: &str, word: &str, nth: usize) -> (usize, usize) {
    let start = block_text(chapter).match_indices(word).nth(nth).unwrap().0;
    (start, start + word.len())
}

impl Book {
    fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let text = BLOCKS.iter().map(|b| b.1).collect::<Vec<_>>().join("\n");
        let source_text = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        store.write(&source_text, text.as_bytes()).unwrap();
        let source = store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"identity.txt","media_type":"text/plain","language":"en","content":source_text})).unwrap();
        let (mut raw_blocks, mut reading_blocks, mut map, mut chapters) =
            (vec![], vec![], vec![], vec![]);
        let mut offset = 0;
        for (chapter, text, _) in BLOCKS {
            let id = block_id(chapter);
            raw_blocks.push(json!({"block_id":id,"text":text,"source_range":{"start":offset,"end":offset+text.len()}}));
            reading_blocks.push(json!({"block_id":id,"text":text,"role":"narration","source_ranges":[{"start":offset,"end":offset+text.len()}]}));
            map.push(json!({"block_id":id,"reading_range":{"start":0,"end":text.len()},"raw_block_id":id,"raw_range":{"start":0,"end":text.len()}}));
            chapters.push(json!({"chapter_id":chapter,"title":chapter,"block_ids":[id]}));
            offset += text.len() + 1;
        }
        let raw = store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":raw_blocks,"language":"en","coverage":{"status":"complete"}})).unwrap();
        let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":chapters,"blocks":reading_blocks,"coverage":{"status":"complete"},"source_map":map});
        let reading = store.write_json(&reading_doc).unwrap();
        let voices = ["v1", "v2", "v3"].iter().map(|v| json!({"voice_id":v,"engine_id":"test-fixture","preset_id":v,"language":"en","license":"test-only","model_assets":[]})).collect::<Vec<_>>();
        let library = store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":voices})).unwrap();
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut book = Self {
            dir,
            store,
            conductor,
            reading: reading.clone(),
            reading_doc,
            library,
            next: 0,
        };
        let grants = book.store.closure(std::slice::from_ref(&source)).unwrap();
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":profile(),"input_artifacts":grants}),
        );
        // Character identity is switched on per book: these tests exercise it.
        book.ok("enable_character_identity", json!({}));
        book.accept(&reading);
        book
    }
    fn snap(&self) -> Value {
        self.conductor.observe("book", 0).unwrap().snapshot
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        let expected_revision = if kind == "open_book" {
            0
        } else {
            self.snap()["revision"].as_u64().unwrap()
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
    fn accept(&mut self, artifact: &ArtifactRef) -> CommandReceipt {
        let grants = self.store.closure(std::slice::from_ref(artifact)).unwrap();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[artifact],"input_artifacts":grants}),
        )
    }
    fn segmentation(&self, chapter: &str) -> Value {
        let text = block_text(chapter);
        let spans = BLOCKS.iter().find(|b| b.0 == chapter).unwrap().2.iter().enumerate().map(|(i, sentence)| {
            let start = text.find(sentence).unwrap();
            json!({"span_id":format!("{chapter}-s{i}"),"block_id":block_id(chapter),"range":{"start":start,"end":start+sentence.len()},"kind":if i == 0 {"narration"} else {"dialogue"}})
        }).collect::<Vec<_>>();
        json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":self.reading,"chapter_id":chapter,"spans":spans})
    }
    /// A chapter's mention set: each (word, occurrence, kind).
    fn mentions(&mut self, chapter: &str, words: &[(&str, usize, &str)]) -> ArtifactRef {
        let segmentation = self.store.write_json(&self.segmentation(chapter)).unwrap();
        let mentions = words.iter().map(|(word, nth, kind)| {
            let (start, end) = find(chapter, word, *nth);
            json!({"mention_id":format!("{chapter}-{word}-{nth}"),"block_id":block_id(chapter),"range":{"start":start,"end":end},"text":word,"kind":kind})
        }).collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":self.reading,"segmentation":segmentation,"chapter_id":chapter,"mentions":mentions})).unwrap()
    }
    /// A cast_candidates artifact: (candidate id, labels, evidence (mention set, mention id)).
    fn candidates(
        &mut self,
        sets: &[&ArtifactRef],
        candidates: &[CandidateSpec<'_>],
        base: Value,
    ) -> ArtifactRef {
        let candidates = candidates.iter().map(|(id, labels, evidence)| json!({"candidate_id":id,"labels":labels,"evidence":evidence.iter().map(|(set, mention)| json!({"mentions":set,"mention_id":mention})).collect::<Vec<_>>()})).collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":sets,"candidates":candidates,"base_cast":base})).unwrap()
    }
    /// Plan and accept a chapter's Script: every dialogue span spoken by
    /// `speaker`, suggested `voice`; the narrator is v1.
    fn script(
        &mut self,
        chapter: &str,
        cast: &ArtifactRef,
        speaker: &str,
        voice: &str,
    ) -> ArtifactRef {
        let segmentation = self.segmentation(chapter);
        let segmentation_ref = self.store.write_json(&segmentation).unwrap();
        let decisions = segmentation["spans"].as_array().unwrap().iter().map(|s| {
            if s["kind"] == "narration" {
                json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":null,"alternatives":[]})
            } else {
                json!({"span_id":s["span_id"],"speaker_kind":"candidate","candidate_id":speaker,"confidence":null,"alternatives":[]})
            }
        }).collect::<Vec<_>>();
        let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":self.reading,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
        let attribution_ref = self.store.write_json(&attribution).unwrap();
        let assignment = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":self.library,"assignments":[{"speaker_kind":"candidate","candidate_id":speaker,"voice_id":voice}],"narrator_voice_id":"v1"});
        let assignment_ref = self.store.write_json(&assignment).unwrap();
        let payload: PlanPayload = serde_json::from_value(json!({"reading_book":self.reading,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
        let script = planner::plan(
            &payload,
            &self.reading_doc,
            &segmentation,
            &attribution,
            &assignment,
        )
        .unwrap();
        let script = self.store.write_json(&script).unwrap();
        self.accept(&script);
        script
    }
    fn utterance(&self, chapter: &str, index: usize) -> Value {
        self.snap()["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["chapter_id"] == chapter)
            .nth(index)
            .unwrap()
            .clone()
    }
    /// Prepare, synthesize and adopt one line: (logical utterance id, take).
    fn adopt_line(&mut self, chapter: &str, index: usize) -> (Value, ArtifactRef) {
        let u = self.utterance(chapter, index);
        let snap = self.snap();
        let script_ref: ArtifactRef =
            serde_json::from_value(snap["script_refs"][chapter].clone()).unwrap();
        let text = u["text"].as_str().unwrap();
        let base = u["range"]["start"].as_u64().unwrap() as usize;
        let segments = text.char_indices().map(|(i, c)| json!({"reading_range":{"start":base+i,"end":base+i+c.len_utf8()},"engine_range":{"start":i,"end":i+c.len_utf8()}})).collect::<Vec<_>>();
        let map = self.store.write_json(&json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script_ref,"utterance_id":u["script_utterance_id"],"engine_text":text,"segments":segments,"realization_version":"test-v1"})).unwrap();
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script_ref,"realized_text_map":map,"utterance_id":u["script_utterance_id"],"engine_text":text,"voice_id":u["voice_id"],"engine_id":u["voice_binding"]["engine_id"],"preset_id":u["voice_binding"]["preset_id"],"language":u["voice_binding"]["language"],"model_assets":u["voice_binding"]["model_assets"],"settings":{"sample_rate":16000,"rate_wpm":175,"voice_binding_version":"1","engine_state_sha256":"test-fixture-only","profile_hash":"test-fixture-only"},"variant_id":u["variant_id"]});
        let key = render_key(&render, &snap["profile"]).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let render = self.store.write_json(&render).unwrap();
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
        let take = self.store.write_json(&json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":audio_ref,"take_id":format!("take-{}", self.next),"sample_rate":16000,"channels":1,"sample_frames":100,"encoding":"pcm_s16le","variant_id":u["variant_id"]})).unwrap();
        let grants = self.store.closure(std::slice::from_ref(&take)).unwrap();
        self.ok("adopt_take", json!({"logical_utterance_id":u["logical_utterance_id"],"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Synthetic fixture tests host policy only"},"input_artifacts":grants}));
        (u["logical_utterance_id"].clone(), take)
    }
    /// Hear an adopted line completely.
    fn record(&mut self, line: &(Value, ArtifactRef)) {
        self.ok(
            "record_playback",
            json!({"logical_utterance_id":line.0,"take":line.1,"start_frame":0,"end_frame":100}),
        );
    }
    /// Prepare, synthesize, adopt and hear one line completely.
    fn hear(&mut self, chapter: &str, index: usize) {
        let line = self.adopt_line(chapter, index);
        self.record(&line);
    }
    fn proposals(&self) -> Value {
        self.snap()
            .get("identity_proposals")
            .cloned()
            .unwrap_or(json!([]))
    }
}
fn ids(evidence: &[(&ArtifactRef, &str)]) -> Vec<(ArtifactRef, String)> {
    evidence
        .iter()
        .map(|(set, id)| ((*set).clone(), id.to_string()))
        .collect()
}

/// R2, R1, R7: a candidate stays derived until its first line is heard; then
/// it is an accepted character, recognised by its lines under a new label,
/// and its voice survives a re-analysis and a new chapter that suggest others.
#[test]
fn a_heard_line_commits_its_speaker_and_its_voice() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let cast = book.candidates(
        &[&m1],
        &[(
            "marie-1",
            &["Marie"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m1, "c1-Marie-1"),
                (&m1, "c1-Marie-2"),
            ]),
        )],
        Value::Null,
    );
    book.script("c1", &cast, "marie-1", "v2");
    // Nobody heard or accepted Marie: no accepted character, a derived identity.
    let snap = book.snap();
    assert_eq!(snap["characters"], json!({}));
    assert_eq!(snap["cast_snapshot"]["characters"], json!([]));
    let derived = book.utterance("c1", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(derived.starts_with("lc-"));
    assert_eq!(
        book.utterance("c1", 2)["logical_character_id"],
        derived.as_str()
    );
    assert_eq!(book.utterance("c1", 1)["voice_id"], "v2");

    book.hear("c1", 1);
    let snap = book.snap();
    let marie = &snap["characters"][&derived];
    assert_eq!(marie["aliases"], json!(["Marie"]));
    // Published: only the mentions the listener has heard (the third Marie is
    // in the next, unheard line); all three still recognise her.
    let heard_end = BLOCKS[0].1.find("Fine").unwrap();
    // Under P: in the horizon's chapter, only the first line naming her.
    let published = marie["anchors"].as_array().unwrap();
    assert_eq!(published.len(), 1);
    assert!(published
        .iter()
        .all(|a| (a["range"]["end"].as_u64().unwrap() as usize) <= heard_end));
    assert_eq!(
        snap["cast_snapshot"]["bindings"][0]["candidate_id"],
        "marie-1"
    );
    let unheard_key = book.utterance("c1", 2)["wanted_key"].clone();

    // A re-analysis of chapter 1 with another label and id, same lines, suggesting v3.
    let relabelled = book.candidates(
        &[&m1],
        &[(
            "arnoux",
            &["Mme Arnoux"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m1, "c1-Marie-1"),
                (&m1, "c1-Marie-2"),
            ]),
        )],
        Value::Null,
    );
    book.script("c1", &relabelled, "arnoux", "v3");
    for index in [1, 2] {
        let u = book.utterance("c1", index);
        assert_eq!(
            u["logical_character_id"],
            derived.as_str(),
            "bound by its lines"
        );
        assert_eq!(u["voice_id"], "v2", "heard voice kept");
    }
    assert_eq!(book.utterance("c1", 2)["wanted_key"], unheard_key);

    // A new chapter whose analysis groups chapter 1's Marie with chapter 3's speaker.
    let m3 = book.mentions("c3", &[("waiter", 0, "name")]);
    let wide = book.candidates(
        &[&m1, &m3],
        &[(
            "marie-wide",
            &["Marie"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m1, "c1-Marie-1"),
                (&m3, "c3-waiter-0"),
            ]),
        )],
        Value::Null,
    );
    book.script("c3", &wide, "marie-wide", "v3");
    let u = book.utterance("c3", 1);
    assert_eq!(u["logical_character_id"], derived.as_str());
    assert_eq!(u["voice_id"], "v2");
    assert_eq!(book.utterance("c1", 2)["wanted_key"], unheard_key);
}

/// R1, R3, R5: the same name in a later chapter is a separate derived
/// identity; the question appears only once the listener has reached that
/// name; accept_cast cannot merge them silently; the listener's merge can.
#[test]
fn the_same_name_later_is_asked_once_reached_and_merged_only_by_the_listener() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let cast1 = book.candidates(
        &[&m1],
        &[(
            "marie-1",
            &["Marie"],
            ids(&[(&m1, "c1-Marie-0"), (&m1, "c1-Marie-1")]),
        )],
        Value::Null,
    );
    book.script("c1", &cast1, "marie-1", "v2");
    book.hear("c1", 1);
    let marie = book.utterance("c1", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Chapter 2, analysed per chapter: its Marie shares no line with chapter 1's.
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-2",
            &["Marie"],
            ids(&[(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")]),
        )],
        Value::Null,
    );
    book.script("c2", &cast2, "marie-2", "v3");
    let later = book.utterance("c2", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(later, marie, "an equal name never binds");
    assert_eq!(book.utterance("c2", 1)["voice_id"], "v3");
    assert_eq!(
        book.proposals(),
        json!([]),
        "chapter 2's Marie is not reached yet"
    );
    // Seeking past her reaches nothing: only what is heard does.
    let ahead = book.utterance("c2", 1)["logical_utterance_id"].clone();
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":ahead,"sample_frame":0}),
    );
    assert_eq!(book.proposals(), json!([]), "a seek revealed chapter 2");
    let back = book.utterance("c1", 0)["logical_utterance_id"].clone();
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":back,"sample_frame":0}),
    );

    // The listener reaches chapter 2's first "Marie": now it may be asked.
    book.hear("c2", 0);
    let proposals = book.proposals();
    assert_eq!(proposals.as_array().unwrap().len(), 1);
    assert_eq!(proposals[0]["basis"], "same_label");
    assert_eq!(proposals[0]["label"], "marie");
    let parties = proposals[0]["parties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["logical_character_id"].as_str().unwrap().to_owned(),
                p["accepted"].as_bool().unwrap(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        parties,
        [(marie.clone(), true), (later.clone(), false)].into()
    );
    // Its evidence is only what the listener has heard: chapter 2's first
    // Marie, not the one in the line still to come.
    let ranges = proposals[0]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["range"]["start"].as_u64().unwrap() as usize)
        .collect::<Vec<_>>();
    assert_eq!(ranges, [source_offset("c2", "Marie", 0)]);

    // Mapping chapter 2's candidate onto Marie by accept_cast is a merge: refused...
    book.accept(&cast2);
    let base = book.snap()["cast_snapshot_ref"].clone();
    let proposal = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-2",
            &["Marie"],
            ids(&[(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")]),
        )],
        base,
    );
    book.accept(&proposal);
    let refused = book.send("accept_cast", json!({"proposal":proposal,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"marie-2","logical_character_id":marie,"aliases":["Marie"]}]}));
    assert!(!refused.accepted);
    assert!(refused.error.unwrap()["message"]
        .as_str()
        .unwrap()
        .contains("unconfirmed_merge"));
    // ...and the listener's merge command merges, with the heard character's voice.
    let receipt = book.ok(
        "merge_characters",
        json!({"logical_character_id":later,"into_logical_character_id":marie}),
    );
    assert!(receipt.result["affected_utterance_ids"]
        .as_array()
        .unwrap()
        .contains(&book.utterance("c2", 1)["logical_utterance_id"]));
    let u = book.utterance("c2", 1);
    assert_eq!(u["logical_character_id"], marie.as_str());
    assert_eq!(u["voice_id"], "v2");
    let snap = book.snap();
    assert_eq!(
        snap["cast_snapshot"]["redirects"],
        json!([{"from_logical_character_id":later,"to_logical_character_id":marie}])
    );
    assert!(snap["characters"].get(&later).is_none());
    assert_eq!(book.proposals(), json!([]));
}

/// The listener says two same-named characters are two people: not asked again.
#[test]
fn separated_characters_are_not_asked_about_again() {
    let mut book = Book::open();
    let m1 = book.mentions("c1", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast1 = book.candidates(
        &[&m1],
        &[(
            "marie-1",
            &["Marie"],
            ids(&[(&m1, "c1-Marie-0"), (&m1, "c1-Marie-1")]),
        )],
        Value::Null,
    );
    book.script("c1", &cast1, "marie-1", "v2");
    book.hear("c1", 1);
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-2",
            &["Marie"],
            ids(&[(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")]),
        )],
        Value::Null,
    );
    book.script("c2", &cast2, "marie-2", "v3");
    book.hear("c2", 0);
    assert_eq!(book.proposals().as_array().unwrap().len(), 1);
    let a = book.utterance("c1", 1)["logical_character_id"].clone();
    let b = book.utterance("c2", 1)["logical_character_id"].clone();
    book.ok(
        "separate_characters",
        json!({"logical_character_ids":[a,b]}),
    );
    assert_eq!(book.proposals(), json!([]));
    // Acting on the derived one accepted it, under its own id and voice.
    let snap = book.snap();
    assert!(snap["characters"].get(b.as_str().unwrap()).is_some());
    assert_eq!(book.utterance("c2", 1)["voice_id"], "v3");
}

/// R6: a speaker known only by a description is one identity per chapter,
/// even when one analysis groups the waiters of two chapters.
#[test]
fn a_description_only_speaker_stays_in_its_chapter() {
    let mut book = Book::open();
    let m1 = book.mentions("c1", &[("Marie", 0, "description")]);
    let m3 = book.mentions(
        "c3",
        &[("waiter", 0, "description"), ("waiter", 1, "description")],
    );
    // A book-wide analysis whose one description-only group spans both
    // chapters, labelled by the description the listener meets in chapter 1.
    let cast = book.candidates(
        &[&m1, &m3],
        &[(
            "someone",
            &["Marie", "waiter"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m3, "c3-waiter-0"),
                (&m3, "c3-waiter-1"),
            ]),
        )],
        Value::Null,
    );
    book.script("c1", &cast, "someone", "v2");
    book.script("c3", &cast, "someone", "v2");
    let first = book.utterance("c1", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let third = book.utterance("c3", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, third, "one identity per chapter");
    book.hear("c1", 1);
    let snap = book.snap();
    let accepted = &snap["characters"][&first];
    // Accepted with chapter 1's anchor only, and chapter 3's waiter stays derived.
    assert_eq!(accepted["anchors"].as_array().unwrap().len(), 1);
    assert_eq!(
        book.utterance("c3", 1)["logical_character_id"],
        third.as_str()
    );
    assert!(snap["characters"].get(&third).is_none());
    // Both carry the label "Marie": only the description scope keeps the
    // question from being asked once chapter 3 is reached.
    assert_eq!(accepted["aliases"], json!(["Marie"]));
    book.hear("c3", 0);
    assert_eq!(
        book.proposals(),
        json!([]),
        "descriptions are never asked across chapters"
    );
}

/// A database written before these rules: no identity state and no stored
/// anchors. It opens, keeps its accepted characters, recognises them by the
/// evidence of the proposals they were accepted from, and freezes the voice
/// of a character it had already heard.
#[test]
fn a_database_from_before_the_identity_rules_keeps_its_characters() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let cast = book.candidates(
        &[&m1],
        &[(
            "marie-1",
            &["Marie"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m1, "c1-Marie-1"),
                (&m1, "c1-Marie-2"),
            ]),
        )],
        Value::Null,
    );
    book.accept(&cast);
    book.ok("accept_cast", json!({"proposal":cast,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"marie-1","logical_character_id":"marie","aliases":["Marie"]}]}));
    book.script("c1", &cast, "marie-1", "v2");
    book.hear("c1", 1);
    let before = book.snap();

    // Rewrite the stored state as an older release wrote it.
    let path = book.dir.path().join("book.db");
    book.conductor =
        Conductor::open_with_store(book.dir.path().join("other.db"), book.store.clone()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let raw: String = db
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    state.as_object_mut().unwrap().remove("identity");
    state["characters"]["marie"]["anchors"] = json!([]);
    db.execute(
        "UPDATE books SET state=?1 WHERE book_id='book'",
        [serde_json::to_string(&state).unwrap()],
    )
    .unwrap();
    drop(db);
    book.conductor = Conductor::open_with_store(&path, book.store.clone()).unwrap();
    assert_eq!(
        book.snap()["characters"]["marie"]["aliases"],
        before["characters"]["marie"]["aliases"]
    );
    assert_eq!(
        book.snap()["characters"]["marie"]["anchors"],
        json!([]),
        "anchors are not fabricated"
    );

    // A re-analysis with another label suggesting v3: the unheard line is still
    // Marie's by the evidence of the stored binding, in the voice she was heard in.
    let relabelled = book.candidates(
        &[&m1],
        &[(
            "arnoux",
            &["Mme Arnoux"],
            ids(&[
                (&m1, "c1-Marie-0"),
                (&m1, "c1-Marie-1"),
                (&m1, "c1-Marie-2"),
            ]),
        )],
        Value::Null,
    );
    book.script("c1", &relabelled, "arnoux", "v3");
    for index in [1, 2] {
        let u = book.utterance("c1", index);
        assert_eq!(u["logical_character_id"], "marie");
        assert_eq!(u["voice_id"], "v2");
    }
    // Her labels are unchanged. The re-analysis bound to her publishes, of
    // the lines the listener has reached, the first naming her host label.
    let after = book.snap()["cast_snapshot"]["characters"].clone();
    assert_eq!(
        after[0]["labels"],
        before["cast_snapshot"]["characters"][0]["labels"]
    );
    let ranges = after[0]["anchors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["range"]["start"].as_u64().unwrap() as usize)
        .collect::<Vec<_>>();
    assert_eq!(ranges, [source_offset("c1", "Marie", 0)]);
}

/// Three prefix analyses as the cast processor now writes them in slice mode:
/// one candidate per name across every chapter of the prefix, with the same
/// id in every prefix. The chapter-2 and chapter-4 analyses' Marie shares her
/// chapter-1 lines with the earlier one.
fn prefix_marie(book: &mut Book) -> [ArtifactRef; 3] {
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let m4 = book.mentions("c4", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let e1 = [
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ];
    let e2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
    let e4 = [(&m4, "c4-Marie-0"), (&m4, "c4-Marie-1")];
    let id = "candidate-4f2a9c0d6b1e";
    [
        book.candidates(&[&m1], &[(id, &["Marie"], ids(&e1))], Value::Null),
        book.candidates(
            &[&m1, &m2],
            &[(id, &["Marie"], ids(&[&e1[..], &e2[..]].concat()))],
            Value::Null,
        ),
        book.candidates(
            &[&m1, &m2, &m4],
            &[(id, &["Marie"], ids(&[&e1[..], &e2[..], &e4[..]].concat()))],
            Value::Null,
        ),
    ]
}
const MARIE: &str = "candidate-4f2a9c0d6b1e";

/// Unheard, she is one derived identity, one voice, across chapters.
#[test]
fn an_unheard_recurring_name_is_one_derived_identity_across_prefix_analyses() {
    let mut book = Book::open();
    let [p1, p2, p4] = prefix_marie(&mut book);
    book.script("c1", &p1, MARIE, "v2");
    book.script("c2", &p2, MARIE, "v3");
    book.script("c4", &p4, MARIE, "v3");
    let marie = book.utterance("c1", 1)["logical_character_id"].clone();
    assert!(book.snap()["characters"]
        .get(marie.as_str().unwrap())
        .is_none());
    for (chapter, index) in [("c1", 1), ("c1", 2), ("c2", 1), ("c4", 1)] {
        let u = book.utterance(chapter, index);
        assert_eq!(u["logical_character_id"], marie, "{chapter}");
        assert_eq!(u["voice_id"], "v2", "{chapter}: one person, one voice");
    }
}

/// Heard, she keeps her identity and voice through chapters 2 and 4, with no
/// proposal and no listener action.
#[test]
fn a_heard_recurring_name_keeps_identity_and_voice_without_a_question() {
    let mut book = Book::open();
    let [p1, p2, p4] = prefix_marie(&mut book);
    book.script("c1", &p1, MARIE, "v2");
    book.hear("c1", 1);
    let marie = book.utterance("c1", 1)["logical_character_id"].clone();
    assert!(book.snap()["characters"]
        .get(marie.as_str().unwrap())
        .is_some());
    book.script("c2", &p2, MARIE, "v3");
    book.script("c4", &p4, MARIE, "v1");
    for (chapter, lines) in [("c1", 3), ("c2", 2), ("c4", 2)] {
        for index in 1..lines {
            let u = book.utterance(chapter, index);
            assert_eq!(u["logical_character_id"], marie, "{chapter}#{index}");
            assert_eq!(u["voice_id"], "v2", "{chapter}#{index}");
        }
    }
    for (chapter, index) in [("c1", 2), ("c2", 0), ("c2", 1), ("c4", 0), ("c4", 1)] {
        book.hear(chapter, index);
        assert_eq!(book.proposals(), json!([]), "asked at {chapter}#{index}");
        assert_eq!(book.utterance("c4", 1)["logical_character_id"], marie);
    }
    // Nothing was published before it was heard, and she is still one person.
    let snap = book.snap();
    assert_eq!(
        snap["cast_snapshot"]["characters"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// Equal candidate ids of two analyses are a name, not a person: chapter 2's
/// analysis gives another Marie the same id, with none of the heard Marie's
/// lines. She is not the heard Marie, neither when the listener hears her nor
/// when the host accepts her, and nothing about chapter 1 changes.
#[test]
fn equal_candidate_ids_of_two_analyses_are_a_name_not_a_person() {
    let open = || {
        let mut book = Book::open();
        let m1 = book.mentions(
            "c1",
            &[
                ("Marie", 0, "name"),
                ("Marie", 1, "name"),
                ("Marie", 2, "name"),
            ],
        );
        let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
        let e1 = [
            (&m1, "c1-Marie-0"),
            (&m1, "c1-Marie-1"),
            (&m1, "c1-Marie-2"),
        ];
        let e2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
        let p1 = book.candidates(&[&m1], &[(MARIE, &["Marie"], ids(&e1))], Value::Null);
        let other = book.candidates(&[&m1, &m2], &[(MARIE, &["Marie"], ids(&e2))], Value::Null);
        book.script("c1", &p1, MARIE, "v2");
        book.hear("c1", 1);
        let heard = book.utterance("c1", 1)["logical_character_id"].clone();
        book.script("c2", &other, MARIE, "v3");
        (book, heard, m1, m2, other)
    };
    let (mut book, heard, _, _, _) = open();
    let second = book.utterance("c2", 1)["logical_character_id"].clone();
    assert_ne!(second, heard, "the same candidate id bound another person");
    assert_eq!(book.utterance("c2", 1)["voice_id"], "v3");
    // Heard: she becomes her own character, bound for her own analysis only.
    book.hear("c2", 1);
    assert_eq!(book.utterance("c2", 1)["logical_character_id"], second);
    for index in [1, 2] {
        assert_eq!(book.utterance("c1", index)["logical_character_id"], heard);
    }
    let bindings = book.snap()["cast_snapshot"]["bindings"].clone();
    assert_eq!(bindings.as_array().unwrap().len(), 2, "{bindings}");

    // Accepted by the host instead: a new character, the heard one untouched.
    let (mut book, heard, m1, m2, other) = open();
    book.accept(&other);
    let base = book.snap()["cast_snapshot_ref"].clone();
    let e2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
    let proposal = book.candidates(&[&m1, &m2], &[(MARIE, &["Marie"], ids(&e2))], base);
    book.accept(&proposal);
    book.ok("accept_cast", json!({"proposal":proposal,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":MARIE,"logical_character_id":"daughter","aliases":["Marie"]}]}));
    for index in [1, 2] {
        assert_eq!(book.utterance("c1", index)["logical_character_id"], heard);
        assert_eq!(book.utterance("c1", index)["voice_id"], "v2");
    }
    let bindings = book.snap()["cast_snapshot"]["bindings"].clone();
    let bound = bindings
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["logical_character_id"].as_str().unwrap().to_owned())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        bound,
        [heard.as_str().unwrap().to_owned(), "daughter".into()].into()
    );
}

/// Suspicion: the speaker a heard line was heard as is keyed by its logical
/// utterance id. A text correction does not change that id (it is the hash of
/// the line's accepted placement), so the line keeps its speaker through a
/// correction and a re-analysis that would give it to someone else.
#[test]
fn a_heard_line_keeps_its_speaker_through_a_text_correction() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let e1 = [
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ];
    let cast = book.candidates(&[&m1], &[(MARIE, &["Marie"], ids(&e1))], Value::Null);
    book.script("c1", &cast, MARIE, "v2");
    book.hear("c1", 1);
    let line = book.utterance("c1", 1);
    let marie = line["logical_character_id"].clone();
    let start = source_offset("c1", "Hello", 0);
    let source = book.snap()["source_snapshot"].clone();
    book.ok("correct", json!({"correction":{"correction_id":"hallo","logical_target_id":line["logical_utterance_id"],"kind":"text","value":"Hallo","anchor":{"source_snapshot":source,"range":{"start":start,"end":start+5},"quote":"Hello","prefix":"","suffix":""},"made_at":"2026-11-15T00:00:00Z"}}));
    let corrected = book.utterance("c1", 1);
    assert_eq!(
        corrected["logical_utterance_id"],
        line["logical_utterance_id"]
    );
    assert_eq!(corrected["text"], "Hallo, said Marie.");
    // A re-analysis that gives the line to an evidence-free stranger.
    let stranger = book.candidates(&[&m1], &[("stranger", &["Stranger"], vec![])], Value::Null);
    book.script("c1", &stranger, "stranger", "v3");
    assert_eq!(book.utterance("c1", 1)["logical_character_id"], marie);
    assert_eq!(book.utterance("c1", 1)["voice_id"], "v2");
    assert_ne!(book.utterance("c1", 2)["logical_character_id"], marie);
}

/// Suspicion: a database from before these rules bound candidates by id
/// alone, so its Scripts could name a candidate of another analysis than the
/// one the binding was accepted from. On upgrade such lines keep their speaker.
#[test]
fn an_upgraded_database_keeps_lines_bound_by_candidate_id_alone() {
    let mut book = Book::open();
    let accepted = book.candidates(&[], &[("marie-1", &["Marie"], vec![])], Value::Null);
    let used = book.candidates(&[], &[("marie-1", &["Marie R."], vec![])], Value::Null);
    book.accept(&accepted);
    book.ok("accept_cast", json!({"proposal":accepted,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"marie-1","logical_character_id":"marie","aliases":["Marie"]}]}));
    // Today a second analysis needs the listener's confirmation...
    let base = book.snap()["cast_snapshot_ref"].clone();
    let used_proposal = book.candidates(&[], &[("marie-1", &["Marie R."], vec![])], base);
    book.accept(&used_proposal);
    book.ok("accept_cast", json!({"proposal":used_proposal,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"marie-1","logical_character_id":"marie","aliases":["Marie"],"confirmed_merge":true}]}));
    book.script("c1", &used_proposal, "marie-1", "v2");
    book.hear("c1", 1);
    assert_eq!(book.utterance("c1", 2)["logical_character_id"], "marie");
    let _ = used;
    // ...but an older release kept one binding per candidate id, naming the
    // first analysis, and resolved every Script by id alone.
    let path = book.dir.path().join("book.db");
    book.conductor =
        Conductor::open_with_store(book.dir.path().join("other.db"), book.store.clone()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let raw: String = db
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    state.as_object_mut().unwrap().remove("identity");
    state["candidate_proposals"]["marie-1"] = json!(accepted);
    state["characters"]["marie"]["anchors"] = json!([]);
    db.execute(
        "UPDATE books SET state=?1 WHERE book_id='book'",
        [serde_json::to_string(&state).unwrap()],
    )
    .unwrap();
    drop(db);
    book.conductor = Conductor::open_with_store(&path, book.store.clone()).unwrap();
    let reading = book.snap()["reading_book"].clone();
    book.ok("reanchor", json!({"reading_book":reading}));
    for index in [1, 2] {
        let u = book.utterance("c1", index);
        assert_eq!(
            u["logical_character_id"], "marie",
            "line {index} moved on upgrade"
        );
        assert_eq!(u["voice_id"], "v2");
    }
    // The inherited resolution is not published: the snapshot's bindings are
    // what the database had.
    assert_eq!(
        book.snap()["cast_snapshot"]["bindings"],
        json!([{"candidate_id":"marie-1","logical_character_id":"marie","cast_candidates":accepted}])
    );
}

/// A command that cannot change an identity does not recompute identities.
/// Recomputing reads the raw book; with its bytes gone from the store,
/// conditions, seeking, playback, hearing a narrator line or an already
/// heard speaker, and a narrator voice change all still work.
#[test]
fn commands_that_cannot_change_identity_do_not_recompute_it() {
    let mut book = Book::open();
    let [p1, _, _] = prefix_marie(&mut book);
    book.script("c1", &p1, MARIE, "v2");
    book.hear("c1", 1);
    let narration = book.adopt_line("c1", 0);
    let again = book.adopt_line("c1", 2);
    let raw = book.snap()["reading"]["raw_book"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::remove_file(book.store.root().join("objects").join(&raw)).unwrap();
    book.ok(
        "set_conditions",
        json!({"network_allowed":false,"background_allowed":true,"thermal_state":"normal","power_connected":true}),
    );
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":again.0,"sample_frame":0}),
    );
    book.ok("set_playback", json!({"intent":"playing"}));
    book.record(&narration);
    book.record(&again);
    book.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v3"}),
    );
}

// ---------------------------------------------------------------- contract round 3

/// Chapter 1's Marie heard and chapter 2's Marie derived; chapter 2's first
/// line heard, so the same_label question between them is reached.
fn two_maries(book: &mut Book, accepted_as: Option<&str>, labels2: &[&str]) -> (String, String) {
    let m1 = book.mentions("c1", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast1 = book.candidates(
        &[&m1],
        &[(
            "marie-1",
            &["Marie"],
            ids(&[(&m1, "c1-Marie-0"), (&m1, "c1-Marie-1")]),
        )],
        Value::Null,
    );
    if let Some(id) = accepted_as {
        book.accept(&cast1);
        book.ok("accept_cast", json!({"proposal":cast1,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"marie-1","logical_character_id":id,"aliases":["Marie"]}]}));
    }
    book.script("c1", &cast1, "marie-1", "v2");
    book.hear("c1", 1);
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-2",
            labels2,
            ids(&[(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")]),
        )],
        Value::Null,
    );
    book.script("c2", &cast2, "marie-2", "v3");
    book.hear("c2", 0);
    let a = book.utterance("c1", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let b = book.utterance("c2", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    (a, b)
}

/// Item 1: merge_characters returns finish_current_utterance.
#[test]
fn merge_result_says_whether_the_current_utterance_finishes() {
    let mut book = Book::open();
    let (a, b) = two_maries(&mut book, None, &["Marie"]);
    let receipt = book.ok(
        "merge_characters",
        json!({"logical_character_id":b,"into_logical_character_id":a}),
    );
    let result = receipt.result.as_object().unwrap();
    assert_eq!(
        result
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "affected_utterance_ids",
            "cast_snapshot",
            "finish_current_utterance",
            "into_logical_character_id",
            "logical_character_id"
        ]
        .map(String::from)
        .into()
    );
    assert!(result["finish_current_utterance"].is_boolean());
}

/// Item 2: separate_characters returns the cast snapshot.
#[test]
fn separate_result_carries_the_cast_snapshot() {
    let mut book = Book::open();
    let (a, b) = two_maries(&mut book, None, &["Marie"]);
    let receipt = book.ok(
        "separate_characters",
        json!({"logical_character_ids":[b,a]}),
    );
    assert_eq!(receipt.result["logical_character_ids"], json!([b, a]));
    assert_eq!(
        receipt.result["cast_snapshot"],
        book.snap()["cast_snapshot"],
        "{}",
        receipt.result
    );
}

/// Item 3: identity_proposals is present, possibly empty, in every snapshot.
#[test]
fn identity_proposals_are_always_in_the_snapshot() {
    let book = Book::open();
    assert_eq!(book.snap().get("identity_proposals"), Some(&json!([])));
}

/// Item 4: a current derived id is not an accept_cast logical_character_id.
#[test]
fn accept_cast_refuses_a_derived_id() {
    let mut book = Book::open();
    let m1 = book.mentions("c1", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let cast = book.candidates(
        &[&m1],
        &[
            (
                "marie-1",
                &["Marie"],
                ids(&[(&m1, "c1-Marie-0"), (&m1, "c1-Marie-1")]),
            ),
            ("other", &["Someone"], vec![]),
        ],
        Value::Null,
    );
    book.script("c1", &cast, "marie-1", "v2");
    let derived = book.utterance("c1", 1)["logical_character_id"].clone();
    assert!(book.snap()["characters"]
        .get(derived.as_str().unwrap())
        .is_none());
    book.accept(&cast);
    let refused = book.send("accept_cast", json!({"proposal":cast,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"other","logical_character_id":derived,"aliases":["Someone"]}]}));
    assert!(!refused.accepted, "a derived id was accepted as a new id");
    assert_eq!(refused.error.unwrap()["code"], "invalid_input");
}

/// Item 5: a proposal's parties are ordered by id.
#[test]
fn proposal_parties_are_ordered_by_id() {
    let mut book = Book::open();
    let (zoe, derived) = two_maries(&mut book, Some("zoe"), &["Marie"]);
    assert_eq!(zoe, "zoe");
    let proposals = book.proposals();
    assert_eq!(proposals.as_array().unwrap().len(), 1, "{proposals}");
    let parties = proposals[0]["parties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["logical_character_id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    let mut sorted = parties.clone();
    sorted.sort();
    assert_eq!(parties, sorted);
    assert!(parties.contains(&derived));
}

/// Item 6 (I8): a derived party shows only the labels its reached lines name.
/// Chapter 2's analysis also calls her "Arnoux", a name no reached line carries.
#[test]
fn a_derived_party_shows_only_labels_named_by_reached_lines() {
    let mut book = Book::open();
    let (_, derived) = two_maries(&mut book, None, &["Marie", "Arnoux"]);
    let proposals = book.proposals();
    let party = proposals[0]["parties"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["logical_character_id"] == derived.as_str())
        .unwrap()
        .clone();
    assert_eq!(party["accepted"], false);
    assert_eq!(party["labels"], json!(["Marie"]), "{party}");
}

/// Source offset of the end of a chapter's `index`th utterance.
fn heard_end(book: &Book, chapter: &str, index: usize) -> usize {
    let start = source_offset(chapter, "", 0);
    start
        + book.utterance(chapter, index)["range"]["end"]
            .as_u64()
            .unwrap() as usize
}
/// Everything published lies within heard text: every anchor of every
/// accepted character ends at or before the horizon, its labels are named by
/// published anchors (or are their texts), and every proposal's evidence and
/// derived-party labels are reached.
fn assert_nothing_beyond(book: &Book, horizon: usize) {
    let snap = book.snap();
    for c in snap["cast_snapshot"]["characters"].as_array().unwrap() {
        let quotes = c["anchors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                assert!(
                    a["range"]["end"].as_u64().unwrap() as usize <= horizon,
                    "published beyond the horizon {horizon}: {a}"
                );
                a["quote"].as_str().unwrap().to_lowercase()
            })
            .collect::<std::collections::BTreeSet<_>>();
        for label in c["labels"].as_array().unwrap() {
            assert!(
                quotes.contains(&label.as_str().unwrap().to_lowercase()),
                "label {label} not named by a published line: {c}"
            );
        }
    }
    for p in snap["identity_proposals"].as_array().unwrap() {
        for a in p["evidence"].as_array().unwrap() {
            assert!(
                a["range"]["end"].as_u64().unwrap() as usize <= horizon,
                "{p}"
            );
        }
    }
}
fn published(book: &Book) -> Value {
    json!(book.snap()["cast_snapshot"]["characters"]
        .as_array()
        .unwrap()
        .iter()
        .map(
            |c| json!({"id":c["logical_character_id"],"labels":c["labels"],"anchors":c["anchors"]})
        )
        .collect::<Vec<_>>())
}

/// Item 10: her first line precedes the tag that names her. Accepted on that
/// line with nothing reached to publish, she gains her name and anchor once
/// the listener hears the line that carries them.
#[test]
fn a_character_heard_before_her_name_is_published_once_it_is_heard() {
    let mut book = Book::open();
    let m1 = book.mentions("c1", &[("Marie", 2, "name")]);
    let cast = book.candidates(
        &[&m1],
        &[("marie-1", &["Marie"], ids(&[(&m1, "c1-Marie-2")]))],
        Value::Null,
    );
    book.script("c1", &cast, "marie-1", "v2");
    book.hear("c1", 1);
    let id = book.utterance("c1", 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let snap = book.snap();
    assert_eq!(snap["characters"][&id]["aliases"], json!([]));
    assert_eq!(snap["characters"][&id]["anchors"], json!([]));
    assert_nothing_beyond(&book, heard_end(&book, "c1", 1));
    book.hear("c1", 2);
    let snap = book.snap();
    assert_eq!(snap["characters"][&id]["aliases"], json!(["Marie"]));
    let anchors = snap["characters"][&id]["anchors"].as_array().unwrap();
    assert_eq!(anchors.len(), 1);
    assert_eq!(
        anchors[0]["range"]["start"].as_u64().unwrap() as usize,
        source_offset("c1", "Marie", 2)
    );
    assert_nothing_beyond(&book, heard_end(&book, "c1", 2));
}

/// Prefix analyses of a two-chapter book: chapter 1's knows Marie by her two
/// speech tags; the chapters 1..2 analysis has the same chapter-1 lines and
/// adds chapter 2's, where the narration also calls her "back".
fn two_chapter_marie(book: &mut Book) -> [ArtifactRef; 2] {
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let m2 = book.mentions(
        "c2",
        &[
            ("Marie", 0, "name"),
            ("back", 0, "name"),
            ("Marie", 1, "name"),
        ],
    );
    let e1 = [(&m1, "c1-Marie-1"), (&m1, "c1-Marie-2")];
    let e2 = [(&m2, "c2-Marie-0"), (&m2, "c2-back-0"), (&m2, "c2-Marie-1")];
    [
        book.candidates(&[&m1], &[(MARIE, &["Marie"], ids(&e1))], Value::Null),
        book.candidates(
            &[&m1, &m2],
            &[(MARIE, &["Marie", "back"], ids(&[&e1[..], &e2[..]].concat()))],
            Value::Null,
        ),
    ]
}

/// I11 (item 10): what is published is a function of the lines and the
/// horizon, not of when analysis arrived. Chapter 2's analysis arrives before
/// anything is heard, or after the first, second or third line of chapter 1:
/// the cast snapshot is the same after every heard line, and never beyond
/// the horizon.
#[test]
fn publication_does_not_depend_on_when_analysis_arrived() {
    let lines = [("c1", 0), ("c1", 1), ("c1", 2), ("c2", 0), ("c2", 1)];
    let run = |arrives_after: usize| {
        let mut book = Book::open();
        let [p1, p2] = two_chapter_marie(&mut book);
        book.script("c1", &p1, MARIE, "v2");
        if arrives_after == 0 {
            book.script("c2", &p2, MARIE, "v3");
        }
        let mut seen = vec![];
        for (n, (chapter, index)) in lines.iter().enumerate() {
            book.hear(chapter, *index);
            assert_nothing_beyond(&book, heard_end(&book, chapter, *index));
            seen.push(published(&book));
            if n + 1 == arrives_after {
                book.script("c2", &p2, MARIE, "v3");
                // Same horizon, same lines up to it: the same snapshot.
                seen.push(published(&book));
            }
        }
        seen
    };
    let ahead = run(0);
    for arrives_after in 1..=3 {
        let mut later = run(arrives_after);
        let arrival = later.remove(arrives_after);
        assert_eq!(
            arrival,
            ahead[arrives_after - 1],
            "just after analysis arrived after line {arrives_after}"
        );
        for (n, (a, b)) in ahead.iter().zip(&later).enumerate() {
            assert_eq!(
                a, b,
                "analysis after line {arrives_after}, at heard line {n}"
            );
        }
    }
    // Heard through chapter 2: chapter 1's lines, and the first line naming
    // each label ("back" in chapter 2); chapter 2's Maries wait for chapter 3.
    let end = &ahead[4][0];
    assert_eq!(end["labels"], json!(["Marie", "back"]));
    let starts = end["anchors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["range"]["start"].as_u64().unwrap() as usize)
        .collect::<Vec<_>>();
    assert_eq!(
        starts,
        [
            source_offset("c1", "Marie", 1),
            source_offset("c1", "Marie", 2),
            source_offset("c2", "back", 0)
        ]
    );
    // In chapter 1, only the first line naming her.
    assert_eq!(ahead[2][0]["anchors"].as_array().unwrap().len(), 1);
}

// ---------------------------------------------------------------- labels and cost

/// Chapter 5's speaker: "she" in her first line, named Anna in her second.
fn anna(book: &mut Book) -> (ArtifactRef, ArtifactRef, ArtifactRef) {
    let m5 = book.mentions("c5", &[("she", 0, "pronoun"), ("Anna", 0, "name")]);
    let tag_only = book.candidates(
        &[&m5],
        &[("anna", &["Anna"], ids(&[(&m5, "c5-Anna-0")]))],
        Value::Null,
    );
    let full = book.candidates(
        &[&m5],
        &[(
            "anna",
            &["Anna"],
            ids(&[(&m5, "c5-she-0"), (&m5, "c5-Anna-0")]),
        )],
        Value::Null,
    );
    (m5, tag_only, full)
}
fn aliases(book: &Book, id: &Value) -> Value {
    book.snap()["characters"][id.as_str().unwrap()]["aliases"].clone()
}

/// Labels are a function of what is published: a pronoun heard before her
/// name stands in as a placeholder and is replaced by the name, whether the
/// analysis that links them came ahead of the listener or after.
#[test]
fn a_placeholder_gives_way_to_the_name_whenever_analysis_arrived() {
    let mut ahead = Book::open();
    let (_, _, full) = anna(&mut ahead);
    ahead.script("c5", &full, "anna", "v2");
    ahead.hear("c5", 1);
    let id = ahead.utterance("c5", 1)["logical_character_id"].clone();
    assert_eq!(aliases(&ahead, &id), json!(["she"]), "a placeholder");
    ahead.hear("c5", 2);
    assert_eq!(aliases(&ahead, &id), json!(["Anna"]));

    let mut late = Book::open();
    let (_, tag_only, full) = anna(&mut late);
    late.script("c5", &tag_only, "anna", "v2");
    late.hear("c5", 1);
    late.hear("c5", 2);
    let late_id = late.utterance("c5", 1)["logical_character_id"].clone();
    late.script("c5", &full, "anna", "v2");
    assert_eq!(late.utterance("c5", 2)["logical_character_id"], late_id);
    assert_eq!(aliases(&late, &late_id), json!(["Anna"]));
    // The same labels and anchors (the ids differ: the first analyses differ).
    let strip = |v: Value| {
        json!(v
            .as_array()
            .unwrap()
            .iter()
            .map(|c| json!([c["labels"], c["anchors"]]))
            .collect::<Vec<_>>())
    };
    assert_eq!(strip(published(&ahead)), strip(published(&late)));
}

/// Labels the host gave in accept_cast are never replaced or reordered.
#[test]
fn host_labels_survive_publication() {
    let mut book = Book::open();
    let (_, _, full) = anna(&mut book);
    book.accept(&full);
    book.ok("accept_cast", json!({"proposal":full,"base_revision":book.snap()["revision"],"characters":[{"candidate_id":"anna","logical_character_id":"anna","aliases":["Miss A"]}]}));
    book.script("c5", &full, "anna", "v2");
    book.hear("c5", 1);
    book.hear("c5", 2);
    let labels = aliases(&book, &json!("anna"));
    assert_eq!(labels[0], "Miss A", "{labels}");
    assert!(
        !labels.as_array().unwrap().contains(&json!("she")),
        "{labels}"
    );
}

/// A description-only speaker without a label keeps its description text.
#[test]
fn a_description_only_speaker_keeps_its_description_text() {
    let mut book = Book::open();
    let m3 = book.mentions(
        "c3",
        &[("waiter", 0, "description"), ("waiter", 1, "description")],
    );
    let cast = book.candidates(
        &[&m3],
        &[("w", &[], ids(&[(&m3, "c3-waiter-0"), (&m3, "c3-waiter-1")]))],
        Value::Null,
    );
    book.script("c3", &cast, "w", "v2");
    book.hear("c3", 1);
    let id = book.utterance("c3", 1)["logical_character_id"].clone();
    assert_eq!(aliases(&book, &id), json!(["waiter"]));
}

fn cast_snapshot_objects(book: &Book) -> usize {
    std::fs::read_dir(book.store.root().join("objects"))
        .unwrap()
        .filter(|e| {
            std::fs::read(e.as_ref().unwrap().path())
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .is_some_and(|v| v["schema_id"] == "whisperbook.cast_snapshot")
        })
        .count()
}

/// Cost: hearing a line that only reaches more mentions of a known name
/// writes no cast snapshot; the first line of the next chapter publishes
/// them in one. Publication never re-plans: Scripts and wanted keys stay.
#[test]
fn publication_is_batched_by_chapter_and_names_and_never_replans() {
    let mut book = Book::open();
    let [p1, p2, _] = prefix_marie(&mut book);
    book.script("c1", &p1, MARIE, "v2");
    book.script("c2", &p2, MARIE, "v2");
    book.hear("c1", 1);
    let id = book.utterance("c1", 1)["logical_character_id"].clone();
    let before = cast_snapshot_objects(&book);
    book.hear("c1", 2);
    assert_eq!(
        cast_snapshot_objects(&book),
        before,
        "a mention of a known name"
    );
    let snap = book.snap();
    // Every wanted key but the heard line's own (adopted, so realized).
    let heard = book.utterance("c2", 0)["logical_utterance_id"].clone();
    let keys = |snap: &Value| {
        snap["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["logical_utterance_id"] != heard)
            .map(|u| u["wanted_key"].clone())
            .collect::<Vec<_>>()
    };
    book.hear("c2", 0);
    assert_eq!(cast_snapshot_objects(&book), before + 1, "a new chapter");
    let after = book.snap();
    assert_eq!(after["script_refs"], snap["script_refs"]);
    assert_eq!(keys(&after), keys(&snap));
    // Chapter 1's three Maries are now published; chapter 2's first, not
    // the first naming her, waits for chapter 3.
    assert_eq!(
        after["characters"][id.as_str().unwrap()]["anchors"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}
