//! A book's passages name the same closure on every command: the book's JSON
//! and the speech model's files. A process reads and hashes it once
//! (src/process_verified.rs), and every result is what a full verification
//! on every command gives.
#![cfg(unix)]
use super::*;
use crate::{
    artifact::{digest, forget_verified, store_reads},
    planner::{self, PlanPayload},
};

/// A whole-Script book of one chapter whose voice has seven model files, as a
/// host prepares it: opened, its reading, Script and cast accepted.
struct Book {
    _dir: tempfile::TempDir,
    store: Store,
    conductor: Conductor,
    /// Every artifact the host knows: its grant list.
    refs: Vec<ArtifactRef>,
    /// What every passage's closure holds and only its verification reads:
    /// raw book, source text, segmentation, mentions, cast candidates,
    /// attribution and the model files. Not the reading, though every closure
    /// holds it: its facts are kept for the process's two latest readings
    /// (src/authority/reading.rs), tests running side by side push them out,
    /// and they are then read again from the store. A reading's reads are
    /// counted in src/process_verified_tests.rs.
    large: Vec<ArtifactRef>,
    raw: ArtifactRef,
    model: ArtifactRef,
    serial: u64,
    last: Option<BookCommand>,
    /// Forget what the process verified in this store before every call.
    forgetful: bool,
    /// A grant the host leaves out of its next commands.
    withheld: Option<ArtifactRef>,
    /// Remove the take's audio before `adopt_take`, as a host that lost it.
    lose_audio: bool,
}
impl Book {
    fn new(sentences: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let words = (0..sentences)
            .map(|i| format!("Sentence {i}."))
            .collect::<Vec<_>>();
        let text = words.join(" ");
        let (mut spans, mut decisions, mut at) = (vec![], vec![], 0);
        for (i, word) in words.iter().enumerate() {
            spans.push(json!({"span_id":format!("s{i}"),"block_id":"b1","range":{"start":at,"end":at+word.len()},"kind":"narration"}));
            decisions.push(json!({"span_id":format!("s{i}"),"speaker_kind":"narrator","confidence":1.0,"alternatives":[]}));
            at += word.len() + 1;
        }
        let mut refs = vec![];
        let mut bytes = |data: &[u8], schema: &str, media: &str| {
            let r = ArtifactRef {
                schema_id: schema.into(),
                schema_version: 1,
                sha256: digest(data),
                media_type: media.into(),
                byte_length: data.len() as u64,
            };
            store.write(&r, data).unwrap();
            refs.push(r.clone());
            r
        };
        let source_text = bytes(text.as_bytes(), "whisperbook.source_bytes", "text/plain");
        let models = (0..7u8)
            .map(|i| {
                bytes(
                    &[i; 2048],
                    "whisperbook.model_asset",
                    "application/octet-stream",
                )
            })
            .collect::<Vec<_>>();
        let mut put = |value: &Value| {
            let r = store.write_json(value).unwrap();
            refs.push(r.clone());
            r
        };
        let source = put(
            &json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"synthetic.txt","media_type":"text/plain","language":"en","content":source_text}),
        );
        let raw = put(
            &json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":[{"block_id":"b1","text":text,"source_range":{"start":0,"end":text.len()}}],"language":"en"}),
        );
        let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c1","title":"Chapter 1","block_ids":["b1"]}],"blocks":[{"block_id":"b1","text":text,"role":"narration","source_ranges":[{"start":0,"end":text.len()}]}],"source_map":[{"block_id":"b1","reading_range":{"start":0,"end":text.len()},"raw_block_id":"b1","raw_range":{"start":0,"end":text.len()}}]});
        let reading = put(&reading_doc);
        let segmentation_doc = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c1","spans":spans});
        let segmentation = put(&segmentation_doc);
        let mentions = put(
            &json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading,"segmentation":segmentation,"mentions":[]}),
        );
        let cast = put(
            &json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[],"base_cast":null}),
        );
        let attribution_doc = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":decisions});
        let attribution = put(&attribution_doc);
        let library = put(
            &json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"fixture","preset_id":"one","language":"en","model_assets":models}]}),
        );
        let assignment_doc = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"assignments":[],"narrator_voice_id":"v1"});
        let assignment = put(&assignment_doc);
        let payload: PlanPayload = decode(&json!({"reading_book":reading,"segmentation":segmentation,"attribution":attribution,"voice_assignment":assignment})).unwrap();
        let script = put(&planner::plan(
            &payload,
            &reading_doc,
            &segmentation_doc,
            &attribution_doc,
            &assignment_doc,
        )
        .unwrap());
        let conductor =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut large = vec![
            raw.clone(),
            source_text,
            segmentation,
            mentions,
            cast.clone(),
            attribution,
        ];
        large.extend(models.iter().cloned());
        let mut book = Self {
            _dir: dir,
            store,
            conductor,
            refs,
            large,
            raw,
            model: models[3].clone(),
            serial: 0,
            last: None,
            forgetful: false,
            withheld: None,
            lose_audio: false,
        };
        let opened = book.send("open_book",json!({"source_snapshot":source,"profile":{"profile_id":"fixture","adapter_id":"whisperbook-voice","adapter_version":"1.1.0","model_assets":models,"settings":{}},"input_artifacts":book.refs}));
        assert!(opened.accepted, "{:?}", opened.error);
        let accepted = book.send(
            "accept_artifacts",
            json!({"artifacts":[reading,script,cast],"input_artifacts":book.refs}),
        );
        assert!(accepted.accepted, "{:?}", accepted.error);
        book
    }
    fn state(&self) -> BookState {
        self.conductor.load("book").unwrap()
    }
    fn forget(&self) {
        if self.forgetful {
            forget_verified(self.store.root());
        }
    }
    fn send(&mut self, command_type: &str, payload: Value) -> CommandReceipt {
        self.serial += 1;
        let command = BookCommand {
            command_id: format!("command-{}", self.serial),
            book_id: "book".into(),
            expected_revision: if command_type == "open_book" {
                0
            } else {
                self.state().revision
            },
            command_type: command_type.into(),
            payload,
        };
        self.last = Some(command.clone());
        self.forget();
        self.conductor.command(command).unwrap()
    }
    /// The last command once more, exactly as it was sent.
    fn again(&mut self) -> CommandReceipt {
        self.forget();
        self.conductor.command(self.last.clone().unwrap()).unwrap()
    }
    fn put(&mut self, value: Value) -> ArtifactRef {
        let r = self.store.write_json(&value).unwrap();
        if !self.refs.contains(&r) {
            self.refs.push(r.clone());
        }
        r
    }
    fn grants(&self) -> Vec<ArtifactRef> {
        self.refs
            .iter()
            .filter(|r| Some(*r) != self.withheld.as_ref())
            .cloned()
            .collect()
    }
    /// What a host sends for one passage: its prepared render request
    /// (`accept_artifacts`), then its take (`adopt_take`).
    fn passage(&mut self, index: usize) -> [CommandReceipt; 2] {
        let state = self.state();
        let u = state.utterances[index].clone();
        let script = state.script_refs[&u.chapter_id].clone();
        if !self.refs.contains(&script) {
            self.refs.push(script.clone());
        }
        let document = self
            .store
            .json(&script, std::slice::from_ref(&script))
            .unwrap();
        let start = document["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["utterance_id"] == u.script_utterance_id)
            .unwrap()["range"]["start"]
            .as_u64()
            .unwrap() as usize;
        let map = self.put(json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script,"utterance_id":u.script_utterance_id,"engine_text":u.text,"realization_version":"fixture","segments":[{"reading_range":{"start":start,"end":start+u.text.len()},"engine_range":{"start":0,"end":u.text.len()}}]}));
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script,"realized_text_map":map,"utterance_id":u.script_utterance_id,"engine_text":u.text,"voice_id":u.voice_id,"engine_id":u.voice_binding["engine_id"],"preset_id":u.voice_binding["preset_id"],"language":u.voice_binding["language"],"model_assets":u.voice_binding["model_assets"],"settings":{"sample_rate":16000},"variant_id":u.variant_id});
        let key = render_key(&render, &state.profile).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let render = self.put(render);
        let accepted = self.send(
            "accept_artifacts",
            json!({"artifacts":[render],"input_artifacts":self.grants()}),
        );
        let audio = vec![index as u8; 200];
        let audio_ref = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 1,
            sha256: digest(&audio),
            media_type: "audio/pcm".into(),
            byte_length: 200,
        };
        self.store.write(&audio_ref, &audio).unwrap();
        if !self.refs.contains(&audio_ref) {
            self.refs.push(audio_ref.clone());
        }
        if self.lose_audio {
            std::fs::remove_file(self.object(&audio_ref)).unwrap();
        }
        let take = self.put(json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":audio_ref,"take_id":format!("take-{index}"),"sample_rate":16000,"channels":1,"sample_frames":100,"encoding":"pcm_s16le","variant_id":u.variant_id}));
        let adopted = self.send("adopt_take",json!({"logical_utterance_id":u.logical_utterance_id,"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Synthetic silence tests the authority only"},"input_artifacts":self.grants()}));
        [accepted, adopted]
    }
    fn reads(&self, r: &ArtifactRef) -> usize {
        store_reads(self.store.root(), &r.sha256)
    }
    fn large_reads(&self) -> Vec<usize> {
        self.large.iter().map(|r| self.reads(r)).collect()
    }
    fn object(&self, r: &ArtifactRef) -> std::path::PathBuf {
        self.store.root().join("objects").join(&r.sha256)
    }
    /// Everything the database holds and every bounded read of the book.
    fn everything(&self) -> Value {
        let rows = |sql: &str| {
            self.conductor
                .conn
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };
        let revision = self.state().revision;
        let pages = [
            "chapters",
            "utterances",
            "readiness",
            "work",
            "accepted_artifacts",
            "events",
        ]
        .map(|collection| {
            self.forget();
            self.conductor
                .page(PageQuery {
                    book_id: "book".into(),
                    revision,
                    collection: collection.into(),
                    chapter_id: None,
                    cursor: None,
                    anchor_logical_utterance_id: None,
                    max_items: 64,
                    max_bytes: 131072,
                })
                .unwrap()
        });
        self.forget();
        let head = self.conductor.head("book", &[3], 131072).unwrap();
        self.forget();
        let observation = self.conductor.observe("book", 0).unwrap();
        json!({
            "state": rows("SELECT state FROM books ORDER BY book_id"),
            "events": rows("SELECT event FROM book_events ORDER BY cursor"),
            "receipts": rows("SELECT command_id||command_hash||receipt FROM receipts ORDER BY command_id"),
            "head": head,
            "pages": pages,
            "observation": observation,
        })
    }
}
/// Waits until every file written so far may be recorded once verified.
fn settle() {
    std::thread::sleep(std::time::Duration::from_millis(2150));
}
fn text(receipts: &[CommandReceipt]) -> Vec<String> {
    receipts
        .iter()
        .map(|receipt| serde_json::to_string(receipt).unwrap())
        .collect()
}

