//! A description candidate ("the doctor") that the owner confirms is a named
//! character ("Mr. Losberne") is re-bound with the existing `accept_cast`: one
//! binding {description candidate -> the named character's logical id}, without
//! `confirmed_merge`, and with no aliases (the app's exact payload). These
//! tests record what a window book then does: the fragments adopted later voice
//! the description's lines as the named character, and the lines of an earlier
//! fragment are re-voiced too (the overlay rebuild re-derives every covered
//! line from the bindings). Binding the description back to its own character
//! (the app's undo) returns every one of its lines.
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::PageQuery,
    window_plan::{plan_window, PlanWindowPayload},
    BookCommand, CommandReceipt, Conductor,
};

const WIDTH: usize = 999;
const CHAPTERS: usize = 4;
const NAMED: &str = "cand-losberne";
const DOCTOR: &str = "cand-doctor";
/// An id that sorts after NAMED.
const DOCTOR_LATE: &str = "cand-zdoctor";

fn chapter_id(chapter: usize) -> String {
    format!("c{chapter}")
}
fn block_id(chapter: usize) -> String {
    format!("b{chapter}")
}

struct Book {
    store: Store,
    conductor: Conductor,
    reading: ArtifactRef,
    reading_doc: Value,
    library: ArtifactRef,
    next: u64,
    _dir: tempfile::TempDir,
}

