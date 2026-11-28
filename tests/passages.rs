//! Passages through both planners: one speaker's consecutive spans in a block are one utterance.
use serde_json::{json, Value};
use whisperbook_conductor::{
    artifact::{key, reference},
    passages::passage_id,
    planner::{self, PlanFeatures, TextRange},
    window_plan::{plan_window, plan_window_with, PlanWindowPayload},
};

struct Book {
    payload: PlanWindowPayload,
    reading: Value,
    segmentation: Value,
    attribution: Value,
    voices: Value,
}

/// One block "b" of chapter "chapter", made of `parts` (text, span kind, speaker), where the
/// speaker is "narrator", "unknown" or a candidate id. `language_ranges` makes it a version-2
/// reading book in French with those English ranges.
fn book(parts: &[(&str, &str, &str)], language_ranges: Option<Value>) -> Book {
    let text: String = parts.iter().map(|p| p.0).collect();
    let mut block = json!({"block_id":"b","text":text});
    let version = if let Some(ranges) = language_ranges {
        block["language_ranges"] = ranges;
        2
    } else {
        1
    };
    let reading = json!({"schema_id":"whisperbook.reading_book","schema_version":version,
        "language":"fr","chapters":[{"chapter_id":"chapter","title":"One","block_ids":["b"]}],
        "blocks":[block]});
    let reading_ref = reference(&reading).unwrap();
    let mut offset = 0;
    let mut spans = vec![];
    let mut decisions = vec![];
    for (i, (text, kind, speaker)) in parts.iter().enumerate() {
        let start = offset;
        offset += text.len();
        spans.push(json!({"span_id":format!("span-{i}"),"block_id":"b",
            "range":{"start":start,"end":offset},"kind":kind}));
        decisions.push(match *speaker {
            "narrator" | "unknown" => json!({"span_id":format!("span-{i}"),"speaker_kind":speaker}),
            candidate => json!({"span_id":format!("span-{i}"),"speaker_kind":"candidate",
                "candidate_id":candidate}),
        });
    }
    let segmentation = json!({"schema_id":"whisperbook.segmentation","schema_version":1,
        "reading_book":reading_ref,"chapter_id":"chapter","spans":spans});
    let cast =
        reference(&json!({"schema_id":"whisperbook.cast_candidates","schema_version":1})).unwrap();
    let attribution = json!({"schema_id":"whisperbook.attribution","schema_version":1,
        "reading_book":reading_ref,"segmentation":reference(&segmentation).unwrap(),
        "cast_candidates":cast,"decisions":decisions});
    let voices = json!({"schema_id":"whisperbook.voice_assignment","schema_version":1,
        "cast_candidates":cast,"narrator_voice_id":"narrator-global",
        "assignments":[{"speaker_kind":"candidate","candidate_id":"alice","voice_id":"alice-global"}]});
    let payload = serde_json::from_value(json!({"reading_book":reading_ref,
        "segmentation":reference(&segmentation).unwrap(),"attribution":reference(&attribution).unwrap(),
        "voice_assignment":reference(&voices).unwrap(),"start_ordinal":0}))
    .unwrap();
    Book {
        payload,
        reading,
        segmentation,
        attribution,
        voices,
    }
}

impl Book {
    /// conductor.plan over the same inputs.
    fn plan(&self) -> Value {
        let mut p = serde_json::to_value(&self.payload).unwrap();
        for field in ["start_ordinal", "max_utterances", "max_script_bytes"] {
            p.as_object_mut().unwrap().remove(field);
        }
        let features = PlanFeatures {
            block_language: self.reading["schema_version"] == 2,
            passages: true,
            ..PlanFeatures::default()
        };
        planner::plan_with(
            &serde_json::from_value(p).unwrap(),
            &self.reading,
            &self.segmentation,
            &self.attribution,
            &self.voices,
            features,
        )
        .unwrap()
    }
    /// Every window of `size` utterances, from ordinal 0, followed by cursor.
    fn windows(&self, size: usize) -> (Vec<Value>, u64) {
        let mut p = self.payload.clone();
        p.max_utterances = size;
        let mut all = vec![];
        loop {
            let w = plan_window_with(
                &p,
                &self.reading,
                &self.segmentation,
                &self.attribution,
                &self.voices,
                true,
            )
            .unwrap();
            all.extend(w.script["utterances"].as_array().unwrap().clone());
            match w.next_cursor {
                Some(cursor) => {
                    p.start_ordinal = None;
                    p.cursor = Some(cursor);
                }
                None => return (all, w.total_utterances),
            }
        }
    }
}

fn texts(utterances: &[Value]) -> Vec<&str> {
    utterances
        .iter()
        .map(|u| u["text"].as_str().unwrap())
        .collect()
}

