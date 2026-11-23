use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    io::Write,
    process::{Command, Stdio},
};
use whisperbook_conductor::{
    artifact::{digest, ArtifactRef, ReadLog, Store},
    authority::render_key,
    planner::{self, PlanPayload},
    BookCommand, CommandReceipt, Conductor,
};

struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    reads: ReadLog,
    authority: Conductor,
    refs: Vec<ArtifactRef>,
    source: ArtifactRef,
    reading: ArtifactRef,
    next: u64,
}
impl Fixture {
    fn new(binary: bool) -> Self {
        Self::sized(binary, 3)
    }
    /// One chapter of `sentences` one-sentence utterances; the first three are Alpha, Beta, Gamma.
    fn sized(binary: bool, sentences: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (store, reads) = Store::with_read_log(dir.path().join("store"));
        let words = (0..sentences)
            .map(|i| match i {
                0 => "Alpha.".to_string(),
                1 => "Beta.".to_string(),
                2 => "Gamma.".to_string(),
                _ => format!("Word{i}."),
            })
            .collect::<Vec<_>>();
        let text = words.join(" ");
        let text = text.as_str();
        let mut spans = vec![];
        let mut decisions = vec![];
        let mut at = 0;
        for (i, word) in words.iter().enumerate() {
            spans.push(json!({"span_id":format!("s{}",i+1),"block_id":"b1","range":{"start":at,"end":at+word.len()},"kind":"narration"}));
            decisions.push(json!({"span_id":format!("s{}",i+1),"speaker_kind":"narrator","confidence":1.0,"alternatives":[]}));
            at += word.len() + 1;
        }
        let mut refs = vec![];
        let mut bytes = |data: &[u8], media: &str| {
            let r = ArtifactRef {
                schema_id: "whisperbook.source_bytes".into(),
                schema_version: 1,
                sha256: digest(data),
                media_type: media.into(),
                byte_length: data.len() as u64,
            };
            store.write(&r, data).unwrap();
            refs.push(r.clone());
            r
        };
        let source_text = bytes(text.as_bytes(), "text/plain");
        let capture = if binary {
            bytes(b"PK\x03\x04\xffbinary EPUB fixture", "application/epub+zip")
        } else {
            source_text.clone()
        };
        let mut put = |v: Value| {
            let r = store.write_json(&v).unwrap();
            refs.push(r.clone());
            r
        };
        let source = put(
            json!({"schema_id":"whisperbook.source_snapshot","schema_version":1,"source_name":"authored-en.txt","media_type":if binary{"application/epub+zip"}else{"text/plain"},"language":"en","content":capture}),
        );
        let raw = put(
            json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":source,"source_text":source_text,"blocks":[{"block_id":"b1","text":text,"source_range":{"start":0,"end":text.len()}}],"language":"en","coverage":{"status":"complete"},"source_units":[{"source_id":"authored","range":{"start":0,"end":text.len()}}]}),
        );
        let reading_doc = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c1","title":"Chapter 1","block_ids":["b1"]}],"blocks":[{"block_id":"b1","text":text,"role":"narration","source_ranges":[{"start":0,"end":text.len()}]}],"coverage":{"status":"complete"},"source_map":[{"block_id":"b1","reading_range":{"start":0,"end":text.len()},"raw_block_id":"b1","raw_range":{"start":0,"end":text.len()}}]});
        let reading = put(reading_doc.clone());
        let segmentation_doc = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading,"chapter_id":"c1","spans":spans});
        let segmentation = put(segmentation_doc.clone());
        let cast = put(
            json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[],"base_cast":null}),
        );
        let attribution_doc = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading,"segmentation":segmentation,"cast_candidates":cast,"decisions":decisions});
        let attribution = put(attribution_doc.clone());
        let library = put(
            json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[{"voice_id":"v1","engine_id":"test-fixture","preset_id":"one","language":"en","license":"test-only","model_assets":[]},{"voice_id":"v2","engine_id":"test-fixture","preset_id":"two","language":"en","license":"test-only","model_assets":[]}]}),
        );
        let assignment_doc = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,"cast_candidates":cast,"voice_library":library,"assignments":[],"narrator_voice_id":"v1"});
        let assignment = put(assignment_doc.clone());
        let payload:PlanPayload=serde_json::from_value(json!({"reading_book":reading,"segmentation":segmentation,"attribution":attribution,"voice_assignment":assignment})).unwrap();
        let script = put(planner::plan(
            &payload,
            &reading_doc,
            &segmentation_doc,
            &attribution_doc,
            &assignment_doc,
        )
        .unwrap());
        let authority =
            Conductor::open_with_store(dir.path().join("book.db"), store.clone()).unwrap();
        let mut f = Self {
            dir,
            store,
            reads,
            authority,
            refs,
            source: source.clone(),
            reading: reading.clone(),
            next: 0,
        };
        f.ok(
            "open_book",
            json!({"source_snapshot":source,"profile":profile(),"input_artifacts":f.refs}),
        );
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[reading,script,cast],"input_artifacts":f.refs}),
        );
        f
    }
    fn snap(&self) -> Value {
        self.authority.observe("book", 0).unwrap().snapshot
    }
    fn progressive(skipped_middle: bool) -> (Self, Vec<ArtifactRef>) {
        let mut f = Self::new(false);
        let base = f.snap()["script"].clone();
        let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
        reading["chapters"] = json!([
            {"chapter_id":"c1","title":"One","block_ids":["b1"]},
            {"chapter_id":"c2","title":"Two","block_ids":["b2"]},
            {"chapter_id":"c3","title":"Three","block_ids":["b3"]}
        ]);
        reading["blocks"] = json!([
            {"block_id":"b1","text":"Alpha.","role":"narration","source_ranges":[{"start":0,"end":6}]},
            {"block_id":"b2","text":"Beta.","role":if skipped_middle {"furniture"} else {"narration"},"source_ranges":[{"start":7,"end":12}]},
            {"block_id":"b3","text":"Gamma.","role":"narration","source_ranges":[{"start":13,"end":19}]}
        ]);
        reading["source_map"] = json!([
            {"block_id":"b1","reading_range":{"start":0,"end":6},"raw_block_id":"b1","raw_range":{"start":0,"end":6}},
            {"block_id":"b2","reading_range":{"start":0,"end":5},"raw_block_id":"b1","raw_range":{"start":7,"end":12}},
            {"block_id":"b3","reading_range":{"start":0,"end":6},"raw_block_id":"b1","raw_range":{"start":13,"end":19}}
        ]);
        let reading_ref = f.put(reading.clone());
        let assignment_ref: ArtifactRef =
            serde_json::from_value(base["voice_assignment"].clone()).unwrap();
        let assignment = f.store.json(&assignment_ref, &f.grants()).unwrap();
        let mut scripts = vec![];
        for index in 0..3 {
            let chapter = format!("c{}", index + 1);
            let block = format!("b{}", index + 1);
            let span = format!("s{}", index + 1);
            let text = reading["blocks"][index]["text"].as_str().unwrap();
            let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading_ref,"chapter_id":chapter,"spans":[{"span_id":span,"block_id":block,"range":{"start":0,"end":text.len()},"kind":"narration"}]});
            let segmentation_ref = f.put(segmentation.clone());
            let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading_ref,"segmentation":segmentation_ref,"cast_candidates":assignment["cast_candidates"],"decisions":[{"span_id":span,"speaker_kind":"narrator","confidence":1,"alternatives":[]}]});
            let attribution_ref = f.put(attribution.clone());
            let payload: PlanPayload = serde_json::from_value(json!({"reading_book":reading_ref,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
            scripts.push(
                f.put(
                    planner::plan(&payload, &reading, &segmentation, &attribution, &assignment)
                        .unwrap(),
                ),
            );
        }
        f.authority =
            Conductor::open_with_store(f.dir.path().join("progressive.db"), f.store.clone())
                .unwrap();
        f.reading = reading_ref;
        f.ok(
            "open_book",
            json!({"source_snapshot":f.source,"profile":profile(),"input_artifacts":f.grants()}),
        );
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[f.reading],"input_artifacts":f.grants()}),
        );
        (f, scripts)
    }
    fn id(&self, index: usize) -> String {
        self.snap()["utterances"][index]["logical_utterance_id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn send(&mut self, t: &str, payload: Value) -> CommandReceipt {
        self.next += 1;
        self.authority
            .command(BookCommand {
                command_id: format!("cmd-{}", self.next),
                book_id: "book".into(),
                expected_revision: self.snap()["revision"].as_u64().unwrap_or(0),
                command_type: t.into(),
                payload,
            })
            .unwrap()
    }
    fn ok(&mut self, t: &str, payload: Value) -> CommandReceipt {
        let receipt = if t == "open_book" {
            self.next += 1;
            self.authority
                .command(BookCommand {
                    command_id: format!("cmd-{}", self.next),
                    book_id: "book".into(),
                    expected_revision: 0,
                    command_type: t.into(),
                    payload,
                })
                .unwrap()
        } else {
            self.send(t, payload)
        };
        assert!(receipt.accepted, "{}: {:?}", t, receipt.error);
        receipt
    }
    fn put(&mut self, value: Value) -> ArtifactRef {
        let r = self.store.write_json(&value).unwrap();
        self.refs.push(r.clone());
        r
    }
    fn grants(&self) -> Vec<ArtifactRef> {
        // Host inventory of its own known fixture objects, including projections.
        let mut refs = self.refs.clone();
        for entry in std::fs::read_dir(self.store.root().join("objects")).unwrap() {
            let entry = entry.unwrap();
            let bytes = std::fs::read(entry.path()).unwrap();
            if let Ok(doc) = serde_json::from_slice::<Value>(&bytes) {
                if let Ok(r) = whisperbook_conductor::artifact::reference(&doc) {
                    if !refs.contains(&r) {
                        refs.push(r);
                    }
                }
            }
        }
        refs
    }
    fn correction(&mut self, index: usize, kind: &str, value: &str) -> CommandReceipt {
        let starts = [0, 7, 13];
        let quotes = ["Alpha.", "Beta.", "Gamma."];
        self.ok("correct",json!({"correction":{"correction_id":format!("correction-{}",self.next),"logical_target_id":self.id(index),"kind":kind,"value":value,"anchor":{"source_snapshot":self.source,"range":{"start":starts[index],"end":starts[index]+quotes[index].len()},"quote":quotes[index],"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}))
    }
    fn accept_candidate_voice(&mut self) {
        let base = self.snap()["script"].clone();
        let proposal = self.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":"candidate-alice","labels":["Alice"],"evidence":[]}],"base_cast":null}));
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[proposal],"input_artifacts":self.grants()}),
        );
        self.ok("accept_cast",json!({"proposal":proposal,"base_revision":self.snap()["revision"],"characters":[{"candidate_id":"candidate-alice","logical_character_id":"alice","aliases":["Alice"]}]}));
        let assignment_ref: ArtifactRef =
            serde_json::from_value(base["voice_assignment"].clone()).unwrap();
        let mut assignment = self.store.json(&assignment_ref, &self.grants()).unwrap();
        assignment["cast_candidates"] = json!(proposal);
        assignment["assignments"] =
            json!([{"speaker_kind":"candidate","candidate_id":"candidate-alice","voice_id":"v2"}]);
        let assignment_ref = self.put(assignment.clone());
        let attribution_ref: ArtifactRef =
            serde_json::from_value(base["attribution"].clone()).unwrap();
        let mut attribution = self.store.json(&attribution_ref, &self.grants()).unwrap();
        attribution["cast_candidates"] = json!(proposal);
        attribution["decisions"][0]["speaker_kind"] = json!("unknown");
        attribution["decisions"][1]["speaker_kind"] = json!("candidate");
        attribution["decisions"][1]["candidate_id"] = json!("candidate-alice");
        let attribution_ref = self.put(attribution.clone());
        let segmentation_ref: ArtifactRef =
            serde_json::from_value(base["segmentation"].clone()).unwrap();
        let segmentation = self.store.json(&segmentation_ref, &self.grants()).unwrap();
        let reading = self.store.json(&self.reading, &self.grants()).unwrap();
        let payload: PlanPayload = serde_json::from_value(json!({"reading_book":self.reading,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
        let script = self.put(
            planner::plan(&payload, &reading, &segmentation, &attribution, &assignment).unwrap(),
        );
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[script],"input_artifacts":self.grants()}),
        );
    }
    fn prepare(&mut self, index: usize) -> (ArtifactRef, String) {
        self.prepare_settings(index, json!({}))
    }
    fn prepare_settings(&mut self, index: usize, settings: Value) -> (ArtifactRef, String) {
        let snap = self.snap();
        let u = &snap["utterances"][index];
        let chapter = u["chapter_id"].as_str().unwrap();
        let script_ref: ArtifactRef =
            serde_json::from_value(snap["script_refs"][chapter].clone()).unwrap();
        let script = self
            .store
            .json(&script_ref, std::slice::from_ref(&script_ref))
            .unwrap();
        let original = script["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["utterance_id"] == u["script_utterance_id"])
            .unwrap();
        let text = u["text"].as_str().unwrap();
        let base = original["range"]["start"].as_u64().unwrap() as usize;
        let segments=text.char_indices().map(|(i,c)|json!({"reading_range":{"start":base+i,"end":base+i+c.len_utf8()},"engine_range":{"start":i,"end":i+c.len_utf8()}})).collect::<Vec<_>>();
        let map=self.put(json!({"schema_id":"whisperbook.realized_text_map","schema_version":1,"script":script_ref,"utterance_id":u["script_utterance_id"],"engine_text":text,"segments":segments,"realization_version":"test-v1"}));
        let is_piper = u["voice_binding"]["engine_id"] == "piper-vits";
        let mut resolved = json!({"sample_rate":if is_piper {44100} else {16000},"voice_binding_version":"1","engine_state_sha256":"test-fixture-only","profile_hash":"test-fixture-only"});
        if !is_piper {
            resolved["rate_wpm"] = json!(175);
        }
        let mut render = json!({"schema_id":"whisperbook.render_request","schema_version":1,"script":script_ref,"realized_text_map":map,"utterance_id":u["script_utterance_id"],"engine_text":text,"voice_id":u["voice_id"],"engine_id":u["voice_binding"]["engine_id"],"preset_id":u["voice_binding"]["preset_id"],"language":u["voice_binding"]["language"],"model_assets":u["voice_binding"]["model_assets"],"settings":resolved,"variant_id":u["variant_id"]});
        render["settings"]
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        let work = self.authority.work("book").unwrap();
        let profile = work["work"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["logical_utterance_id"] == u["logical_utterance_id"])
            .map(|w| w["execution_profile"].clone())
            .unwrap_or(snap["profile"].clone());
        let key = render_key(&render, &profile).unwrap();
        render["settings"]["effective_key"] = json!(key);
        let r = self.put(render);
        let grants = self.grants();
        self.reads.clear();
        self.ok(
            "accept_artifacts",
            json!({"artifacts":[r],"input_artifacts":grants}),
        );
        (r, key)
    }
    fn take(&mut self, render: &ArtifactRef, take_id: &str) -> ArtifactRef {
        self.take_frames(render, take_id, 100)
    }
    fn take_frames(&mut self, render: &ArtifactRef, take_id: &str, frames: u64) -> ArtifactRef {
        let audio = vec![0u8; (frames * 2) as usize];
        let audio_ref = ArtifactRef {
            schema_id: "whisperbook.audio_bytes".into(),
            schema_version: 1,
            sha256: digest(&audio),
            media_type: "audio/pcm".into(),
            byte_length: frames * 2,
        };
        self.store.write(&audio_ref, &audio).unwrap();
        self.refs.push(audio_ref.clone());
        let render_doc = self
            .store
            .json(render, std::slice::from_ref(render))
            .unwrap();
        self.put(json!({"schema_id":"whisperbook.take","schema_version":1,"render_request":render,"audio":audio_ref,"take_id":take_id,"sample_rate":render_doc["settings"]["sample_rate"],"channels":1,"sample_frames":frames,"encoding":"pcm_s16le","variant_id":render_doc["variant_id"]}))
    }
    fn adopt(&mut self, index: usize, take: ArtifactRef, key: &str) -> CommandReceipt {
        self.send("adopt_take",json!({"logical_utterance_id":self.id(index),"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"Synthetic fixture tests host policy only; no speech-quality claim"},"input_artifacts":self.grants()}))
    }
}
fn profile() -> Value {
    json!({"profile_id":"external-native-v1","adapter_id":"whisperbook-voice","adapter_version":"0.1.0","model_assets":[],"settings":{}})
}

#[test]
fn explicit_neural_settings_guard_binding_and_adoption_independently_of_render_hash() {
    let mut f = Fixture::new(false);
    let mut pinned = profile();
    pinned["profile_id"] = json!("synthetic-neural-policy-fixture");
    pinned["settings"] = json!({"steps":8,"speed":1.0});
    f.ok("set_profile", json!({"profile":pinned}));
    // Fixture audio tests authority policy only, with extra adapter defaults permitted.
    let (good, good_key) = f.prepare_settings(0, json!({"steps":8,"speed":1.0,"seed":42}));
    let original = f.store.json(&good, &f.grants()).unwrap();
    for (setting, value) in [
        ("steps", Some(json!(4))),
        ("speed", Some(json!(1.25))),
        ("steps", None),
    ] {
        let mut forged = original.clone();
        if let Some(value) = value {
            forged["settings"][setting] = value;
        } else {
            forged["settings"].as_object_mut().unwrap().remove(setting);
        }
        let forged_key = render_key(&forged, &pinned).unwrap();
        forged["settings"]["effective_key"] = json!(forged_key);
        assert_eq!(render_key(&forged, &pinned).unwrap(), forged_key);
        let forged_ref = f.put(forged);
        let rejected = f.send(
            "accept_artifacts",
            json!({"artifacts":[forged_ref],"input_artifacts":f.grants()}),
        );
        assert!(!rejected.accepted);
        let error = rejected.error.unwrap();
        assert_eq!(error["code"], "invalid_input");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .starts_with("profile_mismatch:"));
        assert_eq!(f.snap()["utterances"][0]["wanted_key"], good_key);
        let take = f.take(&forged_ref, "forged-settings");
        let rejected = f.adopt(0, take, &forged_key);
        assert!(!rejected.accepted);
        let error = rejected.error.unwrap();
        assert_eq!(error["code"], "invalid_input");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .starts_with("profile_mismatch:"));
    }
    let take = f.take(&good, "matching-explicit-settings-and-defaults");
    assert!(f.adopt(0, take, &good_key).accepted);
}

#[test]
fn piper_profile_matches_frozen_neural_settings_and_adopts_the_exact_output_timeline() {
    let mut f = Fixture::new(false);
    let mut assets = vec![];
    for bytes in [
        b"authored Siwis model placeholder".as_slice(),
        b"authored Tom model placeholder".as_slice(),
    ] {
        let asset = ArtifactRef {
            schema_id: "whisperbook.model_asset".into(),
            schema_version: 1,
            sha256: digest(bytes),
            media_type: "application/octet-stream".into(),
            byte_length: bytes.len() as u64,
        };
        f.store.write(&asset, bytes).unwrap();
        f.refs.push(asset.clone());
        assets.push(asset);
    }
    let library = f.put(json!({"schema_id":"whisperbook.voice_library","schema_version":1,"voices":[
        {"voice_id":"v1","engine_id":"piper-vits","preset_id":"siwis","language":"fr","license":"synthetic authority fixture only","model_assets":assets},
        {"voice_id":"v2","engine_id":"piper-vits","preset_id":"tom","language":"fr","license":"synthetic authority fixture only","model_assets":assets}
    ]}));
    let mut script = f.snap()["script"].clone();
    let previous_assignment: ArtifactRef =
        serde_json::from_value(script["voice_assignment"].clone()).unwrap();
    let mut assignment = f.store.json(&previous_assignment, &f.grants()).unwrap();
    assignment["voice_library"] = json!(library);
    let assignment = f.put(assignment);
    script["voice_assignment"] = json!(assignment);
    let script = f.put(script);
    let pinned = json!({"profile_id":"piper-fr-v1","adapter_id":"whisperbook-voice","adapter_version":"1.1.0","model_assets":assets,"settings":{"sample_rate":44100,"num_threads":2,"speed":1.0,"output_resampler":"linear-2x-v1","text_normalization":"enfr-reading-v1"}});
    f.ok("set_profile", json!({"profile":pinned}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[script],"input_artifacts":f.grants()}),
    );
    let captured = f.authority.work("book").unwrap()["work"][0]["execution_profile"].clone();
    assert_eq!(captured, pinned);
    let (prepared, key) = f.prepare_settings(0, pinned["settings"].clone());
    let render = f.store.json(&prepared, &f.grants()).unwrap();
    assert_eq!(render["engine_id"], "piper-vits");
    assert_eq!(render["preset_id"], "siwis");
    assert_eq!(render["language"], "fr");
    assert_eq!(render_key(&render, &captured).unwrap(), key);
    assert_eq!(render["settings"]["speed"], json!(1));
    for unsupported in ["seed", "rate_wpm", "num_steps"] {
        assert!(render["settings"].get(unsupported).is_none());
    }
    for (setting, value) in [
        ("speed", json!(1.25)),
        ("num_threads", json!(3)),
        ("sample_rate", json!(22050)),
        ("output_resampler", json!("linear-2x-v2")),
        ("text_normalization", json!("unrequested-normalizer")),
    ] {
        let mut forged = render.clone();
        forged["settings"][setting] = value;
        let forged_key = render_key(&forged, &captured).unwrap();
        forged["settings"]["effective_key"] = json!(forged_key);
        let reference = f.put(forged);
        let receipt = f.send(
            "accept_artifacts",
            json!({"artifacts":[reference],"input_artifacts":f.grants()}),
        );
        assert!(!receipt.accepted);
        assert!(receipt.error.unwrap()["message"]
            .as_str()
            .unwrap()
            .starts_with("profile_mismatch:"));
        let take = f.take(&reference, "forged-piper-settings");
        assert!(!f.adopt(0, take, &forged_key).accepted);
        assert_eq!(f.snap()["utterances"][0]["wanted_key"], key);
    }
    let take = f.take(&prepared, "matching-piper-output");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["sample_rate"],
        44100
    );
    let mut wrong_rate = f.store.json(&take, &f.grants()).unwrap();
    wrong_rate["sample_rate"] = json!(16000);
    let wrong_rate = f.put(wrong_rate);
    let rejected = f.adopt(0, wrong_rate, &key);
    assert!(!rejected.accepted);
    assert!(rejected.error.unwrap()["message"]
        .as_str()
        .unwrap()
        .starts_with("invalid_audio:"));
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["take"],
        json!(take)
    );
    f.correction(0, "regenerate", "piper-retry-one");
    let work = f.authority.work("book").unwrap();
    let retry_profile = &work["work"][0]["execution_profile"];
    let mut expected = captured;
    expected["settings"]["variant_id"] = json!("piper-retry-one");
    assert_eq!(*retry_profile, expected);
    for unsupported in ["seed", "rate_wpm", "num_steps"] {
        assert!(retry_profile["settings"].get(unsupported).is_none());
    }
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    let (tom, key) = f.prepare_settings(0, pinned["settings"].clone());
    assert_eq!(f.store.json(&tom, &f.grants()).unwrap()["preset_id"], "tom");
    let take = f.take(&tom, "matching-piper-tom-output");
    assert!(f.adopt(0, take, &key).accepted);
    assert_eq!(f.snap()["profile"], pinned);
}

#[test]
fn execution_profile_rejects_render_helper_settings() {
    let mut f = Fixture::new(false);
    let original = f.snap()["profile"].clone();
    for reserved in ["profile_hash", "effective_key"] {
        let mut pinned = profile();
        pinned["settings"][reserved] = json!("forged-helper");
        let rejected = f.send("set_profile", json!({"profile":pinned}));
        assert!(!rejected.accepted);
        let error = rejected.error.unwrap();
        assert_eq!(error["code"], "invalid_input");
        assert!(error["message"]
            .as_str()
            .unwrap()
            .starts_with("invalid_profile:"));
        assert_eq!(f.snap()["profile"], original);
    }
}

#[test]
fn effective_variant_uses_top_level_render_and_preserves_take_reuse_after_corrections() {
    let mut f = Fixture::new(false);
    let mut pinned = profile();
    pinned["settings"] = json!({"variant_id":"initial"});
    f.ok("set_profile", json!({"profile":pinned}));
    let (initial, initial_key) = f.prepare(0);
    let take = f.take(&initial, "original-variant");
    assert!(f.adopt(0, take.clone(), &initial_key).accepted);
    f.correction(0, "regenerate", "reroll-1");
    let work = f.authority.work("book").unwrap();
    assert_eq!(
        work["work"][0]["execution_profile"]["settings"]["variant_id"],
        "reroll-1"
    );
    let (rerolled, rerolled_key) = f.prepare(0);
    assert_ne!(rerolled_key, initial_key);
    let rerolled_take = f.take(&rerolled, "rerolled-variant");
    assert!(f.adopt(0, rerolled_take, &rerolled_key).accepted);
    f.correction(1, "text", "Corrected Beta.");
    assert_eq!(f.snap()["utterances"][0]["wanted_key"], rerolled_key);
    f.correction(0, "regenerate", "initial");
    let (_, restored_key) = f.prepare(0);
    assert_eq!(restored_key, initial_key);
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["take"],
        json!(take)
    );
}

