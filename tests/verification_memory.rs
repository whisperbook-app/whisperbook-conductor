//! Accepting an artifact verifies its whole reference closure. For a long book
//! that closure is tens of megabytes of JSON (on a 2,390-page PDF: reading
//! book 25 MB, mentions 16 MB, raw book 15 MB, segmentation 10 MB). The
//! verification must not hold the closure as decoded `serde_json::Value`
//! trees, which cost many times their bytes. This binary counts the heap with
//! its own allocator, so it holds this one test.
use serde_json::{json, Value};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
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

/// The heap this closure needs above what was live before it, at its peak.
fn peak_above_start(run: impl FnOnce()) -> usize {
    let start = CURRENT.load(Relaxed);
    PEAK.store(start, Relaxed);
    run();
    PEAK.load(Relaxed) - start
}

#[test]
fn accepting_cast_candidates_of_a_long_book_holds_no_decoded_closure() {
    const BLOCKS: usize = 12_000;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path().join("store"));
    let mut grants: Vec<ArtifactRef> = vec![];
    let mut sizes: Vec<u64> = vec![];
    // Synthetic text: numbered placeholder sentences, no book text.
    let sentence = |i: usize| format!("Sentence number {i} of the synthetic fixture.");
    let text: String = (0..BLOCKS).map(|i| sentence(i) + "\n").collect();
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
        sizes.push(r.byte_length);
        grants.push(r.clone());
        r
    };
    let source = put(
        json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"synthetic.txt","media_type":"text/plain","language":"en","content":source_text}),
    );
    let mut at = 0;
    let ranges: Vec<(usize, usize)> = (0..BLOCKS)
        .map(|i| {
            let range = (at, at + sentence(i).len());
            at = range.1 + 1;
            range
        })
        .collect();
    let raw = put(json!({
        "schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,
        "language":"en","coverage":{"status":"complete"},"source_units":[{"source_id":"synthetic","range":{"start":0,"end":text.len()}}],
        "blocks": (0..BLOCKS).map(|i| json!({"block_id":format!("r{i}"),"text":sentence(i),"source_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    }));
    let reading = put(json!({
        "schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","coverage":{"status":"complete"},
        "chapters":[{"chapter_id":"c1","title":"Chapter 1","block_ids":(0..BLOCKS).map(|i| format!("b{i}")).collect::<Vec<_>>()}],
        "blocks": (0..BLOCKS).map(|i| json!({"block_id":format!("b{i}"),"text":sentence(i),"role":"narration","source_ranges":[{"start":ranges[i].0,"end":ranges[i].1}]})).collect::<Vec<_>>(),
        "source_map": (0..BLOCKS).map(|i| json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":sentence(i).len()},"raw_block_id":format!("r{i}"),"raw_range":{"start":ranges[i].0,"end":ranges[i].1}})).collect::<Vec<_>>(),
    }));
    let segmentation = put(json!({
        "schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c1",
        "spans": (0..BLOCKS).map(|i| json!({"span_id":format!("s{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":sentence(i).len()},"kind":"narration"})).collect::<Vec<_>>(),
    }));
    let mentions = put(json!({
        "schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading,"segmentation":segmentation,
        "mentions": (0..BLOCKS).map(|i| json!({"mention_id":format!("m{i}"),"span_id":format!("s{i}"),"block_id":format!("b{i}"),"range":{"start":0,"end":8},"text":"Sentence","kind":"name"})).collect::<Vec<_>>(),
    }));
    let cast = put(
        json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[],"base_cast":null}),
    );
    drop(put);
    let largest = *sizes.iter().max().unwrap() as usize;
    let closure: usize = sizes.iter().map(|s| *s as usize).sum();

    let mut conductor =
        Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
    let mut revision = 0;
    let mut command = |kind: &str, payload: Value| {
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
    };
    let profile = json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}});
    command(
        "open_book",
        json!({"source_snapshot":source,"profile":profile,"input_artifacts":grants}),
    );
    command(
        "accept_artifacts",
        json!({"artifacts":[reading],"input_artifacts":grants}),
    );
    let library = store
        .write_json(
            &json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[]}),
        )
        .unwrap();
    let control = peak_above_start(|| {
        command(
            "accept_artifacts",
            json!({"artifacts":[library],"input_artifacts":[library]}),
        )
    });
    // Every command loads and stores the book's state, reading book included:
    // that is this control's peak, and not what this test bounds.
    let peak = peak_above_start(|| {
        command(
            "accept_artifacts",
            json!({"artifacts":[cast],"input_artifacts":grants}),
        )
    });
    println!(
        "VERIFICATION_MEMORY closure_bytes={closure} largest_artifact_bytes={largest} control_peak={control} peak={peak}"
    );
    // Verifying the closure holds one artifact's bytes at a time and the
    // references it names, never the closure's decoded trees. (Conductor 1.4.0
    // peaked 31.8 MB above the control here, 9.7 times the largest artifact.)
    assert!(
        peak < control + 2 * largest,
        "accepting the cast candidates peaked {peak} bytes above the start, the control {control}; the closure is {closure} bytes, its largest artifact {largest}"
    );
}
