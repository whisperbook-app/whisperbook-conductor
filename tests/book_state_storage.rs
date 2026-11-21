//! From 1.4.2 a book's stored state leaves its reading out: the database keeps
//! the reading's canonical bytes once per book (`book_readings`), and the
//! artifact store keeps them where they were accepted. These tests hold the
//! three promises of that change: a state stored by an earlier version, with
//! its reading inline, is read as before and then kept apart; a host without
//! an artifact store still reads the book; and a reading that can no longer
//! be read fails the call, records nothing, and is never silently absent.
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{canonical, digest, ArtifactRef, Store},
    authority::PageQuery,
    BookCommand, Conductor,
};

struct Book {
    dir: tempfile::TempDir,
    store: Store,
    reading: ArtifactRef,
    tree: Value,
    revision: u64,
}

/// A synthetic book of two chapters, opened with its reading accepted.
fn book() -> Book {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let sentences = ["Alpha one.", "Beta two.", "Gamma three.", "Delta four."];
    let text: String = sentences.iter().map(|s| format!("{s}\n")).collect();
    let source_text = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: digest(text.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: text.len() as u64,
    };
    store.write(&source_text, text.as_bytes()).unwrap();
    let mut grants = vec![source_text.clone()];
    let mut put = |value: Value| {
        let r = store.write_json(&value).unwrap();
        grants.push(r.clone());
        r
    };
    let source = put(
        json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"synthetic.txt","media_type":"text/plain","language":"en","content":source_text}),
    );
    let mut at = 0;
    let ranges: Vec<(usize, usize)> = sentences
        .iter()
        .map(|s| {
            let range = (at, at + s.len());
            at = range.1 + 1;
            range
        })
        .collect();
    let raw = put(json!({
        "schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,
        "language":"en","coverage":{"status":"complete"},"source_units":[{"source_id":"synthetic","range":{"start":0,"end":text.len()}}],
        "blocks": sentences.iter().enumerate().map(|(i, s)| json!({"block_id":format!("r{i}"),"text":s,"source_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    }));
    let tree = json!({
        "schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","coverage":{"status":"complete"},
        "chapters":[{"chapter_id":"c1","title":"One","block_ids":["b0","b1"]},{"chapter_id":"c2","title":"Two","block_ids":["b2","b3"]}],
        "blocks": sentences.iter().enumerate().map(|(i, s)| json!({"block_id":format!("b{i}"),"text":s,"role":if i == 0 {"heading"} else {"narration"},"source_ranges":[{"start":ranges[i].0,"end":ranges[i].1}]})).collect::<Vec<_>>(),
        "source_map": sentences.iter().enumerate().map(|(i, s)| json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":s.len()},"raw_block_id":format!("r{i}"),"raw_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    });
    let reading = put(tree.clone());
    drop(put);
    let mut book = Book {
        dir,
        store,
        reading,
        tree,
        revision: 0,
    };
    let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
    book.ok(
        "open_book",
        json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
    );
    let reading = book.reading.clone();
    book.ok(
        "accept_artifacts",
        json!({"artifacts":[reading],"input_artifacts":grants}),
    );
    book
}
impl Book {
    fn db(&self) -> std::path::PathBuf {
        self.dir.path().join("book.db")
    }
    fn conductor(&self) -> Conductor {
        Conductor::open_with_store(self.db(), self.store.clone()).unwrap()
    }
    fn command(
        &mut self,
        conductor: &mut Conductor,
        kind: &str,
        payload: Value,
    ) -> whisperbook_conductor::Result<whisperbook_conductor::CommandReceipt> {
        let receipt = conductor.command(BookCommand {
            command_id: format!("{kind}-{}", self.revision),
            book_id: "book".into(),
            expected_revision: self.revision,
            command_type: kind.into(),
            payload,
        });
        if receipt.as_ref().is_ok_and(|r| r.accepted) {
            self.revision += 1;
        }
        receipt
    }
    fn ok(&mut self, kind: &str, payload: Value) {
        let mut conductor = self.conductor();
        let receipt = self.command(&mut conductor, kind, payload).unwrap();
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
    }
    fn row(&self) -> String {
        rusqlite::Connection::open(self.db())
            .unwrap()
            .query_row("SELECT state FROM books WHERE book_id='book'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }
    fn kept(&self) -> Option<(String, Vec<u8>)> {
        rusqlite::Connection::open(self.db())
            .unwrap()
            .query_row(
                "SELECT sha256,reading FROM book_readings WHERE book_id='book'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap()
    }
}
fn chapters(conductor: &Conductor, revision: u64) -> Value {
    conductor
        .page(PageQuery {
            book_id: "book".into(),
            revision,
            collection: "chapters".into(),
            chapter_id: None,
            cursor: None,
            anchor_logical_utterance_id: None,
            max_items: 64,
            max_bytes: 131072,
        })
        .unwrap()
}

#[test]
fn the_state_leaves_the_reading_out_and_the_database_keeps_its_bytes_once() {
    let mut book = book();
    let row = book.row();
    assert!(!row.contains("\"reading\":"), "{row}");
    assert!(row.contains(&book.reading.sha256));
    let (sha256, bytes) = book.kept().unwrap();
    assert_eq!(sha256, book.reading.sha256);
    assert_eq!(bytes, canonical(&book.tree).unwrap());
    // Commands that do not change the reading leave its copy alone.
    book.ok("set_playback", json!({"intent":"paused"}));
    assert_eq!(book.kept().unwrap().1, bytes);
}

#[test]
fn a_state_stored_with_its_reading_inline_is_read_as_before_then_kept_apart() {
    let mut book = book();
    let conductor = book.conductor();
    let head = conductor.head("book", &[3], 131072).unwrap();
    let observed = conductor.observe("book", 0).unwrap();
    drop(conductor);
    // The row as 1.4.1 stored it: the reading inline, and no copy apart.
    let mut legacy: Value = serde_json::from_str(&book.row()).unwrap();
    legacy["reading"] = book.tree.clone();
    {
        let db = rusqlite::Connection::open(book.db()).unwrap();
        db.execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [legacy.to_string()],
        )
        .unwrap();
        db.execute("DELETE FROM book_readings", []).unwrap();
    }
    // Read from the row, with a store or without one (`head` publishes the
    // cast snapshot, so it needs a store); nothing is written.
    assert_eq!(book.conductor().head("book", &[3], 131072).unwrap(), head);
    for conductor in [book.conductor(), Conductor::open(book.db()).unwrap()] {
        assert_eq!(
            serde_json::to_value(conductor.observe("book", 0).unwrap()).unwrap(),
            serde_json::to_value(&observed).unwrap()
        );
    }
    assert!(book.kept().is_none());
    // The next accepted command keeps the reading apart, then leaves it out.
    book.ok("set_playback", json!({"intent":"paused"}));
    assert!(!book.row().contains("\"reading\":"));
    assert_eq!(book.kept().unwrap().1, canonical(&book.tree).unwrap());
    let conductor = Conductor::open(book.db()).unwrap();
    assert_eq!(
        conductor.observe("book", 0).unwrap().snapshot["reading"],
        book.tree
    );
}

#[test]
fn a_reading_inline_that_is_not_the_accepted_one_stays_inline() {
    let mut book = book();
    let mut legacy: Value = serde_json::from_str(&book.row()).unwrap();
    let mut altered = book.tree.clone();
    altered["blocks"][1]["text"] = json!("Beta two!");
    legacy["reading"] = altered.clone();
    {
        let db = rusqlite::Connection::open(book.db()).unwrap();
        db.execute(
            "UPDATE books SET state=?1 WHERE book_id='book'",
            [legacy.to_string()],
        )
        .unwrap();
        db.execute("DELETE FROM book_readings", []).unwrap();
    }
    std::fs::remove_file(book.store.root().join("objects").join(&book.reading.sha256)).unwrap();
    // Its bytes are not the accepted reading's, and the store lost those: it
    // is not copied, and the state keeps it inline, as before.
    book.ok("set_playback", json!({"intent":"paused"}));
    assert!(book.kept().is_none());
    let row: Value = serde_json::from_str(&book.row()).unwrap();
    assert_eq!(row["reading"], altered);
}

#[test]
fn a_host_without_a_store_reads_the_book_from_the_database() {
    let mut book = book();
    let with_store = book.conductor();
    let head = with_store.head("book", &[3], 131072).unwrap();
    let observed = with_store.observe("book", 0).unwrap();
    let pages = chapters(&with_store, book.revision);
    drop(with_store);
    // `head` publishes the cast snapshot, so it needs a store (as in 1.4.1).
    let mut without = Conductor::open(book.db()).unwrap();
    assert_eq!(chapters(&without, book.revision), pages);
    assert_eq!(
        serde_json::to_value(without.observe("book", 0).unwrap()).unwrap(),
        serde_json::to_value(&observed).unwrap()
    );
    assert_eq!(head["counts"]["chapters"], 2);
    assert_eq!(head["counts"]["reading_blocks"], 4);
    let receipt = book
        .command(&mut without, "set_playback", json!({"intent":"paused"}))
        .unwrap();
    assert!(receipt.accepted, "{:?}", receipt.error);
}

#[test]
fn a_reading_that_cannot_be_read_fails_the_call_and_records_nothing() {
    let mut book = book();
    std::fs::remove_file(book.store.root().join("objects").join(&book.reading.sha256)).unwrap();
    // The full snapshot needs the tree: it is read again, and is missing.
    let conductor = book.conductor();
    assert_eq!(
        conductor.observe("book", 0).unwrap_err().code(),
        "artifact_io"
    );
    drop(conductor);
    // A store-less host reads the database's copy; without it, the reading is
    // nowhere: reads fail, and a command is refused before anything is stored.
    rusqlite::Connection::open(book.db())
        .unwrap()
        .execute("DELETE FROM book_readings", [])
        .unwrap();
    let without = Conductor::open(book.db()).unwrap();
    assert_eq!(
        without.observe("book", 0).unwrap_err().code(),
        "artifact_integrity"
    );
    let row = book.row();
    let revision = book.revision;
    let mut conductor = book.conductor();
    let error = book
        .command(&mut conductor, "set_playback", json!({"intent":"paused"}))
        .unwrap_err();
    assert_eq!(error.code(), "artifact_integrity");
    assert_eq!(book.revision, revision);
    assert_eq!(book.row(), row);
    let receipts: i64 = rusqlite::Connection::open(book.db())
        .unwrap()
        .query_row(
            "SELECT count(*) FROM receipts WHERE command_id=?1",
            [format!("set_playback-{revision}")],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(receipts, 0);
}
