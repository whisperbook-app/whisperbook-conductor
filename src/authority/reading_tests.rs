use super::*;
use serde_json::json;

/// Facts compared member by member: the parse of the bytes against the
/// reference definition, the tree's.
fn assert_same(bytes: &[u8], tree: &Value, what: &str) {
    let expected = ReadingFacts::of_tree(tree);
    let actual = ReadingFacts::of_bytes(bytes, None)
        .unwrap_or_else(|| panic!("{what}: the parse refused bytes the tree reads"));
    assert_eq!(actual.outline, expected.outline, "{what}: outline");
    assert_eq!(actual.by_id, expected.by_id, "{what}: blocks by id");
    assert_eq!(actual.members, expected.members, "{what}: chapter members");
    assert_eq!(
        actual.text_languages, expected.text_languages,
        "{what}: text languages"
    );
    let shape = |f: &ReadingFacts| {
        f.blocks.as_ref().map(|blocks| {
            blocks
                .iter()
                .map(|b| (b.text.clone(), b.role.clone()))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(shape(&actual), shape(&expected), "{what}: blocks");
}

/// Every reading book anywhere in the fixtures, at any depth.
fn readings(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if map.get("schema_id") == Some(&json!("whisperbook.reading_book")) {
                out.push(value.clone());
            }
            map.values().for_each(|v| readings(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| readings(v, out)),
        _ => {}
    }
}
fn fixture_readings() -> Vec<Value> {
    let mut out = vec![];
    let mut pending =
        vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else if let Ok(value) = serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()) {
            readings(&value, &mut out);
        }
    }
    out
}

#[test]
fn the_parse_of_every_fixture_reading_gives_the_facts_of_its_tree() {
    let all = fixture_readings();
    assert!(all.len() >= 10, "found {} readings", all.len());
    assert!(all.iter().any(|r| r["schema_version"] == 2));
    for (i, reading) in all.iter().enumerate() {
        // Canonical bytes, as the store holds them, and compact non-canonical
        // ones, as an earlier version stored a state.
        assert_same(
            &canonical(reading).unwrap(),
            reading,
            &format!("reading {i}"),
        );
        assert_same(
            serde_json::to_string(reading).unwrap().as_bytes(),
            reading,
            &format!("reading {i}, compact"),
        );
    }
}

#[test]
fn the_parse_gives_the_facts_of_the_tree_for_unusual_shapes() {
    let block =
        |id: Value, text: Value, role: Value| json!({"block_id":id,"text":text,"role":role});
    let cases = [
        // No blocks, null blocks, no chapters, chapters not an array.
        json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en"}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":1,"blocks":null,"chapters":7}),
        // A duplicate block id, a non-string id, text and role, a chapter
        // listing a non-string id, two chapters with one id.
        json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en",
            "chapters":[{"chapter_id":"c","block_ids":["a",1,"b"]},{"chapter_id":"c","block_ids":["d"]},{"chapter_id":5,"block_ids":["a"]},{"block_ids":["e"]}],
            "blocks":[block(json!("a"),json!("One."),json!("heading")),block(json!("a"),json!("Two."),json!("narration")),
                block(json!(1),json!("x"),json!("narration")),block(json!("b"),json!(3),json!(null)),block(json!("d"),json!("Four."),json!(["note"])),
                json!({"block_id":"e"})]}),
        // Version 2: block languages and language ranges; a missing book
        // language; an invalid block language, which `book_languages` refuses.
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,"language":"fr",
            "chapters":[{"chapter_id":"c","block_ids":["a","b"]}],
            "blocks":[{"block_id":"a","text":"Hello there.","language":"en"},
                {"block_id":"b","text":"« Good evening », dit-il.","language_ranges":[{"range":{"start":3,"end":15},"language":"en"}]}]}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,
            "chapters":[],"blocks":[{"block_id":"a","text":"Hello."}]}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,"language":"fr",
            "chapters":[],"blocks":[{"block_id":"a","text":"Bonjour.","language":null}]}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,"language":"fr",
            "chapters":[],"blocks":[{"block_id":"a","text":"Bonjour.","language":"fr"}]}),
        json!({"schema_id":"whisperbook.reading_book","schema_version":2,"language":"fr","chapters":[]}),
    ];
    for (i, reading) in cases.iter().enumerate() {
        assert_same(&canonical(reading).unwrap(), reading, &format!("case {i}"));
    }
    // The cases reach both outcomes of `book_languages`.
    assert!(ReadingFacts::of_tree(&cases[3]).text_languages.is_some());
    assert!(ReadingFacts::of_tree(&cases[5]).text_languages.is_none());
}

