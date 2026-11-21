//! Frozen 1.0.2 anchor oracle.
use super::*;
/// Cast acceptance resolves evidence through `register::Docs`, a view served
/// by the command's `AnchorInputs`, and keeps each item's mention kind and
/// text beside its anchor. The tests below compare the anchors alone, over
/// the inputs they own, so the cached inputs outlive each view.
fn candidate_anchors(
    s: &BookState,
    candidate: &Value,
    inputs: &mut AnchorInputs<'_>,
) -> Result<Vec<Anchor>> {
    let docs = register::Docs::new(inputs);
    Ok(super::candidate_anchors(s, candidate, &docs)?
        .iter()
        .map(|r| r.anchor.clone())
        .collect())
}
fn legacy_candidate_anchors(
    s: &BookState,
    candidate: &Value,
    store: &Store,
) -> Result<Vec<Anchor>> {
    let mut anchors = vec![];
    for evidence in arr(candidate, "evidence")? {
        let mentions_ref: ArtifactRef = decode(&evidence["mentions"])?;
        crate::validation::reference(&mentions_ref, "whisperbook.mentions", "application/json")?;
        let mentions = store.json(&mentions_ref, std::slice::from_ref(&mentions_ref))?;
        let mention = arr(&mentions, "mentions")?
            .iter()
            .find(|m| m["mention_id"] == evidence["mention_id"])
            .ok_or_else(|| {
                Error::domain("invalid_cast", "candidate evidence names an absent mention")
            })?;
        let reading_ref: ArtifactRef = decode(&mentions["reading_book"])?;
        let reading = store.json(&reading_ref, std::slice::from_ref(&reading_ref))?;
        let raw_ref: ArtifactRef = decode(&reading["raw_book"])?;
        let raw = store.json(&raw_ref, std::slice::from_ref(&raw_ref))?;
        let block_id = field_str(mention, "block_id")?;
        let block = arr(&reading, "blocks")?
            .iter()
            .find(|b| b["block_id"] == block_id)
            .ok_or_else(|| Error::domain("invalid_cast", "mention block absent from reading"))?;
        let range: TextRange = decode(&mention["range"])?;
        if range.slice(field_str(block, "text")?)? != field_str(mention, "text")? {
            return Err(Error::domain(
                "invalid_cast",
                "mention text differs from evidence range",
            ));
        }
        let mut starts = BTreeSet::new();
        let mut ends = BTreeSet::new();
        for map in arr(&reading, "source_map")?
            .iter()
            .filter(|m| m["block_id"] == block_id)
        {
            let prepared: TextRange = decode(&map["reading_range"])?;
            let raw_range: TextRange = decode(&map["raw_range"])?;
            let raw_block = arr(&raw, "blocks")?
                .iter()
                .find(|b| b["block_id"] == map["raw_block_id"])
                .ok_or_else(|| Error::domain("invalid_source_map", "unknown raw evidence block"))?;
            if prepared.slice(field_str(block, "text")?)?
                != raw_range.slice(field_str(raw_block, "text")?)?
            {
                return Err(Error::domain(
                    "invalid_source_map",
                    "cast source-map bytes differ",
                ));
            }
            let source: TextRange = decode(&raw_block["source_range"])?;
            if prepared.start <= range.start && range.start < prepared.end {
                starts.insert(source.start + raw_range.start + range.start - prepared.start);
            }
            if prepared.start < range.end && range.end <= prepared.end {
                ends.insert(source.start + raw_range.start + range.end - prepared.start);
            }
        }
        if starts.len() != 1 || ends.len() != 1 {
            return Err(Error::domain(
                "invalid_cast",
                "cast evidence lacks unambiguous original source endpoints",
            ));
        }
        let source_range = TextRange {
            start: *starts.first().unwrap(),
            end: *ends.first().unwrap(),
        };
        let source_ref: ArtifactRef = decode(&raw["source_text"])?;
        let bytes = store.read(&source_ref, std::slice::from_ref(&source_ref))?;
        let source = std::str::from_utf8(&bytes)
            .map_err(|_| Error::domain("invalid_cast", "source text is not UTF8"))?;
        let quote = source_range.slice(source)?.to_owned();
        let prefix = source[..source_range.start]
            .chars()
            .rev()
            .take(32)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let suffix = source[source_range.end..].chars().take(32).collect();
        let anchor = Anchor {
            source_snapshot: decode(&raw["source_snapshot"])?,
            range: source_range,
            quote,
            prefix,
            suffix,
        };
        validate_anchor(s, &anchor, Some(store))?;
        anchors.push(anchor);
    }
    Ok(anchors)
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    state: BookState,
    raw: Value,
    reading: Value,
    mentions: Value,
    mentions_ref: ArtifactRef,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("store"));
        let text = "Alice dit : “Élodie 😀.”\n";
        let source = text.repeat(32);
        let source_ref = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: crate::artifact::digest(source.as_bytes()),
            media_type: "text/plain".into(),
            byte_length: source.len() as u64,
        };
        store.write(&source_ref, source.as_bytes()).unwrap();
        let snapshot=store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored.txt","language":"fr","media_type":"text/plain","content":source_ref})).unwrap();
        let raw = json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":snapshot,"source_text":source_ref,"blocks":(0..32).map(|i|json!({"block_id":format!("r{i}"),"text":text,"source_range":{"start":i*text.len(),"end":(i+1)*text.len()}})).collect::<Vec<_>>()});
        let raw_ref = store.write_json(&raw).unwrap();
        let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw_ref,"language":"fr","blocks":(0..32).map(|i|json!({"block_id":format!("b{i}"),"text":text,"source_ranges":[{"start":i*text.len(),"end":(i+1)*text.len()}]})).collect::<Vec<_>>(),"source_map":(0..32).map(|i|json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":text.len()},"raw_block_id":format!("r{i}"),"raw_range":{"start":0,"end":text.len()}})).collect::<Vec<_>>(),"chapters":[{"chapter_id":"ch","title":"Synthetic","block_ids":(0..32).map(|i|format!("b{i}")).collect::<Vec<_>>()}],"coverage":{"status":"partial"}});
        let reading_ref = store.write_json(&reading).unwrap();
        let mentions = json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading_ref,"chapter_id":"ch","mentions":(0..32).map(|i|json!({"mention_id":format!("m{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":5},"text":"Alice","kind":"name"})).collect::<Vec<_>>()});
        let mentions_ref = store.write_json(&mentions).unwrap();
        let mut state = BookState::new("book");
        state.source_snapshot = Some(snapshot);
        state.source_text = Some(source_ref);
        state.reading_book = Some(reading_ref);
        state.set_reading(reading.clone());
        state.revision = 2;
        state.event_cursor = 2;
        Self {
            _dir: dir,
            store,
            state,
            raw,
            reading,
            mentions,
            mentions_ref,
        }
    }
    fn rebind(&self, raw: Value, mut reading: Value, mut mentions: Value) -> ArtifactRef {
        reading["raw_book"] = json!(self.store.write_json(&raw).unwrap());
        mentions["reading_book"] = json!(self.store.write_json(&reading).unwrap());
        self.store.write_json(&mentions).unwrap()
    }
    fn candidate(&self, reference: &ArtifactRef, ids: Vec<Value>) -> Value {
        json!({"candidate_id":"alice","labels":["Alice"],"evidence":ids.into_iter().map(|id|json!({"mentions":reference,"mention_id":id})).collect::<Vec<_>>()})
    }
}
fn compare(f: &Fixture, candidate: &Value) {
    let old = legacy_candidate_anchors(&f.state, candidate, &f.store);
    let new = candidate_anchors(&f.state, candidate, &mut AnchorInputs::new(&f.store));
    match (old, new) {
        (Ok(old), Ok(new)) => assert_eq!(
            serde_jcs::to_vec(&old).unwrap(),
            serde_jcs::to_vec(&new).unwrap()
        ),
        (Err(old), Err(new)) => assert_eq!(old.to_string(), new.to_string()),
        (old, new) => panic!("anchor mismatch: old={old:?} new={new:?}"),
    }
}

