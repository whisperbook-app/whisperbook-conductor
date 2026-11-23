//! 1.4.6: a host deletes a book for good (conductor.forget_book.v1).
//! `forget_book` removes one book's rows, all of them and only them;
//! `referenced_digests` names every digest the remaining rows still need.
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    ffi, protocol, BookCommand, Conductor,
};

const TEXT: [&str; 4] = ["Alpha one.", "Beta two.", "Gamma three.", "Delta four."];

struct Library {
    dir: tempfile::TempDir,
    store: Store,
}

/// What one opened book wrote: its reading and every object it granted.
struct Opened {
    reading: ArtifactRef,
    grants: Vec<ArtifactRef>,
    revision: u64,
}

impl Library {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        Self { dir, store }
    }
    fn db(&self) -> String {
        self.dir
            .path()
            .join("conductor.sqlite")
            .to_str()
            .unwrap()
            .into()
    }
    fn conductor(&self) -> Conductor {
        Conductor::open_with_store(self.db(), self.store.clone()).unwrap()
    }
    fn call(&self, request: Value) -> whisperbook_conductor::Result<Value> {
        let mut request = request;
        request["schema_version"] = json!(1);
        request["store_path"] = json!(self.store.root().to_str().unwrap());
        ffi::dispatch(&self.db(), request)
    }
    fn command(&self, book_id: &str, revision: u64, kind: &str, payload: Value) -> bool {
        let receipt = self.conductor().command(BookCommand {
            command_id: format!("{book_id}-{kind}-{revision}"),
            book_id: book_id.into(),
            expected_revision: revision,
            command_type: kind.into(),
            payload,
        });
        match receipt {
            Ok(receipt) => receipt.accepted,
            Err(_) => false,
        }
    }
    /// Opens `book_id` on a synthetic reading of `sentences`, its reading
    /// accepted. Two books of the same sentences share every object.
    fn open(&self, book_id: &str, sentences: &[&str]) -> Opened {
        let text: String = sentences.iter().map(|s| format!("{s}\n")).collect();
        let source_text = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: digest(text.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: text.len() as u64,
        };
        self.store.write(&source_text, text.as_bytes()).unwrap();
        let mut grants = vec![source_text.clone()];
        let mut put = |value: Value| {
            let r = self.store.write_json(&value).unwrap();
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
        let reading = put(json!({
            "schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","coverage":{"status":"complete"},
            "chapters":[{"chapter_id":"c1","title":"One","block_ids":["b0","b1"]},{"chapter_id":"c2","title":"Two","block_ids":["b2","b3"]}],
            "blocks": sentences.iter().enumerate().map(|(i, s)| json!({"block_id":format!("b{i}"),"text":s,"role":if i == 0 {"heading"} else {"narration"},"source_ranges":[{"start":ranges[i].0,"end":ranges[i].1}]})).collect::<Vec<_>>(),
            "source_map": sentences.iter().enumerate().map(|(i, s)| json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":s.len()},"raw_block_id":format!("r{i}"),"raw_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
        }));
        let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
        assert!(self.command(
            book_id,
            0,
            "open_book",
            json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
        ));
        assert!(self.command(
            book_id,
            1,
            "accept_artifacts",
            json!({"artifacts":[reading],"input_artifacts":grants}),
        ));
        Opened {
            reading,
            grants,
            revision: 2,
        }
    }
    /// How many rows of `table` belong to `book_id`.
    fn rows(&self, table: &str, book_id: &str) -> i64 {
        let column = if table == "receipts" {
            "json_extract(receipt,'$.book_id')"
        } else {
            "book_id"
        };
        rusqlite::Connection::open(self.db())
            .unwrap()
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE {column}=?1"),
                [book_id],
                |r| r.get(0),
            )
            .unwrap()
    }
    fn digests(&self) -> Vec<String> {
        serde_json::from_value(
            self.call(json!({"action":"referenced_digests"})).unwrap()["sha256"].clone(),
        )
        .unwrap()
    }
}

const TABLES: [&str; 4] = ["books", "book_readings", "book_events", "receipts"];

