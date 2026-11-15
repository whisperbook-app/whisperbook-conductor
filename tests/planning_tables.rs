//! Decision tables for what the Conductor plans (design review C5): what work
//! is wanted, in what order, what is withheld, what the host may show, and
//! what becomes obsolete. Each table is a list of `(situation, expected plan)`
//! rows checked by one generic function. Rows state what the code does today;
//! a row the design asks for and the code does not do is kept in an
//! `#[ignore]`d test named `..._design_gaps`, with the reason.
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use whisperbook_conductor::{
    analysis::{self, AdoptedAnalysis, AnalysisInputs, AnalysisMode},
    artifact::{digest, reference, ArtifactRef, Store},
    authority::{
        plan::{voice_order, LineFacts},
        render_key,
    },
    planner::{self, PlanPayload},
    scheduler::{Completion, Executor, Job, Scheduler},
    BookCommand, CommandReceipt, Conductor,
};

// ====================================================== 1. forward-first order

/// A situation in one string, one character per line in reading order:
/// `-` unheard, wants audio; `p` prepared (adopted take matches its wanted
/// key); `H` heard, its audio stale (a listener changed its voice); `h` heard
/// and prepared; `x` skipped; `s` placement stale (its text changed under
/// it); `o` outside the scope the host requested. A `>` marks the next line as
/// the listening position, `!` as the listening position with its take
/// sounding. `|` separates chapters and is only for the reader. Lines are
/// named `a`, `b`, `c`... in reading order.
fn lines(situation: &str) -> (Vec<LineFacts>, Option<usize>) {
    let (mut facts, mut current, mut sounding) = (vec![], None, false);
    for c in situation.chars() {
        let line = LineFacts {
            included: true,
            placement_current: true,
            in_scope: true,
            ..LineFacts::default()
        };
        let line = match c {
            '|' | ' ' => continue,
            '>' | '!' => {
                current = Some(facts.len());
                sounding = c == '!';
                continue;
            }
            '-' => line,
            'p' => LineFacts {
                prepared: true,
                ..line
            },
            'H' => LineFacts {
                heard: true,
                ..line
            },
            'h' => LineFacts {
                heard: true,
                prepared: true,
                ..line
            },
            'x' => LineFacts {
                included: false,
                ..line
            },
            's' => LineFacts {
                placement_current: false,
                ..line
            },
            'o' => LineFacts {
                in_scope: false,
                ..line
            },
            other => panic!("unknown line state {other:?}"),
        };
        facts.push(line);
    }
    if let (Some(index), true) = (current, sounding) {
        facts[index].sounding = true;
    }
    (facts, current)
}

/// The plan as the names of the wanted lines, first first.
fn order(situation: &str) -> String {
    let (facts, current) = lines(situation);
    voice_order(&facts, current)
        .iter()
        .map(|w| (b'a' + w.index as u8) as char)
        .collect()
}

/// (situation, wanted lines in order, the rule the row states).
#[rustfmt::skip]
const ORDER: &[(&str, &str, &str)] = &[
    ("--|--|-", "abcde", "no position: reading order from the first line"),
    ("--|>--|-", "cdeab", "the current line, the rest of its chapter, later chapters, then earlier ones"),
    ("--|->-|--", "defabc", "nearest later lines first across the chapter end; the current chapter's start goes with the earlier lines"),
    ("----|>--", "efabcd", "earlier lines come after every later one, from the book start, not backwards"),
    ("--|-->-|", "eabcd", "the last line current: it, then the earlier lines in reading order"),
    ("pp|>p--|-", "def", "prepared lines, the current one included, want nothing"),
    ("--|!---", "deab", "a sounding current line finishes as it is; the next line comes first"),
    ("HH|->-|-", "decab", "heard lines whose audio is stale come after every unheard line"),
    ("->-H-", "bdac", "a heard line after the position still comes last"),
    (">H--", "bca", "a heard current line that is not sounding also comes last"),
    ("hh|--|--", "cdef", "no position after chapter 1 was heard: from the first unheard line"),
    ("-x|s>-|o-", "dfa", "skipped, stale and out-of-scope lines are never wanted"),
    ("pp|hh", "", "everything prepared: no work"),
];

#[test]
fn forward_first_order_table() {
    for (situation, expected, rule) in ORDER {
        assert_eq!(order(situation), *expected, "{situation}: {rule}");
    }
}

/// Priorities are distinct for every line state, so the order needs no tie-break.
#[test]
fn priorities_are_a_total_order() {
    for (situation, _, _) in ORDER {
        let (facts, current) = lines(situation);
        let priorities = voice_order(&facts, current)
            .iter()
            .map(|w| w.priority)
            .collect::<BTreeSet<_>>();
        assert_eq!(
            priorities.len(),
            voice_order(&facts, current).len(),
            "{situation}"
        );
    }
}

// ----------------------------------------------- analysis order (pure planner)

fn cast_profile() -> Value {
    json!({"profile_id":"rules-en-fr-v1","adapter_id":"whisperbook-cast","adapter_version":"1.0.0","model_assets":[],"settings":{}})
}
/// A reading of one block per chapter, chapters `c1`, `c2`...
fn analysis_reading(texts: &[&str]) -> Value {
    let chapters = (1..=texts.len())
        .map(|i| json!({"chapter_id":format!("c{i}"),"title":format!("Chapter {i}"),"block_ids":[format!("b{i}")]}))
        .collect::<Vec<_>>();
    let blocks = texts
        .iter()
        .enumerate()
        .map(|(i, t)| json!({"block_id":format!("b{}",i+1),"text":t,"role":"narration","source_ranges":[]}))
        .collect::<Vec<_>>();
    json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":null,"language":"en","chapters":chapters,"blocks":blocks,"coverage":{"status":"complete"},"source_map":[]})
}
fn short(operation: &str) -> &'static str {
    match operation {
        "cast.segment" => "seg",
        "cast.mentions" => "men",
        "cast.reconcile" => "rec",
        "cast.attribute" => "att",
        other => panic!("{other}"),
    }
}
/// A stand-in result: any distinct reference will do, the planner only links it.
fn fake_output(request: &analysis::AnalysisRequest) -> AdoptedAnalysis {
    let schema = match request.request.operation_id.as_str() {
        "cast.segment" => "segmentation",
        "cast.mentions" => "mentions",
        "cast.reconcile" => "cast_candidates",
        _ => "attribution",
    };
    let bytes = request.derivation_key.as_bytes();
    AdoptedAnalysis {
        operation_id: request.request.operation_id.clone(),
        chapter_id: request.chapter_id.clone(),
        output: ArtifactRef {
            schema_id: format!("whisperbook.{schema}"),
            schema_version: 2,
            sha256: digest(bytes),
            media_type: "application/json".into(),
            byte_length: bytes.len() as u64,
        },
    }
}
/// Run the planner to a fixed point, adopting every pending request except
/// `held` (a result that never comes). Each wave is what work lists at once.
fn waves(
    mode: AnalysisMode,
    reading: &Value,
    adopted: &mut BTreeMap<String, AdoptedAnalysis>,
    held: Option<(&str, &str)>,
) -> String {
    let profile = cast_profile();
    let reading_ref = reference(reading).unwrap();
    let load = |_: &ArtifactRef| -> whisperbook_conductor::Result<Value> { unreachable!() };
    let (mut out, mut listed_held) = (vec![], false);
    loop {
        let plan = analysis::plan(&AnalysisInputs {
            mode,
            execution_profile: &profile,
            reading_ref: &reading_ref,
            reading,
            corrections: &[],
            adopted,
            load: &load,
        })
        .unwrap();
        let is_held = |r: &&analysis::AnalysisRequest| {
            held.is_some_and(|(op, chapter)| {
                short(&r.request.operation_id) == op && r.chapter_id.as_deref() == Some(chapter)
            })
        };
        let wave = plan
            .pending(adopted)
            .filter(|r| !(listed_held && is_held(r)))
            .cloned()
            .collect::<Vec<_>>();
        if wave.is_empty() {
            return out.join(" / ");
        }
        let mut names = vec![];
        for request in &wave {
            names.push(format!(
                "{} {}",
                short(&request.request.operation_id),
                request.chapter_id.as_deref().unwrap_or("book")
            ));
            if is_held(&request) {
                listed_held = true;
            } else {
                adopted.insert(request.derivation_key.clone(), fake_output(request));
            }
        }
        out.push(names.join(", "));
    }
}