#[test]
fn repeated_evidence_and_multiple_candidates_load_each_unique_input_once() {
    let f = Fixture::new();
    for count in [1, 8, 32] {
        let candidate = f.candidate(
            &f.mentions_ref,
            (0..count).map(|i| json!(format!("m{i}"))).collect(),
        );
        crate::artifact::take_read_counts();
        let old = legacy_candidate_anchors(&f.state, &candidate, &f.store).unwrap();
        let old_reads = crate::artifact::take_read_counts();
        assert_eq!(old_reads.values().sum::<usize>(), 5 * count);
        let mut inputs = AnchorInputs::new(&f.store);
        let new = candidate_anchors(&f.state, &candidate, &mut inputs).unwrap();
        let reads = crate::artifact::take_read_counts();
        assert_eq!(reads.len(), 4);
        assert!(reads.values().all(|&n| n == 1));
        assert_eq!(
            serde_jcs::to_vec(&old).unwrap(),
            serde_jcs::to_vec(&new).unwrap()
        );
        assert_eq!(new.len(), count);
        candidate_anchors(&f.state, &candidate, &mut inputs).unwrap();
        assert!(crate::artifact::take_read_counts().is_empty());
    }
}

#[test]
fn source_map_order_duplicate_first_ids_unicode_and_error_precedence_match_frozen_behavior() {
    let f = Fixture::new();
    let candidate = f.candidate(&f.mentions_ref, vec![json!("m0"), json!("m1"), json!("m0")]);
    compare(&f, &candidate);
    for case in 0..9 {
        let mut raw = f.raw.clone();
        let mut reading = f.reading.clone();
        let mut mentions = f.mentions.clone();
        let mut id = json!("m0");
        match case {
            0 => {
                let duplicate = mentions["mentions"][1].clone();
                mentions["mentions"]
                    .as_array_mut()
                    .unwrap()
                    .insert(0, duplicate);
                mentions["mentions"][0]["mention_id"] = json!("m0");
            }
            1 => {
                mentions["mentions"][0]["mention_id"] = json!(7);
                id = json!(7);
            }
            2 => {
                mentions["mentions"][0]["mention_id"] = Value::Null;
                id = Value::Null;
            }
            3 => {
                reading["source_map"]
                    .as_array_mut()
                    .unwrap()
                    .insert(0, f.reading["source_map"][0].clone());
            }
            4 => {
                let mut map = reading["source_map"][0].clone();
                map["raw_block_id"] = json!("r1");
                reading["source_map"].as_array_mut().unwrap().push(map);
            }
            5 => {
                mentions["mentions"][0]["range"] = json!({"start":16,"end":17});
            }
            6 => {
                raw["blocks"][0]["text"] = json!(raw["blocks"][0]["text"]
                    .as_str()
                    .unwrap()
                    .replace("Alice", "Other"));
            }
            7 => {
                reading["source_map"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"block_id":"unselected","reading_range":"malformed and ignored"}));
            }
            8 => {
                id = json!("absent");
            }
            _ => unreachable!(),
        }
        let reference = f.rebind(raw, reading, mentions);
        compare(&f, &f.candidate(&reference, vec![id]));
    }
}