#[test]
fn durable_receipts_restart_conflict_and_cursor_compaction() {
    let mut f = Fixture::new(false);
    let cmd = BookCommand {
        command_id: "fixed-id".into(),
        book_id: "book".into(),
        expected_revision: 2,
        command_type: "set_playback".into(),
        payload: json!({"intent":"paused"}),
    };
    let first = f.authority.command(cmd.clone()).unwrap();
    assert!(first.accepted);
    let mut reopened =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(first).unwrap(),
        serde_json::to_value(reopened.command(cmd.clone()).unwrap()).unwrap()
    );
    let mut changed = cmd;
    changed.payload = json!({"intent":"playing"});
    assert_eq!(
        reopened.command(changed).unwrap_err().code(),
        "command_id_conflict"
    );
    let cursor = f.snap()["event_cursor"].as_u64().unwrap();
    f.ok("compact_events", json!({"through_cursor":cursor}));
    let obs = reopened.observe("book", 0).unwrap();
    assert!(obs.reset_required);
    assert!(obs.events.is_empty());
    assert_eq!(obs.snapshot["playback"]["intent"], "paused");
}

#[test]
fn unrelated_correction_preserves_realized_key_and_old_script_take() {
    let mut f = Fixture::new(false);
    let first = f.id(0);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "first");
    let old_revision = f.snap()["revision"].as_u64().unwrap();
    let receipt = f.correction(1, "text", "Bêta corrected.");
    assert!(receipt.result["regeneration_pending"].as_bool().unwrap());
    assert_eq!(f.id(0), first);
    assert_eq!(f.snap()["utterances"][0]["wanted_key"], key);
    let mut cmd = BookCommand {
        command_id: "old-revision-result".into(),
        book_id: "book".into(),
        expected_revision: old_revision,
        command_type: "adopt_take".into(),
        payload: json!({"logical_utterance_id":first,"take":take,"derivation_key":key,"quality":{"accepted":true,"diagnostic":false,"reason":"test policy fixture"},"input_artifacts":f.grants()}),
    };
    let accepted = f.authority.command(cmd.clone()).unwrap();
    assert!(accepted.accepted, "{:?}", accepted.error);
    assert_eq!(f.snap()["readiness"][0]["status"], "ready");
    let wanted = f.snap()["utterances"][0]["wanted_key"].clone();
    f.ok("set_alternatives",json!({"logical_utterance_id":f.id(0),"alternatives":[{"take":take,"derivation_key":key,"quality":{"accepted":false,"diagnostic":false,"reason":"alternate metadata"}}]}));
    assert_eq!(wanted, f.snap()["utterances"][0]["wanted_key"]);
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    cmd.command_id = "old-after-voice-edit".into();
    cmd.payload["input_artifacts"] = json!(f.grants());
    let rejected = f.authority.command(cmd).unwrap();
    assert!(!rejected.accepted);
    assert_eq!(rejected.error.unwrap()["code"], "conflict");
}