fn dialogue() -> Book {
    book(
        &[
            ("He waited. ", "narration", "narrator"),
            ("It rained. ", "narration", "narrator"),
            ("“Go,” ", "dialogue", "alice"),
            ("she said. ", "narration", "narrator"),
            ("“Now. ", "dialogue", "alice"),
            ("Please.”", "dialogue", "alice"),
        ],
        None,
    )
}

#[test]
fn conductor_plan_says_one_speakers_sentences_as_one_utterance() {
    let plan = dialogue().plan();
    let utterances = plan["utterances"].as_array().unwrap();
    assert_eq!(
        texts(utterances),
        [
            "He waited. It rained. ",
            "“Go,” ",
            "she said. ",
            "“Now. Please.”"
        ]
    );
    assert!(utterances.iter().all(|u| u["pause_after_ms"] == 250));
    let merged = TextRange { start: 0, end: 22 };
    assert_eq!(utterances[0]["range"], json!(merged));
    assert_eq!(
        utterances[0]["utterance_id"],
        passage_id("chapter", "b", &["span-0", "span-1"], &merged).unwrap()
    );
    let go = TextRange { start: 22, end: 32 }; // “ and ” are 3 bytes each
    let today = key(&json!({"chapter":"chapter","span":"span-2","block":"b","range":go})).unwrap();
    assert_eq!(utterances[1]["utterance_id"], format!("u-{}", &today[..24]));
    assert_eq!(utterances[3]["speaker_kind"], "candidate");
    assert_eq!(utterances[3]["candidate_id"], "alice");
    assert_eq!(utterances[3]["voice_id"], "alice-global");
}

#[test]
fn windows_of_every_size_join_to_the_passage_plan() {
    let b = dialogue();
    let plan = b.plan();
    for size in 1..=4 {
        let (utterances, total) = b.windows(size);
        assert_eq!(total, 4, "window size {size}");
        assert_eq!(json!(utterances), plan["utterances"], "window size {size}");
    }
}

#[test]
fn a_language_change_inside_a_span_ends_the_passage() {
    // "Hello there. " is English inside a French block; span 0 runs into the French "Il ".
    let b = book(
        &[
            ("Hello there. Il ", "narration", "narrator"),
            ("part.", "narration", "narrator"),
        ],
        Some(json!([{"range":{"start":0,"end":13},"language":"en"}])),
    );
    let plan = b.plan();
    let utterances = plan["utterances"].as_array().unwrap();
    assert_eq!(texts(utterances), ["Hello there. ", "Il part."]);
    assert_eq!(utterances[0]["language"], "en");
    assert_eq!(utterances[0]["pause_after_ms"], 0);
    assert_eq!(utterances[1]["language"], "fr");
    assert_eq!(utterances[1]["pause_after_ms"], 250);
    assert_eq!(
        utterances[1]["utterance_id"],
        passage_id(
            "chapter",
            "b",
            &["span-0", "span-1"],
            &TextRange { start: 13, end: 21 }
        )
        .unwrap()
    );
    for size in 1..=2 {
        assert_eq!(json!(b.windows(size).0), plan["utterances"]);
    }
}

#[test]
fn a_punctuation_only_piece_joins_its_speakers_sentence() {
    let b = book(
        &[
            ("“Are you an M. D. ", "dialogue", "alice"),
            ("?”", "dialogue", "alice"),
            (" I asked.", "narration", "narrator"),
        ],
        None,
    );
    let plan = b.plan();
    assert_eq!(
        texts(plan["utterances"].as_array().unwrap()),
        ["“Are you an M. D. ?”", " I asked."]
    );
}

#[test]
fn the_plan_key_names_plan_window_v2() {
    let p = dialogue().payload;
    assert_eq!(
        p.plan_key_with(true).unwrap(),
        key(&json!({"semantics":"whisperbook.conductor.plan_window.v2","inputs":p.inputs()}))
            .unwrap()
    );
    assert_eq!(
        p.plan_key().unwrap(),
        key(&json!({"semantics":"whisperbook.conductor.plan_window.v1","inputs":p.inputs()}))
            .unwrap()
    );
}

#[test]
fn without_the_feature_each_span_is_its_own_utterance() {
    let b = dialogue();
    let mut p = serde_json::to_value(&b.payload).unwrap();
    for field in ["start_ordinal", "max_utterances", "max_script_bytes"] {
        p.as_object_mut().unwrap().remove(field);
    }
    let plan = planner::plan(
        &serde_json::from_value(p).unwrap(),
        &b.reading,
        &b.segmentation,
        &b.attribution,
        &b.voices,
    )
    .unwrap();
    let utterances = plan["utterances"].as_array().unwrap();
    assert_eq!(utterances.len(), 6);
    let w = plan_window(
        &b.payload,
        &b.reading,
        &b.segmentation,
        &b.attribution,
        &b.voices,
    )
    .unwrap();
    assert_eq!(w.script["utterances"], plan["utterances"]);
    assert_eq!(w.plan_key, b.payload.plan_key().unwrap());
}