#[test]
fn cache_budget_ownership_full_refs_integrity_and_command_reset_remain_explicit() {
    use std::sync::Arc;
    let f = Fixture::new();
    let candidate = f.candidate(&f.mentions_ref, vec![json!("m0"), json!("m1")]);
    let mut inputs = AnchorInputs::new(&f.store);
    let held = inputs.json(&f.mentions_ref).unwrap();
    assert!(Arc::ptr_eq(&held, &inputs.json(&f.mentions_ref).unwrap()));
    let mut alias = f.mentions_ref.clone();
    alias.schema_id = "whisperbook.raw_book".into();
    assert_eq!(
        inputs.json(&alias).err().unwrap().code(),
        "artifact_integrity"
    );
    let mut wrong = f.mentions_ref.clone();
    wrong.byte_length += 1;
    assert_eq!(
        inputs.json(&wrong).err().unwrap().code(),
        "artifact_integrity"
    );
    let budget = inputs.cached_bytes() + 64;
    inputs.set_limit(budget);
    let evicted_owner = inputs.json(&f.mentions_ref).unwrap();
    inputs
        .text(
            f.state.source_text.as_ref().unwrap(),
            "invalid_anchor",
            "invalid source",
        )
        .unwrap();
    let reloaded = inputs.json(&f.mentions_ref).unwrap();
    assert!(!Arc::ptr_eq(&evicted_owner, &reloaded));
    assert!(inputs.cached_bytes() <= budget);
    assert_eq!(
        evicted_owner.mention(&json!("m0")).unwrap().unwrap()["text"],
        "Alice"
    );
    inputs.set_limit(1);
    assert_eq!(inputs.cached_bytes(), 0);
    let expected = legacy_candidate_anchors(&f.state, &candidate, &f.store).unwrap();
    let actual = candidate_anchors(&f.state, &candidate, &mut inputs).unwrap();
    assert_eq!(
        serde_jcs::to_vec(&actual).unwrap(),
        serde_jcs::to_vec(&expected).unwrap()
    );
    assert_eq!(inputs.cached_bytes(), 0);
    assert_eq!(
        held.mention(&json!("m0")).unwrap().unwrap()["text"],
        "Alice"
    );
    let mut cached = AnchorInputs::new(&f.store);
    cached.json(&f.mentions_ref).unwrap();
    std::fs::write(
        f.store.root().join("objects").join(&f.mentions_ref.sha256),
        b"corrupt",
    )
    .unwrap();
    assert!(cached.json(&f.mentions_ref).is_ok());
    assert_eq!(
        AnchorInputs::new(&f.store)
            .json(&f.mentions_ref)
            .err()
            .unwrap()
            .code(),
        "artifact_integrity"
    );
}