#[test]
fn forgetting_one_of_two_copies_removes_its_rows_and_keeps_the_other_copy() {
    let library = Library::new();
    let first = library.open("copy-1", &TEXT);
    let second = library.open("copy-2", &TEXT);
    // Two copies of the same book: the same reading, the same objects.
    assert_eq!(first.reading, second.reading);
    let before = library.conductor().observe("copy-2", 0).unwrap();
    for table in TABLES {
        assert!(library.rows(table, "copy-1") > 0, "{table}");
    }

    let forgotten = library
        .call(json!({"action":"forget_book","book_id":"copy-1"}))
        .unwrap();
    assert_eq!(forgotten["book_id"], "copy-1");
    assert_eq!(forgotten["forgotten"], true);
    assert_eq!(forgotten["rows"]["books"], 1);
    assert_eq!(forgotten["rows"]["book_readings"], 1);
    assert_eq!(forgotten["rows"]["book_events"], 2);
    assert_eq!(forgotten["rows"]["receipts"], 2);
    for table in TABLES {
        assert_eq!(library.rows(table, "copy-1"), 0, "{table}");
    }

    // The forgotten copy is gone from every read.
    let missing = library.conductor().observe("copy-1", 0).err().unwrap();
    assert_eq!(missing.code(), "book_not_found");
    // The other copy is unchanged, reads its reading and takes commands.
    let after = library.conductor().observe("copy-2", 0).unwrap();
    assert_eq!(
        serde_json::to_value(&after).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    for table in TABLES {
        assert!(library.rows(table, "copy-2") > 0, "{table}");
    }
    assert!(library.command(
        "copy-2",
        second.revision,
        "set_playback",
        json!({"intent":"playing"})
    ));
    // Every object the remaining copy uses is still named.
    let named = library.digests();
    for r in second.grants.iter().chain([&second.reading]) {
        assert!(named.contains(&r.sha256), "{}", r.schema_id);
    }
}

#[test]
fn a_forgotten_book_stays_forgotten() {
    let library = Library::new();
    let opened = library.open("gone", &TEXT);
    library
        .call(json!({"action":"forget_book","book_id":"gone"}))
        .unwrap();
    // A late command of a worker that still knew the book does not bring it back.
    assert!(!library.command(
        "gone",
        opened.revision,
        "set_playback",
        json!({"intent":"playing"})
    ));
    let late = library
        .conductor()
        .command(BookCommand {
            command_id: "late".into(),
            book_id: "gone".into(),
            expected_revision: opened.revision,
            command_type: "set_playback".into(),
            payload: json!({"intent":"playing"}),
        })
        .unwrap();
    assert!(!late.accepted);
    let error = late.error.as_ref().unwrap();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("book_not_found"),
        "{error}"
    );
    // Its rejected receipt is the only row, and forgetting again removes it.
    assert_eq!(library.rows("books", "gone"), 0);
    let again = library
        .call(json!({"action":"forget_book","book_id":"gone"}))
        .unwrap();
    assert_eq!(again["forgotten"], false);
    assert_eq!(
        again["rows"],
        json!({"books":0,"book_readings":0,"book_events":0,"receipts":2})
    );
    // Nothing left to forget: a no-op, not an error, so a host can retry.
    let third = library
        .call(json!({"action":"forget_book","book_id":"gone"}))
        .unwrap();
    assert_eq!(
        third["rows"],
        json!({"books":0,"book_readings":0,"book_events":0,"receipts":0})
    );
    for table in TABLES {
        assert_eq!(library.rows(table, "gone"), 0, "{table}");
    }
}

#[test]
fn referenced_digests_name_the_remaining_books_only() {
    let library = Library::new();
    let kept = library.open("kept", &TEXT);
    let other = ["Epsilon five.", "Zeta six.", "Eta seven.", "Theta eight."];
    let deleted = library.open("deleted", &other);
    let named = library.digests();
    for r in kept.grants.iter().chain(deleted.grants.iter()) {
        assert!(named.contains(&r.sha256), "{}", r.schema_id);
    }
    // Sorted, each once, each a digest.
    let mut sorted = named.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, named);
    assert!(named
        .iter()
        .all(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())));

    library
        .call(json!({"action":"forget_book","book_id":"deleted"}))
        .unwrap();
    let named = library.digests();
    for r in kept.grants.iter() {
        assert!(named.contains(&r.sha256), "{}", r.schema_id);
    }
    // What only the forgotten book used is no longer named.
    let only_deleted: Vec<_> = deleted
        .grants
        .iter()
        .filter(|r| !kept.grants.contains(r))
        .collect();
    assert!(!only_deleted.is_empty());
    for r in only_deleted {
        assert!(!named.contains(&r.sha256), "{}", r.schema_id);
    }

    library
        .call(json!({"action":"forget_book","book_id":"kept"}))
        .unwrap();
    assert_eq!(library.digests(), Vec::<String>::new());
}

#[test]
fn the_host_actions_are_advertised_and_closed() {
    let capabilities = protocol::describe();
    let operations = capabilities["operations"].as_array().unwrap();
    let advertises = |id: &str| {
        operations
            .iter()
            .find(|op| op["operation_id"] == id)
            .unwrap()["features"]
            .as_array()
            .unwrap()
            .contains(&json!("conductor.forget_book.v1"))
    };
    assert!(advertises("conductor.plan"));
    assert!(!advertises("conductor.plan_window"));
    // Advertised as a feature token, the document keeps its shape.
    let mut keys: Vec<_> = capabilities.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "adapter_id",
            "adapter_version",
            "diagnostic",
            "operations",
            "wire_version"
        ]
    );

    let library = Library::new();
    for (request, code) in [
        (json!({"action":"forget_book"}), "invalid_request"),
        (
            json!({"action":"forget_book","book_id":""}),
            "invalid_request",
        ),
        (
            json!({"action":"forget_book","book_id":"b","cursor":0}),
            "invalid_request",
        ),
        (
            json!({"action":"referenced_digests","book_id":"b"}),
            "invalid_request",
        ),
    ] {
        let error = library.call(request.clone()).err().unwrap();
        assert_eq!(error.code(), code, "{request}");
    }
}

#[test]
fn the_c_boundary_forgets_a_book() {
    use std::ffi::{CStr, CString};
    let library = Library::new();
    library.open("c-book", &TEXT);
    let db = CString::new(library.db()).unwrap();
    let request = CString::new(
        json!({"schema_version":1,"action":"forget_book","book_id":"c-book"}).to_string(),
    )
    .unwrap();
    unsafe {
        let result = ffi::wb_conductor_call(db.as_ptr(), request.as_ptr());
        let value: Value = serde_json::from_str(CStr::from_ptr(result).to_str().unwrap()).unwrap();
        ffi::wb_conductor_free(result);
        assert_eq!(value["ok"], true, "{value}");
        assert_eq!(value["result"]["forgotten"], true);
    }
    assert_eq!(library.rows("books", "c-book"), 0);
}