#[test]
fn binary_source_text_anchor_and_projected_ranges_are_exact() {
    let mut f = Fixture::new(true);
    let original = f.source.clone();
    f.correction(0, "text", "Élodie speaks.");
    let snap = f.snap();
    assert_eq!(
        snap["corrections"][0]["correction"]["anchor"]["source_snapshot"],
        json!(original)
    );
    let script_ref: ArtifactRef = serde_json::from_value(snap["script_ref"].clone()).unwrap();
    let script = f.store.json(&script_ref, &f.grants()).unwrap();
    let reading_ref: ArtifactRef = serde_json::from_value(script["reading_book"].clone()).unwrap();
    let reading = f.store.json(&reading_ref, &f.grants()).unwrap();
    let text = reading["blocks"][0]["text"].as_str().unwrap();
    assert_eq!(text, "Élodie speaks. Beta. Gamma.");
    assert_eq!(reading["projection_of"], json!(f.reading));
    let raw: ArtifactRef = serde_json::from_value(reading["raw_book"].clone()).unwrap();
    let raw = f.store.json(&raw, &f.grants()).unwrap();
    let raw_text = raw["blocks"][0]["text"].as_str().unwrap();
    for map in reading["source_map"].as_array().unwrap() {
        let reading_range: whisperbook_conductor::planner::TextRange =
            serde_json::from_value(map["reading_range"].clone()).unwrap();
        let raw_range: whisperbook_conductor::planner::TextRange =
            serde_json::from_value(map["raw_range"].clone()).unwrap();
        assert_eq!(
            reading_range.slice(text).unwrap(),
            raw_range.slice(raw_text).unwrap()
        );
    }
    assert_eq!(
        reading["correction_map"][0]["anchor"]["source_snapshot"],
        json!(original)
    );
    for utterance in script["utterances"].as_array().unwrap() {
        let range: whisperbook_conductor::planner::TextRange =
            serde_json::from_value(utterance["range"].clone()).unwrap();
        assert_eq!(
            range.slice(text).unwrap(),
            utterance["text"].as_str().unwrap()
        );
    }
    let (render, key) = f.prepare(1);
    let take = f.take(&render, "nonzero-offset");
    let receipt = f.adopt(1, take, &key);
    assert!(receipt.accepted, "{:?}", receipt.error);
}

#[test]
fn shortening_text_edit_splits_maps_and_keeps_original_provenance() {
    let mut f = Fixture::new(false);
    f.correction(1, "text", "B.");
    let snap = f.snap();
    let script_ref: ArtifactRef = serde_json::from_value(snap["script_ref"].clone()).unwrap();
    let script = f.store.json(&script_ref, &f.grants()).unwrap();
    let reading_ref: ArtifactRef = serde_json::from_value(script["reading_book"].clone()).unwrap();
    let reading = f.store.json(&reading_ref, &f.grants()).unwrap();
    let text = reading["blocks"][0]["text"].as_str().unwrap();
    assert_eq!(text, "Alpha. B. Gamma.");
    assert_eq!(
        reading["blocks"][0]["source_ranges"][0],
        json!({"start":0,"end":19})
    );
    for map in reading["source_map"].as_array().unwrap() {
        let rr: whisperbook_conductor::planner::TextRange =
            serde_json::from_value(map["reading_range"].clone()).unwrap();
        let raw: whisperbook_conductor::planner::TextRange =
            serde_json::from_value(map["raw_range"].clone()).unwrap();
        assert_eq!(
            rr.slice(text).unwrap(),
            raw.slice("Alpha. Beta. Gamma.").unwrap()
        );
    }
    assert_eq!(
        script["utterances"][2]["range"],
        json!({"start":10,"end":16})
    );
}

#[test]
fn reaccepting_base_script_preserves_final_corrected_wanted_identity() {
    let mut f = Fixture::new(false);
    f.correction(1, "text", "Corrected Beta.");
    f.correction(1, "voice", "v2");
    let (render, key) = f.prepare(1);
    let take = f.take(&render, "corrected");
    assert!(f.adopt(1, take.clone(), &key).accepted);
    let base = whisperbook_conductor::artifact::reference(&f.snap()["script"]).unwrap();
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[base],"input_artifacts":f.grants()}),
    );
    assert_eq!(f.snap()["utterances"][1]["wanted_key"], key);
    assert_eq!(
        f.snap()["utterances"][1]["adopted_take"]["take"],
        json!(take)
    );
}

#[test]
fn versioned_public_api_samples_are_representative() {
    let mut f = Fixture::new(false);
    let accepted = f.ok("set_playback", json!({"intent":"paused"}));
    let rejected = f
        .authority
        .command(BookCommand {
            command_id: "stale-public-sample".into(),
            book_id: "book".into(),
            expected_revision: 0,
            command_type: "set_playback".into(),
            payload: json!({"intent":"playing"}),
        })
        .unwrap();
    assert!(!rejected.accepted);
    assert_eq!(rejected.error.as_ref().unwrap()["code"], "conflict");
    let observed = f.authority.observe("book", 0).unwrap();
    let work = f.authority.work("book").unwrap();
    assert_eq!(work["schema_version"], 1);
    let response = whisperbook_conductor::ffi::dispatch(
        f.dir.path().join("book.db").to_str().unwrap(),
        json!({"schema_version":1,"action":"observe","book_id":"book","cursor":0}),
    )
    .unwrap();
    assert_eq!(response["schema_version"], 1);
    if let Ok(directory) = std::env::var("WB_CONDUCTOR_API_SAMPLE_DIR") {
        std::fs::create_dir_all(&directory).unwrap();
        for (name, value) in [
            ("accepted-receipt", serde_json::to_value(accepted).unwrap()),
            ("rejected-receipt", serde_json::to_value(rejected).unwrap()),
            ("observation", serde_json::to_value(&observed).unwrap()),
            ("snapshot", observed.snapshot),
            ("work", work),
            ("local-response", json!({"ok":true,"result":response})),
        ] {
            std::fs::write(
                std::path::Path::new(&directory).join(format!("{name}.json")),
                serde_json::to_vec_pretty(&value).unwrap(),
            )
            .unwrap();
        }
    }
}

#[test]
fn playback_pins_current_audio_and_prioritizes_next_unheard() {
    let mut f = Fixture::new(false);
    let (r, k) = f.prepare(0);
    let take = f.take(&r, "playing");
    assert!(f.adopt(0, take.clone(), &k).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    assert_eq!(f.snap()["playback"]["finish_current_utterance"], true);
    let work = f.authority.work("book").unwrap();
    assert_eq!(work["work"][0]["logical_utterance_id"], f.id(1));
    let wrong = f.send(
        "record_playback",
        json!({"logical_utterance_id":f.id(1),"take":take,"start_frame":0,"end_frame":100}),
    );
    assert!(!wrong.accepted);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":take,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], true);
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(1));
}

#[test]
fn voice_change_queues_heard_stale_material_after_every_unheard_item() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "heard-before-voice-change");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":take,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], true);
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    let work = f.authority.work("book").unwrap();
    let items = work["work"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["logical_utterance_id"], f.id(1));
    assert_eq!(items[1]["logical_utterance_id"], f.id(2));
    assert_eq!(items[2]["logical_utterance_id"], f.id(0));
    assert!(items[2]["priority"].as_u64().unwrap() > items[1]["priority"].as_u64().unwrap());
    assert_eq!(items[2]["operation_id"], "voice.prepare");
}

#[test]
fn same_utterance_seek_retains_sounding_take_and_refuses_replacement_timeline() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take_a = f.take_frames(&render, "sounding-A", 100);
    assert!(f.adopt(0, take_a.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    let take_b = f.take_frames(&render, "replacement-B", 200);
    assert!(f.adopt(0, take_b.clone(), &key).accepted);
    assert_eq!(f.snap()["playback"]["active_take"]["take"], json!(take_a));
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["take"],
        json!(take_b)
    );
    let wrong_seek = f.send(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(0),"sample_frame":150}),
    );
    assert!(!wrong_seek.accepted);
    assert_eq!(wrong_seek.error.unwrap()["code"], "invalid_input");
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(0),"sample_frame":50}),
    );
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(f.snap()["playback"]["active_take"]["take"], json!(take_a));
    let wrong_evidence = f.send(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":take_b,"start_frame":50,"end_frame":150}),
    );
    assert!(!wrong_evidence.accepted);
    assert_eq!(wrong_evidence.error.unwrap()["code"], "conflict");
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":take_a,"start_frame":50,"end_frame":100}),
    );
    assert_eq!(
        f.snap()["utterances"][0]["heard_ranges"][&take_a.sha256],
        json!([[50, 100]])
    );
    assert_eq!(
        f.snap()["utterances"][0]["heard_ranges"][&take_b.sha256],
        Value::Null
    );
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], false);
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(1));
    assert_eq!(f.snap()["playback"]["active_take"], Value::Null);
}