#[test]
fn the_passages_of_a_book_read_its_closure_once() {
    const PASSAGES: usize = 8;
    let mut book = Book::new(PASSAGES);
    settle();
    let before = book.large_reads();
    for index in 0..PASSAGES {
        for receipt in book.passage(index) {
            assert!(receipt.accepted, "{:?}", receipt.error);
        }
        // Sixteen commands name the closure; the first one read it.
        assert_eq!(
            book.large_reads(),
            before.iter().map(|count| count + 1).collect::<Vec<_>>(),
            "after passage {index}"
        );
    }
    assert_eq!(
        book.state()
            .utterances
            .iter()
            .filter(|u| u.adopted_take.is_some())
            .count(),
        PASSAGES
    );
    // Forgotten, the same commands read all of it again: twice a passage
    // (`accept_artifacts`, then `adopt_take`).
    let mut book = Book::new(PASSAGES);
    book.forgetful = true;
    settle();
    let before = book.large_reads();
    for index in 0..PASSAGES {
        book.passage(index);
    }
    assert_eq!(
        book.large_reads(),
        before
            .iter()
            .map(|count| count + 2 * PASSAGES)
            .collect::<Vec<_>>()
    );
}

/// One passage sent to both books: the same receipts, and afterwards the
/// same database and the same reads. Returns the receipts.
fn both(kept: &mut Book, full: &mut Book, index: usize) -> [CommandReceipt; 2] {
    let (left, right) = (kept.passage(index), full.passage(index));
    assert_eq!(text(&left), text(&right), "passage {index}");
    assert_eq!(kept.everything(), full.everything(), "passage {index}");
    left
}