impl Book {
    /// An open book whose chapters hold `words` at their places, with its
    /// reading accepted.
    fn open(words: &[(usize, usize, &str)]) -> Self {
        let mut texts = vec![vec![b'.'; WIDTH]; CHAPTERS];
        for (chapter, offset, text) in words {
            texts[*chapter][*offset..*offset + text.len()].copy_from_slice(text.as_bytes());
        }
        let texts = texts
            .into_iter()
            .map(|t| String::from_utf8(t).unwrap())
            .collect::<Vec<_>>();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let text = texts.join("\n");
        let source_text = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        store.write(&source_text, text.as_bytes()).unwrap();
        let source = store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"book.txt","media_type":"text/plain","language":"en","content":source_text})).unwrap();
        let (mut raw_blocks, mut blocks, mut map, mut chapters) = (vec![], vec![], vec![], vec![]);
        for (k, text) in texts.iter().enumerate() {
            let (id, start) = (block_id(k), k * (WIDTH + 1));
            raw_blocks.push(
                json!({"block_id":id,"text":text,"source_range":{"start":start,"end":start+WIDTH}}),
            );
            blocks.push(json!({"block_id":id,"text":text,"role":"narration","source_ranges":[{"start":start,"end":start+WIDTH}]}));
            map.push(json!({"block_id":id,"reading_range":{"start":0,"end":WIDTH},"raw_block_id":id,"raw_range":{"start":0,"end":WIDTH}}));
            chapters
                .push(json!({"chapter_id":chapter_id(k),"title":chapter_id(k),"block_ids":[id]}));
        }
        let raw = store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":raw_blocks,"language":"en","coverage":{"status":"complete"}})).unwrap();
        let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":chapters,"blocks":blocks,"coverage":{"status":"complete"},"source_map":map});
        let reading = store.write_json(&reading_doc).unwrap();
        let voices = ["v1", "v-n", "v-d"].iter().map(|v| json!({"voice_id":v,"engine_id":"test-fixture","preset_id":v,"language":"en","license":"test-only","model_assets":[]})).collect::<Vec<_>>();
        let library = store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":voices})).unwrap();
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut book = Self {
            store,
            conductor,
            reading: reading.clone(),
            reading_doc,
            library,
            next: 0,
            _dir: dir,
        };
        let grants = book.store.closure(std::slice::from_ref(&source)).unwrap();
        let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
        );
        book.accept(&reading);
        book
    }
    fn head(&self) -> Value {
        self.conductor.head("book", &[3], 131072).unwrap()
    }
    fn revision(&self) -> u64 {
        self.head()["revision"].as_u64().unwrap()
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        let command = BookCommand {
            command_id: format!("cmd-{}", self.next),
            book_id: "book".into(),
            expected_revision: if kind == "open_book" {
                0
            } else {
                self.revision()
            },
            command_type: kind.into(),
            payload,
        };
        self.conductor.command(command).unwrap()
    }
    fn ok(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        let receipt = self.send(kind, payload);
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
        receipt
    }
    fn accept(&mut self, artifact: &ArtifactRef) {
        let grants = self.store.closure(std::slice::from_ref(artifact)).unwrap();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[artifact],"input_artifacts":grants}),
        );
    }
    fn segmentation(&self, chapter: usize) -> Value {
        // One narration span, then one dialogue span.
        let spans = [(0, 300, "narration"), (300, WIDTH, "dialogue")].iter().enumerate().map(|(i, (start, end, kind))| json!({"span_id":format!("c{chapter}-s{i}"),"block_id":block_id(chapter),"range":{"start":start,"end":end},"kind":kind})).collect::<Vec<_>>();
        json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":self.reading,"chapter_id":chapter_id(chapter),"spans":spans})
    }
    /// A cast_candidates artifact over (candidate id, label, (chapter, offset,
    /// text)) rows, accepted, on the current cast.
    fn analysis(&mut self, candidates: &[(&str, &str, (usize, usize, &str))]) -> ArtifactRef {
        let base = if self.head()["cast_revision"] == 0 {
            Value::Null
        } else {
            self.head()["cast_snapshot_ref"].clone()
        };
        let mut sets = std::collections::BTreeMap::new();
        for (_, _, (chapter, _, _)) in candidates {
            sets.entry(*chapter).or_insert_with(|| {
                let segmentation = self.store.write_json(&self.segmentation(*chapter)).unwrap();
                let mentions = candidates.iter().filter(|(_, _, (c, _, _))| c == chapter).map(|(_, _, (c, offset, text))| json!({"mention_id":format!("c{c}-{offset}"),"block_id":block_id(*c),"range":{"start":offset,"end":offset+text.len()},"text":text,"kind":"name"})).collect::<Vec<_>>();
                self.store.write_json(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":self.reading,"segmentation":segmentation,"chapter_id":chapter_id(*chapter),"mentions":mentions})).unwrap()
            });
        }
        let mut set_refs = sets.values().collect::<Vec<_>>();
        set_refs.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        let rows = candidates.iter().map(|(id, label, (c, offset, _))| json!({"candidate_id":id,"labels":[label],"evidence":[{"mentions":sets[c],"mention_id":format!("c{c}-{offset}")}]})).collect::<Vec<_>>();
        let cast = self.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":set_refs,"candidates":rows,"base_cast":base})).unwrap();
        self.accept(&cast);
        cast
    }
    /// accept_cast of one candidate to a character, with no aliases and no
    /// confirmed_merge: what the app sends for "Same person" and its undo.
    fn rebind_to(&mut self, cast: &ArtifactRef, candidate: &str, id: &str) {
        self.ok(
            "accept_cast",
            json!({"proposal":cast,"base_revision":self.revision(),"characters":[{"candidate_id":candidate,"logical_character_id":id,"aliases":[]}]}),
        );
    }
    /// accept_cast of an analysis, binding each candidate to the id given.
    fn bind(&mut self, cast: &ArtifactRef, bindings: &[(&str, &str, &str)]) {
        let characters = bindings.iter().map(|(candidate, id, alias)| json!({"candidate_id":candidate,"logical_character_id":id,"aliases":[alias]})).collect::<Vec<_>>();
        self.ok(
            "accept_cast",
            json!({"proposal":cast,"base_revision":self.revision(),"characters":characters}),
        );
    }
    /// Adopt a fragment: the whole of `chapter`, narrated, its dialogue
    /// spoken by `speaker` as `cast` names it, suggested voice `voice`.
    fn adopt(&mut self, chapter: usize, cast: &ArtifactRef, speaker: &str, voice: &str) {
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
        for input in [&segmentation_ref, &attribution_ref, &assignment_ref] {
            self.accept(input);
        }
        let payload: PlanWindowPayload = serde_json::from_value(json!({"reading_book":self.reading,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref,"start_ordinal":0})).unwrap();
        let out = plan_window(
            &payload,
            &self.reading_doc,
            &segmentation,
            &attribution,
            &assignment,
        )
        .unwrap();
        let script = self.store.write_json(&out.script).unwrap();
        let fragment = self.store.write_json(&out.fragment(&script)).unwrap();
        let grants = self.store.closure(std::slice::from_ref(&fragment)).unwrap();
        self.ok(
            "adopt_script_fragment",
            json!({"fragment":fragment,"input_artifacts":grants}),
        );
    }
    fn rows(&self, collection: &str) -> Vec<Value> {
        let (mut rows, mut cursor) = (vec![], None);
        loop {
            let page = self
                .conductor
                .page(PageQuery {
                    book_id: "book".into(),
                    revision: self.revision(),
                    collection: collection.into(),
                    chapter_id: None,
                    cursor,
                    anchor_logical_utterance_id: None,
                    max_items: 64,
                    max_bytes: 131072,
                })
                .unwrap();
            assert_eq!(page["reset_required"], false, "{collection}");
            rows.extend(page["items"].as_array().unwrap().iter().cloned());
            if page["has_more"] == false {
                return rows;
            }
            cursor = Some(serde_json::from_value(page["next_cursor"].clone()).unwrap());
        }
    }
    /// The utterance row of the dialogue line of `chapter`.
    fn dialogue(&self, chapter: usize) -> Value {
        self.rows("utterances")
            .into_iter()
            .find(|row| {
                row["utterance"]["chapter_id"] == chapter_id(chapter).as_str()
                    && row["utterance"]["logical_character_id"] != "narrator"
            })
            .unwrap_or_else(|| panic!("no dialogue line in {}", chapter_id(chapter)))
    }
}