const BOOK: &[&str] = &["One.", "Two.", "Three."];
const BOOK_EDITED: &[&str] = &["One.", "Two, edited.", "Three."];
const BOOK_LONGER: &[&str] = &["One.", "Two.", "Three.", "Four."];

/// (mode, text analysed to completion first, text now, held result, waves).
type AnalysisRow = (
    AnalysisMode,
    Option<&'static [&'static str]>,
    &'static [&'static str],
    Option<(&'static str, &'static str)>,
    &'static str,
);
#[rustfmt::skip]
const ANALYSIS: &[AnalysisRow] = &[
    // Dependency order, each step for every chapter at once: never position order.
    (AnalysisMode::ChapterSlice, None, BOOK, None,
     "seg c1, seg c2, seg c3 / men c1, men c2, men c3 / rec c1, rec c2, rec c3 / att c1, att c2, att c3"),
    (AnalysisMode::WholeBook, None, BOOK, None,
     "seg c1, seg c2, seg c3 / men c1, men c2, men c3 / rec c1, rec c2, rec c3 / att c1, att c2, att c3"),
    // Nothing changed: nothing wanted.
    (AnalysisMode::ChapterSlice, Some(BOOK), BOOK, None, ""),
    // Slices: an edit in c2 redoes c2 and the prefixes that include it, never c1.
    (AnalysisMode::ChapterSlice, Some(BOOK), BOOK_EDITED, None,
     "seg c2 / men c2 / rec c2, rec c3 / att c2, att c3"),
    // Whole book: every request names the reading, so every chapter is redone.
    (AnalysisMode::WholeBook, Some(BOOK), BOOK_EDITED, None,
     "seg c1, seg c2, seg c3 / men c1, men c2, men c3 / rec c1, rec c2, rec c3 / att c1, att c2, att c3"),
    // An appended chapter is analysed alone.
    (AnalysisMode::ChapterSlice, Some(BOOK), BOOK_LONGER, None, "seg c4 / men c4 / rec c4 / att c4"),
    // Missing mentions of c2 hold back the reconcile and attribution of c2 and c3.
    (AnalysisMode::ChapterSlice, None, BOOK, Some(("men", "c2")),
     "seg c1, seg c2, seg c3 / men c1, men c2, men c3 / rec c1 / att c1"),
    // The processor cannot read this book: nothing is planned.
    (AnalysisMode::Unavailable, None, BOOK, None, ""),
];

#[test]
fn analysis_order_table() {
    for (mode, before, now, held, expected) in ANALYSIS {
        let mut adopted = BTreeMap::new();
        if let Some(before) = before {
            waves(*mode, &analysis_reading(before), &mut adopted, None);
        }
        let actual = waves(*mode, &analysis_reading(now), &mut adopted, *held);
        assert_eq!(
            actual, *expected,
            "{mode:?} {before:?} -> {now:?} held {held:?}"
        );
    }
}

/// Design gaps in order. The design asks for the next chapter's analysis
/// before work far ahead; analysis requests carry no priority and the
/// planner has no listening position, so a host taking the first listed
/// request segments and finds mentions in every chapter of the book before
/// chapter 1 can be attributed (and so voiced).
#[test]
#[ignore = "design gap: analysis requests have no priority and ignore the listening position"]
fn analysis_order_design_gaps() {
    let reading = analysis_reading(BOOK);
    let profile = cast_profile();
    let reading_ref = reference(&reading).unwrap();
    let load = |_: &ArtifactRef| -> whisperbook_conductor::Result<Value> { unreachable!() };
    let mut adopted = BTreeMap::new();
    let mut done = vec![];
    // One slot: run the first listed request, then ask again.
    loop {
        let plan = analysis::plan(&AnalysisInputs {
            mode: AnalysisMode::ChapterSlice,
            execution_profile: &profile,
            reading_ref: &reading_ref,
            reading: &reading,
            corrections: &[],
            adopted: &adopted,
            load: &load,
        })
        .unwrap();
        let Some(first) = plan.pending(&adopted).next().cloned() else {
            break;
        };
        done.push(format!(
            "{} {}",
            short(&first.request.operation_id),
            first.chapter_id.clone().unwrap()
        ));
        adopted.insert(first.derivation_key.clone(), fake_output(&first));
    }
    let at = |name: &str| done.iter().position(|d| d == name).unwrap();
    assert!(at("att c1") < at("seg c3"), "{done:?}");
}

// ================================================= a book driven by commands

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
fn block_id(chapter: &str) -> String {
    format!("b{}", &chapter[1..])
}
fn block_text(chapter: &str) -> &'static str {
    BLOCKS.iter().find(|b| b.0 == chapter).unwrap().1
}
fn find(chapter: &str, word: &str, nth: usize) -> (usize, usize) {
    let start = block_text(chapter).match_indices(word).nth(nth).unwrap().0;
    (start, start + word.len())
}
/// Source offset of a chapter's block (blocks are joined by newlines).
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
fn voice_profile() -> Value {
    json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}})
}
type CandidateSpec<'a> = (&'a str, &'a [&'a str], Vec<(ArtifactRef, String)>);