#[test]
fn late_cast_failure_preserves_state_and_new_command_does_not_reuse_old_inputs() {
    let f = Fixture::new();
    let good = f.candidate(&f.mentions_ref, vec![json!("m0")]);
    let mut bad = f.candidate(&f.mentions_ref, vec![json!("absent")]);
    bad["candidate_id"] = json!("bad");
    let proposal=f.store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"base_cast":null,"mention_sets":[f.mentions_ref],"candidates":[good,bad]})).unwrap();
    let path = f._dir.path().join("book.db");
    let mut authority = Conductor::open_with_store(path, f.store.clone()).unwrap();
    let mut state = f.state.clone();
    state.accepted_artifacts.push(proposal.clone());
    let before = serde_json::to_string(&state).unwrap();
    authority
        .conn
        .execute("INSERT INTO books VALUES('book',?1)", [&before])
        .unwrap();
    let mut command = BookCommand {
        command_id: "late".into(),
        book_id: "book".into(),
        expected_revision: 2,
        command_type: "accept_cast".into(),
        payload: json!({"proposal":proposal,"base_revision":2,"characters":[{"candidate_id":"alice","logical_character_id":"alice","aliases":["Alice"]},{"candidate_id":"bad","logical_character_id":"bad","aliases":[]}]}),
    };
    let rejected = authority.command(command.clone()).unwrap();
    assert!(!rejected.accepted);
    assert_eq!((rejected.revision, rejected.event_cursor), (2, 2));
    assert_eq!(
        authority
            .conn
            .query_row("SELECT state FROM books", [], |r| r.get::<_, String>(0))
            .unwrap(),
        before
    );
    assert_eq!(
        serde_jcs::to_vec(&authority.command(command.clone()).unwrap()).unwrap(),
        serde_jcs::to_vec(&rejected).unwrap()
    );
    std::fs::write(
        f.store.root().join("objects").join(&f.mentions_ref.sha256),
        b"corrupt",
    )
    .unwrap();
    command.command_id = "fresh".into();
    command.payload["characters"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    let failed = authority.command(command).unwrap();
    assert!(!failed.accepted);
    assert_eq!(failed.error.unwrap()["code"], "integrity_failure");
    assert_eq!(
        authority
            .conn
            .query_row("SELECT state FROM books", [], |r| r.get::<_, String>(0))
            .unwrap(),
        before
    );
}

#[test]
fn invalid_utf8_and_noncanonical_inputs_keep_original_error_classes() {
    for raw_source in [true, false] {
        let mut f = Fixture::new();
        let bytes = [255u8];
        let bad = ArtifactRef {
            schema_id: "whisperbook.source_bytes".into(),
            schema_version: 1,
            sha256: crate::artifact::digest(&bytes),
            media_type: "text/plain".into(),
            byte_length: 1,
        };
        f.store.write(&bad, &bytes).unwrap();
        let reference = if raw_source {
            let mut raw = f.raw.clone();
            raw["source_text"] = json!(bad);
            f.rebind(raw, f.reading.clone(), f.mentions.clone())
        } else {
            f.state.source_text = Some(bad);
            f.mentions_ref.clone()
        };
        let candidate = f.candidate(&reference, vec![json!("m0")]);
        let old = legacy_candidate_anchors(&f.state, &candidate, &f.store).unwrap_err();
        let new =
            candidate_anchors(&f.state, &candidate, &mut AnchorInputs::new(&f.store)).unwrap_err();
        assert_eq!(old.to_string(), new.to_string());
        assert_eq!(
            new.code(),
            if raw_source {
                "invalid_cast"
            } else {
                "invalid_anchor"
            }
        );
    }
    let f = Fixture::new();
    let bytes = br#"{ "schema_id":"whisperbook.mentions", "schema_version":1, "mentions":[] }"#;
    let r = ArtifactRef {
        schema_id: "whisperbook.mentions".into(),
        schema_version: 1,
        sha256: crate::artifact::digest(bytes),
        media_type: "application/json".into(),
        byte_length: bytes.len() as u64,
    };
    f.store.write(&r, bytes).unwrap();
    let mut inputs = AnchorInputs::new(&f.store);
    assert_eq!(inputs.json(&r).err().unwrap().code(), "artifact_integrity");
    assert_eq!(inputs.cached_bytes(), 0);
}

