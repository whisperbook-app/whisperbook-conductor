//! A command loads the book's state and stores it again. Up to 1.4.1 that
//! state held the accepted reading book as a decoded `serde_json::Value`, so
//! every command decoded and re-encoded the whole reading, whatever it did:
//! on a 3.3 MB synthetic reading, 47 MB of heap per command, and 1 to 5 s per
//! read on a 2,390-page PDF on an Android emulator. A command or a read that
//! does not need the reading's text must cost what the rest of the state
//! costs. This binary counts the heap with its own allocator, so it holds
//! only these tests.
use serde_json::{json, Value};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::{Duration, Instant},
};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::PageQuery,
    BookCommand, Conductor,
};

struct Counting;
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(now, Relaxed);
        }
        pointer
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Relaxed);
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            if size >= layout.size() {
                let now = CURRENT.fetch_add(size - layout.size(), Relaxed) + size - layout.size();
                PEAK.fetch_max(now, Relaxed);
            } else {
                CURRENT.fetch_sub(layout.size() - size, Relaxed);
            }
        }
        moved
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The heap a closure needs above what was live before it, at its peak, and
/// how long it took.
fn measure<T>(run: impl FnOnce() -> T) -> (usize, Duration, T) {
    let start = CURRENT.load(Relaxed);
    PEAK.store(start, Relaxed);
    let began = Instant::now();
    let result = run();
    let elapsed = began.elapsed();
    (PEAK.load(Relaxed).saturating_sub(start), elapsed, result)
}

const CHAPTERS: usize = 40;
const BLOCKS: usize = 12_000;

