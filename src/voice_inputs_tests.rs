use super::*;
use crate::artifact::{
    canonical, take_canonical_counts, take_decode_counts, take_read_counts, DecodeCacheScope,
};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    script: Value,
    assignment: ArtifactRef,
    library: ArtifactRef,
}
impl Fixture {
    fn new(unused: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let candidates = (0..unused)
            .map(|i| format!("unused-{i}-{}", "x".repeat(80)))
            .collect::<Vec<_>>();
        let cast=store.write_json(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"base_cast":null,"mention_sets":[],"candidates":candidates.iter().map(|id|json!({"candidate_id":id,"labels":["Unused"],"evidence":[]})).collect::<Vec<_>>()})).unwrap();
        let library=store.write_json(&json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"fixture","preset_id":"one","language":"fr","model_assets":[]},{"voice_id":"v2","engine_id":"fixture","preset_id":"two","language":"fr","model_assets":[]},{"voice_id":"bad","engine_id":"fixture","language":"fr","model_assets":[]}]})).unwrap();
        let assignment=store.write_json(&json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"narrator_voice_id":"v1","assignments":candidates.iter().map(|id|json!({"speaker_kind":"candidate","candidate_id":id,"voice_id":"v1"})).collect::<Vec<_>>()})).unwrap();
        Self {
            _dir: dir,
            store,
            script: json!({"voice_assignment":assignment}),
            assignment,
            library,
        }
    }
}
// Frozen 1.1.4 metadata binding path for result/error and benchmark comparison.
fn frozen_binding(script: &Value, voice_id: &str, store: &Store) -> Result<Value> {
    let reference: ArtifactRef = decode(&script["voice_assignment"])?;
    let assignment = crate::validation::json(
        store,
        &reference,
        "whisperbook.voice_assignment",
        std::slice::from_ref(&reference),
    )?;
    let reference: ArtifactRef = decode(&assignment["voice_library"])?;
    let library = crate::validation::json(
        store,
        &reference,
        "whisperbook.voice_library",
        std::slice::from_ref(&reference),
    )?;
    let matches = arr(&library, "voices")?
        .iter()
        .filter(|v| v["voice_id"] == voice_id)
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(Error::domain(
            "unknown_voice",
            "voice ID must select one immutable library entry",
        ));
    }
    let voice = matches[0];
    for field in ["engine_id", "preset_id", "language"] {
        field_str(voice, field)?;
    }
    arr(voice, "model_assets")?;
    Ok(
        json!({"engine_id":voice["engine_id"],"preset_id":voice["preset_id"],"language":voice["language"],"model_assets":voice["model_assets"]}),
    )
}
#[test]
fn command_voice_metadata_is_verified_once_and_preserves_binding_and_error_results() {
    let _scope = DecodeCacheScope::new(0);
    let f = Fixture::new(16);
    let mut voices = VoiceInputs::new();
    let expected = frozen_binding(&f.script, "v1", &f.store).unwrap();
    take_read_counts();
    take_decode_counts();
    for _ in 0..128 {
        assert_eq!(voices.binding(&f.script, "v1", &f.store).unwrap(), expected);
    }
    let reads = take_read_counts();
    assert_eq!(reads.get(&f.assignment), Some(&1));
    assert_eq!(reads.get(&f.library), Some(&1));
    assert_eq!(take_decode_counts().values().sum::<usize>(), 2);
    assert!(voices.document_bytes <= DOC_BYTES);
    assert!(voices.binding_bytes <= BINDING_BYTES);
    for id in ["bad", "missing"] {
        assert_eq!(
            voices.binding(&f.script, id, &f.store).unwrap_err().json(),
            frozen_binding(&f.script, id, &f.store).unwrap_err().json()
        );
    }
    let mut mutated = voices.binding(&f.script, "v1", &f.store).unwrap();
    mutated["engine_id"] = json!("caller change");
    assert_eq!(voices.binding(&f.script, "v1", &f.store).unwrap(), expected);
}
#[test]
fn command_voice_cache_budgets_bypass_and_evict_without_changing_values() {
    let _scope = DecodeCacheScope::new(0);
    let f = Fixture::new(0);
    let mut sizing = VoiceInputs::new();
    sizing.binding(&f.script, "v1", &f.store).unwrap();
    sizing.binding(&f.script, "v2", &f.store).unwrap();
    let doc_limit = sizing.documents.values().map(|d| d.bytes).max().unwrap();
    let binding_limit = sizing.bindings.values().map(|d| d.bytes).max().unwrap();
    let mut voices = VoiceInputs::new();
    voices.document_limit = doc_limit;
    voices.binding_limit = binding_limit;
    for id in ["v1", "v2", "v1"] {
        assert_eq!(
            voices.binding(&f.script, id, &f.store).unwrap(),
            frozen_binding(&f.script, id, &f.store).unwrap()
        );
        assert!(voices.document_bytes <= doc_limit);
        assert!(voices.binding_bytes <= binding_limit);
    }
    assert_eq!(voices.documents.len(), 1);
    assert_eq!(voices.bindings.len(), 1);
    let mut voices = VoiceInputs::new();
    voices.document_limit = 0;
    voices.binding_limit = 0;
    for _ in 0..2 {
        assert!(voices.binding(&f.script, "v1", &f.store).is_ok());
    }
    assert_eq!(voices.document_bytes, 0);
    assert_eq!(voices.binding_bytes, 0);
}
#[test]
fn a_new_command_rechecks_corrupt_metadata_even_with_warm_process_decode() {
    let _scope = DecodeCacheScope::new(128 * 1024 * 1024);
    let f = Fixture::new(0);
    VoiceInputs::new()
        .binding(&f.script, "v1", &f.store)
        .unwrap();
    std::fs::write(
        f.store.root().join("objects").join(&f.library.sha256),
        b"changed frozen library",
    )
    .unwrap();
    assert_eq!(
        VoiceInputs::new()
            .binding(&f.script, "v1", &f.store)
            .unwrap_err()
            .code(),
        "artifact_integrity"
    );
    let mut alias = f.assignment.clone();
    alias.schema_id = "whisperbook.raw_book".into();
    assert_eq!(
        VoiceInputs::new()
            .binding(&json!({"voice_assignment":alias}), "v1", &f.store)
            .unwrap_err()
            .code(),
        "invalid_artifact"
    );
}

