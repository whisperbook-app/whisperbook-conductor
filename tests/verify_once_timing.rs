//! Host timing of a passage's commands over a book-sized closure. Every
//! passage of a book names the same closure: the book's JSON and the speech
//! model's files. This measures, through the entry point a host calls
//! (`ffi::dispatch`, one database connection a call), what
//! `accept_artifacts` of a prepared render request, `adopt_take` and `head`
//! cost over about 50 MB of JSON and 50 MB of model files. Synthetic content;
//! a host number, not a device's.
//!
//! ```text
//! cargo test --release --test verify_once_timing -- --ignored --nocapture
//! ```
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, Store},
    authority::render_key,
    ffi::dispatch,
    planner::{self, PlanPayload},
    Conductor,
};

const PASSAGES: usize = 10;
const MIB: usize = 1024 * 1024;

/// About `bytes` of JSON as short strings, numbered so that no two differ
/// only by position.
fn padding(bytes: usize, tag: &str) -> Value {
    Value::Array(
        (0..bytes / 128)
            .map(|i| Value::String(format!("{tag} {i:012} {}", "synthetic filler ".repeat(6))))
            .collect(),
    )
}

#[test]
#[ignore = "Synthetic 100 MB closure timing; run explicitly in release mode"]
fn ten_passages_over_a_book_sized_closure() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("store");
    let db_path = dir.path().join("book.db");
    let store = Store::new(&store_path);
    let words = (0..PASSAGES)
        .map(|i| format!("Sentence {i}."))
        .collect::<Vec<_>>();
    let text = words.join(" ");
    let (mut spans, mut decisions, mut at) = (vec![], vec![], 0);
    for (i, word) in words.iter().enumerate() {
        spans.push(json!({"span_id":format!("s{i}"),"block_id":"b1","range":{"start":at,"end":at+word.len()},"kind":"narration"}));
        decisions.push(json!({"span_id":format!("s{i}"),"speaker_kind":"narrator","confidence":1.0,"alternatives":[]}));
        at += word.len() + 1;
    }
    let mut refs: Vec<ArtifactRef> = vec![];
    let mut sizes: Vec<(String, u64)> = vec![];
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
        sizes.push((schema.into(), r.byte_length));
        r
    };
    let source_text = bytes(text.as_bytes(), "whisperbook.source_bytes", "text/plain");
    // Seven model files of 7 MiB, each with its own bytes.
    let models = (0..7usize)
        .map(|i| {
            let data = (0..7 * MIB)
                .map(|n| (n.wrapping_mul(31).wrapping_add(i * 17) >> 3) as u8)
                .collect::<Vec<_>>();
            bytes(&data, "whisperbook.model_asset", "application/octet-stream")
        })
        .collect::<Vec<_>>();
    let mut put = |value: &Value| {
        let r = store.write_json(value).unwrap();
        refs.push(r.clone());
        sizes.push((r.schema_id.clone(), r.byte_length));
        r
    };
    let source = put(
        &json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"synthetic.txt","media_type":"text/plain","language":"en","content":source_text}),
    );
    let raw = put(
        &json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":[{"block_id":"b1","text":text,"source_range":{"start":0,"end":text.len()}}],"language":"en","padding":padding(15*MIB,"raw")}),
    );
    let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c1","title":"Chapter 1","block_ids":["b1"]}],"blocks":[{"block_id":"b1","text":text,"role":"narration","source_ranges":[{"start":0,"end":text.len()}]}],"source_map":[{"block_id":"b1","reading_range":{"start":0,"end":text.len()},"raw_block_id":"b1","raw_range":{"start":0,"end":text.len()}}],"padding":padding(13*MIB,"reading")});
    let reading = put(&reading_doc);
    let segmentation_doc = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c1","spans":spans});
    let segmentation = put(&segmentation_doc);
    let mentions = put(
        &json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":reading,"segmentation":segmentation,"mentions":[],"padding":padding(12*MIB,"mentions")}),
    );
    let cast = put(
        &json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[],"base_cast":null,"padding":padding(10*MIB,"cast")}),
    );
    let attribution_doc = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":decisions});
    let attribution = put(&attribution_doc);
    let library = put(
        &json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"fixture","preset_id":"one","language":"en","model_assets":models}]}),
    );
    let assignment_doc = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"assignments":[],"narrator_voice_id":"v1"});
    let assignment = put(&assignment_doc);
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":reading,"segmentation":segmentation,"attribution":attribution,"voice_assignment":assignment})).unwrap();
    let script = put(&planner::plan(
        &payload,
        &reading_doc,
        &segmentation_doc,
        &attribution_doc,
        &assignment_doc,
    )
    .unwrap());
    drop(reading_doc);
    let json_bytes: u64 = sizes
        .iter()
        .filter(|(schema, _)| schema != "whisperbook.model_asset")
        .map(|(_, size)| size)
        .sum();
    let model_bytes: u64 = sizes
        .iter()
        .filter(|(schema, _)| schema == "whisperbook.model_asset")
        .map(|(_, size)| size)
        .sum();

    let db = db_path.to_str().unwrap();
    let revision = std::cell::Cell::new(0u64);
    let mut serial = 0u64;
    // One command through the host's entry point; returns its duration.
    let mut command = |kind: &str, payload: Value| -> Duration {
        serial += 1;
        let request = json!({"schema_version":1,"action":"command_bounded","store_path":store_path,"max_bytes":131072,"command":{"command_id":format!("command-{serial}"),"book_id":"book","expected_revision":revision.get(),"type":kind,"payload":payload}});
        let started = Instant::now();
        let ack = dispatch(db, request).unwrap();
        let elapsed = started.elapsed();
        assert_eq!(ack["accepted"], true, "{kind}: {ack}");
        revision.set(ack["revision"].as_u64().unwrap());
        elapsed
    };
    let profile = json!({"profile_id":"fixture","adapter_id":"whisperbook-voice","adapter_version":"1.1.0","model_assets":models,"settings":{}});
    command(
        "open_book",
        json!({"source_snapshot":source,"profile":profile,"input_artifacts":refs}),
    );
    command(
        "accept_artifacts",
        json!({"artifacts":[reading,script,cast],"input_artifacts":refs}),
    );
    // What each passage is, from one full snapshot taken before the clock runs.
    let snapshot = Conductor::open_with_store(&db_path, store.clone())
        .unwrap()
        .observe("book", 0)
        .unwrap()
        .snapshot;
    let utterances = snapshot["utterances"].as_array().unwrap().clone();
    let effective: ArtifactRef =
        serde_json::from_value(snapshot["script_refs"]["c1"].clone()).unwrap();
    let effective_doc = store
        .json(&effective, std::slice::from_ref(&effective))
        .unwrap();
    drop(snapshot);
    refs.push(effective.clone());
    assert_eq!(utterances.len(), PASSAGES);
    // A process records a file as verified only once it has been left
    // unchanged for two seconds (src/process_verified.rs): the book's files
    // are that old when its passages are prepared. Each passage's own files
    // are written just before its commands, as a host writes them.
    std::thread::sleep(Duration::from_millis(2200));

    let (mut accepts, mut adopts, mut heads) = (vec![], vec![], vec![]);
    for u in &utterances {
        let text = u["text"].as_str().unwrap();
        let start = effective_doc["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["utterance_id"] == u["script_utterance_id"])
            .unwrap()["range"]["start"]
            .as_u64()
            .unwrap() as usize;
        let map = store.write_json(&json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":effective,"utterance_id":u["script_utterance_id"],"engine_text":text,"realization_version":"fixture","segments":[{"reading_range":{"start":start,"end":start+text.len()},"engine_range":{"start":0,"end":text.len()}}]})).unwrap();
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":effective,"realized_text_map":map,"utterance_id":u["script_utterance_id"],"engine_text":text,"voice_id":u["voice_id"],"engine_id":u["voice_binding"]["engine_id"],"preset_id":u["voice_binding"]["preset_id"],"language":u["voice_binding"]["language"],"model_assets":u["voice_binding"]["model_assets"],"settings":{"sample_rate":16000},"variant_id":u["variant_id"]});
        let key = render_key(&render, &profile).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let render = store.write_json(&render).unwrap();
        refs.extend([map, render.clone()]);
        accepts.push(command(
            "accept_artifacts",
            json!({"artifacts":[render],"input_artifacts":refs}),
        ));
        // Ten seconds of 16 kHz mono PCM.
        let audio = vec![0u8; 320_000];
        let audio_ref = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 1,
            sha256: digest(&audio),
            media_type: "audio/pcm".into(),
            byte_length: audio.len() as u64,
        };
        store.write(&audio_ref, &audio).unwrap();
        let take = store.write_json(&json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":audio_ref,"take_id":format!("take-{}",accepts.len()),"sample_rate":16000,"channels":1,"sample_frames":160_000,"encoding":"pcm_s16le","variant_id":u["variant_id"]})).unwrap();
        if !refs.contains(&audio_ref) {
            refs.push(audio_ref);
        }
        refs.push(take.clone());
        adopts.push(command("adopt_take",json!({"logical_utterance_id":u["logical_utterance_id"],"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Synthetic silence times the authority only"},"input_artifacts":refs})));
        for _ in 0..5 {
            let started = Instant::now();
            let head = dispatch(db, json!({"schema_version":1,"action":"head","store_path":store_path,"book_id":"book","snapshot_versions":[3],"max_bytes":131072})).unwrap();
            heads.push(started.elapsed());
            assert_eq!(head["revision"], revision.get());
        }
    }
    let ms = |times: &[Duration]| {
        times
            .iter()
            .map(|t| format!("{:.1}", t.as_secs_f64() * 1e3))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let total = |times: &[Duration]| times.iter().sum::<Duration>().as_secs_f64() * 1e3;
    println!(
        "VERIFY_ONCE_TIMING closure_json_bytes={json_bytes} model_bytes={model_bytes} passages={PASSAGES}"
    );
    println!("VERIFY_ONCE_TIMING accept_artifacts_ms: {}", ms(&accepts));
    println!("VERIFY_ONCE_TIMING adopt_take_ms: {}", ms(&adopts));
    println!(
        "VERIFY_ONCE_TIMING totals_ms accept_artifacts={:.1} adopt_take={:.1} head_x{}={:.1} commands={:.1}",
        total(&accepts),
        total(&adopts),
        heads.len(),
        total(&heads),
        total(&accepts) + total(&adopts)
    );
}