#[test]
fn the_parse_declines_bytes_of_another_shape_or_schema() {
    // A block that is not an object: the tree reads it, the parse does not.
    let odd = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"chapters":[],"blocks":["a"]});
    assert!(ReadingFacts::of_bytes(&canonical(&odd).unwrap(), None).is_none());
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"chapters":[],"blocks":[]});
    let bytes = canonical(&reading).unwrap();
    let mut r = crate::artifact::reference(&reading).unwrap();
    assert!(ReadingFacts::of_bytes(&bytes, Some(&r)).is_some());
    r.schema_version = 2;
    assert!(ReadingFacts::of_bytes(&bytes, Some(&r)).is_none());
}

#[test]
fn facts_answer_the_questions_of_the_frequent_paths() {
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en",
        "chapters":[{"chapter_id":"c1","block_ids":["h","p"]},{"chapter_id":"c2","block_ids":["q"]}],
        "blocks":[{"block_id":"h","text":"Title","role":"heading"},{"block_id":"p","text":"Hello world.","role":"narration"},
            {"block_id":"q","text":"Bye.","role":"furniture"},{"block_id":"q","text":"Bye now.","role":"narration"}]});
    let facts = ReadingFacts::of_tree(&reading);
    assert!(
        facts.in_chapter("c1", "p") && !facts.in_chapter("c2", "p") && !facts.in_chapter("c3", "p")
    );
    let range = TextRange { start: 0, end: 5 };
    assert!(facts.text_at("p", &range, "Hello") && !facts.text_at("p", &range, "Hullo"));
    assert!(!facts.text_at("x", &range, "Hello"));
    // Out of the text's bounds: no match, no panic.
    assert!(!facts.text_at("q", &TextRange { start: 2, end: 40 }, "e"));
    // The first block with an id decides `first_spoken`; any one, `any_spoken`.
    assert_eq!(facts.first_spoken("h"), Some(false));
    assert_eq!(facts.first_spoken("q"), Some(false));
    assert!(facts.any_spoken("q") && !facts.any_spoken("h"));
    assert_eq!(facts.first_spoken("x"), None);
    assert_eq!(facts.outline()["chapters"], reading["chapters"]);
    assert_eq!(facts.outline().get("blocks"), None);
}

fn stored_reading(dir: &std::path::Path) -> (Store, ArtifactRef, Value) {
    let store = Store::new(dir.join("store"));
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en",
        "chapters":[{"chapter_id":"c","block_ids":["b"]}],"blocks":[{"block_id":"b","text":"Hello.","role":"narration"}]});
    let r = store.write_json(&reading).unwrap();
    (store, r, reading)
}

#[test]
fn a_reading_stored_inline_is_read_from_there_and_its_bytes_are_kept_only_when_they_are_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let (store, r, reading) = stored_reading(dir.path());
    let inline = serde_json::to_string(&reading).unwrap();
    // Read from the inline bytes, without a store or a database.
    let slot = inline_slot(&inline);
    assert!(slot.present(None) && slot.inline());
    assert_eq!(*slot.tree(Some(&r)).unwrap(), reading);
    let slot = inline_slot(&inline);
    assert_eq!(slot.facts(Some(&r)).unwrap().outline()["language"], "en");
    assert!(slot.take_failure().is_none());
    // The bytes to keep: the store's, else the inline tree's canonical bytes.
    let canonical_bytes = canonical(&reading).unwrap();
    let mut slot = inline_slot(&inline);
    slot.attach(Some(&store), None, "book");
    assert_eq!(slot.stored_bytes(&r).unwrap(), canonical_bytes);
    std::fs::remove_file(store.root().join("objects").join(&r.sha256)).unwrap();
    assert_eq!(slot.stored_bytes(&r).unwrap(), canonical_bytes);
    // Inline bytes that are not the accepted reading's are not kept.
    let altered = inline_slot(&inline.replace("Hello.", "Hullo."));
    assert!(altered.stored_bytes(&r).is_none());
    assert_eq!(
        serde_json::to_value(&altered).unwrap()["blocks"][0]["text"],
        "Hullo."
    );
    slot.drop_inline();
    assert!(slot.not_inline());
}
fn inline_slot(text: &str) -> ReadingSlot {
    let mut de = serde_json::Deserializer::from_str(text);
    inline(&mut de).unwrap()
}