#[test]
#[ignore = "Authored 64-utterance/25MB reading performance kernels; run explicitly in release mode"]
fn synthetic_binding_and_big_reading_benchmark() {
    let f = Fixture::new(8192);
    let uncached = DecodeCacheScope::new(0);
    take_read_counts();
    let began = std::time::Instant::now();
    let mut reference = None;
    for _ in 0..128 {
        reference = Some(frozen_binding(&f.script, "v1", &f.store).unwrap());
    }
    let old = began.elapsed();
    let old_reads = take_read_counts();
    drop(uncached);
    let scope = DecodeCacheScope::new(128 * 1024 * 1024);
    take_read_counts();
    let began = std::time::Instant::now();
    let mut voices = VoiceInputs::new();
    for _ in 0..128 {
        assert_eq!(
            voices.binding(&f.script, "v1", &f.store).unwrap(),
            reference.clone().unwrap()
        );
    }
    let new = began.elapsed();
    let new_reads = take_read_counts();
    println!("binding_kernel utterances=64 passes=2 assignment_bytes={} uncached_ms={} cached_ms={} assignment_reads={}->{} library_reads={}->{}",f.assignment.byte_length,old.as_millis(),new.as_millis(),old_reads[&f.assignment],new_reads[&f.assignment],old_reads[&f.library],new_reads[&f.library]);
    drop(scope);
    let text = "Authored Unicode é 😀 paragraph. ".repeat(14);
    let blocks=(0..39923).map(|i|json!({"block_id":format!("b{i}"),"text":text,"role":"narration","source_ranges":[{"start":i*text.len(),"end":(i+1)*text.len()}]})).collect::<Vec<_>>();
    let maps=(0..39923).map(|i|json!({"block_id":format!("b{i}"),"reading_range":{"start":0,"end":text.len()},"raw_block_id":format!("b{i}"),"raw_range":{"start":0,"end":text.len()}})).collect::<Vec<_>>();
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"language":"fr","blocks":blocks,"source_map":maps});
    let r = f.store.write_json(&reading).unwrap();
    let mut results = vec![];
    for limit in [0, 128 * 1024 * 1024] {
        let scope = DecodeCacheScope::new(limit);
        take_decode_counts();
        take_canonical_counts();
        let began = std::time::Instant::now();
        for _ in 0..3 {
            assert_eq!(f.store.json(&r, std::slice::from_ref(&r)).unwrap(), reading);
        }
        results.push((
            limit,
            began.elapsed().as_millis(),
            take_decode_counts().get(&r).copied().unwrap_or(0),
            take_canonical_counts().get(&r).copied().unwrap_or(0),
            scope.contains(&r),
            scope.has_value(&r),
        ));
    }
    println!("reading_kernel blocks=39923 canonical_bytes={} owned_bytes={} repeats=3 scenarios={results:?}",r.byte_length,crate::artifact::owned_value_bytes(&reading));
    let began = std::time::Instant::now();
    let clone = reading.clone();
    let cloned_ms = began.elapsed().as_millis();
    assert_eq!(canonical(&clone).unwrap(), canonical(&reading).unwrap());
    println!("reading_clone_ms={cloned_ms}");
}