#[test]
fn seek_does_not_invent_heard_ranges_or_cross_readiness_gaps() {
    let mut f = Fixture::new(false);
    let (r, k) = f.prepare(2);
    let take = f.take(&r, "future");
    assert!(f.adopt(2, take.clone(), &k).accepted);
    assert_eq!(f.snap()["contiguous_ready_utterances"], 0);
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(2),"sample_frame":50}),
    );
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], false);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(2),"take":take,"start_frame":50,"end_frame":100}),
    );
    assert_eq!(f.snap()["utterances"][2]["heard_complete"], false);
    f.ok("set_playback", json!({"intent":"paused"}));
    let (r, k) = f.prepare(1);
    let take = f.take(&r, "late");
    assert!(f.adopt(1, take, &k).accepted);
    assert_eq!(f.snap()["playback"]["intent"], "paused");
    assert_eq!(f.snap()["playback"]["can_play"], false);
}

#[test]
fn reject_quality_and_exact_timing_mismatches_atomically() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "good");
    let mut payload = json!({"logical_utterance_id":f.id(0),"take":take,"derivation_key":key,"quality":{"accepted":false,"diagnostic":false,"reason":"bad audio"},"input_artifacts":f.grants()});
    assert!(!f.send("adopt_take", payload.clone()).accepted);
    payload["quality"] = json!({"accepted":true,"diagnostic":true,"reason":"diagnostic tone"});
    assert!(!f.send("adopt_take", payload.clone()).accepted);
    let other = f.take(&render, "other-take");
    let audio = f.store.json(&take, &f.grants()).unwrap()["audio"].clone();
    let timing=f.put(json!({"schema_id":"whisperbook.timing","schema_version":1,"take":other,"audio":audio,"render_request":render,"sample_rate":16000,"method":"test","confidence":0.5,"granularity":"sentence","intervals":[{"text_range":{"start":0,"end":6},"start_frame":0,"end_frame":100}]}));
    payload["quality"] = json!({"accepted":true,"diagnostic":false,"reason":"test policy"});
    payload["timing"] = json!(timing);
    payload["input_artifacts"] = json!(f.grants());
    let rejected = f.send("adopt_take", payload);
    assert_eq!(rejected.error.unwrap()["code"], "conflict");
    assert_eq!(f.snap()["readiness"][0]["status"], "missing_audio");
}

#[test]
fn take_with_wrong_audio_schema_is_never_adopted() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let good = f.take(&render, "right-bytes-wrong-audio-type");
    let mut doc = f.store.json(&good, &f.grants()).unwrap();
    doc["audio"]["schema_id"] = json!("whisperbook.audio");
    let wrong_audio: ArtifactRef = serde_json::from_value(doc["audio"].clone()).unwrap();
    // Explicitly grant the complete wrong tuple, and prove the same bytes exist:
    // rejection must come from the typed boundary rather than absent artifacts.
    f.refs.push(wrong_audio.clone());
    assert_eq!(f.store.read(&wrong_audio, &f.grants()).unwrap().len(), 200);
    let bad = f.put(doc);
    let revision = f.snap()["revision"].clone();
    let receipt = f.adopt(0, bad, &key);
    assert!(!receipt.accepted);
    assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
    assert_eq!(f.snap()["revision"], revision);
    assert_eq!(f.snap()["utterances"][0]["adopted_take"], Value::Null);
}

#[test]
fn take_envelope_fields_and_nested_reference_types_are_checked() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let good = f.take(&render, "typed-envelope");
    let original = f.store.json(&good, &f.grants()).unwrap();
    let mut cases = vec![];
    for (field, value) in [
        ("take_id", Value::Null),
        ("channels", json!("1")),
        ("sample_rate", json!(0)),
        ("sample_frames", json!(9_007_199_254_740_992u64)),
        ("encoding", json!("mp3")),
        ("variant_id", json!("")),
    ] {
        let mut doc = original.clone();
        if value.is_null() {
            doc.as_object_mut().unwrap().remove(field);
        } else {
            doc[field] = value;
        }
        cases.push(doc);
    }
    for (field, value) in [
        ("schema_version", json!(2)),
        ("media_type", json!("audio/wav")),
    ] {
        let mut doc = original.clone();
        doc["audio"][field] = value;
        cases.push(doc);
    }
    let mut wrong_render = original.clone();
    wrong_render["render_request"]["schema_id"] = json!("whisperbook.script");
    cases.push(wrong_render);
    for (index, doc) in cases.into_iter().enumerate() {
        for field in ["audio", "render_request"] {
            if let Ok(r) = serde_json::from_value::<ArtifactRef>(doc[field].clone()) {
                f.refs.push(r);
            }
        }
        let bad = f.put(doc);
        let receipt = f.adopt(0, bad, &key);
        assert!(!receipt.accepted, "invalid take case {index} was adopted");
        assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
        assert_eq!(f.snap()["utterances"][0]["adopted_take"], Value::Null);
    }
    assert!(f.adopt(0, good, &key).accepted);
}

#[test]
fn timing_envelope_and_every_typed_interval_field_are_checked() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "typed-timing");
    let audio = f.store.json(&take, &f.grants()).unwrap()["audio"].clone();
    let original = json!({"schema_id":"whisperbook.timing","schema_version":1,"take":take,"audio":audio,"render_request":render,"sample_rate":16000,"method":"test-bound-timeline","confidence":0.5,"granularity":"sentence","intervals":[{"text_range":{"start":0,"end":6},"start_frame":0,"end_frame":100}]});
    let mut cases = vec![];
    for (field, value) in [
        ("schema_id", json!("whisperbook.script")),
        ("method", Value::Null),
        ("granularity", json!("phoneme")),
        ("confidence", json!("0.5")),
        ("sample_rate", json!("16000")),
    ] {
        let mut doc = original.clone();
        if value.is_null() {
            doc.as_object_mut().unwrap().remove(field);
        } else {
            doc[field] = value;
        }
        cases.push(doc);
    }
    let mut wrong_audio = original.clone();
    wrong_audio["audio"]["schema_id"] = json!("whisperbook.audio");
    cases.push(wrong_audio);
    let mut wrong_render = original.clone();
    wrong_render["render_request"]["schema_id"] = json!("whisperbook.source_snapshot");
    cases.push(wrong_render);
    let mut unknown_interval_field = original.clone();
    unknown_interval_field["intervals"][0]["unknown"] = json!(true);
    cases.push(unknown_interval_field);
    let mut invalid_range_type = original.clone();
    invalid_range_type["intervals"][0]["text_range"]["start"] = json!("0");
    cases.push(invalid_range_type);
    for (index, doc) in cases.into_iter().enumerate() {
        for field in ["audio", "take", "render_request"] {
            if let Ok(r) = serde_json::from_value::<ArtifactRef>(doc[field].clone()) {
                f.refs.push(r);
            }
        }
        let timing = f.put(doc);
        let receipt=f.send("adopt_take",json!({"logical_utterance_id":f.id(0),"take":take,"derivation_key":key,"timing":timing,"quality":{"accepted":true,"diagnostic":false,"reason":"test policy"},"input_artifacts":f.grants()}));
        assert!(!receipt.accepted, "invalid timing case {index} was adopted");
        assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
    }
    let timing = f.put(original);
    f.ok("adopt_take",json!({"logical_utterance_id":f.id(0),"take":take,"derivation_key":key,"timing":timing,"quality":{"accepted":true,"diagnostic":false,"reason":"test policy"},"input_artifacts":f.grants()}));
    assert_eq!(f.snap()["readiness"][0]["timing_ready"], true);
}

#[test]
fn prepared_render_rejects_invalid_map_envelope_and_segment_types() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let original = f.store.json(&render, &f.grants()).unwrap();
    let map_ref: ArtifactRef =
        serde_json::from_value(original["realized_text_map"].clone()).unwrap();
    let original_map = f.store.json(&map_ref, &f.grants()).unwrap();
    let mut missing_version = original_map.clone();
    missing_version
        .as_object_mut()
        .unwrap()
        .remove("realization_version");
    let mut wrong_segment = original_map.clone();
    wrong_segment["segments"][0]["reading_range"]["start"] = json!("0");
    let mut unexpected_field = original_map;
    unexpected_field["segments"][0]["extra"] = json!(true);
    for map in [missing_version, wrong_segment, unexpected_field] {
        let map_ref = f.put(map);
        let mut doc = original.clone();
        doc["realized_text_map"] = json!(map_ref);
        let bad_render = f.put(doc);
        let receipt = f.send(
            "accept_artifacts",
            json!({"artifacts":[bad_render],"input_artifacts":f.grants()}),
        );
        assert!(!receipt.accepted);
        assert_eq!(receipt.error.unwrap()["code"], "invalid_input");
        assert_eq!(f.snap()["utterances"][0]["wanted_key"], key);
    }
}

#[test]
fn ambiguous_reanchor_preserves_original_correction_and_history() {
    let mut f = Fixture::new(false);
    f.correction(0, "voice", "v2");
    let old = f.snap()["corrections"][0]["correction"].clone();
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    let mut duplicate = reading["blocks"][0].clone();
    duplicate["block_id"] = json!("b2");
    reading["blocks"].as_array_mut().unwrap().push(duplicate);
    reading["chapters"][0]["block_ids"]
        .as_array_mut()
        .unwrap()
        .push(json!("b2"));
    let r = f.put(reading);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[r],"input_artifacts":f.grants()}),
    );
    let snap = f.snap();
    assert_eq!(snap["corrections"][0]["placement"]["status"], "ambiguous");
    assert_eq!(snap["corrections"][0]["correction"], old);
    assert_eq!(
        snap["corrections"][0]["placement_history"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn changed_reading_blocks_stale_playback_work_and_adoption_without_harming_other_passages() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "result-from-old-reading");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    reading["blocks"][0]["text"] = json!("Omega. Beta. Gamma.");
    let changed = f.put(reading);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[changed],"input_artifacts":f.grants()}),
    );
    f.ok("set_playback", json!({"intent":"playing"}));
    let snapshot = f.snap();
    assert_eq!(snapshot["readiness"][0]["status"], "missing_audio");
    assert_eq!(snapshot["playback"]["active_take"], Value::Null);
    assert_eq!(snapshot["playback"]["can_play"], false);
    assert!(!f.adopt(0, take, &key).accepted);
    let work = f.authority.work("book").unwrap();
    let items = work["work"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["logical_utterance_id"], f.id(1));
}