/// N, a named character, and D, a description of the same person, both
/// accepted and voiced; fragment 1 (chapter 0) holds one D line; D is then
/// re-bound to N's logical id; fragment 2 (chapter 3) holds one D line.
fn rebound_book() -> Book {
    rebound_book_with(DOCTOR)
}

fn rebound_book_with(doctor: &str) -> Book {
    let (mut book, rebind) = confirmed_book_with(doctor);
    book.adopt(3, &rebind, doctor, "v-d");
    book
}

/// The book up to the confirm: D re-bound to N, fragment 2 not adopted yet.
fn confirmed_book_with(doctor: &str) -> (Book, ArtifactRef) {
    let mut book = Book::open(&[(1, 0, "Mr. Losberne"), (2, 0, "the doctor")]);
    let cast = book.analysis(&[
        (NAMED, "Mr. Losberne", (1, 0, "Mr. Losberne")),
        (doctor, "the doctor", (2, 0, "the doctor")),
    ]);
    book.bind(
        &cast,
        &[
            (NAMED, "character-N", "Mr. Losberne"),
            (doctor, "character-D", "the doctor"),
        ],
    );
    book.ok(
        "set_voice",
        json!({"logical_character_id":"character-N","voice_id":"v-n"}),
    );
    book.ok(
        "set_voice",
        json!({"logical_character_id":"character-D","voice_id":"v-d"}),
    );
    book.adopt(0, &cast, doctor, "v-d");
    // Before the confirm, fragment 1's D line is the doctor's own.
    let before = book.dialogue(0);
    assert_eq!(before["utterance"]["logical_character_id"], "character-D");
    assert_eq!(before["utterance"]["voice_id"], "v-d");
    // The owner confirms the doctor is Mr. Losberne: one binding, no
    // aliases, no confirmed_merge.
    let rebind = book.analysis(&[(doctor, "the doctor", (2, 0, "the doctor"))]);
    book.rebind_to(&rebind, doctor, "character-N");
    (book, rebind)
}

/// `rebound_book`, then the app's undo: the description is bound back to its
/// own character, again with no aliases and no confirmed_merge.
fn undone_book() -> Book {
    let mut book = rebound_book();
    let again = book.analysis(&[(DOCTOR, "the doctor", (2, 0, "the doctor"))]);
    book.rebind_to(&again, DOCTOR, "character-D");
    // A fragment adopted after the undo (chapter 1's) is the doctor's own too.
    book.adopt(1, &again, DOCTOR, "v-d");
    book
}

