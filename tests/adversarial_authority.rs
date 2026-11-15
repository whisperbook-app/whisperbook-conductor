//! Adversarial authority tests (reviewer). Fixture copied from identity_authority.rs.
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
const BLOCKS: [(&str, &str, &[&str]); 3] = [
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
];

/// (candidate id, labels, evidence as (mention set, mention id)).
type CandidateSpec<'a> = (&'a str, &'a [&'a str], Vec<(ArtifactRef, String)>);

struct Book {
    _dir: tempfile::TempDir,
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
            _dir: dir,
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
    /// Prepare, synthesize, adopt and hear one line completely.
    fn hear(&mut self, chapter: &str, index: usize) {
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
        self.ok(
            "record_playback",
            json!({"logical_utterance_id":u["logical_utterance_id"],"take":take,"start_frame":0,"end_frame":100}),
        );
    }
    #[allow(dead_code)] // lint only (author): unused by these scenarios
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

/// R3 / R7. accept_cast maps a candidate holding the lines of two accepted
/// characters onto one of them without confirmed_merge, because it overlaps
/// the target. Marie's anchors are copied into Anna. A later re-analysis of
/// chapter 1 then ties between Marie and Anna and Marie's unheard line goes to
/// Anna: a heard character silently absorbed, with no listener merge.
#[test]
fn accept_cast_copies_one_heard_characters_anchors_into_another() {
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
    let all1 = [
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ];
    let all2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
    let cast = book.candidates(
        &[&m1, &m2],
        &[
            ("marie-1", &["Marie"], ids(&all1)),
            ("anna-2", &["Anna"], ids(&all2)),
            ("both", &["Anna"], ids(&[&all1[..], &all2[..]].concat())),
        ],
        Value::Null,
    );
    book.accept(&cast);
    book.ok(
        "accept_cast",
        json!({"proposal":cast,"base_revision":book.snap()["revision"],"characters":[
        {"candidate_id":"marie-1","logical_character_id":"marie","aliases":["Marie"]},
        {"candidate_id":"anna-2","logical_character_id":"anna","aliases":["Anna"]}]}),
    );
    book.script("c1", &cast, "marie-1", "v2");
    book.hear("c1", 1);
    assert_eq!(book.utterance("c1", 2)["logical_character_id"], "marie");
    // The host maps "both" onto Anna; it overlaps Anna, and also Marie.
    let base = book.snap()["cast_snapshot_ref"].clone();
    let again = book.candidates(
        &[&m1, &m2],
        &[("both", &["Anna"], ids(&[&all1[..], &all2[..]].concat()))],
        base,
    );
    book.accept(&again);
    let r = book.send(
        "accept_cast",
        json!({"proposal":again,"base_revision":book.snap()["revision"],"characters":[
        {"candidate_id":"both","logical_character_id":"anna","aliases":["Anna"]}]}),
    );
    if !r.accepted {
        return; // refused without confirmed_merge: what R3 asks for
    }
    let anna_anchors = book.snap()["characters"]["anna"]["anchors"]
        .as_array()
        .unwrap()
        .len();
    eprintln!("accept_cast accepted; anna now has {anna_anchors} anchors");
    // An ordinary re-analysis of chapter 1, new ids, same lines.
    let reanalysed = book.candidates(&[&m1], &[("x", &["Marie"], ids(&all1))], Value::Null);
    book.script("c1", &reanalysed, "x", "v3");
    let u = book.utterance("c1", 2);
    assert_eq!(
        u["logical_character_id"], "marie",
        "Marie's unheard line now speaks as {}",
        u["logical_character_id"]
    );
    assert_eq!(u["voice_id"], "v2");
}

/// R5 (shown). Analyses are prefix analyses: chapter 1's knows "Marie";
/// chapter 2's (chapters 1..2) also calls her "Mme Arnoux". The listener is
/// positioned inside chapter 1 when chapter 2's Script arrives, so the two
/// unheard candidates auto-merge on chapter-1 lines. Hearing chapter 1 then
/// accepts her with chapter 2's name and chapter 2's anchors in the cast
/// snapshot, before the listener has reached chapter 2.
#[test]
fn hearing_chapter_one_publishes_a_name_and_anchors_from_chapter_two() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let all1 = [
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ];
    let cast1 = book.candidates(&[&m1], &[("marie-1", &["Marie"], ids(&all1))], Value::Null);
    book.script("c1", &cast1, "marie-1", "v2");
    let target = book.utterance("c1", 2)["logical_utterance_id"].clone();
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":target,"sample_frame":0}),
    );
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let all2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-12",
            &["Marie", "Mme Arnoux"],
            ids(&[&all1[..], &all2[..]].concat()),
        )],
        Value::Null,
    );
    book.script("c2", &cast2, "marie-12", "v3");
    eprintln!(
        "c1#1 speaks as {} / c2#1 speaks as {}",
        book.utterance("c1", 1)["logical_character_id"],
        book.utterance("c2", 1)["logical_character_id"]
    );
    book.hear("c1", 1);
    let snap = book.snap();
    let c1_len = block_text("c1").len();
    for c in snap["cast_snapshot"]["characters"].as_array().unwrap() {
        eprintln!("{}", c);
        assert!(
            !c["labels"]
                .as_array()
                .unwrap()
                .contains(&json!("Mme Arnoux")),
            "a name first given in chapter 2 is published while the listener is in chapter 1"
        );
        for a in c["anchors"].as_array().unwrap() {
            assert!(
                (a["range"]["start"].as_u64().unwrap() as usize) < c1_len,
                "an anchor from chapter 2 is published while the listener is in chapter 1: {a}"
            );
        }
    }
}