#[test]
fn original_anchor_maps_through_joined_text_and_changed_logical_placement() {
    let mut f = Fixture::new(false);
    let original_id = f.id(0);
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    reading["blocks"][0]["text"] = json!("Alpha.Beta. Gamma.");
    reading["source_map"] = json!([
        {"block_id":"b1","reading_range":{"start":0,"end":6},"raw_block_id":"b1","raw_range":{"start":0,"end":6}},
        {"block_id":"b1","reading_range":{"start":6,"end":18},"raw_block_id":"b1","raw_range":{"start":7,"end":19}}
    ]);
    let prepared = f.put(reading);
    let mut script = f.snap()["script"].clone();
    script["reading_book"] = json!(prepared);
    script["utterances"][0]["text"] = json!("Alpha.Beta.");
    script["utterances"][0]["range"] = json!({"start":0,"end":11});
    script["utterances"].as_array_mut().unwrap().remove(1);
    script["utterances"][1]["range"] = json!({"start":12,"end":18});
    let script = f.put(script);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[prepared,script],"input_artifacts":f.grants()}),
    );
    assert_ne!(f.id(0), original_id);
    let receipt = f.ok("correct",json!({"correction":{"correction_id":"joined-edit","logical_target_id":original_id,"kind":"text","value":"Joined.","anchor":{"source_snapshot":f.source,"range":{"start":0,"end":12},"quote":"Alpha. Beta.","prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    assert_eq!(
        receipt.result["placement"]["range"],
        json!({"start":0,"end":11})
    );
    assert_eq!(receipt.result["affected_utterance_ids"], json!([f.id(0)]));
    assert_eq!(f.snap()["utterances"][0]["text"], "Joined.");
}

#[test]
fn cross_page_sentence_correction_does_not_edit_interposed_scripted_footer_or_header() {
    let mut f = Fixture::new(true);
    let base = f.snap()["script"].clone();
    let first = "The first half of a sen-";
    let footer = "12";
    let header = "BOOK TITLE";
    let second = "tence ends here.";
    let tail = "Later words.";
    let source = format!("{first}\n{footer}\n{header}\n{second}\n{tail}");
    let footer_start = first.len() + 1;
    let header_start = footer_start + footer.len() + 1;
    let second_start = header_start + header.len() + 1;
    let tail_start = second_start + second.len() + 1;
    let prefix = first.strip_suffix('-').unwrap();
    let joined = format!("{prefix}{second}");
    let source_text = ArtifactRef {
        schema_id: "whisperbook.source_bytes".into(),
        schema_version: 1,
        sha256: digest(source.as_bytes()),
        media_type: "text/plain".into(),
        byte_length: source.len() as u64,
    };
    f.store.write(&source_text, source.as_bytes()).unwrap();
    f.refs.push(source_text.clone());
    let raw_blocks = [("raw-first",0,first),("raw-footer",footer_start,footer),("raw-header",header_start,header),("raw-second",second_start,second),("raw-tail",tail_start,tail)].into_iter().map(|(id,start,text)|json!({"block_id":id,"text":text,"source_range":{"start":start,"end":start+text.len()}})).collect::<Vec<_>>();
    let raw = f.put(json!({"schema_id":"whisperbook.raw_book","schema_version":1,"source_snapshot":f.source,"source_text":source_text,"blocks":raw_blocks,"language":"en","coverage":{"status":"complete"},"source_units":[{"source_id":"authored-cross-page","range":{"start":0,"end":source.len()}}]}));
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":1,"raw_book":raw,"language":"en","chapters":[{"chapter_id":"c1","title":"One","block_ids":["joined","footer","header","tail"]}],"blocks":[
        {"block_id":"joined","text":joined,"role":"narration","source_ranges":[{"start":0,"end":first.len()},{"start":second_start,"end":second_start+second.len()}]},
        {"block_id":"footer","text":footer,"role":"furniture","source_ranges":[{"start":footer_start,"end":footer_start+footer.len()}]},
        {"block_id":"header","text":header,"role":"furniture","source_ranges":[{"start":header_start,"end":header_start+header.len()}]},
        {"block_id":"tail","text":tail,"role":"narration","source_ranges":[{"start":tail_start,"end":tail_start+tail.len()}]}
    ],"coverage":{"status":"complete"},"source_map":[
        {"block_id":"joined","reading_range":{"start":0,"end":prefix.len()},"raw_block_id":"raw-first","raw_range":{"start":0,"end":prefix.len()}},
        {"block_id":"joined","reading_range":{"start":prefix.len(),"end":joined.len()},"raw_block_id":"raw-second","raw_range":{"start":0,"end":second.len()}},
        {"block_id":"footer","reading_range":{"start":0,"end":footer.len()},"raw_block_id":"raw-footer","raw_range":{"start":0,"end":footer.len()}},
        {"block_id":"header","reading_range":{"start":0,"end":header.len()},"raw_block_id":"raw-header","raw_range":{"start":0,"end":header.len()}},
        {"block_id":"tail","reading_range":{"start":0,"end":tail.len()},"raw_block_id":"raw-tail","raw_range":{"start":0,"end":tail.len()}}
    ]});
    let reading_ref = f.put(reading.clone());
    let spans = [("joined",joined.as_str()),("footer",footer),("header",header),("tail",tail)].into_iter().enumerate().map(|(index,(id,text))|json!({"span_id":format!("s{index}"),"block_id":id,"range":{"start":0,"end":text.len()},"kind":"narration"})).collect::<Vec<_>>();
    let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading_ref,"chapter_id":"c1","spans":spans});
    let segmentation_ref = f.put(segmentation.clone());
    let assignment_ref: ArtifactRef =
        serde_json::from_value(base["voice_assignment"].clone()).unwrap();
    let assignment = f.store.json(&assignment_ref, &f.grants()).unwrap();
    let decisions = (0..4).map(|index|json!({"span_id":format!("s{index}"),"speaker_kind":"narrator","confidence":1,"alternatives":[]})).collect::<Vec<_>>();
    let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading_ref,"segmentation":segmentation_ref,"cast_candidates":assignment["cast_candidates"],"decisions":decisions});
    let attribution_ref = f.put(attribution.clone());
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":reading_ref,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
    let script =
        f.put(planner::plan(&payload, &reading, &segmentation, &attribution, &assignment).unwrap());
    f.authority =
        Conductor::open_with_store(f.dir.path().join("cross-page.db"), f.store.clone()).unwrap();
    f.reading = reading_ref.clone();
    f.ok(
        "open_book",
        json!({"source_snapshot":f.source,"profile":profile(),"input_artifacts":f.grants()}),
    );
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading_ref,script],"input_artifacts":f.grants()}),
    );
    let (render, key) = f.prepare(3);
    let tail_take = f.take(&render, "unrelated-tail");
    assert!(f.adopt(3, tail_take.clone(), &key).accepted);
    let before = f.snap();
    assert_eq!(before["utterances"][1]["included"], false);
    assert_eq!(before["utterances"][2]["included"], false);
    let quote = &source[..second_start + second.len()];
    assert!(quote.contains("\n12\nBOOK TITLE\n"));
    let correction = f.ok("correct",json!({"correction":{"correction_id":"cross-page-edit","logical_target_id":f.id(0),"kind":"text","value":"The repaired sentence.","anchor":{"source_snapshot":f.source,"range":{"start":0,"end":quote.len()},"quote":quote,"prefix":"","suffix":""},"made_at":"2026-01-01T00:00:00Z"}}));
    assert_eq!(
        correction.result["affected_utterance_ids"],
        json!([f.id(0)])
    );
    let after = f.snap();
    assert_eq!(after["utterances"][0]["text"], "The repaired sentence.");
    for index in [1, 2, 3] {
        assert_eq!(after["utterances"][index], before["utterances"][index]);
    }
    assert_eq!(
        after["utterances"][3]["adopted_take"]["take"],
        json!(tail_take)
    );
    let effective_script: ArtifactRef =
        serde_json::from_value(after["script_refs"]["c1"].clone()).unwrap();
    let effective = f.store.json(&effective_script, &f.grants()).unwrap();
    let effective_reading: ArtifactRef =
        serde_json::from_value(effective["reading_book"].clone()).unwrap();
    let projection = f.store.json(&effective_reading, &f.grants()).unwrap();
    for index in [1, 2, 3] {
        assert_eq!(projection["blocks"][index], reading["blocks"][index]);
    }
    for id in ["footer", "header", "tail"] {
        let original_map = reading["source_map"]
            .as_array()
            .unwrap()
            .iter()
            .find(|map| map["block_id"] == id)
            .unwrap();
        let projected_map = projection["source_map"]
            .as_array()
            .unwrap()
            .iter()
            .find(|map| map["block_id"] == id)
            .unwrap();
        assert_eq!(projected_map, original_map);
    }
}

#[test]
fn matching_source_position_wins_over_an_unmapped_repeated_quote() {
    let mut f = Fixture::new(false);
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    let mut repeated = reading["blocks"][0].clone();
    repeated["block_id"] = json!("repeated");
    repeated["source_ranges"] = json!([]);
    reading["blocks"].as_array_mut().unwrap().push(repeated);
    reading["chapters"][0]["block_ids"]
        .as_array_mut()
        .unwrap()
        .push(json!("repeated"));
    let prepared = f.put(reading);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[prepared],"input_artifacts":f.grants()}),
    );
    let receipt = f.correction(0, "voice", "v2");
    assert_eq!(receipt.result["placement"]["status"], "attached");
    assert_eq!(receipt.result["placement"]["block_id"], "b1");
}

#[test]
fn explicit_chapter_selection_survives_restart_and_reuses_prepared_audio() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "selection-retains-audio");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    let unknown = f.send("set_chapter_selection", json!({"chapter_ids":["missing"]}));
    assert!(!unknown.accepted);
    assert!(
        !f.send("set_chapter_selection", json!({"chapter_ids":["c1","c1"]}))
            .accepted
    );
    let selection = f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    assert_eq!(
        selection.result["affected_utterance_ids"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(f.snap()["chapter_selection"], json!([]));
    assert_eq!(f.snap()["schema_version"], 2);
    assert_eq!(f.snap()["readiness"][0]["status"], "skipped");
    assert!(f.authority.work("book").unwrap()["work"]
        .as_array()
        .unwrap()
        .is_empty());
    f.authority =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(f.snap()["chapter_selection"], json!([]));
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(f.snap()["playback"]["can_play"], false);
    f.ok("set_chapter_selection", json!({"chapter_ids":["c1"]}));
    assert_eq!(f.snap()["utterances"][0]["wanted_key"], key);
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["take"],
        json!(take)
    );
    assert_eq!(f.snap()["readiness"][0]["status"], "ready");
    f.correction(1, "inclusion", "skip");
    f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    f.ok("set_chapter_selection", json!({"chapter_ids":["c1"]}));
    assert_eq!(f.snap()["utterances"][1]["included"], false);
    f.correction(0, "inclusion", "skip");
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(2));
}

#[test]
fn deselecting_a_pinned_legacy_take_reports_finish_current_without_changing_render_identity() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "finish-excluded-current");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    let before = f.snap();
    assert!(before["playback"]["active_take"].is_object());
    assert_eq!(before["playback"]["finish_current_utterance"], false);
    f.ok("set_chapter_selection", json!({"chapter_ids":["c1"]}));
    assert_eq!(f.snap()["playback"]["finish_current_utterance"], false);
    let receipt = f.ok("set_chapter_selection", json!({"chapter_ids":[]}));
    let after = f.snap();
    assert_eq!(receipt.result["finish_current_utterance"], true);
    assert_eq!(after["utterances"][0]["included"], false);
    assert_eq!(after["utterances"][0]["wanted_key"], key);
    assert_eq!(
        after["utterances"][0]["render_request"],
        before["utterances"][0]["render_request"]
    );
    assert_eq!(
        after["playback"]["active_take"],
        before["playback"]["active_take"]
    );
    assert_eq!(
        after["playback"]["finish_current_utterance"], true,
        "Pinned excluded current take must finish even when the wanted key is unchanged"
    );
    assert_eq!(after["playback"]["can_play"], true);
}

#[test]
fn undo_replays_live_corrections_and_recovers_the_previous_exact_take() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "before-correction");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    let first = f.correction(0, "text", "Corrected.");
    let id = first.result["correction_id"].clone();
    let source_anchor = f.snap()["corrections"][0]["correction"]["anchor"].clone();
    f.correction(1, "voice", "v2");
    let other_key = f.snap()["utterances"][1]["wanted_key"].clone();
    let undone = f.ok("undo_correction", json!({"correction_id":id}));
    assert_eq!(undone.result["regeneration_pending"], false);
    assert_eq!(undone.result["affected_utterance_ids"], json!([f.id(0)]));
    let snapshot = f.snap();
    assert_eq!(snapshot["utterances"][0]["text"], "Alpha.");
    assert_eq!(
        snapshot["utterances"][0]["adopted_take"]["take"],
        json!(take)
    );
    assert_eq!(snapshot["utterances"][0]["wanted_key"], key);
    assert_eq!(snapshot["utterances"][1]["wanted_key"], other_key);
    assert_eq!(snapshot["corrections"][0]["active"], false);
    assert_eq!(
        snapshot["corrections"][0]["correction"]["anchor"],
        source_anchor
    );
    assert!(
        !f.send("undo_correction", json!({"correction_id":id}))
            .accepted
    );
    assert!(
        !f.send("undo_correction", json!({"correction_id":"unknown"}))
            .accepted
    );
    f.authority =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(f.snap()["corrections"][0]["active"], false);
    f.correction(0, "text", "Another correction.");
    assert_eq!(f.snap()["utterances"][0]["text"], "Another correction.");
}