/// The labels of a character in the head's accepted cast.
fn labels(book: &Book, id: &str) -> Vec<String> {
    let cast: ArtifactRef =
        serde_json::from_value(book.head()["cast_snapshot_ref"].clone()).unwrap();
    let cast = book.store.json(&cast, std::slice::from_ref(&cast)).unwrap();
    cast["characters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["logical_character_id"] == id)
        .unwrap_or_else(|| panic!("no {id}: {cast}"))["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn description_candidate_rebinds_to_named_character_retroactively() {
    let book = rebound_book();
    let later = book.dialogue(3);
    assert_eq!(later["utterance"]["logical_character_id"], "character-N");
    assert_eq!(later["utterance"]["voice_id"], "v-n");
    // The overlay rebuild re-derives every covered line from candidate_bindings,
    // so the re-bind is retroactive: fragment 1's D line is N's too.
    let earlier = book.dialogue(0);
    assert_eq!(earlier["utterance"]["logical_character_id"], "character-N");
    assert_eq!(earlier["utterance"]["voice_id"], "v-n");
    // The re-bind sent no aliases: "the doctor" is no name of N's.
    assert_eq!(labels(&book, "character-N"), vec!["Mr. Losberne"]);
    // The accepted cast: its bindings (one per candidate) and its characters.
    let cast: ArtifactRef =
        serde_json::from_value(book.head()["cast_snapshot_ref"].clone()).unwrap();
    let cast = book.store.json(&cast, std::slice::from_ref(&cast)).unwrap();
    let bound = |candidate: &str| {
        cast["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["candidate_id"] == candidate)
            .map(|b| b["logical_character_id"].clone())
    };
    assert_eq!(bound(DOCTOR), Some(json!("character-N")));
    assert_eq!(bound(NAMED), Some(json!("character-N")));
    // character-D still exists, with no candidate bound to it.
    let exists = |id: &str| {
        cast["characters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["logical_character_id"] == id)
    };
    assert!(exists("character-D"), "{cast}");
    assert!(exists("character-N"), "{cast}");
    assert!(
        cast["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["logical_character_id"] != "character-D"),
        "{cast}"
    );
}

/// `accept_cast` of a book that is not switched re-derives the lines already
/// adopted at once: the confirm and the undo need no later command to be heard.
#[test]
fn rebind_re_voices_adopted_lines_at_once() {
    let (book, _) = confirmed_book_with(DOCTOR);
    let line = book.dialogue(0);
    assert_eq!(line["utterance"]["logical_character_id"], "character-N");
    assert_eq!(line["utterance"]["voice_id"], "v-n");
}

#[test]
fn undo_re_voices_adopted_lines_at_once() {
    let mut book = rebound_book();
    let again = book.analysis(&[(DOCTOR, "the doctor", (2, 0, "the doctor"))]);
    book.rebind_to(&again, DOCTOR, "character-D");
    for chapter in [0, 3] {
        let line = book.dialogue(chapter);
        assert_eq!(
            line["utterance"]["logical_character_id"], "character-D",
            "c{chapter}"
        );
        assert_eq!(line["utterance"]["voice_id"], "v-d", "c{chapter}");
    }
}

#[test]
fn rebinding_back_returns_every_description_line_to_its_own_character() {
    let book = undone_book();
    for chapter in [0, 1, 3] {
        let line = book.dialogue(chapter);
        assert_eq!(
            line["utterance"]["logical_character_id"], "character-D",
            "c{chapter}"
        );
        assert_eq!(line["utterance"]["voice_id"], "v-d", "c{chapter}");
    }
    // N is unchanged, and the doctor's own character never gained N's name.
    assert_eq!(labels(&book, "character-N"), vec!["Mr. Losberne"]);
    assert_eq!(labels(&book, "character-D"), vec!["the doctor"]);
}

/// The candidate id the effective Script of fragment 2 names for its dialogue line.
fn reverse_lookup(book: &Book) -> Value {
    let row = book.dialogue(3);
    let script: ArtifactRef = serde_json::from_value(row["script"].clone()).unwrap();
    let script = book
        .store
        .json(&script, std::slice::from_ref(&script))
        .unwrap();
    let id = row["utterance"]["script_utterance_id"].clone();
    let item = script["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["utterance_id"] == id)
        .unwrap();
    assert_eq!(item["speaker_kind"], "candidate");
    item["candidate_id"].clone()
}

/// Recorded, not judged: the effective Script names a line of character-N by
/// the first candidate bound to it, and two candidates now carry it. The
/// result depends on BTreeMap key order of candidate_bindings: the doctor when
/// its id sorts before N's, N's candidate when it sorts after.
#[test]
fn rebind_reverse_lookup_is_recorded() {
    assert_eq!(reverse_lookup(&rebound_book_with(DOCTOR)), DOCTOR);
    assert_eq!(reverse_lookup(&rebound_book_with(DOCTOR_LATE)), NAMED);
}