#[test]
fn every_result_is_the_one_a_full_verification_on_every_command_gives() {
    let mut kept = Book::new(6);
    let mut full = Book::new(6);
    full.forgetful = true;
    assert_eq!(kept.refs, full.refs);
    settle();
    let (kept_before, full_before) = (kept.large_reads(), full.large_reads());
    for index in 0..2 {
        let [accepted, adopted] = both(&mut kept, &mut full, index);
        assert!(accepted.accepted && adopted.accepted);
    }
    // Four commands named the whole closure. With the record kept, the first
    // read it; forgetting, every one did.
    let read = |book: &Book, before: &[usize]| {
        book.large_reads()
            .iter()
            .zip(before)
            .map(|(now, then)| now - then)
            .collect::<Vec<_>>()
    };
    assert_eq!(read(&kept, &kept_before), vec![1; kept.large.len()]);
    assert_eq!(read(&full, &full_before), vec![4; full.large.len()]);

    // A grant left out is refused, though the closure was verified before.
    for book in [&mut kept, &mut full] {
        book.withheld = Some(book.raw.clone());
    }
    let [refused, _] = both(&mut kept, &mut full, 2);
    assert!(!refused.accepted);
    assert_eq!(
        refused.error.unwrap()["message"],
        format!("artifact_not_granted: {}", kept.raw.sha256)
    );
    for book in [&mut kept, &mut full] {
        book.withheld = None;
    }
    let [accepted, adopted] = both(&mut kept, &mut full, 2);
    assert!(accepted.accepted && adopted.accepted);

    // A model file changed in place at the same length is refused; restored,
    // it is accepted again.
    let original = std::fs::read(kept.object(&kept.model)).unwrap();
    let mut changed = original.clone();
    changed[100] ^= 1;
    for book in [&kept, &full] {
        std::fs::write(book.object(&book.model), &changed).unwrap();
    }
    let [refused, _] = both(&mut kept, &mut full, 3);
    assert!(!refused.accepted);
    assert_eq!(refused.error.unwrap()["code"], "integrity_failure");
    for book in [&kept, &full] {
        std::fs::write(book.object(&book.model), &original).unwrap();
    }
    for index in [3, 4] {
        let [accepted, adopted] = both(&mut kept, &mut full, index);
        assert!(accepted.accepted && adopted.accepted);
    }

    // The same command again is its stored receipt, in both.
    let adopted = text(&[kept.again()]);
    assert_eq!(adopted, text(&[full.again()]));
    assert_eq!(kept.everything(), full.everything());
    assert_eq!(
        kept.state()
            .utterances
            .iter()
            .filter(|u| u.adopted_take.is_some())
            .count(),
        5
    );
}