#[test]
fn legacy_persisted_state_defaults_to_live_corrections_and_all_chapters() {
    let mut f = Fixture::new(false);
    f.correction(0, "voice", "v2");
    let db = f.dir.path().join("book.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let raw: String = conn
        .query_row("SELECT state FROM books WHERE book_id='book'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let mut legacy: Value = serde_json::from_str(&raw).unwrap();
    legacy.as_object_mut().unwrap().remove("chapter_selection");
    legacy.as_object_mut().unwrap().remove("pending_chapter_id");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("completed_through_chapter_id");
    legacy["corrections"][0]
        .as_object_mut()
        .unwrap()
        .remove("active");
    conn.execute(
        "UPDATE books SET state=?1 WHERE book_id='book'",
        [serde_json::to_string(&legacy).unwrap()],
    )
    .unwrap();
    drop(conn);
    f.authority = Conductor::open_with_store(&db, f.store.clone()).unwrap();
    assert_eq!(f.snap()["chapter_selection"], Value::Null);
    assert_eq!(f.snap()["corrections"][0]["active"], true);
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v2");
}

#[test]
fn retained_cleanup_blocks_default_to_skipped_and_can_be_read_back_then_undone() {
    let mut f = Fixture::new(false);
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    reading["blocks"][0]["role"] = json!("furniture");
    let reading = f.put(reading);
    let mut script = f.snap()["script"].clone();
    script["reading_book"] = json!(reading);
    let script = f.put(script);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading,script],"input_artifacts":f.grants()}),
    );
    assert!(f.authority.work("book").unwrap()["work"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(f.snap()["readiness"][0]["status"], "skipped");
    let correction = f.correction(0, "inclusion", "include");
    assert_eq!(f.snap()["utterances"][0]["included"], true);
    assert_eq!(
        f.authority.work("book").unwrap()["work"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    f.ok(
        "undo_correction",
        json!({"correction_id":correction.result["correction_id"]}),
    );
    assert_eq!(f.snap()["utterances"][0]["included"], false);
}

#[test]
fn explicit_profile_upgrade_preserves_playhead_live_take_and_corrections() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "legacy-pinned");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(0),"sample_frame":20}),
    );
    f.correction(2, "voice", "v2");
    let mut upgraded = profile();
    upgraded["adapter_version"] = json!("1.0.0");
    f.ok("set_profile", json!({"profile":upgraded}));
    assert_eq!(f.snap()["profile"]["adapter_version"], "1.0.0");
    assert_eq!(f.snap()["playback"]["sample_frame"], 20);
    assert_eq!(f.snap()["playback"]["active_take"]["take"], json!(take));
    assert_eq!(f.snap()["utterances"][2]["voice_id"], "v2");
    assert_eq!(
        f.authority.work("book").unwrap()["work"][0]["logical_utterance_id"],
        f.id(1)
    );
}

#[test]
fn regeneration_changes_neural_seed_only_for_the_new_explicit_profile() {
    for adapter_version in ["1.0.0", "1.1.0"] {
        let mut f = Fixture::new(false);
        let mut neural = json!({"profile_id":"supertonic3-v1","adapter_id":"whisperbook-voice","adapter_version":adapter_version,"model_assets":[],"settings":{"seed":42}});
        if adapter_version == "1.1.0" {
            neural["settings"]["text_normalization"] = json!("enfr-reading-v1");
        }
        f.ok("set_profile", json!({"profile":neural}));
        assert_eq!(
            f.authority.work("book").unwrap()["work"][0]["execution_profile"]["settings"]["seed"],
            42
        );
        f.correction(0, "regenerate", "retry-one");
        let expected =
            whisperbook_conductor::artifact::key(&json!({"base_seed":42,"variant_id":"retry-one"}))
                .unwrap();
        let seed = u32::from_str_radix(&expected[..8], 16).unwrap() & 0x7fff_ffff;
        let work = f.authority.work("book").unwrap();
        assert_eq!(
            work["work"][0]["execution_profile"]["settings"]["seed"],
            seed
        );
        assert_eq!(f.snap()["profile"]["settings"]["seed"], 42);
        let mut legacy = neural;
        legacy["adapter_version"] = json!("0.1.0");
        legacy["settings"]
            .as_object_mut()
            .unwrap()
            .remove("text_normalization");
        f.ok("set_profile", json!({"profile":legacy}));
        assert_eq!(
            f.authority.work("book").unwrap()["work"][0]["execution_profile"]["settings"]["seed"],
            42
        );
    }
}

#[test]
fn reaching_the_end_reports_zero_contiguous_prepared_utterances() {
    let mut f = Fixture::new(false);
    for index in 0..3 {
        let (render, key) = f.prepare(index);
        let take = f.take(&render, &format!("ending-{index}"));
        assert!(f.adopt(index, take.clone(), &key).accepted);
        f.ok(
            "record_playback",
            json!({"logical_utterance_id":f.id(index),"take":take,"start_frame":0,"end_frame":100}),
        );
    }
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(f.snap()["contiguous_ready_utterances"], 0);
}

// The end of the story: `playback_ended: true` in the bounded head, present only while playback
// holds no line because nothing is left after the last chapter heard through. The snapshot keeps
// its released shape and never carries it.

/// Records line `index` and has it heard from its first frame to its last.
fn hear(f: &mut Fixture, index: usize) {
    let (render, key) = f.prepare(index);
    let take = f.take(&render, &format!("heard-{index}"));
    assert!(f.adopt(index, take.clone(), &key).accepted);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(index),"take":take,"start_frame":0,"end_frame":100}),
    );
}
fn ended(f: &Fixture) -> Option<Value> {
    assert!(f.snap().get("playback_ended").is_none());
    f.authority
        .head("book", &[3], 131072)
        .unwrap()
        .get("playback_ended")
        .cloned()
}
const ENDED: Option<Value> = Some(Value::Bool(true));

#[test]
fn a_book_heard_through_its_last_line_reports_playback_ended() {
    let mut f = Fixture::new(false);
    f.ok("set_playback", json!({"intent":"playing"}));
    for index in 0..3 {
        assert_eq!(ended(&f), None, "before line {index}");
        hear(&mut f, index);
    }
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(ended(&f), ENDED);
}

#[test]
fn the_end_survives_a_restart() {
    let mut f = Fixture::new(false);
    f.ok("set_playback", json!({"intent":"playing"}));
    for index in 0..3 {
        hear(&mut f, index);
    }
    f.authority =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(ended(&f), ENDED);
}

#[test]
fn a_book_made_ready_but_never_played_does_not_report_playback_ended() {
    let mut f = Fixture::new(false);
    for index in 0..3 {
        let (render, key) = f.prepare(index);
        let take = f.take(&render, &format!("ready-{index}"));
        assert!(f.adopt(index, take, &key).accepted);
    }
    // Accepting a Script already places playback on its first line.
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(0));
    assert_eq!(ended(&f), None);
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(ended(&f), None);
}

#[test]
fn waiting_for_the_next_chapters_script_is_not_the_end() {
    let (mut f, scripts) = Fixture::progressive(false);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[0]],"input_artifacts":f.grants()}),
    );
    f.ok("set_playback", json!({"intent":"playing"}));
    hear(&mut f, 0);
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(ended(&f), None, "chapters two and three are still to come");
    for (index, script) in scripts.iter().enumerate().skip(1) {
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[script],"input_artifacts":f.grants()}),
        );
        assert_eq!(ended(&f), None);
        hear(&mut f, index);
    }
    assert_eq!(ended(&f), ENDED);
}

#[test]
fn hearing_the_story_again_clears_the_end_until_it_is_reached_again() {
    let mut f = Fixture::new(false);
    f.ok("set_playback", json!({"intent":"playing"}));
    for index in 0..3 {
        hear(&mut f, index);
    }
    assert_eq!(ended(&f), ENDED);
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(0),"sample_frame":0}),
    );
    assert_eq!(ended(&f), None);
    let snap = f.snap();
    for index in 0..3 {
        let take = snap["utterances"][index]["adopted_take"]["take"].clone();
        f.ok(
            "record_playback",
            json!({"logical_utterance_id":f.id(index),"take":take,"start_frame":0,"end_frame":100}),
        );
    }
    assert_eq!(ended(&f), ENDED);
}

#[test]
fn a_chapter_left_out_after_the_last_one_heard_does_not_hold_the_end_back() {
    let (mut f, scripts) = Fixture::progressive(false);
    for script in &scripts {
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[script],"input_artifacts":f.grants()}),
        );
    }
    f.ok("set_chapter_selection", json!({"chapter_ids":["c1","c2"]}));
    f.ok("set_playback", json!({"intent":"playing"}));
    hear(&mut f, 0);
    assert_eq!(ended(&f), None);
    hear(&mut f, 1);
    assert_eq!(ended(&f), ENDED);
}

#[test]
fn progressive_append_resumes_unheard_chapter_and_preserves_a_live_cursor_and_correction() {
    let (mut f, scripts) = Fixture::progressive(false);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[0]],"input_artifacts":f.grants()}),
    );
    let (render, key) = f.prepare(0);
    let first = f.take(&render, "first-chapter");
    assert!(f.adopt(0, first.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":first,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(f.snap()["contiguous_ready_utterances"], 0);
    f.authority =
        Conductor::open_with_store(f.dir.path().join("progressive.db"), f.store.clone()).unwrap();
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[1]],"input_artifacts":f.grants()}),
    );
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(1));
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], true);
    let (render, key) = f.prepare(1);
    let second = f.take(&render, "second-chapter");
    assert!(f.adopt(1, second.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(1),"sample_frame":25}),
    );
    f.correction(1, "voice", "v2");
    let pinned_profile = f.snap()["profile"].clone();
    let wanted = f.snap()["utterances"][1]["wanted_key"].clone();
    let id = f.id(1);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[2]],"input_artifacts":f.grants()}),
    );
    let snapshot = f.snap();
    assert_eq!(snapshot["playback"]["logical_utterance_id"], id);
    assert_eq!(snapshot["playback"]["sample_frame"], 25);
    assert_eq!(snapshot["playback"]["active_take"]["take"], json!(second));
    assert_eq!(snapshot["utterances"][1]["voice_id"], "v2");
    assert_eq!(snapshot["utterances"][1]["wanted_key"], wanted);
    assert_eq!(snapshot["profile"], pinned_profile);
    assert!(snapshot.get("pending_chapter_id").is_none());
    assert!(snapshot.get("completed_through_chapter_id").is_none());
}

#[test]
fn out_of_order_progressive_scripts_wait_at_selected_gaps_and_resume_after_restart() {
    let (mut f, scripts) = Fixture::progressive(false);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[0],scripts[2]],"input_artifacts":f.grants()}),
    );
    for index in 0..2 {
        let (render, key) = f.prepare(index);
        let take = f.take(&render, &format!("progressive-{index}"));
        assert!(f.adopt(index, take, &key).accepted);
    }
    assert_eq!(f.snap()["contiguous_ready_utterances"], 1);
    let first: ArtifactRef =
        serde_json::from_value(f.snap()["utterances"][0]["adopted_take"]["take"].clone()).unwrap();
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":first,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(f.snap()["utterances"][1]["chapter_id"], "c3");
    f.authority =
        Conductor::open_with_store(f.dir.path().join("progressive.db"), f.store.clone()).unwrap();
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(f.snap()["playback"]["can_play"], false);
    f.ok("set_playback", json!({"intent":"paused"}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[1]],"input_artifacts":f.grants()}),
    );
    assert_eq!(f.snap()["utterances"][1]["chapter_id"], "c2");
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(1));
    assert_eq!(f.snap()["playback"]["intent"], "paused");
    assert_eq!(f.snap()["playback"]["can_play"], false);
}

#[test]
fn explicit_seek_clears_a_progressive_wait_and_late_earlier_scripts_do_not_rewind() {
    let (mut f, scripts) = Fixture::progressive(false);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[0],scripts[2]],"input_artifacts":f.grants()}),
    );
    let (render, key) = f.prepare(1);
    let take = f.take(&render, "intentional-third-chapter-seek");
    assert!(f.adopt(1, take.clone(), &key).accepted);
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(1),"sample_frame":0}),
    );
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(1),"take":take,"start_frame":0,"end_frame":100}),
    );
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    f.authority =
        Conductor::open_with_store(f.dir.path().join("progressive.db"), f.store.clone()).unwrap();
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[scripts[1]],"input_artifacts":f.grants()}),
    );
    f.ok("set_playback", json!({"intent":"playing"}));
    assert_eq!(f.snap()["playback"]["logical_utterance_id"], Value::Null);
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], false);
    assert_eq!(f.snap()["utterances"][1]["heard_complete"], false);
    assert_eq!(f.snap()["utterances"][2]["heard_complete"], true);
}

