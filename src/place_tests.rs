//! `place` against a frozen copy of its 1.4.2 form, and its cost on a long book.
use super::*;

/// `place` as Conductor 1.4.2 shipped it: for each reading block without one direct source
/// range, it scanned the whole source map, and the raw blocks, for that block's entries.
fn legacy_place(s: &BookState, a: &Anchor, store: &Store) -> Result<Placement> {
    let reading = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept reading before correction"))?;
    let reading = &*reading;
    let mut direct_matches = vec![];
    let mut quote_matches = vec![];
    let raw_ref: ArtifactRef = decode(&reading["raw_book"])?;
    let raw = store.json_shared(&raw_ref, std::slice::from_ref(&raw_ref))?;
    let raw_blocks = arr(&raw, "blocks")?;
    for block in arr(reading, "blocks")? {
        let text = field_str(block, "text")?;
        let block_id = field_str(block, "block_id")?;
        let mut direct = false;
        let source_ranges = arr(block, "source_ranges")?;
        if source_ranges.len() == 1 {
            let sr: TextRange = decode(&source_ranges[0])?;
            if sr.end >= sr.start
                && sr.end - sr.start == text.len()
                && a.range.start >= sr.start
                && a.range.end <= sr.end
            {
                let r = TextRange {
                    start: a.range.start - sr.start,
                    end: a.range.end - sr.start,
                };
                if r.slice(text).ok() == Some(a.quote.as_str()) {
                    direct_matches.push((block_id.to_owned(), r));
                    direct = true;
                }
            }
        }
        // Exact provenance maps retain source position even when preparation
        // joined lines or removed a hyphen inside the original quoted passage.
        if !direct {
            let mut starts = BTreeSet::new();
            let mut ends = BTreeSet::new();
            for map in arr(reading, "source_map")?
                .iter()
                .filter(|m| m["block_id"] == block_id)
            {
                let raw_block = raw_blocks
                    .iter()
                    .find(|b| b["block_id"] == map["raw_block_id"])
                    .ok_or_else(|| Error::domain("invalid_source_map", "unknown raw block"))?;
                let source: TextRange = decode(&raw_block["source_range"])?;
                let rr: TextRange = decode(&map["raw_range"])?;
                let prepared: TextRange = decode(&map["reading_range"])?;
                if rr.slice(field_str(raw_block, "text")?)? != prepared.slice(text)? {
                    return Err(Error::domain(
                        "invalid_source_map",
                        "source map bytes differ",
                    ));
                }
                let start = source
                    .start
                    .checked_add(rr.start)
                    .ok_or_else(|| Error::domain("invalid_source_map", "offset overflow"))?;
                let end = source
                    .start
                    .checked_add(rr.end)
                    .ok_or_else(|| Error::domain("invalid_source_map", "offset overflow"))?;
                if start <= a.range.start && a.range.start < end {
                    starts.insert(prepared.start + a.range.start - start);
                }
                if start < a.range.end && a.range.end <= end {
                    ends.insert(prepared.start + a.range.end - start);
                }
            }
            for start in starts {
                for end in &ends {
                    let range = TextRange { start, end: *end };
                    if range.start < range.end && range.slice(text).is_ok() {
                        direct_matches.push((block_id.to_owned(), range));
                        direct = true;
                    }
                }
            }
        }
        if !direct && !a.quote.is_empty() {
            for (start, _) in text.match_indices(&a.quote) {
                let end = start + a.quote.len();
                if text[..start].ends_with(&a.prefix) && text[end..].starts_with(&a.suffix) {
                    quote_matches.push((block_id.to_owned(), TextRange { start, end }));
                }
            }
        }
    }
    let mut matches = if direct_matches.is_empty() {
        quote_matches
    } else {
        direct_matches
    };
    if matches.len() == 1 {
        let (block_id, range) = matches.remove(0);
        Ok(Placement {
            status: "attached".into(),
            block_id: Some(block_id),
            range: Some(range),
        })
    } else {
        Ok(Placement {
            status: if matches.is_empty() {
                "unplaced"
            } else {
                "ambiguous"
            }
            .into(),
            block_id: None,
            range: None,
        })
    }
}

struct Book {
    _dir: tempfile::TempDir,
    store: Store,
    state: BookState,
    raw: Value,
    reading: Value,
    source: String,
}

