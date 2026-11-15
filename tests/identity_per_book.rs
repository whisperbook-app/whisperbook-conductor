//! Character identity is switched on per book (docs/adr/0018; the contract's
//! docs/conductor-api.md#character-identity, "Switching a book", "A book that
//! is not switched" and "Conversion"). The 17 `book_cases` of
//! conformance/character-identity.json are replayed against the authority,
//! then the rules they do not model: the four `accept_cast` refusals, the
//! command sent twice, the conversion, and what the bounded reader shows.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::{render_key, PageQuery},
    planner::{self, PlanPayload},
    protocol,
    window_plan::{plan_window, PlanWindowPayload},
    BookCommand, CommandReceipt, Conductor,
};

const IDENTITY: &str = "conductor.character_identity.v1";
/// Bytes of a chapter's one block. With the newline that follows it a chapter
/// is 1000 source bytes, so the line `{chapter, offset, text}` of the vectors
/// has the source range `[1000*chapter+offset, 1000*chapter+offset+len)`.
const WIDTH: usize = 999;
/// A chapter's utterances: one narration span, then two dialogue spans.
const SPANS: [(usize, usize); 3] = [(0, 300), (300, 600), (600, WIDTH)];
/// Chapters c0..c3. No vector line is in c0: fragments are planned there.
const CHAPTERS: usize = 4;

/// A line in vector terms.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Line {
    chapter: usize,
    offset: usize,
    text: String,
}
fn line(chapter: usize, offset: usize, text: &str) -> Line {
    Line {
        chapter,
        offset,
        text: text.into(),
    }
}
fn lines_of(v: &Value) -> Vec<Line> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|l| {
            line(
                l["chapter"].as_u64().unwrap() as usize,
                l["offset"].as_u64().unwrap() as usize,
                l["text"].as_str().unwrap(),
            )
        })
        .collect()
}
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}
/// One candidate of an analysis: its id, labels and evidence lines (names).
struct Candidate {
    id: String,
    labels: Vec<String>,
    lines: Vec<Line>,
}
fn candidate(id: &str, labels: &[&str], lines: &[Line]) -> Candidate {
    Candidate {
        id: id.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        lines: lines.to_vec(),
    }
}
fn chapter_id(chapter: usize) -> String {
    format!("c{chapter}")
}
fn block_id(chapter: usize) -> String {
    format!("b{chapter}")
}