/// R2 / reload. A derived identity's speakers are recomputed only on some
/// commands. After a seek forward the stored derived view is computed at the
/// old horizon; a later refresh recomputes at the new one. Shows that the
/// state after a sequence depends on whether a refresh ran in between, by
/// comparing the stored view with a fresh recomputation (set_profile-free:
/// we use an idempotent re-accept of the same Script).
#[test]
fn the_derived_view_depends_on_when_it_was_last_refreshed() {
    let mut book = Book::open();
    let m1 = book.mentions(
        "c1",
        &[
            ("Marie", 0, "name"),
            ("Marie", 1, "name"),
            ("Marie", 2, "name"),
        ],
    );
    let all1 = [
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ];
    let cast1 = book.candidates(&[&m1], &[("marie-1", &["Marie"], ids(&all1))], Value::Null);
    let s1 = book.script("c1", &cast1, "marie-1", "v2");
    let m2 = book.mentions("c2", &[("Marie", 0, "name"), ("Marie", 1, "name")]);
    let all2 = [(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")];
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-12",
            &["Marie"],
            ids(&[&all1[..], &all2[..]].concat()),
        )],
        Value::Null,
    );
    book.script("c2", &cast2, "marie-12", "v3");
    let before = book.utterance("c2", 1)["logical_character_id"].clone();
    // Seek to chapter 2 (horizon moves), then back to chapter 1's start.
    let far = book.utterance("c2", 1)["logical_utterance_id"].clone();
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":far,"sample_frame":0}),
    );
    let stale = book.utterance("c2", 1)["logical_character_id"].clone();
    book.accept(&s1); // any command that refreshes
    let fresh = book.utterance("c2", 1)["logical_character_id"].clone();
    let home = book.utterance("c1", 0)["logical_utterance_id"].clone();
    book.ok(
        "set_listening_position",
        json!({"logical_utterance_id":home,"sample_frame":0}),
    );
    let after_back = book.utterance("c2", 1)["logical_character_id"].clone();
    book.accept(&s1);
    let refreshed_back = book.utterance("c2", 1)["logical_character_id"].clone();
    eprintln!("before {before} stale {stale} fresh {fresh} after_back {after_back} refreshed_back {refreshed_back}");
    assert_eq!(
        after_back, refreshed_back,
        "stored identity differs from what a recomputation gives"
    );
}