struct Book {
    _dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    source: ArtifactRef,
    raw: ArtifactRef,
    reading: ArtifactRef,
    reading_doc: Value,
    library: ArtifactRef,
    next: u64,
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
        let source = store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"planning.txt","media_type":"text/plain","language":"en","content":source_text})).unwrap();
        let mut raw_blocks = vec![];
        for (chapter, text, _) in BLOCKS {
            let offset = chapter_start(chapter);
            raw_blocks.push(json!({"block_id":block_id(chapter),"text":text,"source_range":{"start":offset,"end":offset+text.len()}}));
        }
        let raw = store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":raw_blocks,"language":"en","coverage":{"status":"complete"}})).unwrap();
        let voices = ["v1", "v2", "v3"].iter().map(|v| json!({"voice_id":v,"engine_id":"test-fixture","preset_id":v,"language":"en","license":"test-only","model_assets":[]})).collect::<Vec<_>>();
        let library = store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":voices})).unwrap();
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut book = Self {
            _dir: dir,
            store,
            conductor,
            source: source.clone(),
            raw,
            reading: source.clone(),
            reading_doc: Value::Null,
            library,
            next: 0,
        };
        let grants = book.store.closure(std::slice::from_ref(&source)).unwrap();
        book.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":voice_profile(),"input_artifacts":grants}),
        );
        book.read(|_, text| text.to_owned());
        book
    }
    /// A book switched to character identity, for the tables that exercise it
    /// (speakers nobody accepted, heard voices, the listening horizon).
    fn switched() -> Self {
        let mut book = Self::open();
        book.ok("enable_character_identity", json!({}));
        book
    }
    /// Accept a reading whose block texts are `edit(chapter, original)`.
    fn read(&mut self, edit: impl Fn(&str, &str) -> String) {
        let (mut blocks, mut map, mut chapters) = (vec![], vec![], vec![]);
        for (chapter, original, _) in BLOCKS {
            let (id, offset, text) = (
                block_id(chapter),
                chapter_start(chapter),
                edit(chapter, original),
            );
            blocks.push(json!({"block_id":id,"text":text,"role":"narration","source_ranges":[{"start":offset,"end":offset+original.len()}]}));
            map.push(json!({"block_id":id,"reading_range":{"start":0,"end":text.len()},"raw_block_id":id,"raw_range":{"start":0,"end":original.len()}}));
            chapters.push(json!({"chapter_id":chapter,"title":chapter,"block_ids":[id]}));
        }
        self.reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":self.raw,"language":"en","chapters":chapters,"blocks":blocks,"coverage":{"status":"complete"},"source_map":map});
        self.reading = self.store.write_json(&self.reading_doc).unwrap();
        let reading = self.reading.clone();
        self.accept(&reading);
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
    /// A chapter's mention set of `word` occurrences `nth`, all names.
    fn mentions(&mut self, chapter: &str, word: &str, nths: &[usize]) -> ArtifactRef {
        let segmentation = self.store.write_json(&self.segmentation(chapter)).unwrap();
        let mentions = nths.iter().map(|nth| {
            let (start, end) = find(chapter, word, *nth);
            json!({"mention_id":format!("{chapter}-{word}-{nth}"),"block_id":block_id(chapter),"range":{"start":start,"end":end},"text":word,"kind":"name"})
        }).collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":self.reading,"segmentation":segmentation,"chapter_id":chapter,"mentions":mentions})).unwrap()
    }
    fn candidates(
        &mut self,
        sets: &[&ArtifactRef],
        candidates: &[CandidateSpec<'_>],
    ) -> ArtifactRef {
        let candidates = candidates.iter().map(|(id, labels, evidence)| json!({"candidate_id":id,"labels":labels,"evidence":evidence.iter().map(|(set, mention)| json!({"mentions":set,"mention_id":mention})).collect::<Vec<_>>()})).collect::<Vec<_>>();
        self.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":sets,"candidates":candidates,"base_cast":null})).unwrap()
    }
    /// Plan and accept a chapter's Script: narration by the narrator in
    /// `narrator`, every dialogue span by `speaker`, suggested `voice`
    /// (`unknown`: dialogue nobody is attributed, read in the narrator voice).
    fn script(
        &mut self,
        chapter: &str,
        cast: &ArtifactRef,
        speaker: &str,
        voice: &str,
        narrator: &str,
    ) {
        let segmentation = self.segmentation(chapter);
        let segmentation_ref = self.store.write_json(&segmentation).unwrap();
        let decisions = segmentation["spans"].as_array().unwrap().iter().map(|s| {
            if s["kind"] == "narration" {
                json!({"span_id":s["span_id"],"speaker_kind":"narrator","confidence":null,"alternatives":[]})
            } else if speaker == "unknown" {
                json!({"span_id":s["span_id"],"speaker_kind":"unknown","confidence":null,"alternatives":[]})
            } else {
                json!({"span_id":s["span_id"],"speaker_kind":"candidate","candidate_id":speaker,"confidence":null,"alternatives":[]})
            }
        }).collect::<Vec<_>>();
        let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":self.reading,"segmentation":segmentation_ref,"cast_candidates":cast,"decisions":decisions});
        let attribution_ref = self.store.write_json(&attribution).unwrap();
        let assignment = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":self.library,"assignments":if speaker == "unknown" {json!([])} else {json!([{"speaker_kind":"candidate","candidate_id":speaker,"voice_id":voice}])},"narrator_voice_id":narrator});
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
    /// Utterances as `c1#0`-style names, with their snapshot entries.
    fn lines(&self) -> Vec<(String, Value)> {
        let mut seen = BTreeMap::<String, usize>::new();
        self.snap()["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| {
                let chapter = u["chapter_id"].as_str().unwrap().to_owned();
                let n = seen.entry(chapter.clone()).or_default();
                *n += 1;
                (format!("{chapter}#{}", *n - 1), u.clone())
            })
            .collect()
    }
    fn line(&self, name: &str) -> Value {
        self.lines().into_iter().find(|(n, _)| n == name).unwrap().1
    }
    fn id(&self, name: &str) -> Value {
        self.line(name)["logical_utterance_id"].clone()
    }
    fn name_of(&self, id: &Value) -> String {
        self.lines()
            .into_iter()
            .find(|(_, u)| &u["logical_utterance_id"] == id)
            .unwrap()
            .0
    }
    fn work(&self) -> Value {
        self.conductor.work("book").unwrap()
    }
    /// The voice work, as line names in plan order.
    fn work_lines(&self) -> Vec<String> {
        self.work()["work"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| self.name_of(&w["logical_utterance_id"]))
            .collect()
    }
    /// Prepare, synthesize and adopt one line; returns its take.
    fn adopt(&mut self, name: &str) -> ArtifactRef {
        let u = self.line(name);
        let snap = self.snap();
        let chapter = u["chapter_id"].as_str().unwrap();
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
        take
    }
    /// Prepare, adopt and hear one line completely.
    fn hear(&mut self, name: &str) {
        let take = self.adopt(name);
        let id = self.id(name);
        self.ok(
            "record_playback",
            json!({"logical_utterance_id":id,"take":take,"start_frame":0,"end_frame":100}),
        );
    }
    fn seek(&mut self, name: &str) {
        let id = self.id(name);
        self.ok(
            "set_listening_position",
            json!({"logical_utterance_id":id,"sample_frame":0}),
        );
    }
    /// A correction of `kind` on the `nth` `quote` of a chapter.
    fn correct(&mut self, line: &str, kind: &str, value: &str, quote: &str, nth: usize) {
        let chapter = &line[..2];
        let start = chapter_start(chapter) + find(chapter, quote, nth).0;
        let (id, source) = (self.id(line), self.source.clone());
        self.ok("correct", json!({"correction":{"correction_id":format!("fix-{}", self.next),"logical_target_id":id,"kind":kind,"value":value,"anchor":{"source_snapshot":source,"range":{"start":start,"end":start+quote.len()},"quote":quote,"prefix":"","suffix":""},"made_at":"2026-11-15T00:00:00Z"}}));
    }
    fn speaker(&self, line: &str) -> Value {
        self.line(line)["logical_character_id"].clone()
    }
    fn proposals(&self) -> Vec<Value> {
        self.snap()["identity_proposals"]
            .as_array()
            .unwrap()
            .clone()
    }
}
fn ids(evidence: &[(&ArtifactRef, &str)]) -> Vec<(ArtifactRef, String)> {
    evidence
        .iter()
        .map(|(set, id)| ((*set).clone(), id.to_string()))
        .collect()
}

/// Two same-named speakers from two per-chapter analyses: chapter 1's Marie
/// suggested v2, chapter 2's Marie suggested v3; the narrator is v1.
struct TwoMaries {
    m1: ArtifactRef,
    cast1: ArtifactRef,
}
fn two_maries(book: &mut Book) -> TwoMaries {
    let m1 = book.mentions("c1", "Marie", &[0, 1, 2]);
    let e1 = ids(&[
        (&m1, "c1-Marie-0"),
        (&m1, "c1-Marie-1"),
        (&m1, "c1-Marie-2"),
    ]);
    let cast1 = book.candidates(&[&m1], &[("marie-1", &["Marie"], e1)]);
    book.script("c1", &cast1, "marie-1", "v2", "v1");
    let m2 = book.mentions("c2", "Marie", &[0, 1]);
    let e2 = ids(&[(&m2, "c2-Marie-0"), (&m2, "c2-Marie-1")]);
    let cast2 = book.candidates(&[&m1, &m2], &[("marie-2", &["Marie"], e2)]);
    book.script("c2", &cast2, "marie-2", "v3", "v1");
    TwoMaries { m1, cast1 }
}

// ================================================ 2. heard voices never change

/// What may happen after lines were heard.
type Event = fn(&mut Book, &TwoMaries);

/// (event, heard lines it re-renders). Heard before each event: `c1#0`
/// (narrator, v1), `c1#1` (chapter 1's Marie, v2) and `c2#0` (narrator); the
/// listener has reached chapter 2's "Marie", so a same-label proposal exists.
/// After every event the book has one narrator voice.
#[rustfmt::skip]
const HEARD_VOICES: &[(&str, Event, &[&str])] = &[
    // Arrivals nobody asked for: no heard line is re-rendered.
    ("a re-analysis of chapter 1 relabels Marie and suggests v3", |b, m| {
        let e = ids(&[(&m.m1, "c1-Marie-0"), (&m.m1, "c1-Marie-1"), (&m.m1, "c1-Marie-2")]);
        let cast = b.candidates(&[&m.m1], &[("arnoux", &["Mme Arnoux"], e)]);
        b.script("c1", &cast, "arnoux", "v3", "v1");
    }, &[]),
    ("a re-analysis gives chapter 1's dialogue to an evidence-free stranger", |b, m| {
        let cast = b.candidates(&[&m.m1], &[("stranger", &["Stranger"], vec![])]);
        b.script("c1", &cast, "stranger", "v3", "v1");
    }, &[]),
    ("chapter 3's analysis groups chapter 1's Marie with the waiter, suggesting v3", |b, m| {
        let m3 = b.mentions("c3", "waiter", &[0]);
        let e = ids(&[(&m.m1, "c1-Marie-0"), (&m.m1, "c1-Marie-1"), (&m3, "c3-waiter-0")]);
        let cast = b.candidates(&[&m.m1, &m3], &[("wide", &["Marie"], e)]);
        b.script("c3", &cast, "wide", "v3", "v1");
    }, &[]),
    ("the same Script is accepted again", |b, m| {
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v1");
    }, &[]),
    // The narrator keeps the voice its first heard line had, like a character.
    ("a re-plan of chapter 1 with another narrator voice", |b, m| {
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
    }, &[]),
    ("a later chapter planned with another narrator voice", |b, m| {
        let m3 = b.mentions("c3", "waiter", &[0]);
        let cast = b.candidates(&[&m.m1, &m3], &[("waiter", &["waiter"], ids(&[(&m3, "c3-waiter-0")]))]);
        b.script("c3", &cast, "waiter", "v2", "v3");
    }, &[]),
    ("a text correction of an unheard line", |b, _| {
        b.correct("c1#2", "text", "Good", "Fine", 0);
    }, &[]),
    ("the listener separates the two Maries", |b, _| {
        let (x, y) = (b.speaker("c1#1"), b.speaker("c2#1"));
        b.ok("separate_characters", json!({"logical_character_ids":[x,y]}));
    }, &[]),
    ("the listener merges chapter 2's Marie into chapter 1's", |b, _| {
        let (x, y) = (b.speaker("c2#1"), b.speaker("c1#1"));
        b.ok("merge_characters", json!({"logical_character_id":x,"into_logical_character_id":y}));
    }, &[]),
    // Listener commands that change a heard line's voice: it is re-rendered,
    // after every unheard line (table 1).
    ("the listener sets Marie's voice", |b, _| {
        let x = b.speaker("c1#1");
        b.ok("set_voice", json!({"logical_character_id":x,"voice_id":"v3"}));
    }, &["c1#1"]),
    ("the listener sets the narrator's voice", |b, _| {
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v3"}));
    }, &["c1#0", "c2#0"]),
    ("the listener says a heard line is the narrator's", |b, _| {
        b.correct("c1#1", "speaker", "narrator", "Hello", 0);
    }, &["c1#1"]),
    ("the listener gives a heard passage another voice", |b, _| {
        b.correct("c1#1", "voice", "v3", "Hello", 0);
    }, &["c1#1"]),
    ("the listener merges chapter 1's heard Marie into chapter 2's", |b, _| {
        let (x, y) = (b.speaker("c1#1"), b.speaker("c2#1"));
        b.ok("merge_characters", json!({"logical_character_id":x,"into_logical_character_id":y}));
    }, &[]),
];

/// The distinct voices of the narrator's lines.
fn narrator_voices(book: &Book) -> BTreeSet<String> {
    book.lines()
        .iter()
        .filter(|(_, u)| u["logical_character_id"] == "narrator")
        .map(|(_, u)| u["voice_id"].as_str().unwrap().to_owned())
        .collect()
}

fn heard_voices(event: Event) -> (Vec<String>, Vec<String>, BTreeSet<String>) {
    let mut book = Book::switched();
    let maries = two_maries(&mut book);
    for line in ["c1#0", "c1#1", "c2#0"] {
        book.hear(line);
    }
    assert_eq!(
        book.proposals().len(),
        1,
        "the base situation has a proposal"
    );
    let before = book
        .lines()
        .into_iter()
        .filter(|(_, u)| u["heard_complete"] == true)
        .map(|(n, u)| (n, u["voice_id"].clone()))
        .collect::<BTreeMap<_, _>>();
    event(&mut book, &maries);
    let rerendered = book
        .work_lines()
        .into_iter()
        .filter(|n| before.contains_key(n))
        .collect::<Vec<_>>();
    let changed = before
        .iter()
        .filter(|(n, voice)| book.line(n)["voice_id"] != **voice)
        .map(|(n, _)| n.clone())
        .collect();
    (rerendered, changed, narrator_voices(&book))
}

#[test]
fn heard_voices_table() {
    for (event, name, expected) in HEARD_VOICES.iter().map(|(n, e, x)| (e, n, x)) {
        let (rerendered, changed, narrator) = heard_voices(*event);
        assert_eq!(rerendered, *expected, "{name}: re-rendered heard lines");
        assert_eq!(narrator.len(), 1, "{name}: narrator voices {narrator:?}");
        // A heard line changes voice only where it is re-rendered.
        for line in &changed {
            assert!(
                rerendered.contains(line),
                "{name}: {line} changed voice silently"
            );
        }
    }
}

/// The narrator's voice, as `line voice` for every narrator and `unknown` line. Before any
/// narration is heard each Script's narrator voice applies to its chapter; the
/// first heard narrator line fixes the voice of every narrator line, heard or
/// not, until the listener sets another.
type NarratorRow = (&'static str, fn(&mut Book, &TwoMaries), &'static str);
#[rustfmt::skip]
const NARRATOR: &[NarratorRow] = &[
    ("nothing heard", |_, _| {}, "c1#0 v1, c2#0 v1"),
    ("nothing heard, chapter 1 re-planned with v3: it applies", |b, m| {
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
    }, "c1#0 v3, c2#0 v1"),
    ("then chapter 1's narration is heard: one narrator voice", |b, m| {
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
        b.hear("c1#0");
    }, "c1#0 v3, c2#0 v3"),
    ("narration heard, then chapter 1 re-planned with v3", |b, m| {
        b.hear("c1#0");
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
    }, "c1#0 v1, c2#0 v1"),
    ("narration heard, then the listener sets v2, then a re-plan with v3", |b, m| {
        b.hear("c1#0");
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v2"}));
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
    }, "c1#0 v2, c2#0 v2"),
    ("only dialogue heard: the narrator voice may still change", |b, m| {
        b.hear("c1#1");
        let cast = m.cast1.clone();
        b.script("c1", &cast, "marie-1", "v2", "v3");
    }, "c1#0 v3, c2#0 v1"),
    // Unattributed dialogue (`unknown`) is read in the effective narrator voice.
    ("chapter 1's dialogue unknown, nothing heard", |b, _| {
        unknown_dialogue(b, "v1");
    }, "c1#0 v1, c1#1 v1, c1#2 v1, c2#0 v1"),
    ("an unknown line heard first fixes the narrator voice", |b, _| {
        unknown_dialogue(b, "v3");
        b.hear("c1#1");
    }, "c1#0 v3, c1#1 v3, c1#2 v3, c2#0 v3"),
    ("an unknown line heard, then a re-plan with another narrator voice", |b, _| {
        unknown_dialogue(b, "v1");
        b.hear("c1#1");
        unknown_dialogue(b, "v3");
    }, "c1#0 v1, c1#1 v1, c1#2 v1, c2#0 v1"),
    ("an unknown line heard, then the listener sets the narrator's voice", |b, _| {
        unknown_dialogue(b, "v1");
        b.hear("c1#1");
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v2"}));
    }, "c1#0 v2, c1#1 v2, c1#2 v2, c2#0 v2"),
    ("unknown has its own voice, then the listener sets the narrator's", |b, _| {
        unknown_dialogue(b, "v1");
        b.ok("set_voice", json!({"logical_character_id":"unknown","voice_id":"v3"}));
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v2"}));
    }, "c1#0 v2, c1#1 v3, c1#2 v3, c2#0 v2"),
    ("unknown has its own voice: hearing it does not fix the narrator's", |b, _| {
        unknown_dialogue(b, "v1");
        b.ok("set_voice", json!({"logical_character_id":"unknown","voice_id":"v3"}));
        b.hear("c1#1");
        unknown_dialogue(b, "v2");
    }, "c1#0 v2, c1#1 v3, c1#2 v3, c2#0 v1"),
];
/// Plan chapter 1 with its dialogue unattributed and `narrator` as narrator voice.
fn unknown_dialogue(b: &mut Book, narrator: &str) {
    let cast = b.candidates(&[], &[]);
    b.script("c1", &cast, "unknown", "-", narrator);
}

#[test]
fn narrator_voice_table() {
    for (name, act, expected) in NARRATOR {
        let mut book = Book::switched();
        let maries = two_maries(&mut book);
        act(&mut book, &maries);
        let voices = book
            .lines()
            .iter()
            .filter(|(_, u)| {
                matches!(
                    u["logical_character_id"].as_str(),
                    Some("narrator" | "unknown")
                )
            })
            .map(|(n, u)| format!("{n} {}", u["voice_id"].as_str().unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(voices.join(", "), *expected, "{name}");
    }
}

// ================================================ 3. the spoiler rule in planning

/// The end, as a source offset, of the furthest heard line (the horizon).
fn horizon(book: &Book) -> Option<usize> {
    book.lines()
        .iter()
        .filter(|(_, u)| u["heard_complete"] == true)
        .map(|(_, u)| {
            chapter_start(u["chapter_id"].as_str().unwrap())
                + u["range"]["end"].as_u64().unwrap() as usize
        })
        .max()
}
/// Every source range the host may display: proposal evidence and the
/// published anchors of accepted characters.
fn displayed_ranges(book: &Book) -> Vec<usize> {
    let snap = book.snap();
    let mut ends = vec![];
    for p in snap["identity_proposals"].as_array().unwrap() {
        for a in p["evidence"].as_array().unwrap() {
            ends.push(a["range"]["end"].as_u64().unwrap() as usize);
        }
    }
    for c in snap["cast_snapshot"]["characters"].as_array().unwrap() {
        for a in c["anchors"].as_array().unwrap() {
            ends.push(a["range"]["end"].as_u64().unwrap() as usize);
        }
    }
    ends
}

/// (situation, proposals shown, published labels, voice work beyond the horizon).
type SpoilerRow = (
    &'static str,
    fn(&mut Book),
    usize,
    &'static [&'static str],
    usize,
);
#[rustfmt::skip]
const SPOILERS: &[SpoilerRow] = &[
    ("nothing heard", |_| {}, 0, &[], 5),
    ("chapter 1's Marie heard; chapter 2's unheard", |b| b.hear("c1#1"), 0, &["Marie"], 3),
    ("then a seek past chapter 2's Marie, without hearing", |b| {
        b.hear("c1#1");
        b.seek("c2#1");
    }, 0, &["Marie"], 3),
    ("chapter 2's first Marie heard", |b| {
        b.hear("c1#1");
        b.hear("c2#0");
    }, 1, &["Marie"], 1),
];

#[test]
fn spoiler_table() {
    for (name, setup, proposals, labels, ahead) in SPOILERS {
        let mut book = Book::switched();
        two_maries(&mut book);
        setup(&mut book);
        let reach = horizon(&book);
        // Nothing displayed rests on text beyond the horizon...
        for end in displayed_ranges(&book) {
            assert!(
                reach.is_some_and(|h| end <= h),
                "{name}: shows text ending at {end}"
            );
        }
        assert_eq!(book.proposals().len(), *proposals, "{name}: proposals");
        let snap = book.snap();
        let shown = snap["cast_snapshot"]["characters"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["labels"].as_array().unwrap().clone())
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            labels.iter().map(|l| json!(l)).collect::<Vec<_>>(),
            "{name}: labels"
        );
        // ...while voice work runs ahead of it, and proposals never become work.
        let beyond = book
            .work_lines()
            .iter()
            .filter(|n| {
                let u = book.line(n);
                let end = chapter_start(u["chapter_id"].as_str().unwrap())
                    + u["range"]["end"].as_u64().unwrap() as usize;
                reach.is_none_or(|h| end > h)
            })
            .count();
        assert_eq!(beyond, *ahead, "{name}: work beyond the horizon");
    }
}

// ================================================ 4. blocked and withheld work

fn voice_capabilities(languages: &[&str]) -> Value {
    let op = |id: &str| json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":[],"output_schema_versions":[],"features":["reading.block_language.v1"],"languages":languages,"media_types":["application/json"],"profiles":[voice_profile()]});
    json!({"wire_version":"1.2.0","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","diagnostic":false,"operations":[op("voice.prepare"),op("voice.synthesize")]})
}
/// A whole-book Cast describe document reading `reading_book` of `versions`.
fn cast_capabilities(versions: &[u64]) -> Value {
    let s = |id: &str, v: &[u64]| json!({"schema_id":format!("whisperbook.{id}"),"versions":v});
    let op = |id: &str, inputs: Vec<Value>, output: Value| json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":inputs,"output_schema_versions":[output],"features":[],"languages":["en"],"media_types":["application/json"],"profiles":[cast_profile()]});
    json!({"wire_version":"1.2.0","adapter_id":"whisperbook-cast","adapter_version":"1.0.0","diagnostic":false,"operations":[
        op("cast.segment", vec![s("reading_book", versions)], s("segmentation", &[1])),
        op("cast.mentions", vec![s("reading_book", versions), s("segmentation", &[1])], s("mentions", &[1])),
        op("cast.reconcile", vec![s("mentions", &[1])], s("cast_candidates", &[1])),
        op("cast.attribute", vec![s("reading_book", versions), s("segmentation", &[1]), s("cast_candidates", &[1])], s("attribution", &[1])),
    ]})
}

/// What the plan says: voice work by line, whether it may run now, the voice
/// language policy and the analysis mode ("-" when absent).
#[derive(Debug, PartialEq)]
struct Plan {
    work: String,
    runnable: bool,
    policy: String,
    analysis: String,
}
fn plan_of(book: &Book) -> Plan {
    let work = book.work();
    let text = |v: &Value| v.as_str().unwrap_or("-").to_owned();
    Plan {
        work: book.work_lines().join(" "),
        runnable: work["runnable"] == true,
        policy: text(&work["voice_language_policy"]["status"]),
        analysis: text(&work["analysis"]["mode"]),
    }
}
fn expect(work: &str, runnable: bool, policy: &str, analysis: &str) -> Plan {
    Plan {
        work: work.into(),
        runnable,
        policy: policy.into(),
        analysis: analysis.into(),
    }
}
fn conditions(b: &mut Book, background: bool, thermal: &str) {
    b.ok("set_conditions", json!({"network_allowed":false,"background_allowed":background,"thermal_state":thermal,"power_connected":true}));
}

/// Chapters 1 and 2 have Scripts (5 lines); 3 to 5 wait for analysis. The
/// listener has not started; default conditions allow background work.
/// Each row acts on that book.
const C12: &str = "c1#0 c1#1 c1#2 c2#0 c2#1";
type BlockedRow = (&'static str, fn(&mut Book), fn() -> Plan);
#[rustfmt::skip]
const BLOCKED: &[BlockedRow] = &[
    ("chapters without a Script have no voice work", |_| {}, || expect(C12, true, "unverified", "-")),
    ("background work not allowed: not runnable, intentions kept", |b| conditions(b, false, "normal"),
     || expect(C12, false, "unverified", "-")),
    ("critical heat: not runnable, intentions kept", |b| conditions(b, true, "critical"), || expect(C12, false, "unverified", "-")),
    ("the voice speaks the book language", |b| {
        b.ok("set_voice_capabilities", json!({"capabilities":voice_capabilities(&["en"])}));
    }, || expect(C12, true, "supported", "-")),
    ("the voice cannot speak the book language: all voice work withheld", |b| {
        b.ok("set_voice_capabilities", json!({"capabilities":voice_capabilities(&["fr"])}));
    }, || expect("", true, "unsupported", "-")),
    ("a skipped passage", |b| b.correct("c1#1", "inclusion", "skip", "Hello, said Marie.", 0),
     || expect("c1#0 c1#2 c2#0 c2#1", true, "unverified", "-")),
    ("chapter 1 deselected", |b| { b.ok("set_chapter_selection", json!({"chapter_ids":["c2"]})); },
     || expect("c2#0 c2#1", true, "unverified", "-")),
    ("the host asks for chapter 2 only", |b| {
        b.ok("request_work", json!({"scope":{"chapter_ids":["c2"],"utterance_ids":[]},"required_features":[]}));
    }, || expect("c2#0 c2#1", true, "unverified", "-")),
    ("a new reading changes one line of chapter 1 before its Script is redone", |b| {
        b.read(|chapter, text| if chapter == "c1" { text.replace("Marie came in", "Marie went in") } else { text.to_owned() });
    }, || expect("c1#1 c1#2 c2#0 c2#1", true, "unverified", "-")),
    ("a prepared line made obsolete by a text correction wants audio again", |b| {
        b.adopt("c1#2");
        b.correct("c1#2", "text", "Good", "Fine", 0);
    }, || expect(C12, true, "unverified", "-")),
    ("a prepared line keeps its audio through a correction elsewhere", |b| {
        b.adopt("c1#2");
        b.correct("c1#1", "text", "Hi", "Hello", 0);
    }, || expect("c1#0 c1#1 c2#0 c2#1", true, "unverified", "-")),
    ("a Cast processor that can read the book: analysis planned, voice work unchanged", |b| {
        b.ok("set_cast_processor", json!({"profile":cast_profile(),"capabilities":cast_capabilities(&[1])}));
    }, || expect(C12, true, "unverified", "whole_book")),
    ("a Cast processor that cannot: nothing analysed, voice work unchanged", |b| {
        b.ok("set_cast_processor", json!({"profile":cast_profile(),"capabilities":cast_capabilities(&[2])}));
    }, || expect(C12, true, "unverified", "unavailable")),
];

#[test]
fn blocked_and_withheld_table() {
    for (name, act, expected) in BLOCKED {
        let mut book = Book::switched();
        two_maries(&mut book);
        act(&mut book);
        assert_eq!(plan_of(&book), expected(), "{name}");
    }
}

/// `network_allowed` is deprecated in the contract and carries no meaning: the
/// plan is the same whatever its value. Consent to send work off the device
/// belongs to the host, which checks it before dispatch.
#[test]
fn network_flag_changes_no_plan() {
    let plans = [false, true].map(|network| {
        let mut book = Book::switched();
        two_maries(&mut book);
        book.ok(
            "set_conditions",
            json!({"network_allowed":network,"background_allowed":true,"thermal_state":"normal","power_connected":true}),
        );
        book.work()
    });
    assert_eq!(plans[0], plans[1]);
}

/// What `unavailable` adds to the plan: the input versions the processor lacks.
#[test]
fn unavailable_analysis_names_what_is_missing() {
    let mut book = Book::open();
    book.ok(
        "set_cast_processor",
        json!({"profile":cast_profile(),"capabilities":cast_capabilities(&[2])}),
    );
    let analysis = &book.work()["analysis"];
    assert_eq!(analysis["requests"], json!([]));
    let missing = analysis["missing_input_versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            format!(
                "{} {}",
                m["operation_id"].as_str().unwrap(),
                m["schema_id"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        missing,
        [
            "cast.segment whisperbook.reading_book",
            "cast.mentions whisperbook.reading_book",
            "cast.attribute whisperbook.reading_book"
        ]
    );
}

/// Playback waiting at a chapter without a Script has no position: the order
/// starts at that chapter, so the chapters after it come before a chapter the
/// listener skipped.
#[test]
fn waiting_for_a_chapter_orders_from_it() {
    let mut book = Book::switched();
    let maries = two_maries(&mut book);
    let m4 = book.mentions("c4", "Marie", &[0, 1]);
    let e4 = ids(&[(&m4, "c4-Marie-0"), (&m4, "c4-Marie-1")]);
    let cast4 = book.candidates(&[&maries.m1, &m4], &[("marie-4", &["Marie"], e4)]);
    book.script("c4", &cast4, "marie-4", "v3", "v1");
    book.seek("c2#0");
    book.hear("c2#0");
    book.hear("c2#1");
    // Chapter 3 has no Script: playback waits there, without a position.
    assert_eq!(book.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(book.work_lines(), ["c4#0", "c4#1", "c1#0", "c1#1", "c1#2"]);
    // Once chapter 3 arrives, playback resumes there and the order follows it.
    let m3 = book.mentions("c3", "waiter", &[0]);
    let cast3 = book.candidates(
        &[&maries.m1, &m3],
        &[("waiter", &["waiter"], ids(&[(&m3, "c3-waiter-0")]))],
    );
    book.script("c3", &cast3, "waiter", "v2", "v1");
    assert_eq!(
        book.work_lines(),
        ["c3#0", "c3#1", "c4#0", "c4#1", "c1#0", "c1#1", "c1#2"]
    );
}

/// The bounded reader's work page is the work view of the same revision: the
/// same rows in the same order, also while playback waits for a chapter and
/// the order starts there.
#[test]
fn page_work_follows_work_while_waiting_for_a_chapter() {
    let mut book = Book::switched();
    let maries = two_maries(&mut book);
    let m4 = book.mentions("c4", "Marie", &[0, 1]);
    let e4 = ids(&[(&m4, "c4-Marie-0"), (&m4, "c4-Marie-1")]);
    let cast4 = book.candidates(&[&maries.m1, &m4], &[("marie-4", &["Marie"], e4)]);
    book.script("c4", &cast4, "marie-4", "v3", "v1");
    let page = |book: &Book| {
        let (mut rows, mut cursor) = (vec![], None);
        loop {
            let page = book
                .conductor
                .page(whisperbook_conductor::authority::PageQuery {
                    book_id: "book".into(),
                    revision: book.snap()["revision"].as_u64().unwrap(),
                    collection: "work".into(),
                    chapter_id: None,
                    cursor,
                    anchor_logical_utterance_id: None,
                    max_items: 2,
                    max_bytes: 131072,
                })
                .unwrap();
            rows.extend(page["items"].as_array().unwrap().iter().cloned());
            if page["has_more"] == false {
                return rows;
            }
            cursor = Some(serde_json::from_value(page["next_cursor"].clone()).unwrap());
        }
    };
    assert_eq!(&page(&book), book.work()["work"].as_array().unwrap());
    book.seek("c2#0");
    book.hear("c2#0");
    book.hear("c2#1");
    // Chapter 3 has no Script: playback waits there, and the order starts after it.
    assert_eq!(book.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(book.work_lines(), ["c4#0", "c4#1", "c1#0", "c1#1", "c1#2"]);
    let rows = page(&book);
    assert_eq!(&rows, book.work()["work"].as_array().unwrap());
    assert_eq!(
        rows.iter()
            .map(|w| book.name_of(&w["logical_utterance_id"]))
            .collect::<Vec<_>>(),
        ["c4#0", "c4#1", "c1#0", "c1#1", "c1#2"]
    );
}

// ======================================== 5. what may be deleted or obsolete

/// The bounded local scheduler, as a table: jobs running and pending, then
/// the wanted keys change. `cancel_obsolete` cancels exactly the running jobs
/// whose key is no longer wanted; `update` replaces the pending queue and
/// never queues a key already running; a completion from another placement
/// epoch releases nothing.
#[derive(Default)]
struct Log(Vec<String>);
impl Executor for Log {
    fn start(&mut self, job: &Job) -> whisperbook_conductor::Result<()> {
        self.0.push(format!("start {}", job.job_id));
        Ok(())
    }
    fn cancel(&mut self, job_id: &str) -> whisperbook_conductor::Result<()> {
        self.0.push(format!("cancel {job_id}"));
        Ok(())
    }
}
fn job(id: &str, key: &str, priority: u64) -> Job {
    Job {
        job_id: id.into(),
        wanted_key: key.into(),
        priority,
        placement_epoch: 1,
    }
}

/// (running jobs as (id, key), next pending jobs (id, key, priority), keys
/// still wanted, what the executor is told after cancel + dispatch).
type SchedulerRow = (
    &'static [(&'static str, &'static str)],
    &'static [(&'static str, &'static str, u64)],
    &'static [&'static str],
    &'static str,
);
#[rustfmt::skip]
const SCHEDULER: &[SchedulerRow] = &[
    (&[("j1", "k1")], &[], &["k1"], ""),
    (&[("j1", "k1")], &[], &[], "cancel j1"),
    (&[("j1", "k1"), ("j2", "k2")], &[("j3", "k3", 0)], &["k2", "k3"], "cancel j1, start j3"),
    // A pending job for a key already running is dropped, not run twice.
    (&[("j1", "k1")], &[("j9", "k1", 0), ("j3", "k3", 5)], &["k1", "k3"], "start j3"),
    // Lowest priority first, then job id.
    (&[], &[("jb", "kb", 2), ("ja", "ka", 2), ("jc", "kc", 1)], &["ka", "kb", "kc"], "start jc, start ja"),
];

#[test]
fn scheduler_obsolete_table() {
    for (running, pending, wanted, expected) in SCHEDULER {
        let mut scheduler = Scheduler::new(2).unwrap();
        let mut log = Log::default();
        scheduler.update(
            running
                .iter()
                .enumerate()
                .map(|(i, (id, key))| job(id, key, i as u64))
                .collect(),
        );
        scheduler.dispatch(&mut log).unwrap();
        log.0.clear();
        scheduler.update(
            pending
                .iter()
                .map(|(id, key, p)| job(id, key, *p))
                .collect(),
        );
        let wanted = wanted
            .iter()
            .map(|k| k.to_string())
            .collect::<BTreeSet<_>>();
        scheduler.cancel_obsolete(&wanted, &mut log).unwrap();
        scheduler.dispatch(&mut log).unwrap();
        assert_eq!(
            log.0.join(", "),
            *expected,
            "{running:?} {pending:?} {wanted:?}"
        );
    }
    // A completion from an older placement epoch keeps its slot.
    let mut scheduler = Scheduler::new(1).unwrap();
    scheduler.update(vec![job("j1", "k1", 0)]);
    scheduler.dispatch(&mut Log::default()).unwrap();
    let stale = Completion {
        job_id: "j1".into(),
        wanted_key: "k1".into(),
        placement_epoch: 0,
    };
    assert!(!scheduler.complete(&stale));
    assert_eq!(scheduler.running(), 1);
}

/// The Conductor deletes no take: audio made obsolete moves to `prior_takes`
/// and is adopted again when its key is wanted again. (event, then: takes
/// retained as prior, the line's adopted take current, the line wants work).
type RetainRow = (&'static str, fn(&mut Book), usize, bool, bool);
#[rustfmt::skip]
const RETAINED: &[RetainRow] = &[
    ("nothing happens", |_| {}, 0, true, false),
    ("the narrator's voice changes", |b| {
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v3"}));
    }, 1, false, true),
    ("and changes back", |b| {
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v3"}));
        b.ok("set_voice", json!({"logical_character_id":"narrator","voice_id":"v1"}));
    }, 0, true, false),
    ("a text correction", |b| b.correct("c1#0", "text", "went", "came", 0), 1, false, true),
    ("a text correction, undone", |b| {
        b.correct("c1#0", "text", "went", "came", 0);
        let id = b.snap()["corrections"][0]["correction"]["correction_id"].clone();
        b.ok("undo_correction", json!({"correction_id":id}));
    }, 0, true, false),
];

#[test]
fn obsolete_takes_are_retained_table() {
    for (name, event, prior, current, wanted) in RETAINED {
        let mut book = Book::switched();
        two_maries(&mut book);
        book.adopt("c1#0");
        event(&mut book);
        let u = book.line("c1#0");
        let adopted = u["adopted_take"]
            .get("wanted_key")
            .is_some_and(|k| *k == u["wanted_key"]);
        assert_eq!(
            (
                u["prior_takes"].as_array().unwrap().len(),
                adopted,
                book.work_lines().contains(&"c1#0".to_owned())
            ),
            (*prior, *current, *wanted),
            "{name}"
        );
    }
}

/// The one deletion the Conductor makes: compacted events. (events written,
/// compacted through, observed from) -> (reset required, events returned).
#[test]
fn event_compaction_table() {
    const ROWS: &[(u64, u64, (bool, usize))] = &[
        (0, 0, (false, 2)),
        (1, 0, (true, 0)),
        (1, 1, (false, 1)),
        (2, 3, (false, 0)),
        (2, 9, (true, 0)),
    ];
    for (through, from, expected) in ROWS {
        let mut book = Book::open();
        // open_book and the reading wrote events 1 and 2.
        assert_eq!(book.conductor.observe("book", 0).unwrap().events.len(), 2);
        if *through > 0 {
            book.ok("compact_events", json!({"through_cursor":through}));
        }
        let seen = book.conductor.observe("book", *from).unwrap();
        // The compaction command is itself event 3.
        let returned = seen.events.iter().filter(|e| e.cursor <= 2).count();
        assert_eq!(
            (seen.reset_required, returned),
            *expected,
            "through {through} from {from}"
        );
    }
}