struct Book {
    dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    reading: ArtifactRef,
    reading_doc: Value,
    library: ArtifactRef,
    next: u64,
}
impl Book {
    /// An open book with its reading accepted; `lines` are written at their places.
    fn open(lines: &[Line]) -> Self {
        let mut texts = vec![vec![b'.'; WIDTH]; CHAPTERS];
        for l in lines {
            let cell = &mut texts[l.chapter][l.offset..l.offset + l.text.len()];
            assert!(
                cell.iter().all(|b| *b == b'.') || cell == l.text.as_bytes(),
                "two texts at one place: {l:?}"
            );
            cell.copy_from_slice(l.text.as_bytes());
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
        let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
        );
        book.accept(&reading);
        book
    }
    /// The bounded head: readable for every kind of book.
    fn head(&self) -> Value {
        self.conductor.head("book", &[3], 131072).unwrap()
    }
    fn revision(&self) -> u64 {
        self.head()["revision"].as_u64().unwrap()
    }
    fn cursor(&self) -> u64 {
        self.head()["event_cursor"].as_u64().unwrap()
    }
    fn switched(&self) -> bool {
        self.head().get("character_identity") == Some(&json!(true))
    }
    fn snap(&self) -> Value {
        self.conductor.observe("book", 0).unwrap().snapshot
    }
    /// The stored state, byte for byte.
    fn state_row(&self) -> String {
        rusqlite::Connection::open(self.dir.path().join("book.db"))
            .unwrap()
            .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }
    fn command(&mut self, kind: &str, payload: Value) -> BookCommand {
        self.next += 1;
        BookCommand {
            command_id: format!("cmd-{}", self.next),
            book_id: "book".into(),
            expected_revision: if kind == "open_book" {
                0
            } else {
                self.revision()
            },
            command_type: kind.into(),
            payload,
        }
    }
    fn send(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        let command = self.command(kind, payload);
        self.conductor.command(command).unwrap()
    }
    fn ok(&mut self, kind: &str, payload: Value) -> CommandReceipt {
        let receipt = self.send(kind, payload);
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
        receipt
    }
    /// The command is refused with this wire code, its message names `needle`,
    /// and nothing changed: the stored state has the same bytes.
    fn refused(&mut self, kind: &str, payload: Value, code: &str, needle: &str) {
        let before = self.state_row();
        let receipt = self.send(kind, payload);
        assert!(!receipt.accepted, "{kind} was accepted");
        assert_eq!(receipt.result, Value::Null);
        let error = receipt.error.unwrap();
        assert_eq!(error["code"], code, "{kind}: {error}");
        assert!(
            error["message"].as_str().unwrap().contains(needle),
            "{kind}: {error}"
        );
        assert_eq!(
            self.state_row(),
            before,
            "{kind}: a refusal changed the book"
        );
    }
    fn enable(&mut self) -> CommandReceipt {
        self.ok("enable_character_identity", json!({}))
    }
    fn accept(&mut self, artifact: &ArtifactRef) -> CommandReceipt {
        let grants = self.store.closure(std::slice::from_ref(artifact)).unwrap();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[artifact],"input_artifacts":grants}),
        )
    }
    fn segmentation(&self, chapter: usize) -> Value {
        let spans = SPANS.iter().enumerate().map(|(i, (start, end))| json!({"span_id":format!("c{chapter}-s{i}"),"block_id":block_id(chapter),"range":{"start":start,"end":end},"kind":if i == 0 {"narration"} else {"dialogue"}})).collect::<Vec<_>>();
        json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":self.reading,"chapter_id":chapter_id(chapter),"spans":spans})
    }
    /// A cast_candidates artifact, with one mention set per chapter its lines are in.
    fn analysis(&mut self, candidates: &[Candidate], base: Value) -> ArtifactRef {
        let mut by_chapter: BTreeMap<usize, Vec<&Line>> = BTreeMap::new();
        for l in candidates.iter().flat_map(|c| &c.lines) {
            let list = by_chapter.entry(l.chapter).or_default();
            if !list.contains(&l) {
                list.push(l);
            }
        }
        let mut sets = BTreeMap::new();
        for (chapter, lines) in by_chapter {
            let segmentation = self.store.write_json(&self.segmentation(chapter)).unwrap();
            let mentions = lines.iter().map(|l| json!({"mention_id":format!("c{}-{}",l.chapter,l.offset),"block_id":block_id(chapter),"range":{"start":l.offset,"end":l.offset+l.text.len()},"text":l.text,"kind":"name"})).collect::<Vec<_>>();
            sets.insert(chapter, self.store.write_json(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":self.reading,"segmentation":segmentation,"chapter_id":chapter_id(chapter),"mentions":mentions})).unwrap());
        }
        let mut set_refs = sets.values().collect::<Vec<_>>();
        set_refs.sort_by(|a, b| a.sha256.cmp(&b.sha256));
        let candidates = candidates.iter().map(|c| json!({"candidate_id":c.id,"labels":c.labels,"evidence":c.lines.iter().map(|l| json!({"mentions":sets[&l.chapter],"mention_id":format!("c{}-{}",l.chapter,l.offset)})).collect::<Vec<_>>()})).collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":set_refs,"candidates":candidates,"base_cast":base})).unwrap()
    }
    /// What a new proposal names as its base: the accepted cast, if there is one.
    fn cast_base(&self) -> Value {
        let head = self.head();
        if head["cast_revision"] == 0 {
            Value::Null
        } else {
            head["cast_snapshot_ref"].clone()
        }
    }
    /// An accepted analysis of the current cast and the accept_cast payload
    /// that maps its candidates as `entries` say.
    fn proposal(&mut self, candidates: &[Candidate], entries: Value) -> Value {
        let base = self.cast_base();
        let cast = self.analysis(candidates, base);
        self.accept(&cast);
        json!({"proposal":cast,"base_revision":self.revision(),"characters":entries})
    }
    /// Plan and accept a chapter's Script: both dialogue spans spoken by
    /// `speaker`, suggested `voice`; the narrator is v1.
    fn script(&mut self, chapter: usize, cast: &ArtifactRef, speaker: &str, voice: &str) {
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
    }
    fn utterance(&self, chapter: usize, index: usize) -> Value {
        self.snap()["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|u| u["chapter_id"] == chapter_id(chapter).as_str())
            .nth(index)
            .unwrap()
            .clone()
    }
    /// Prepare, synthesize, adopt and hear one line completely.
    fn hear(&mut self, chapter: usize, index: usize) {
        let u = self.utterance(chapter, index);
        let snap = self.snap();
        let script_ref: ArtifactRef =
            serde_json::from_value(snap["script_refs"][chapter_id(chapter)].clone()).unwrap();
        let text = u["text"].as_str().unwrap();
        let base = u["range"]["start"].as_u64().unwrap() as usize;
        let segments = json!([{"reading_range":{"start":base,"end":base+text.len()},"engine_range":{"start":0,"end":text.len()}}]);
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
    /// The payload that adopts a valid fragment: the whole of chapter c0, read
    /// by the narrator. Its planning inputs are accepted here.
    fn fragment_payload(&mut self) -> Value {
        let segmentation = self.segmentation(0);
        let segmentation_ref = self.store.write_json(&segmentation).unwrap();
        let cast = self.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":null})).unwrap();
        let decisions = segmentation["spans"].as_array().unwrap().iter().map(|s| json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":1,"alternatives":[]})).collect::<Vec<_>>();
        let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":self.reading,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
        let attribution_ref = self.store.write_json(&attribution).unwrap();
        let assignment = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":self.library,"assignments":[],"narrator_voice_id":"v1"});
        let assignment_ref = self.store.write_json(&assignment).unwrap();
        for input in [&segmentation_ref, &attribution_ref, &assignment_ref, &cast] {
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
        json!({"fragment":fragment,"input_artifacts":grants})
    }
    /// Every row of a collection, read one row per page through its cursors.
    fn page_all(&self, collection: &str) -> Vec<Value> {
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
                    max_items: 1,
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
    fn event(&self, cursor: u64) -> Value {
        self.page_all("events")
            .into_iter()
            .find(|e| e["cursor"] == cursor)
            .unwrap()
    }
}
fn marie() -> Vec<Line> {
    vec![line(1, 0, "Marie"), line(1, 27, "Marie")]
}
fn anna() -> Vec<Line> {
    vec![line(2, 0, "Anna"), line(2, 26, "Anna")]
}
fn entry(candidate: &str, id: &str, aliases: &[&str]) -> Value {
    json!({"candidate_id":candidate,"logical_character_id":id,"aliases":aliases})
}

// ------------------------------------------------------------- book_cases

/// The contract's conformance file: the copy under tests/fixtures (the bytes
/// of contract commit 3cef3d6), or the contract tree named by WB_CONTRACT_DIR.
fn vectors() -> Value {
    let path = match std::env::var("WB_CONTRACT_DIR") {
        Ok(dir) => std::path::Path::new(&dir).join("conformance/character-identity.json"),
        Err(_) => std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/character-identity.json"),
    };
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// What this Conductor says for each of the table's names of a refusing rule.
/// Only `unconfirmed_merge` is named on the wire.
fn needle(reason: &str) -> &'static str {
    match reason {
        "not_switched" => "this book is not switched",
        "window_book" => "is not available in a window book",
        "switched_book" => "a book switched to character identity cannot adopt a script fragment",
        "cast_not_convertible" => "cast_not_convertible",
        "unconfirmed_merge" => "unconfirmed_merge",
        "lines_of_accepted_character" => "the anchored lines of candidate",
        other => panic!("no message known for reason {other}"),
    }
}

/// One book of the table, built with commands: its accepted characters (by
/// candidate id, or under the identity rules when the book starts switched),
/// what was heard, and its fragments.
fn case_book(case: &Value) -> Book {
    let spec = &case["book"];
    let characters = spec["characters"].as_array().unwrap();
    let mut lines = characters
        .iter()
        .flat_map(|c| lines_of(&c["anchors"]))
        .collect::<Vec<_>>();
    for command in case["commands"].as_array().unwrap() {
        if let Some(candidate) = command.get("candidate") {
            lines.extend(lines_of(&candidate["evidence"]));
        }
    }
    let mut book = Book::open(&lines);
    if spec["character_identity"] == true {
        book.enable();
    }
    if !characters.is_empty() {
        let setup = |c: &Value| format!("setup-{}", c["logical_character_id"].as_str().unwrap());
        let candidates = characters
            .iter()
            .map(|c| Candidate {
                id: setup(c),
                labels: strings(&c["labels"]),
                lines: lines_of(&c["anchors"]),
            })
            .collect::<Vec<_>>();
        let entries = characters.iter().map(|c| json!({"candidate_id":setup(c),"logical_character_id":c["logical_character_id"],"aliases":c["labels"]})).collect::<Vec<_>>();
        let payload = book.proposal(&candidates, json!(entries));
        let cast: ArtifactRef = serde_json::from_value(payload["proposal"].clone()).unwrap();
        book.ok("accept_cast", payload);
        // A heard character: a line of its chapter's Script is heard as it.
        let mut scripted = vec![];
        for c in characters.iter().filter(|c| c["heard"] == true) {
            let chapter = lines_of(&c["anchors"])[0].chapter;
            assert!(
                !scripted.contains(&chapter),
                "one heard speaker per chapter"
            );
            scripted.push(chapter);
            book.script(chapter, &cast, &setup(c), "v2");
            book.hear(chapter, 1);
        }
    }
    for _ in 0..spec["fragments"].as_u64().unwrap() {
        let payload = book.fragment_payload();
        book.ok("adopt_script_fragment", payload);
    }
    book
}

#[test]
fn contract_book_cases_hold_against_the_authority() {
    let vectors = vectors();
    let advertised = strings(&protocol::describe()["operations"][0]["features"]);
    assert!(advertised.iter().any(|f| f == IDENTITY));
    let (mut executed, mut not_executable) = (0, vec![]);
    for case in vectors["book_cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let features = strings(&case["book"]["features"]);
        assert!(features.iter().all(|f| advertised.contains(f)), "{id}");
        // This Conductor always advertises the token: a book of a Conductor
        // without it cannot be built here.
        if !features.iter().any(|f| f == IDENTITY) {
            not_executable.push(id.to_owned());
            continue;
        }
        let mut book = case_book(case);
        let spec = &case["book"];
        assert_eq!(book.switched(), spec["character_identity"] == true, "{id}");
        assert_eq!(
            book.head()["counts"]["fragments"],
            spec["fragments"],
            "{id}"
        );
        let mut events = 0;
        let mut sent: BTreeMap<String, (BookCommand, Value)> = BTreeMap::new();
        for (n, command) in case["commands"].as_array().unwrap().iter().enumerate() {
            let name = format!("{id} command {}", n + 1);
            let kind = command["type"].as_str().unwrap();
            let expected = &command["expected"];
            let command_id = command["command_id"].as_str().unwrap();
            let receipt = if let Some((first, receipt)) = sent.get(command_id) {
                // A repeated command_id is a retry: the first receipt, no event.
                let before = book.cursor();
                let again = book.conductor.command(first.clone()).unwrap();
                assert_eq!(&serde_json::to_value(&again).unwrap(), receipt, "{name}");
                assert_eq!(book.cursor(), before, "{name}: a retry records no event");
                again
            } else {
                let payload = match kind {
                    "enable_character_identity" => json!({}),
                    "accept_cast" => {
                        let c = &command["candidate"];
                        let candidate = Candidate {
                            id: c["candidate_id"].as_str().unwrap().into(),
                            labels: strings(&c["labels"]),
                            lines: lines_of(&c["evidence"]),
                        };
                        let mut entry = command["mapping"].clone();
                        entry["candidate_id"] = c["candidate_id"].clone();
                        entry["aliases"] = c["labels"].clone();
                        book.proposal(&[candidate], json!([entry]))
                    }
                    "merge_characters" => {
                        json!({"logical_character_id":command["logical_character_id"],"into_logical_character_id":command["into_logical_character_id"]})
                    }
                    "separate_characters" => {
                        json!({"logical_character_ids":command["logical_character_ids"]})
                    }
                    "adopt_script_fragment" => book.fragment_payload(),
                    other => panic!("{name}: {other}"),
                };
                let mut wire = book.command(kind, payload);
                wire.command_id = format!("{id}-{command_id}");
                let (before, state) = (book.cursor(), book.state_row());
                let receipt = book.conductor.command(wire.clone()).unwrap();
                // One event when accepted; a refusal changes nothing.
                assert_eq!(book.cursor() - before, receipt.accepted as u64, "{name}");
                if receipt.accepted {
                    assert_eq!(receipt.event_cursor, before + 1, "{name}");
                    let event = book.event(receipt.event_cursor);
                    assert_eq!(event["type"], kind, "{name}");
                    assert_eq!(event["revision"], receipt.revision, "{name}");
                    if kind == "enable_character_identity" {
                        assert_eq!(event["payload"], receipt.result, "{name}");
                    }
                } else {
                    assert_eq!(
                        book.state_row(),
                        state,
                        "{name}: a refusal changed the book"
                    );
                    assert_eq!(receipt.result, Value::Null, "{name}");
                }
                events += receipt.accepted as u64;
                sent.insert(
                    command_id.into(),
                    (wire, serde_json::to_value(&receipt).unwrap()),
                );
                receipt
            };
            assert_eq!(
                receipt.accepted, expected["accepted"],
                "{name}: {:?}",
                receipt.error
            );
            if kind == "enable_character_identity" && receipt.accepted {
                assert_eq!(
                    receipt.result,
                    json!({"changed":expected["changed"]}),
                    "{name}"
                );
            } else {
                assert!(expected.get("changed").is_none(), "{name}");
            }
            if !receipt.accepted {
                let error = receipt.error.as_ref().unwrap();
                assert_eq!(error["code"], expected["error"], "{name}: {error}");
                let reason = expected["reason"].as_str().unwrap();
                assert!(
                    error["message"].as_str().unwrap().contains(needle(reason)),
                    "{name}: {reason}: {error}"
                );
            }
            let after = &expected["book"];
            assert_eq!(
                book.switched(),
                after["character_identity"] == true,
                "{name}"
            );
            assert_eq!(
                book.head()["counts"]["fragments"],
                after["fragments"],
                "{name}"
            );
            assert_eq!(json!(events), after["events"], "{name}");
        }
        executed += 1;
    }
    assert_eq!(executed, 16);
    assert_eq!(not_executable, ["conductor-without-the-token"]);
}

// ------------------------------------------- the four accept_cast refusals

/// Marie (heard in chapter 1) and Anna accepted from one analysis, in a book
/// that is switched first or not at all.
fn cast_book(switched: bool, extra: &[Line]) -> Book {
    let mut lines = [marie(), anna()].concat();
    lines.extend(extra.iter().cloned());
    let mut book = Book::open(&lines);
    if switched {
        book.enable();
    }
    let payload = book.proposal(
        &[
            candidate("setup-marie", &["Marie"], &marie()),
            candidate("setup-anna", &["Anna"], &anna()),
        ],
        json!([
            entry("setup-marie", "marie", &["Marie"]),
            entry("setup-anna", "anna", &["Anna"])
        ]),
    );
    let cast: ArtifactRef = serde_json::from_value(payload["proposal"].clone()).unwrap();
    book.ok("accept_cast", payload);
    book.script(1, &cast, "setup-marie", "v2");
    book.hear(1, 1);
    book
}

/// The same mapping on the same cast: accepted by candidate id in a book that
/// is not switched, refused by the identity rules in a switched one.
fn accepted_until_switched(lines: &[Line], target: &str, code: &str, needle: &str) {
    let extra = lines
        .iter()
        .filter(|l| !marie().contains(l) && !anna().contains(l))
        .cloned()
        .collect::<Vec<_>>();
    for switched in [false, true] {
        let mut book = cast_book(switched, &extra);
        let payload = book.proposal(
            &[candidate("later", &["Marie"], lines)],
            json!([entry("later", target, &["Marie"])]),
        );
        if switched {
            book.refused("accept_cast", payload, code, needle);
        } else {
            let accepted = book.ok("accept_cast", payload);
            let snap = book.snap();
            assert_eq!(snap["candidate_bindings"]["later"], target);
            assert_eq!(accepted.result["cast_snapshot"], snap["cast_snapshot"]);
            assert_eq!(snap["cast_snapshot"]["redirects"], json!([]));
            assert!(snap.get("character_identity").is_none());
            assert!(snap.get("identity_proposals").is_none());
        }
    }
}

#[test]
fn a_candidate_without_a_shared_line_maps_onto_a_character_until_the_book_is_switched() {
    accepted_until_switched(
        &[line(2, 40, "Marie"), line(2, 60, "Marie")],
        "marie",
        "invalid_input",
        "unconfirmed_merge: candidate later shares no anchored lines with accepted character marie",
    );
}

#[test]
fn a_candidate_holding_two_characters_maps_onto_one_until_the_book_is_switched() {
    accepted_until_switched(
        &[marie(), anna()].concat(),
        "marie",
        "invalid_input",
        "unconfirmed_merge: candidate later holds the anchored lines of accepted character anna as well as marie",
    );
}

#[test]
fn a_new_id_for_an_accepted_characters_lines_is_accepted_until_the_book_is_switched() {
    accepted_until_switched(
        &marie(),
        "someone-else",
        "invalid_input",
        "the anchored lines of candidate later are accepted character marie's",
    );
}

#[test]
fn a_derived_speaker_id_is_a_plain_id_until_the_book_is_switched() {
    let paul = [line(2, 40, "Paul"), line(2, 60, "Paul")];
    let zoe = [line(3, 0, "Zoe"), line(3, 20, "Zoe")];
    let extra = [&paul[..], &zoe[..]].concat();
    // A switched book: nobody accepted Paul, so his lines speak under a derived id.
    let mut switched = cast_book(true, &extra);
    let analysis = switched.analysis(&[candidate("paul", &["Paul"], &paul)], Value::Null);
    switched.script(2, &analysis, "paul", "v3");
    let derived = switched.utterance(2, 1)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(derived.starts_with("lc-"));
    assert!(switched.snap()["characters"].get(&derived).is_none());
    let mapping = |book: &mut Book| {
        book.proposal(
            &[candidate("zoe", &["Zoe"], &zoe)],
            json!([entry("zoe", &derived, &["Zoe"])]),
        )
    };
    let payload = mapping(&mut switched);
    switched.refused(
        "accept_cast",
        payload,
        "invalid_input",
        "is a derived speaker id",
    );
    // A book that is not switched derives no speaker id: the same string is
    // an id like any other. (Such a book also refuses Paul's Script: a
    // candidate speaks only once its id is accepted, as under 1.1.0.)
    let mut plain = cast_book(false, &extra);
    let payload = mapping(&mut plain);
    plain.ok("accept_cast", payload);
    assert_eq!(plain.snap()["candidate_bindings"]["zoe"], derived.as_str());
    assert!(plain.snap()["characters"].get(&derived).is_some());
}

#[test]
fn a_book_that_is_not_switched_refuses_what_only_identity_gives() {
    let mut book = cast_book(false, &[]);
    for (kind, payload) in [
        (
            "merge_characters",
            json!({"logical_character_id":"anna","into_logical_character_id":"marie"}),
        ),
        (
            "separate_characters",
            json!({"logical_character_ids":["marie","anna"]}),
        ),
    ] {
        book.refused(kind, payload, "unsupported", "this book is not switched");
    }
    // confirmed_merge is refused whatever its value; the entry without it is accepted.
    let later = [line(2, 40, "Marie"), line(2, 60, "Marie")];
    let mut book = cast_book(false, &later);
    for confirmed in [true, false] {
        let mut mapping = entry("later", "marie", &["Marie"]);
        mapping["confirmed_merge"] = json!(confirmed);
        let payload = book.proposal(&[candidate("later", &["Marie"], &later)], json!([mapping]));
        book.refused(
            "accept_cast",
            payload,
            "unsupported",
            "this book is not switched",
        );
    }
    // Nothing of identity is stored or shown, and the line a listener heard
    // keeps the voice its Script suggests: no heard voice is frozen.
    let state: Value = serde_json::from_str(&book.state_row()).unwrap();
    assert!(state.get("character_identity").is_none());
    assert!(state.get("identity").is_none());
    let snap = book.snap();
    assert!(snap.get("character_identity").is_none());
    assert!(snap.get("identity_proposals").is_none());
    assert!(book.head().get("character_identity").is_none());
    assert_eq!(book.head()["counts"]["identity_proposals"], 0);
    assert_eq!(book.page_all("identity_proposals"), Vec::<Value>::new());
    let reanalysis = book.analysis(&[candidate("setup-marie", &["Marie"], &[])], Value::Null);
    book.script(1, &reanalysis, "setup-marie", "v3");
    for index in [1, 2] {
        let u = book.utterance(1, index);
        assert_eq!(u["logical_character_id"], "marie", "bound by candidate id");
        assert_eq!(u["voice_id"], "v3");
    }
}

// ------------------------------------------------------- the command twice

#[test]
fn the_command_switches_once_and_then_changes_nothing() {
    let mut book = Book::open(&[]);
    let before = book.snap();
    assert!(before.get("character_identity").is_none());
    assert!(before.get("identity_proposals").is_none());
    // The payload is the empty object, nothing else.
    for payload in [json!({"enabled":true}), json!(null), json!([]), json!("")] {
        book.refused(
            "enable_character_identity",
            payload,
            "invalid_input",
            "takes the empty payload",
        );
    }
    let first = book.command("enable_character_identity", json!({}));
    let switched = book.conductor.command(first.clone()).unwrap();
    assert!(switched.accepted);
    assert_eq!(switched.result, json!({"changed":true}));
    assert_eq!(switched.revision, first.expected_revision + 1);
    assert_eq!(
        book.event(switched.event_cursor),
        json!({"cursor":switched.event_cursor,"revision":switched.revision,"type":"enable_character_identity","payload":{"changed":true}})
    );
    let snap = book.snap();
    assert_eq!(snap["character_identity"], true);
    assert_eq!(snap["identity_proposals"], json!([]));
    assert_eq!(snap["schema_version"], 2);
    assert_eq!(book.head()["character_identity"], true);
    let state: Value = serde_json::from_str(&book.state_row()).unwrap();
    assert_eq!(state["character_identity"], true);
    // Retrying the command id that switched the book: its receipt, no event.
    let stored = book.state_row();
    let retried = book.conductor.command(first.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&retried).unwrap(),
        serde_json::to_value(&switched).unwrap()
    );
    assert_eq!(book.state_row(), stored);
    // The ordinary revision guard: a new command id with the old revision.
    let mut stale = first.clone();
    stale.command_id = "stale".into();
    let refused = book.conductor.command(stale).unwrap();
    assert!(!refused.accepted);
    assert_eq!(refused.error.unwrap()["code"], "conflict");
    // A new command id on the switched book: accepted, one event, nothing else.
    let again = book.enable();
    assert_eq!(again.result, json!({"changed":false}));
    assert_eq!(again.revision, switched.revision + 1);
    assert_eq!(
        book.event(again.event_cursor)["payload"],
        json!({"changed":false})
    );
    let mut later = book.snap();
    for field in ["revision", "event_cursor"] {
        later[field] = snap[field].clone();
    }
    assert_eq!(later, snap);
}

// ---------------------------------------------------------- the conversion

#[test]
fn switching_converts_the_cast_accepted_by_candidate_id() {
    let mut book = Book::open(&[marie(), anna()].concat());
    let payload = book.proposal(
        &[
            candidate("setup-marie", &["Marie"], &marie()),
            candidate("setup-anna", &["Anna"], &anna()),
            candidate("setup-manual", &["Le facteur"], &[]),
        ],
        json!([
            entry("setup-marie", "marie", &["Marie"]),
            entry("setup-anna", "anna", &["Anna"]),
            entry("setup-manual", "manual", &["Le facteur"])
        ]),
    );
    let cast: ArtifactRef = serde_json::from_value(payload["proposal"].clone()).unwrap();
    book.ok("accept_cast", payload);
    book.script(1, &cast, "setup-marie", "v2");
    book.hear(1, 1);
    // Chapter 2's Script names a candidate of another analysis with the id
    // Anna was accepted under: by candidate id, its lines are hers.
    let other = book.analysis(&[candidate("setup-anna", &["Anne"], &[])], Value::Null);
    book.script(2, &other, "setup-anna", "v3");
    book.hear(2, 1);
    assert_eq!(book.utterance(2, 2)["logical_character_id"], "anna");
    let before = book.snap();
    let cursor = book.cursor();

    let switched = book.enable();
    assert_eq!(switched.result, json!({"changed":true}));
    assert_eq!(book.cursor(), cursor + 1, "one command, one event");
    let after = book.snap();
    assert_eq!(after["character_identity"], true);
    assert_eq!(after["identity_proposals"], json!([]));
    // Each character under its own id, with its voice, its labels and its
    // anchors, still published; each binding kept for its analysis.
    assert_eq!(after["characters"], before["characters"]);
    assert_eq!(after["cast_snapshot"], before["cast_snapshot"]);
    assert_eq!(after["cast_snapshot_ref"], before["cast_snapshot_ref"]);
    assert_eq!(after["candidate_bindings"], before["candidate_bindings"]);
    assert_eq!(
        after["cast_snapshot"]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| (b["candidate_id"].clone(), b["cast_candidates"].clone()))
            .collect::<Vec<_>>(),
        ["setup-anna", "setup-manual", "setup-marie"].map(|id| (json!(id), json!(cast)))
    );
    // A heard line keeps its speaker (I10). The unheard line of that other
    // analysis is no longer Anna's through an equal candidate id: its
    // candidate has no line holding her anchors, so it is a derived identity.
    assert_eq!(book.utterance(2, 1)["logical_character_id"], "anna");
    let derived = book.utterance(2, 2)["logical_character_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(derived.starts_with("lc-"), "{derived}");
    assert!(after["characters"].get(&derived).is_none());
    // Her anchors recognise Marie under another candidate id and label (I1),
    // and she keeps the voice she was heard in (I10).
    let relabelled = book.analysis(
        &[candidate("arnoux", &["Mme Arnoux"], &marie())],
        Value::Null,
    );
    book.script(1, &relabelled, "arnoux", "v3");
    for index in [1, 2] {
        let u = book.utterance(1, index);
        assert_eq!(u["logical_character_id"], "marie");
        assert_eq!(u["voice_id"], "v2");
    }
    // The identity commands now apply.
    let separated = book.ok(
        "separate_characters",
        json!({"logical_character_ids":["marie","anna"]}),
    );
    assert_eq!(
        separated.result["logical_character_ids"],
        json!(["marie", "anna"])
    );
}

#[test]
fn a_cast_that_cannot_be_converted_is_refused_as_a_whole_until_it_is_repaired() {
    let more = [
        line(1, 45, "Marie"),
        line(1, 60, "Marie"),
        line(1, 80, "Marie"),
    ];
    let mut book = Book::open(&[marie(), more.to_vec()].concat());
    // Two characters accepted by candidate id with the same lines.
    let payload = book.proposal(
        &[
            candidate("a", &["Marie"], &marie()),
            candidate("b", &["Marie"], &marie()),
        ],
        json!([
            entry("a", "marie", &["Marie"]),
            entry("b", "someone-else", &["Marie"])
        ]),
    );
    let cast: ArtifactRef = serde_json::from_value(payload["proposal"].clone()).unwrap();
    book.ok("accept_cast", payload);
    book.script(1, &cast, "a", "v2");
    book.hear(1, 1);
    let cursor = book.cursor();
    for _ in 0..2 {
        book.refused(
            "enable_character_identity",
            json!({}),
            "conflict",
            "cast_not_convertible: the anchors of marie hold those of someone-else",
        );
    }
    assert_eq!(book.cursor(), cursor, "a refusal records no event");
    assert!(!book.switched());
    assert!(book.snap().get("character_identity").is_none());
    // The book still follows the earlier rules.
    book.refused(
        "separate_characters",
        json!({"logical_character_ids":["marie","someone-else"]}),
        "unsupported",
        "this book is not switched",
    );
    // Repaired: with three more lines of its own, someone-else shares two of
    // five lines with Marie, below the holds threshold. The command is sent again.
    let payload = book.proposal(
        &[candidate("more", &["Marie"], &more)],
        json!([entry("more", "someone-else", &["Marie"])]),
    );
    book.ok("accept_cast", payload);
    assert_eq!(book.enable().result, json!({"changed":true}));
    assert!(book.switched());
    assert_eq!(book.utterance(1, 1)["logical_character_id"], "marie");
}

// ------------------------------------------------- what the reader shows

#[test]
fn the_reader_shows_the_proposals_and_bindings_of_a_switched_book() {
    let later = [line(2, 0, "Marie"), line(2, 26, "Marie")];
    let anne = [line(3, 0, "Anne"), line(3, 20, "Anne")];
    let mut book = Book::open(&[marie(), later.to_vec(), anne.to_vec()].concat());
    book.enable();
    let payload = book.proposal(
        &[candidate("marie", &["Marie"], &marie())],
        json!([entry("marie", "marie", &["Marie"])]),
    );
    let first: ArtifactRef = serde_json::from_value(payload["proposal"].clone()).unwrap();
    book.ok("accept_cast", payload);
    // Another analysis uses the same candidate id for someone else: two bindings.
    let payload = book.proposal(
        &[candidate("marie", &["Anne"], &anne)],
        json!([entry("marie", "anne", &["Anne"])]),
    );
    book.ok("accept_cast", payload);
    book.script(1, &first, "marie", "v2");
    book.hear(1, 1);
    // Chapter 2 has a Marie nobody accepted. The question is reached once the
    // listener is past the line that names her there.
    let second = book.analysis(&[candidate("marie-2", &["Marie"], &later)], Value::Null);
    book.script(2, &second, "marie-2", "v3");
    assert_eq!(book.head()["counts"]["identity_proposals"], 0);
    assert_eq!(book.page_all("identity_proposals"), Vec::<Value>::new());
    book.hear(2, 0);
    let snap = book.snap();
    let proposals = snap["identity_proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0]["basis"], "same_label");
    let head = book.head();
    assert_eq!(head["character_identity"], true);
    assert_eq!(head["script_mode"], "whole");
    assert_eq!(head["counts"]["identity_proposals"], 1);
    assert_eq!(&book.page_all("identity_proposals"), proposals);
    // candidate_bindings are the cast snapshot's rows: one per candidate and analysis.
    let bindings = snap["cast_snapshot"]["bindings"].as_array().unwrap();
    assert_eq!(bindings.len(), 2);
    assert_eq!(snap["candidate_bindings"].as_object().unwrap().len(), 1);
    assert_eq!(head["counts"]["candidate_bindings"], 2);
    assert_eq!(&book.page_all("candidate_bindings"), bindings);
    // The other pages are the snapshot's collections.
    assert_eq!(
        book.page_all("characters")
            .iter()
            .map(|row| row["character"].clone())
            .collect::<Vec<_>>(),
        snap["characters"]
            .as_object()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        book.page_all("utterances")
            .iter()
            .map(|row| row["utterance"].clone())
            .collect::<Vec<_>>(),
        *snap["utterances"].as_array().unwrap()
    );
    // page(work) is work: the same rows in the same order.
    let work = book.conductor.work("book").unwrap();
    assert!(!work["work"].as_array().unwrap().is_empty());
    assert_eq!(&book.page_all("work"), work["work"].as_array().unwrap());
    assert_eq!(
        head["counts"]["work"],
        work["work"].as_array().unwrap().len()
    );
}

// ------------------------------------ main's 1.1.3 and 1.1.4 in every book

/// The utterance anchor (1.1.3) and the finish-current signal of a pinned
/// take whose chapter is deselected (1.1.4) are pinned by main's tests for a
/// window book and for a book that is not switched. They do not depend on
/// the switch: a switched book answers the same.
#[test]
fn the_utterance_anchor_and_the_pinned_take_signal_do_not_depend_on_the_switch() {
    for switched in [false, true] {
        let mut book = cast_book(switched, &[]);
        assert_eq!(book.switched(), switched);
        let rows = book.page_all("utterances");
        assert_eq!(rows.len(), 3);
        // An anchored page starts at the exact row and names its offset.
        let id = rows[2]["utterance"]["logical_utterance_id"].clone();
        let anchored = book
            .conductor
            .page(PageQuery {
                book_id: "book".into(),
                revision: book.revision(),
                collection: "utterances".into(),
                chapter_id: None,
                cursor: None,
                anchor_logical_utterance_id: Some(id.as_str().unwrap().into()),
                max_items: 1,
                max_bytes: 131072,
            })
            .unwrap();
        assert_eq!(anchored["reset_required"], false, "switched {switched}");
        assert_eq!(anchored["items"], json!([rows[2]]));
        assert_eq!(
            anchored["resolved_cursor"],
            json!({"book_id":"book","revision":book.revision(),"collection":"utterances","chapter_id":null,"offset":2})
        );
        assert_eq!(anchored["has_more"], false);
        // The heard line sounds; deselecting its chapter keeps its take and
        // render identity and asks the player to finish it.
        let heard = book.utterance(1, 1);
        book.ok(
            "set_listening_position",
            json!({"logical_utterance_id":heard["logical_utterance_id"],"sample_frame":0}),
        );
        book.ok("set_playback", json!({"intent":"playing"}));
        let before = book.snap();
        assert!(before["playback"]["active_take"].is_object());
        assert_eq!(before["playback"]["finish_current_utterance"], false);
        assert_eq!(book.head()["playback"]["finish_current_utterance"], false);
        let receipt = book.ok(
            "set_chapter_selection",
            json!({"chapter_ids":[chapter_id(0)]}),
        );
        assert_eq!(receipt.result["finish_current_utterance"], true);
        let after = book.snap();
        let line = book.utterance(1, 1);
        assert_eq!(line["included"], false);
        assert_eq!(line["wanted_key"], heard["wanted_key"]);
        assert_eq!(line["render_request"], heard["render_request"]);
        assert_eq!(
            after["playback"]["active_take"],
            before["playback"]["active_take"]
        );
        assert_eq!(
            after["playback"]["finish_current_utterance"], true,
            "switched {switched}"
        );
        assert_eq!(
            book.head()["playback"]["finish_current_utterance"],
            true,
            "switched {switched}"
        );
    }
}