/// A synthetic book: numbered placeholder sentences in `chapters` chapters,
/// no book text. Returns the store, its grants, the source and the reading.
fn synthetic_book(
    dir: &std::path::Path,
    chapters: usize,
    blocks: usize,
) -> (Store, Vec<ArtifactRef>, ArtifactRef, ArtifactRef) {
    let store = Store::new(dir.join("store"));
    let mut grants: Vec<ArtifactRef> = vec![];
    let sentence = |i: usize| format!("Sentence number {i} of the synthetic fixture.");
    let text: String = (0..blocks).map(|i| sentence(i) + "\n").collect();
    let source_text = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: digest(text.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: text.len() as u64,
    };
    store.write(&source_text, text.as_bytes()).unwrap();
    grants.push(source_text.clone());
    let mut put = |value: Value| {
        let r = store.write_json(&value).unwrap();
        grants.push(r.clone());
        r
    };
    let source = put(
        json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"synthetic.txt","media_type":"text/plain","language":"en","content":source_text}),
    );
    let mut at = 0;
    let ranges: Vec<(usize, usize)> = (0..blocks)
        .map(|i| {
            let range = (at, at + sentence(i).len());
            at = range.1 + 1;
            range
        })
        .collect();
    let raw = put(json!({
        "schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,
        "language":"en","coverage":{"status":"complete"},"source_units":[{"source_id":"synthetic","range":{"start":0,"end":text.len()}}],
        "blocks": (0..blocks).map(|i| json!({"block_id":format!("r{i}"),"text":sentence(i),"source_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    }));
    let per_chapter = blocks / chapters;
    let reading = put(json!({
        "schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","coverage":{"status":"complete"},
        "chapters": (0..chapters).map(|c| json!({"chapter_id":format!("c{c}"),"title":format!("Chapter {c}"),"block_ids":(c * per_chapter..(c + 1) * per_chapter).map(|i| format!("b{i}")).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "blocks": (0..blocks).map(|i| json!({"block_id":format!("b{i}"),"text":sentence(i),"role":if i % per_chapter == 0 {"heading"} else {"narration"},"source_ranges":[{"start":ranges[i].0,"end":ranges[i].1}]})).collect::<Vec<_>>(),
        "source_map": (0..blocks).map(|i| json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":sentence(i).len()},"raw_block_id":format!("r{i}"),"raw_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    }));
    (store, grants, source, reading)
}

/// Per call, (name, heap peak above its start, time), on a book opened in
/// `dir` with its reading accepted: two commands that never need the
/// reading, and two reads that need its outline.
fn calls(
    dir: &std::path::Path,
    chapters: usize,
    blocks: usize,
) -> (usize, Vec<(&'static str, usize, Duration)>) {
    let (store, grants, source, reading) = synthetic_book(dir, chapters, blocks);
    let mut conductor = Conductor::open_with_store(dir.join("book.db"), store.clone()).unwrap();
    let mut revision = 0;
    let mut command = |conductor: &mut Conductor, kind: &str, payload: Value| {
        revision += 1;
        let receipt = conductor
            .command(BookCommand {
                command_id: format!("c{revision}"),
                book_id: "book".into(),
                expected_revision: revision - 1,
                command_type: kind.into(),
                payload,
            })
            .unwrap();
        assert!(receipt.accepted, "{kind}: {:?}", receipt.error);
        revision
    };
    let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
    command(
        &mut conductor,
        "open_book",
        json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
    );
    command(
        &mut conductor,
        "accept_artifacts",
        json!({"artifacts":[reading],"input_artifacts":grants}),
    );
    // Warm whatever a process keeps between calls; the bounds are per call.
    let _ = conductor.head("book", &[3], 131072).unwrap();
    command(&mut conductor, "set_playback", json!({"intent":"paused"}));

    let mut out = vec![];
    let (peak, time, _) =
        measure(|| command(&mut conductor, "set_playback", json!({"intent":"paused"})));
    out.push(("set_playback", peak, time));
    let (peak, time, _) = measure(|| {
        command(
            &mut conductor,
            "set_conditions",
            json!({"network_allowed":false,"background_allowed":true,"thermal_state":"warm","power_connected":true}),
        )
    });
    out.push(("set_conditions", peak, time));
    let (peak, time, head) = measure(|| conductor.head("book", &[3], 131072).unwrap());
    out.push(("head", peak, time));
    assert_eq!(head["counts"]["chapters"], chapters);
    assert_eq!(head["counts"]["reading_blocks"], blocks);
    assert_eq!(head["language"], "en");
    let current = head["revision"].as_u64().unwrap();
    let (peak, time, page) = measure(|| {
        conductor
            .page(PageQuery {
                book_id: "book".into(),
                revision: current,
                collection: "chapters".into(),
                chapter_id: None,
                cursor: None,
                anchor_logical_utterance_id: None,
                max_items: 64,
                max_bytes: 131072,
            })
            .unwrap()
    });
    out.push(("page(chapters)", peak, time));
    assert_eq!(page["items"].as_array().unwrap().len(), chapters);
    (reading.byte_length as usize, out)
}

#[test]
fn commands_and_reads_of_a_long_book_cost_its_state_not_its_reading() {
    // The control: the same calls on a book of 40 blocks.
    let small_dir = tempfile::tempdir().unwrap();
    let (_, small) = calls(small_dir.path(), CHAPTERS, CHAPTERS);
    let dir = tempfile::tempdir().unwrap();
    let (reading_bytes, large) = calls(dir.path(), CHAPTERS, BLOCKS);
    // The yardstick: one decode of the long reading's bytes into a tree, in
    // this build and on this machine.
    let store = Store::new(dir.path().join("store"));
    let objects = std::fs::read_dir(store.root().join("objects")).unwrap();
    let bytes = objects
        .map(|e| std::fs::read(e.unwrap().path()).unwrap())
        .find(|b| b.len() == reading_bytes)
        .unwrap();
    let (decode_peak, decode_time, tree) =
        measure(|| serde_json::from_slice::<Value>(&bytes).unwrap());
    drop(tree);
    drop(bytes);
    let show = |calls: &[(&str, usize, Duration)]| {
        calls
            .iter()
            .map(|(name, peak, time)| format!("{name}: peak {peak} B, {} us", time.as_micros()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    println!(
        "BOOK_STATE_MEMORY reading_bytes={reading_bytes} decode_peak={decode_peak} decode_us={} | 40 blocks: {} | {BLOCKS} blocks: {}",
        decode_time.as_micros(),
        show(&small),
        show(&large)
    );
    // Conductor 1.4.1 decoded and re-encoded the whole reading in each of
    // these calls. On this book, in a debug build: set_playback peaked
    // 47.4 MB above its start and took 189 ms, set_conditions 47.4 MB and
    // 196 ms, head 46.5 MB and 102 ms, page(chapters) 46.5 MB and 115 ms;
    // one decode of the reading, 43.2 MB and 81 ms.
    //
    // Now a call on the long book costs what it costs on the 40-block book,
    // but for what its answer holds of the book's size (40 chapter rows of
    // block counts, here): far less than one tree, and far less time than
    // one decode.
    for ((name, small_peak, small_time), (_, peak, time)) in small.iter().zip(&large) {
        assert!(
            *peak < small_peak + reading_bytes / 8,
            "{name} peaked {peak} bytes, {small_peak} on the 40-block book; the reading is {reading_bytes} bytes"
        );
        assert!(
            *time < *small_time + decode_time / 4,
            "{name} took {time:?}, {small_time:?} on the 40-block book; one decode of the reading takes {decode_time:?}"
        );
    }
}