/// Source offset where a chapter's block starts.
fn chapter_start(chapter: &str) -> usize {
    let mut offset = 0;
    for (id, text, _) in BLOCKS {
        if id == chapter {
            return offset;
        }
        offset += text.len() + 1;
    }
    unreachable!()
}

/// I8 with publication following the horizon (item 10). Prefix analyses
/// whose chapters 1..2 analysis also names her "back" in chapter 2's
/// narration. Heard line by line, narration included: after every line, no
/// accepted character has an anchor ending beyond the horizon or a label no
/// published anchor names, and no proposal shows evidence beyond it; and
/// what was published before is still published.
#[test]
fn nothing_beyond_the_horizon_is_ever_published_as_it_grows() {
    let mut book = Book::open();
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
    let late1 = [(&m1, "c1-Marie-2")];
    let all2 = [(&m2, "c2-Marie-0"), (&m2, "c2-back-0"), (&m2, "c2-Marie-1")];
    let cast1 = book.candidates(&[&m1], &[("marie-1", &["Marie"], ids(&late1))], Value::Null);
    let cast2 = book.candidates(
        &[&m1, &m2],
        &[(
            "marie-12",
            &["Marie", "back"],
            ids(&[&[(&m1, "c1-Marie-0"), (&m1, "c1-Marie-2")][..], &all2[..]].concat()),
        )],
        Value::Null,
    );
    book.script("c1", &cast1, "marie-1", "v2");
    book.script("c2", &cast2, "marie-12", "v3");
    let mut before: Vec<Value> = vec![];
    for (chapter, index) in [("c1", 0), ("c1", 1), ("c1", 2), ("c2", 0), ("c2", 1)] {
        book.hear(chapter, index);
        let horizon = chapter_start(chapter)
            + book.utterance(chapter, index)["range"]["end"]
                .as_u64()
                .unwrap() as usize;
        let snap = book.snap();
        let characters = snap["cast_snapshot"]["characters"]
            .as_array()
            .unwrap()
            .clone();
        for c in &characters {
            let quotes = c["anchors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| {
                    assert!(
                        a["range"]["end"].as_u64().unwrap() as usize <= horizon,
                        "{chapter}#{index}: anchor beyond the horizon {horizon}: {a}"
                    );
                    a["quote"].as_str().unwrap().to_lowercase()
                })
                .collect::<std::collections::BTreeSet<_>>();
            for label in c["labels"].as_array().unwrap() {
                assert!(
                    quotes.contains(&label.as_str().unwrap().to_lowercase()),
                    "{chapter}#{index}: label {label} named by no published line"
                );
            }
        }
        for p in snap["identity_proposals"].as_array().unwrap() {
            for a in p["evidence"].as_array().unwrap() {
                assert!(a["range"]["end"].as_u64().unwrap() as usize <= horizon);
            }
        }
        // Publication only grows.
        for old in &before {
            let now = characters
                .iter()
                .find(|c| c["logical_character_id"] == old["logical_character_id"])
                .expect("an accepted character vanished");
            for a in old["anchors"].as_array().unwrap() {
                assert!(now["anchors"].as_array().unwrap().contains(a));
            }
            for l in old["labels"].as_array().unwrap() {
                assert!(now["labels"].as_array().unwrap().contains(l));
            }
        }
        before = characters;
    }
    // At the end she is published with both names: chapter 1's lines, and
    // chapter 2's first line naming "back"; its Maries wait for chapter 3.
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["anchors"].as_array().unwrap().len(), 3);
    let labels = before[0]["labels"].as_array().unwrap();
    assert!(labels.contains(&json!("Marie")) && labels.contains(&json!("back")));
}