/// A book of `blocks` reading blocks. Every fifth has one direct source range; the others join
/// two raw blocks, as PDF lines are joined, and are placed through the source map.
fn book(blocks: usize, edit: impl FnOnce(&mut Value, &mut Value)) -> Book {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let mut raw_texts = vec![];
    let mut reading_parts = vec![];
    for i in 0..blocks {
        if i % 5 == 0 {
            reading_parts.push(vec![raw_texts.len()]);
            raw_texts.push(format!("Line {i} stands alone. "));
        } else {
            reading_parts.push(vec![raw_texts.len(), raw_texts.len() + 1]);
            raw_texts.push(format!("Block {i} begins "));
            raw_texts.push("and ends here. ".to_string());
        }
    }
    let mut starts = vec![];
    let mut source = String::new();
    for t in &raw_texts {
        starts.push(source.len());
        source.push_str(t);
    }
    let source_ref = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: crate::artifact::digest(source.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: source.len() as u64,
    };
    store.write(&source_ref, source.as_bytes()).unwrap();
    let snapshot = store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored.txt","language":"en","media_type":"text/plain","content":source_ref})).unwrap();
    let mut raw = json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":snapshot,"source_text":source_ref,
        "blocks":raw_texts.iter().enumerate().map(|(r, t)| json!({"block_id":format!("r{r}"),"text":t,"source_range":{"start":starts[r],"end":starts[r]+t.len()}})).collect::<Vec<_>>()});
    let mut reading_blocks = vec![];
    let mut source_map = vec![];
    for (i, parts) in reading_parts.iter().enumerate() {
        let text: String = parts.iter().map(|&r| raw_texts[r].as_str()).collect();
        let ranges: Vec<Value> = parts
            .iter()
            .map(|&r| json!({"start":starts[r],"end":starts[r]+raw_texts[r].len()}))
            .collect();
        let mut at = 0;
        for &r in parts {
            let len = raw_texts[r].len();
            source_map.push(json!({"block_id":format!("b{i}"),"reading_range":{"start":at,"end":at+len},"raw_block_id":format!("r{r}"),"raw_range":{"start":0,"end":len}}));
            at += len;
        }
        reading_blocks.push(json!({"block_id":format!("b{i}"),"text":text,"source_ranges":ranges}));
    }
    let mut reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"en","blocks":reading_blocks,"source_map":source_map,
        "chapters":[{"chapter_id":"ch","title":"Synthetic","block_ids":(0..blocks).map(|i|format!("b{i}")).collect::<Vec<_>>()}],"coverage":{"status":"partial"}});
    edit(&mut raw, &mut reading);
    reading["raw_book"] = json!(store.write_json(&raw).unwrap());
    let reading_ref = store.write_json(&reading).unwrap();
    let mut state = BookState::new("book");
    state.source_snapshot = Some(snapshot);
    state.source_text = Some(source_ref);
    state.reading_book = Some(reading_ref);
    state.set_reading(reading.clone());
    Book {
        _dir: dir,
        store,
        state,
        raw,
        reading,
        source,
    }
}

impl Book {
    /// The anchor of `quote`'s first occurrence in the source at or after `from`.
    fn anchor(&self, quote: &str, from: usize, prefix: &str, suffix: &str) -> Anchor {
        let start = from + self.source[from..].find(quote).expect("quote in source");
        self.anchor_at(start, start + quote.len(), quote, prefix, suffix)
    }
    fn anchor_at(
        &self,
        start: usize,
        end: usize,
        quote: &str,
        prefix: &str,
        suffix: &str,
    ) -> Anchor {
        Anchor {
            source_snapshot: self.state.source_snapshot.clone().unwrap(),
            range: TextRange { start, end },
            quote: quote.into(),
            prefix: prefix.into(),
            suffix: suffix.into(),
        }
    }
}

fn outcome(r: Result<Placement>) -> String {
    match r {
        Ok(p) => serde_json::to_string(&p).unwrap(),
        Err(e) => format!("error: {e}"),
    }
}
fn same(b: &Book, a: &Anchor) {
    let old = outcome(legacy_place(&b.state, a, &b.store));
    let new = outcome(place(&b.state, a, &b.store));
    assert_eq!(
        old,
        new,
        "anchor {:?}",
        (a.range.start, a.range.end, &a.quote)
    );
}

#[test]
fn placements_and_errors_match_the_frozen_form() {
    let b = book(60, |_, _| {});
    let late = b.source.find("Block 57 begins").unwrap();
    for a in [
        b.anchor("Block 3 begins", 0, "", ""), // inside the first joined part
        b.anchor("begins and ends", late, "", ""), // across the join
        b.anchor("Line 10 stands", 0, "", ""), // a direct block
        b.anchor_at(1, 2, "Line 55 stands", "", ""), // wrong range: quote fallback, unique
        b.anchor_at(1, 2, "and ends here.", "", ""), // quote fallback, ambiguous
        b.anchor_at(1, 2, "nowhere in the book", "", ""), // unplaced
        b.anchor("Block 7 begins", 0, "x", ""), // prefix differs: no placement
    ] {
        same(&b, &a);
    }
    // An unknown raw block, source-map bytes that differ, duplicated raw ids (the first wins),
    // a map whose block id is not a string, and no source map while every block is direct.
    type Mutator = Box<dyn Fn(&mut Value, &mut Value)>;
    let cases: Vec<Mutator> = vec![
        Box::new(|_, r| r["source_map"][3]["raw_block_id"] = json!("missing")),
        Box::new(|raw, _| raw["blocks"][2]["text"] = json!("Block 1 begxns ")),
        Box::new(|raw, _| {
            let mut first = raw["blocks"][2].clone();
            first["text"] = json!("Block 1 BEGINS ");
            raw["blocks"].as_array_mut().unwrap().insert(0, first);
        }),
        Box::new(|_, r| r["source_map"][1]["block_id"] = json!(1)),
        Box::new(|_, r| r["source_map"][1]["raw_block_id"] = Value::Null),
    ];
    for edit in cases {
        let b = book(12, |raw, reading| edit(raw, reading));
        same(&b, &b.anchor("Block 1 begins", 0, "", ""));
        same(&b, &b.anchor("Block 6 begins", 0, "", ""));
    }
    let b = book(1, |_, reading| {
        reading.as_object_mut().unwrap().remove("source_map");
    });
    same(&b, &b.anchor("Line 0 stands", 0, "", ""));
    assert!(b.raw.is_object() && b.reading.is_object());
}

#[test]
fn a_correction_on_a_long_book_is_placed_without_scanning_the_book_per_block() {
    // 3,000 blocks, 2,400 of them joined from two raw blocks: the frozen form scanned the
    // 5,400-entry source map and the raw blocks for each of the 2,400.
    let b = book(3_000, |_, _| {});
    let a = b.anchor("Block 2998 begins", 0, "", "");
    let started = std::time::Instant::now();
    let placed = place(&b.state, &a, &b.store).unwrap();
    let took = started.elapsed();
    assert_eq!(placed.status, "attached");
    assert_eq!(placed.block_id.as_deref(), Some("b2998"));
    assert!(
        took < std::time::Duration::from_millis(250),
        "place took {took:?}"
    );
}