#[test]
fn current_reading_seed_borrows_exact_dom_and_keeps_lazy_error_order_and_frozen_anchors() {
    let _scope = crate::artifact::DecodeCacheScope::new(0);
    let f = Fixture::new();
    let candidate = f.candidate(
        &f.mentions_ref,
        (0..32).map(|i| json!(format!("m{i}"))).collect(),
    );
    let expected = legacy_candidate_anchors(&f.state, &candidate, &f.store).unwrap();
    let tree = f.state.reading_tree();
    let mut inputs =
        AnchorInputs::seeded(&f.store, f.state.reading_book.as_ref().zip(tree.as_deref()));
    crate::artifact::take_read_counts();
    crate::artifact::take_decode_counts();
    let actual = candidate_anchors(&f.state, &candidate, &mut inputs).unwrap();
    assert_eq!(
        serde_jcs::to_vec(&actual).unwrap(),
        serde_jcs::to_vec(&expected).unwrap()
    );
    let r = f.state.reading_book.as_ref().unwrap();
    assert_eq!(crate::artifact::take_read_counts()[r], 1);
    assert!(!crate::artifact::take_decode_counts().contains_key(r));
    let checked = inputs.json(r).unwrap();
    assert!(std::ptr::eq(&**checked, &*f.state.reading_tree().unwrap()));
    let mut stale = f.state.clone();
    stale.reading_tree_mut().unwrap()["language"] = json!("und");
    let stale_tree = stale.reading_tree();
    let mut fallback = AnchorInputs::seeded(
        &f.store,
        stale.reading_book.as_ref().zip(stale_tree.as_deref()),
    );
    let actual = candidate_anchors(&stale, &candidate, &mut fallback).unwrap();
    assert_eq!(
        serde_jcs::to_vec(&actual).unwrap(),
        serde_jcs::to_vec(&expected).unwrap()
    );
    std::fs::write(f.store.root().join("objects").join(&r.sha256), b"corrupt").unwrap();
    let absent = f.candidate(&f.mentions_ref, vec![json!("absent")]);
    let mut inputs =
        AnchorInputs::seeded(&f.store, f.state.reading_book.as_ref().zip(tree.as_deref()));
    assert_eq!(
        candidate_anchors(&f.state, &absent, &mut inputs)
            .unwrap_err()
            .code(),
        "invalid_cast"
    );
    assert_eq!(
        candidate_anchors(&f.state, &candidate, &mut inputs)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
}

#[test]
#[ignore = "Authored dense 39,923-block/80,366-map ownership benchmark; run explicitly in release mode"]
fn dense_cast_reading_seed_ownership_benchmark() {
    let _scope = crate::artifact::DecodeCacheScope::new(0);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path());
    let text = "Alice dit bonjour dans cette ligne de provenance synthetique.\n";
    let raw_count = 80366;
    let block_count = 39923;
    let extra = raw_count - 2 * block_count;
    let source = text.repeat(raw_count);
    let source_ref = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: crate::artifact::digest(source.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: source.len() as u64,
    };
    store.write(&source_ref, source.as_bytes()).unwrap();
    drop(source);
    let snapshot=store.write_json(&json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"content":source_ref})).unwrap();
    let raw=store.write_json(&json!({"schema_id":"whisperbook.raw_book","schema_version":1,"language":"fr","source_snapshot":snapshot,"source_text":source_ref,"blocks":(0..raw_count).map(|i|json!({"block_id":format!("r{i}"),"text":text,"role":"narration","source_id":format!("unit{}",i/34),"source_range":{"start":i*text.len(),"end":(i+1)*text.len()}})).collect::<Vec<_>>(),"source_units":(0..2390).map(|i|json!({"source_id":format!("unit{i}"),"range":{"start":0,"end":text.len()},"page":i+1})).collect::<Vec<_>>()})).unwrap();
    let mut blocks = Vec::new();
    let mut maps = Vec::new();
    let mut raw_at = 0;
    for i in 0..block_count {
        let n = if i < extra { 3 } else { 2 };
        blocks.push(json!({"block_id":format!("b{i}"),"text":text.repeat(n),"role":"narration","source_ranges":(0..n).map(|j|json!({"start":(raw_at+j)*text.len(),"end":(raw_at+j+1)*text.len()})).collect::<Vec<_>>()}));
        for j in 0..n {
            maps.push(json!({"block_id":format!("b{i}"),"reading_range":{"start":j*text.len(),"end":(j+1)*text.len()},"raw_block_id":format!("r{}",raw_at+j),"raw_range":{"start":0,"end":text.len()}}));
        }
        raw_at += n;
    }
    assert_eq!(raw_at, raw_count);
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"fr","blocks":blocks,"source_map":maps,"chapters":(0..36).map(|j|json!({"chapter_id":format!("c{j}"),"title":"Synthetic","block_ids":(j..block_count).step_by(36).map(|i|format!("b{i}")).collect::<Vec<_>>()})).collect::<Vec<_>>(),"coverage":{"status":"complete"}});
    let reading_ref = store.write_json(&reading).unwrap();
    let mentions=store.write_json(&json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading_ref,"chapter_id":"c0","mentions":(0..9184).map(|i|json!({"mention_id":format!("m{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":5},"text":"Alice","kind":"name"})).collect::<Vec<_>>()})).unwrap();
    let mut state = BookState::new("synthetic");
    state.source_snapshot = Some(snapshot);
    state.source_text = Some(source_ref);
    state.reading_book = Some(reading_ref.clone());
    state.set_reading(reading);
    let tree = state.reading_tree();
    let candidate = json!({"candidate_id":"synthetic","evidence":(0..9184).map(|i|json!({"mentions":mentions,"mention_id":format!("m{i}")})).collect::<Vec<_>>()});
    let mode = std::env::var("CONDUCTOR_SEED_BENCH_MODE").unwrap_or_else(|_| "both".into());
    let mut previous = None;
    for seeded in [false, true] {
        if mode == "seeded" && !seeded || mode == "unseeded" && seeded {
            continue;
        }
        let mut inputs = AnchorInputs::seeded(
            &store,
            if seeded {
                state.reading_book.as_ref().zip(tree.as_deref())
            } else {
                None
            },
        );
        crate::artifact::take_read_counts();
        crate::artifact::take_decode_counts();
        let began = std::time::Instant::now();
        let anchors = candidate_anchors(&state, &candidate, &mut inputs).unwrap();
        let bytes = crate::artifact::canonical(&serde_json::to_value(&anchors).unwrap()).unwrap();
        let checksum = crate::artifact::digest(&bytes);
        if let Some(old) = &previous {
            assert_eq!(old, &checksum);
        }
        previous = Some(checksum.clone());
        let decodes = crate::artifact::take_decode_counts()
            .get(&reading_ref)
            .copied()
            .unwrap_or(0);
        assert_eq!(decodes, usize::from(!seeded));
        assert_eq!(crate::artifact::take_read_counts()[&reading_ref], 1);
        let checked = inputs.json(&reading_ref).unwrap();
        assert_eq!(
            std::ptr::eq(&**checked, &*state.reading_tree().unwrap()),
            seeded
        );
        println!("dense_cast seeded={seeded} blocks={block_count} maps={raw_count} evidence={} canonical_reading_bytes={} conservative_reading_bytes={} reading_decodes={decodes} elapsed_ms={} anchor_digest={checksum}",anchors.len(),reading_ref.byte_length,crate::artifact::owned_value_bytes(&state.reading_tree().unwrap()),began.elapsed().as_millis());
        #[cfg(unix)]
        {
            let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) }, 0);
            println!(
                "dense_cast_maxrss seeded={seeded} native_platform_units={}",
                usage.ru_maxrss
            );
        }
    }
}