#[test]
fn without_a_store_the_reading_is_read_from_the_database_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (_, r, reading) = stored_reading(dir.path());
    let path = dir.path().join("book.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(TABLE).unwrap();
    let bytes = canonical(&reading).unwrap();
    db.execute(
        "INSERT INTO book_readings VALUES('book',?1,?2)",
        rusqlite::params![r.sha256, bytes],
    )
    .unwrap();
    let attached = |book: &str| {
        let mut slot = ReadingSlot::default();
        slot.attach(None, path.to_str(), book);
        slot
    };
    assert_eq!(*attached("book").tree(Some(&r)).unwrap(), reading);
    let slot = attached("book");
    assert_eq!(
        slot.facts(Some(&r)).unwrap().outline(),
        &ReadingFacts::of_tree(&reading).outline
    );
    assert!(slot.take_failure().is_none());
    // Another book's row, or altered bytes, are not this reading.
    let slot = attached("other");
    assert!(slot.tree(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_integrity");
    let mut altered = bytes.clone();
    *altered.last_mut().unwrap() = b' ';
    db.execute("UPDATE book_readings SET reading=?1", [altered])
        .unwrap();
    let slot = attached("book");
    assert!(slot.tree(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_integrity");
    // An in-memory database has no file to read from.
    let mut slot = ReadingSlot::default();
    slot.attach(None, Some(""), "book");
    assert!(slot.tree(Some(&r)).is_none());
    assert_eq!(
        slot.take_failure().unwrap().code(),
        "artifact_store_required"
    );
}

#[test]
fn a_missing_or_altered_reading_is_a_failure_not_an_absence() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    // A reading of its own: the process shares facts by reference.
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en",
        "chapters":[{"chapter_id":"c","block_ids":["b"]}],"blocks":[{"block_id":"b","text":"Failure fixture.","role":"narration"}]});
    let r = store.write_json(&reading).unwrap();
    let path = store.root().join("objects").join(&r.sha256);
    let fresh = || {
        let mut slot = ReadingSlot::default();
        slot.attach(Some(&store), None, "book");
        slot
    };
    // No store attached.
    let detached = ReadingSlot::default();
    assert!(detached.facts(Some(&r)).is_none());
    assert_eq!(
        detached.take_failure().unwrap().code(),
        "artifact_store_required"
    );
    // Altered bytes, for the facts and the tree.
    let bytes = std::fs::read(&path).unwrap();
    let mut altered = bytes.clone();
    *altered.last_mut().unwrap() = b' ';
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, &altered).unwrap();
    let slot = fresh();
    assert!(slot.facts(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_integrity");
    let slot = fresh();
    assert!(slot.tree(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_integrity");
    // No bytes.
    std::fs::remove_file(&path).unwrap();
    let slot = fresh();
    assert!(slot.facts(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_io");
    // Only the first failure is kept, and taking it clears it.
    assert!(slot.take_failure().is_none());
    // Once verified in this process, the facts come from the process; the
    // tree is read and verified again on every load.
    std::fs::write(&path, &bytes).unwrap();
    let slot = fresh();
    assert_eq!(slot.facts(Some(&r)).unwrap().outline()["language"], "en");
    assert!(slot.take_failure().is_none());
    std::fs::remove_file(&path).unwrap();
    let slot = fresh();
    assert!(slot.facts(Some(&r)).is_some());
    assert!(slot.tree(Some(&r)).is_none());
    assert_eq!(slot.take_failure().unwrap().code(), "artifact_io");
}