/// The phone does not hold the model files its pinned voice profile names: a
/// server runs Voice. Every file a take names is still checked, except that
/// absence of a pinned `whisperbook.model_asset` is accepted on its pin.
#[test]
fn unheld_pinned_model_is_accepted() {
    let mut book = Book::new(2);
    settle();
    std::fs::remove_file(book.object(&book.model)).unwrap();
    for receipt in book.passage(0) {
        assert!(receipt.accepted, "{:?}", receipt.error);
    }
    assert!(book.state().utterances[0].adopted_take.is_some());
}

#[test]
fn unheld_unpinned_model_is_refused() {
    // The audio is no pinned model asset: absent, it is refused as ever.
    let mut book = Book::new(2);
    book.lose_audio = true;
    let [accepted, adopted] = book.passage(0);
    assert!(accepted.accepted, "{:?}", accepted.error);
    assert!(!adopted.accepted);
    assert_eq!(adopted.error.unwrap()["code"], "unavailable");
    // A model asset the pinned profile does not list is no pinned one either.
    let book = Book::new(1);
    std::fs::remove_file(book.object(&book.model)).unwrap();
    let grants = book.grants();
    let mut session = crate::artifact::VerificationSession::new(&book.store, &grants, &[])
        .with_pinned_models(&[]);
    let error = session.closure(&json!(book.model)).unwrap_err();
    assert_eq!(error.code(), "artifact_io");
    // Nor is a pinned model asset that is not granted.
    let pinned = [book.model.clone()];
    let others: Vec<_> = grants.into_iter().filter(|r| *r != book.model).collect();
    let mut session = crate::artifact::VerificationSession::new(&book.store, &others, &[])
        .with_pinned_models(&pinned);
    let error = session.closure(&json!(book.model)).unwrap_err();
    assert_eq!(error.code(), "artifact_not_granted");
}