#[test]
fn excluded_or_default_skipped_chapters_do_not_create_progressive_playback_gaps() {
    for skipped_middle in [false, true] {
        let (mut f, scripts) = Fixture::progressive(skipped_middle);
        if !skipped_middle {
            f.ok("set_chapter_selection", json!({"chapter_ids":["c1","c3"]}));
        }
        f.ok(
            "accept_artifacts",
            json!({"artifacts":[scripts[0],scripts[2]],"input_artifacts":f.grants()}),
        );
        for index in 0..2 {
            let (render, key) = f.prepare(index);
            let take = f.take(&render, &format!("skip-middle-{index}"));
            assert!(f.adopt(index, take, &key).accepted);
        }
        assert_eq!(f.snap()["contiguous_ready_utterances"], 2);
        let first: ArtifactRef =
            serde_json::from_value(f.snap()["utterances"][0]["adopted_take"]["take"].clone())
                .unwrap();
        f.ok(
            "record_playback",
            json!({"logical_utterance_id":f.id(0),"take":first,"start_frame":0,"end_frame":100}),
        );
        assert_eq!(f.snap()["playback"]["logical_utterance_id"], f.id(1));
        assert_eq!(f.snap()["utterances"][1]["chapter_id"], "c3");
    }
}

#[test]
fn partial_replay_of_an_equivalent_take_retains_complete_listening_evidence() {
    let mut f = Fixture::new(false);
    let (render, key) = f.prepare(0);
    let first = f.take(&render, "first-complete-listen");
    assert!(f.adopt(0, first.clone(), &key).accepted);
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":first,"start_frame":0,"end_frame":100}),
    );
    let replay = f.take(&render, "equivalent-replay");
    assert!(f.adopt(0, replay.clone(), &key).accepted);
    f.ok(
        "set_listening_position",
        json!({"logical_utterance_id":f.id(0),"sample_frame":0}),
    );
    f.ok(
        "record_playback",
        json!({"logical_utterance_id":f.id(0),"take":replay,"start_frame":0,"end_frame":40}),
    );
    assert_eq!(f.snap()["utterances"][0]["heard_complete"], true);
}

#[test]
fn version_2_candidates_and_library_bind_and_plan_as_version_1() {
    // cast.candidate_gender.v1: the genders on cast_candidates and voice_library
    // version 2 are Voice's to read. The Conductor accepts, binds and plans
    // with them exactly as with version 1.
    let mut f = Fixture::new(false);
    let base = f.snap()["script"].clone();
    let proposal = f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":2,"mention_sets":[],"candidates":[{"candidate_id":"candidate-alice","labels":["Alice"],"evidence":[],"gender":"female"}],"base_cast":null,"storyteller_gender":"male"}));
    assert_eq!(proposal.schema_version, 2);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[proposal],"input_artifacts":f.grants()}),
    );
    f.ok("accept_cast",json!({"proposal":proposal,"base_revision":f.snap()["revision"],"characters":[{"candidate_id":"candidate-alice","logical_character_id":"alice","aliases":["Alice"]}]}));
    let assignment_ref: ArtifactRef =
        serde_json::from_value(base["voice_assignment"].clone()).unwrap();
    let mut assignment = f.store.json(&assignment_ref, &f.grants()).unwrap();
    let library_ref: ArtifactRef =
        serde_json::from_value(assignment["voice_library"].clone()).unwrap();
    let mut library = f.store.json(&library_ref, &f.grants()).unwrap();
    library["schema_version"] = json!(2);
    for voice in library["voices"].as_array_mut().unwrap() {
        voice["gender"] = json!("unknown");
    }
    let library_ref = f.put(library);
    assert_eq!(library_ref.schema_version, 2);
    assignment["voice_library"] = json!(library_ref);
    assignment["cast_candidates"] = json!(proposal);
    assignment["assignments"] =
        json!([{"speaker_kind":"candidate","candidate_id":"candidate-alice","voice_id":"v2"}]);
    let assignment_ref = f.put(assignment.clone());
    let attribution_ref: ArtifactRef = serde_json::from_value(base["attribution"].clone()).unwrap();
    let mut attribution = f.store.json(&attribution_ref, &f.grants()).unwrap();
    attribution["cast_candidates"] = json!(proposal);
    attribution["decisions"][1]["speaker_kind"] = json!("candidate");
    attribution["decisions"][1]["candidate_id"] = json!("candidate-alice");
    let attribution_ref = f.put(attribution.clone());
    let segmentation_ref: ArtifactRef =
        serde_json::from_value(base["segmentation"].clone()).unwrap();
    let segmentation = f.store.json(&segmentation_ref, &f.grants()).unwrap();
    let reading = f.store.json(&f.reading, &f.grants()).unwrap();
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":f.reading,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
    let script =
        f.put(planner::plan(&payload, &reading, &segmentation, &attribution, &assignment).unwrap());
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[script],"input_artifacts":f.grants()}),
    );
    let snap = f.snap();
    assert_eq!(
        snap["cast_snapshot"]["bindings"][0]["cast_candidates"],
        json!(proposal)
    );
    let voiced: Vec<_> = snap["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["voice_id"].clone())
        .collect();
    assert!(voiced.contains(&json!("v2")), "{voiced:?}");
}

#[test]
fn cast_proposals_require_frozen_base_and_preserve_binding_provenance() {
    let mut f = Fixture::new(false);
    let a=f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":"a","labels":["Alice"],"evidence":[]}],"base_cast":null}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[a],"input_artifacts":f.grants()}),
    );
    let base = f.snap()["revision"].clone();
    f.ok("accept_cast",json!({"proposal":a,"base_revision":base,"characters":[{"candidate_id":"a","logical_character_id":"alice","aliases":["Alice"]}]}));
    let stale=f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":"b","labels":["Bob"],"evidence":[]}],"base_cast":null}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[stale],"input_artifacts":f.grants()}),
    );
    let rejected=f.send("accept_cast",json!({"proposal":stale,"base_revision":f.snap()["revision"],"characters":[{"candidate_id":"b","logical_character_id":"bob","aliases":["Bob"]}]}));
    assert_eq!(rejected.error.unwrap()["code"], "conflict");
    let mut corrected = f.store.json(&stale, &f.grants()).unwrap();
    corrected["base_cast"] = f.snap()["cast_snapshot_ref"].clone();
    let b = f.put(corrected);
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[b],"input_artifacts":f.grants()}),
    );
    f.ok("accept_cast",json!({"proposal":b,"base_revision":f.snap()["revision"],"characters":[{"candidate_id":"b","logical_character_id":"bob","aliases":["Bob"]}]}));
    let snapshot = f.snap();
    let bindings = snapshot["cast_snapshot"]["bindings"].as_array().unwrap();
    assert_eq!(bindings[0]["cast_candidates"], json!(a));
    assert_eq!(bindings[1]["cast_candidates"], json!(b));
}

#[test]
fn accepted_cast_keeps_verified_source_anchors_and_never_merges_equal_labels() {
    let mut f = Fixture::new(false);
    let mentions = f.put(json!({"schema_id":"whisperbook.mentions","schema_version":1,"reading_book":f.reading,"segmentation":f.snap()["script"]["segmentation"],"chapter_id":"c1","mentions":[{"mention_id":"m1","block_id":"b1","range":{"start":0,"end":5},"text":"Alpha","kind":"name"},{"mention_id":"m2","block_id":"b1","range":{"start":7,"end":11},"text":"Beta","kind":"name"}]}));
    let proposal = f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[{"candidate_id":"first","labels":["Catherine"],"evidence":[{"mentions":mentions,"mention_id":"m1"}]},{"candidate_id":"second","labels":["Catherine"],"evidence":[{"mentions":mentions,"mention_id":"m2"}]}],"base_cast":null}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[proposal],"input_artifacts":f.grants()}),
    );
    f.ok("accept_cast",json!({"proposal":proposal,"base_revision":f.snap()["revision"],"characters":[{"candidate_id":"first","logical_character_id":"first-catherine","aliases":["Catherine"]},{"candidate_id":"second","logical_character_id":"second-catherine","aliases":["Catherine"]}]}));
    let snapshot = f.snap();
    let characters = snapshot["cast_snapshot"]["characters"].as_array().unwrap();
    assert_eq!(characters.len(), 2);
    assert_eq!(
        characters[0]["anchors"][0]["source_snapshot"],
        json!(f.source)
    );
    assert_eq!(
        characters[0]["anchors"][0]["range"],
        json!({"start":0,"end":5})
    );
    assert_eq!(characters[0]["anchors"][0]["quote"], "Alpha");
    assert_eq!(characters[1]["anchors"][0]["quote"], "Beta");
    f.authority =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(
        f.snap()["cast_snapshot"]["characters"],
        snapshot["cast_snapshot"]["characters"]
    );
    let bad = f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[mentions],"candidates":[{"candidate_id":"forged","labels":["Catherine"],"evidence":[{"mentions":mentions,"mention_id":"absent"}]}],"base_cast":snapshot["cast_snapshot_ref"]}));
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[bad],"input_artifacts":f.grants()}),
    );
    assert!(!f.send("accept_cast",json!({"proposal":bad,"base_revision":f.snap()["revision"],"characters":[{"candidate_id":"forged","logical_character_id":"first-catherine","aliases":["Catherine"]}]})).accepted);
}

#[test]
fn speaker_correction_resolves_the_frozen_candidate_voice_and_survives_undo_and_rebuild() {
    let mut f = Fixture::new(false);
    f.accept_candidate_voice();
    assert_eq!(f.snap()["characters"]["alice"]["voice_id"], Value::Null);
    assert_eq!(f.snap()["utterances"][0]["logical_character_id"], "unknown");
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v1");
    let (render, key) = f.prepare(0);
    let take = f.take(&render, "before-speaker-correction");
    assert!(f.adopt(0, take.clone(), &key).accepted);
    f.ok("set_playback", json!({"intent":"playing"}));
    let unaffected = f.snap()["utterances"][2]["wanted_key"].clone();
    let correction = f.correction(0, "speaker", "alice");
    assert_eq!(f.snap()["utterances"][0]["logical_character_id"], "alice");
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v2");
    assert_eq!(
        f.snap()["utterances"][0]["voice_binding"]["preset_id"],
        "two"
    );
    assert_eq!(f.snap()["utterances"][2]["wanted_key"], unaffected);
    assert_eq!(f.snap()["playback"]["active_take"]["take"], json!(take));
    f.authority =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    f.ok("reanchor", json!({"reading_book":f.reading}));
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v2");
    f.ok(
        "undo_correction",
        json!({"correction_id":correction.result["correction_id"]}),
    );
    assert_eq!(f.snap()["utterances"][0]["logical_character_id"], "unknown");
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v1");
    assert_eq!(
        f.snap()["utterances"][0]["adopted_take"]["take"],
        json!(take)
    );
}

#[test]
fn speaker_correction_uses_narrator_defaults_and_honors_explicit_voice_overrides() {
    let mut f = Fixture::new(false);
    f.accept_candidate_voice();
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v2");
    f.correction(1, "speaker", "unknown");
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v1");
    assert_eq!(
        f.snap()["utterances"][1]["voice_binding"]["preset_id"],
        "one"
    );
    f.correction(1, "speaker", "narrator");
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v1");
    f.ok(
        "set_voice",
        json!({"logical_character_id":"alice","voice_id":"v1"}),
    );
    f.correction(0, "speaker", "alice");
    assert_eq!(f.snap()["utterances"][0]["voice_id"], "v1");
    f.ok(
        "set_voice",
        json!({"logical_character_id":"narrator","voice_id":"v2"}),
    );
    f.correction(1, "speaker", "unknown");
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v2");
    f.ok(
        "set_voice",
        json!({"logical_character_id":"unknown","voice_id":"v1"}),
    );
    f.correction(1, "speaker", "unknown");
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v1");
    f.correction(1, "speaker", "narrator");
    assert_eq!(f.snap()["utterances"][1]["voice_id"], "v2");
}