#[test]
fn present_corrupt_pinned_model_still_fails() {
    let mut book = Book::new(2);
    settle();
    let mut changed = std::fs::read(book.object(&book.model)).unwrap();
    changed[100] ^= 1;
    std::fs::write(book.object(&book.model), changed).unwrap();
    let [refused, _] = book.passage(0);
    assert!(!refused.accepted);
    assert_eq!(refused.error.unwrap()["code"], "integrity_failure");
}

#[test]
fn unheld_model_parents_are_verified_once() {
    let mut present = Book::new(4);
    let mut unheld = Book::new(4);
    std::fs::remove_file(unheld.object(&unheld.model)).unwrap();
    settle();
    let opened = unheld.reads(&unheld.model);
    for index in 0..2 {
        for book in [&mut present, &mut unheld] {
            for receipt in book.passage(index) {
                assert!(receipt.accepted, "{:?}", receipt.error);
            }
        }
    }
    let script = |book: &Book| book.state().script_refs["c1"].clone();
    let (a, b) = (script(&present), script(&unheld));
    assert_eq!(present.reads(&a), unheld.reads(&b));
    // The other models are read once, by the first command that names them.
    for (kept, lost) in present.large.iter().zip(&unheld.large) {
        if *lost != unheld.model {
            assert_eq!(present.reads(kept), unheld.reads(lost));
        }
    }
    assert_eq!(unheld.reads(&unheld.model), opened);
}

#[test]
fn a_recorded_unheld_model_stands_only_while_pinned_and_granted() {
    let book = Book::new(1);
    std::fs::remove_file(book.object(&book.model)).unwrap();
    settle();
    let grants = book.grants();
    let library = book
        .refs
        .iter()
        .find(|r| r.schema_id == "whisperbook.voice_library")
        .unwrap()
        .clone();
    let value = json!(library);
    let pinned: Vec<_> = book.large[6..].to_vec();
    // Pinned: accepted, and recorded with the library above it.
    let mut session = crate::artifact::VerificationSession::new(&book.store, &grants, &[])
        .with_pinned_models(&pinned);
    session.closure(&value).unwrap();
    assert!(crate::artifact::verified_recorded(
        book.store.root(),
        &library
    ));
    // The same store, no longer pinned: refused as without the rule.
    let mut session = crate::artifact::VerificationSession::new(&book.store, &grants, &[])
        .with_pinned_models(&[]);
    assert_eq!(session.closure(&value).unwrap_err().code(), "artifact_io");
    // Pinned but not granted: the grant error.
    let others: Vec<_> = grants.into_iter().filter(|r| *r != book.model).collect();
    let mut session = crate::artifact::VerificationSession::new(&book.store, &others, &[])
        .with_pinned_models(&pinned);
    assert_eq!(
        session.closure(&value).unwrap_err().code(),
        "artifact_not_granted"
    );
}