#[test]
fn speaker_correction_reuses_an_accepted_characters_frozen_voice_from_an_earlier_chapter() {
    let mut f = Fixture::new(false);
    f.accept_candidate_voice();
    let base = f.snap()["script"].clone();
    let mut reading = f.store.json(&f.reading, &f.grants()).unwrap();
    reading["blocks"][0]["text"] = json!("Alpha. Beta.");
    reading["blocks"][0]["source_ranges"] = json!([{"start":0,"end":12}]);
    reading["blocks"].as_array_mut().unwrap().push(json!({"block_id":"b2","text":"Gamma.","role":"narration","source_ranges":[{"start":13,"end":19}]}));
    reading["chapters"]
        .as_array_mut()
        .unwrap()
        .push(json!({"chapter_id":"c2","title":"Chapter 2","block_ids":["b2"]}));
    reading["source_map"] = json!([
        {"block_id":"b1","reading_range":{"start":0,"end":12},"raw_block_id":"b1","raw_range":{"start":0,"end":12}},
        {"block_id":"b2","reading_range":{"start":0,"end":6},"raw_block_id":"b1","raw_range":{"start":13,"end":19}}
    ]);
    let reading_ref = f.put(reading.clone());
    let original_segmentation: ArtifactRef =
        serde_json::from_value(base["segmentation"].clone()).unwrap();
    let mut segmentation = f.store.json(&original_segmentation, &f.grants()).unwrap();
    segmentation["reading_book"] = json!(reading_ref);
    segmentation["spans"].as_array_mut().unwrap().pop();
    let segmentation_ref = f.put(segmentation.clone());
    let original_attribution: ArtifactRef =
        serde_json::from_value(base["attribution"].clone()).unwrap();
    let mut attribution = f.store.json(&original_attribution, &f.grants()).unwrap();
    attribution["reading_book"] = json!(reading_ref);
    attribution["segmentation"] = json!(segmentation_ref);
    attribution["decisions"].as_array_mut().unwrap().pop();
    let attribution_ref = f.put(attribution.clone());
    let assignment_ref: ArtifactRef =
        serde_json::from_value(base["voice_assignment"].clone()).unwrap();
    let assignment = f.store.json(&assignment_ref, &f.grants()).unwrap();
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":reading_ref,"segmentation":segmentation_ref,"attribution":attribution_ref,"voice_assignment":assignment_ref})).unwrap();
    let first =
        f.put(planner::plan(&payload, &reading, &segmentation, &attribution, &assignment).unwrap());
    let second_segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,"reading_book":reading_ref,"chapter_id":"c2","spans":[{"span_id":"s4","block_id":"b2","range":{"start":0,"end":6},"kind":"narration"}]});
    let second_segmentation_ref = f.put(second_segmentation.clone());
    let second_attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,"reading_book":reading_ref,"segmentation":second_segmentation_ref,"cast_candidates":assignment["cast_candidates"],"decisions":[{"span_id":"s4","speaker_kind":"unknown","confidence":1,"alternatives":[]}]});
    let second_attribution_ref = f.put(second_attribution.clone());
    let mut second_assignment = assignment;
    second_assignment["assignments"] = json!([]);
    let second_assignment_ref = f.put(second_assignment.clone());
    let payload: PlanPayload = serde_json::from_value(json!({"reading_book":reading_ref,"segmentation":second_segmentation_ref,"attribution":second_attribution_ref,"voice_assignment":second_assignment_ref})).unwrap();
    let second = f.put(
        planner::plan(
            &payload,
            &reading,
            &second_segmentation,
            &second_attribution,
            &second_assignment,
        )
        .unwrap(),
    );
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[reading_ref,first,second],"input_artifacts":f.grants()}),
    );
    f.reading = reading_ref;
    assert_eq!(f.snap()["utterances"][2]["chapter_id"], "c2");
    assert_eq!(f.snap()["utterances"][2]["voice_id"], "v1");
    f.correction(2, "speaker", "alice");
    assert_eq!(f.snap()["utterances"][2]["voice_id"], "v2");
    assert_eq!(
        f.snap()["utterances"][2]["voice_binding"]["preset_id"],
        "two"
    );
}

#[test]
fn subprocess_command_and_observe_share_durable_state() {
    let f = Fixture::new(false);
    let payload = json!({"command_id":"subprocess-pause","book_id":"book","expected_revision":2,"type":"set_playback","payload":{"intent":"paused"}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_whisperbook-conductor"))
        .args([
            "--db",
            f.dir.path().join("book.db").to_str().unwrap(),
            "command",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["accepted"]
            .as_bool()
            .unwrap()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_whisperbook-conductor"))
        .args([
            "--db",
            f.dir.path().join("book.db").to_str().unwrap(),
            "observe",
            "book",
            "2",
        ])
        .output()
        .unwrap();
    let observed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(observed["snapshot"]["revision"], 3);
    assert_eq!(observed["events"].as_array().unwrap().len(), 1);
}

#[test]
fn scheduler_bounds_slots_and_fences_out_of_order_completions() {
    use whisperbook_conductor::scheduler::*;
    #[derive(Default)]
    struct Fake {
        started: Vec<String>,
        cancelled: Vec<String>,
    }
    impl Executor for Fake {
        fn start(&mut self, j: &Job) -> whisperbook_conductor::Result<()> {
            self.started.push(j.job_id.clone());
            Ok(())
        }
        fn cancel(&mut self, id: &str) -> whisperbook_conductor::Result<()> {
            self.cancelled.push(id.into());
            Ok(())
        }
    }
    let job = |id: &str, p: u64| Job {
        job_id: id.into(),
        wanted_key: id.into(),
        priority: p,
        placement_epoch: 1,
    };
    let mut scheduler = Scheduler::new(2).unwrap();
    let mut fake = Fake::default();
    scheduler.update(vec![job("future", 9), job("next", 1), job("now", 0)]);
    assert_eq!(
        scheduler
            .dispatch(&mut fake)
            .unwrap()
            .iter()
            .map(|j| j.job_id.as_str())
            .collect::<Vec<_>>(),
        vec!["now", "next"]
    );
    assert_eq!(scheduler.running(), 2);
    assert!(!scheduler.complete(&Completion {
        job_id: "now".into(),
        wanted_key: "stale".into(),
        placement_epoch: 1
    }));
    assert!(scheduler.complete(&Completion {
        job_id: "next".into(),
        wanted_key: "next".into(),
        placement_epoch: 1
    }));
    scheduler.set_paused(true);
    assert!(scheduler.dispatch(&mut fake).unwrap().is_empty());
    scheduler.set_paused(false);
    scheduler.dispatch(&mut fake).unwrap();
    scheduler
        .cancel_obsolete(&BTreeSet::from(["future".into()]), &mut fake)
        .unwrap();
    assert_eq!(fake.cancelled, vec!["now"]);
}

/// A fixed sequence of commands whose stored events must not change with the storage format.
fn accept_sequence(f: &mut Fixture) {
    let (r0, k0) = f.prepare(0);
    let take = f.take(&r0, "first");
    assert!(f.adopt(0, take, &k0).accepted);
    f.prepare(1);
    f.correction(1, "text", "Beta, corrected.");
    f.prepare(1);
    f.prepare(2);
}

#[test]
fn accept_events_are_byte_identical_to_the_stored_form_before_compaction() {
    let mut f = Fixture::new(false);
    accept_sequence(&mut f);
    let events = f.authority.observe("book", 0).unwrap().events;
    assert_eq!(
        serde_json::to_string(&events).unwrap(),
        include_str!("fixtures/accept-sequence-events.json")
    );
}

/// Reads of the voice_assignment during one operation on a book of `sentences` utterances.
fn assignment_reads(sentences: usize) -> (usize, usize) {
    let mut f = Fixture::sized(false, sentences);
    let snap = f.snap();
    let assignment = snap["script"]["voice_assignment"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    f.prepare(0);
    let render_accept = f.reads.count(&assignment);
    let script = snap["accepted_artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["schema_id"] == "whisperbook.script")
        .unwrap()
        .clone();
    let grants = f.grants();
    f.reads.clear();
    f.ok(
        "accept_artifacts",
        json!({"artifacts":[script],"input_artifacts":grants}),
    );
    (render_accept, f.reads.count(&assignment))
}

#[test]
fn voice_assignment_reads_do_not_grow_with_the_number_of_utterances() {
    let small = assignment_reads(3);
    let large = assignment_reads(60);
    eprintln!("assignment reads (render accept, script accept): 3 utterances {small:?}, 60 utterances {large:?}");
    assert_eq!(small, large, "reads must not depend on the book size");
    assert!(small.0 <= 6 && small.1 <= 6, "{small:?}");
}

/// Accept one more cast_candidates artifact with a command whose id and payload the test keeps.
fn accept_extra(f: &mut Fixture, tag: u64) -> (BookCommand, CommandReceipt) {
    let extra = f.put(json!({"schema_id":"whisperbook.cast_candidates","schema_version":1,"mention_sets":[],"candidates":[{"candidate_id":format!("extra-{tag}"),"labels":[],"evidence":[]}],"base_cast":null}));
    let command = BookCommand {
        command_id: format!("extra-{tag}"),
        book_id: "book".into(),
        expected_revision: f.snap()["revision"].as_u64().unwrap(),
        command_type: "accept_artifacts".into(),
        payload: json!({"artifacts":[extra],"input_artifacts":f.grants()}),
    };
    let receipt = f.authority.command(command.clone()).unwrap();
    assert!(receipt.accepted);
    (command, receipt)
}

fn stored_rows(f: &Fixture) -> (Vec<String>, Vec<String>) {
    let conn = rusqlite::Connection::open(f.dir.path().join("book.db")).unwrap();
    let column = |sql: &str| {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect::<Vec<_>>()
    };
    (
        column("SELECT event FROM book_events ORDER BY cursor"),
        column("SELECT receipt FROM receipts ORDER BY rowid"),
    )
}

#[test]
fn replaying_an_early_accept_returns_the_list_it_returned_then_not_the_current_one() {
    let mut f = Fixture::new(false);
    let mut first = vec![];
    for tag in 0..4 {
        // The receipt the host got the first time.
        let (command, receipt) = accept_extra(&mut f, tag);
        first.push((command, serde_json::to_value(receipt).unwrap()));
    }
    let lengths = first
        .iter()
        .map(|(_, r)| r["result"]["accepted_artifacts"].as_array().unwrap().len())
        .collect::<Vec<_>>();
    assert!(lengths.windows(2).all(|w| w[0] + 1 == w[1]), "{lengths:?}");
    let current = f.snap()["accepted_artifacts"].as_array().unwrap().len();
    assert!(lengths[0] < current);
    // The stored rows hold a length, not a list.
    let (events, receipts) = stored_rows(&f);
    assert!(events.iter().any(|e| e.contains("$prefix")));
    assert!(receipts.iter().any(|r| r.contains("$prefix")));
    let mut reopened =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    for (command, expected) in &first {
        let again = serde_json::to_value(reopened.command(command.clone()).unwrap()).unwrap();
        assert_eq!(&again, expected);
        assert_eq!(
            serde_json::to_string(&again).unwrap(),
            serde_json::to_string(expected).unwrap()
        );
    }
}

#[test]
fn rows_written_with_the_full_list_are_read_back_unchanged() {
    let mut f = Fixture::new(false);
    let (early, _) = accept_extra(&mut f, 0);
    accept_extra(&mut f, 1);
    let expected_events =
        serde_json::to_string(&f.authority.observe("book", 0).unwrap().events).unwrap();
    let expected_receipt =
        serde_json::to_value(f.authority.command(early.clone()).unwrap()).unwrap();
    // Rewrite every row the way earlier versions wrote it: the full list.
    let events: Vec<Value> = serde_json::from_str(&expected_events).unwrap();
    {
        let conn = rusqlite::Connection::open(f.dir.path().join("book.db")).unwrap();
        for event in &events {
            conn.execute(
                "UPDATE book_events SET event=?1 WHERE cursor=?2",
                rusqlite::params![event.to_string(), event["cursor"].as_i64().unwrap()],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE receipts SET receipt=?1 WHERE command_id=?2",
            rusqlite::params![expected_receipt.to_string(), early.command_id],
        )
        .unwrap();
    }
    let (rows, receipts) = stored_rows(&f);
    assert!(!rows.iter().any(|e| e.contains("$prefix")));
    assert!(!receipts
        .iter()
        .any(|r| r.contains("$prefix") && r.contains("extra-0")));
    let mut reopened =
        Conductor::open_with_store(f.dir.path().join("book.db"), f.store.clone()).unwrap();
    assert_eq!(
        serde_json::to_string(&reopened.observe("book", 0).unwrap().events).unwrap(),
        expected_events
    );
    assert_eq!(
        serde_json::to_value(reopened.command(early).unwrap()).unwrap(),
        expected_receipt
    );
}
