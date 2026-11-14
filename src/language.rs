//! Pure language decisions for feature `reading.block_language.v1`: effective
//! language runs of a reading block, span splitting at language boundaries and
//! the book-voice language policy. No store, clock or database.
use crate::{planner::TextRange, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

pub const BLOCK_LANGUAGE_FEATURE: &str = "reading.block_language.v1";

fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_artifact", message)
}

/// A nonempty byte range of one block whose effective language is `language`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageRun {
    pub range: TextRange,
    pub language: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LanguageRange {
    range: TextRange,
    language: String,
}

/// Effective language runs covering a reading block's whole text, in byte order.
/// Validates the reading_book version 2 rules: nonempty, ascending,
/// non-overlapping ranges on character boundaries, and no redundant tag (a block
/// language equal to the book language, a range language equal to its block
/// language, or an empty `language_ranges`). Adjacent runs never share a language.
pub fn block_runs(book_language: &str, block: &Value) -> Result<Vec<LanguageRun>> {
    let text = block["text"]
        .as_str()
        .ok_or_else(|| invalid("reading block text must be a string"))?;
    let block_language = match block.get("language") {
        None => book_language,
        Some(value) => {
            let language = value
                .as_str()
                .filter(|l| !l.is_empty())
                .ok_or_else(|| invalid("block language must be a nonempty string"))?;
            if language == book_language {
                return Err(invalid(
                    "block language equal to the book language is redundant",
                ));
            }
            language
        }
    };
    let ranges: Vec<LanguageRange> = match block.get("language_ranges") {
        None => vec![],
        Some(value) => serde_json::from_value(value.clone())?,
    };
    if block.get("language_ranges").is_some() && ranges.is_empty() {
        return Err(invalid("empty language_ranges is redundant"));
    }
    let mut runs: Vec<LanguageRun> = vec![];
    let mut push = |range: TextRange, language: &str| {
        if range.start == range.end {
            return;
        }
        match runs.last_mut() {
            Some(last) if last.language == language && last.range.end == range.start => {
                last.range.end = range.end;
            }
            _ => runs.push(LanguageRun {
                range,
                language: language.into(),
            }),
        }
    };
    let mut cursor = 0;
    for item in &ranges {
        let range = &item.range;
        if range.start < cursor
            || range.start >= range.end
            || range.end > text.len()
            || !text.is_char_boundary(range.start)
            || !text.is_char_boundary(range.end)
        {
            return Err(invalid(
                "language ranges must be nonempty, ascending, non-overlapping character ranges of the block",
            ));
        }
        if item.language.is_empty() || item.language == block_language {
            return Err(invalid(
                "a language range must name a language other than its block's",
            ));
        }
        push(
            TextRange {
                start: cursor,
                end: range.start,
            },
            block_language,
        );
        push(range.clone(), &item.language);
        cursor = range.end;
    }
    push(
        TextRange {
            start: cursor,
            end: text.len(),
        },
        block_language,
    );
    Ok(runs)
}

/// Split one byte range at every language boundary. The parts are ordered,
/// contiguous and nonempty, so their bytes concatenate to exactly `range`.
pub fn split_by_language(range: &TextRange, runs: &[LanguageRun]) -> Vec<LanguageRun> {
    runs.iter()
        .filter_map(|run| {
            let start = range.start.max(run.range.start);
            let end = range.end.min(run.range.end);
            (start < end).then(|| LanguageRun {
                range: TextRange { start, end },
                language: run.language.clone(),
            })
        })
        .collect()
}

/// Version gate and full language validation of an accepted reading_book.
/// Version 1 forbids block language fields; version 2 validates every block.
pub fn validate_reading(reading: &Value) -> Result<()> {
    let blocks = reading["blocks"]
        .as_array()
        .ok_or_else(|| invalid("missing reading blocks"))?;
    match reading["schema_version"].as_u64() {
        Some(1) => {
            if blocks
                .iter()
                .any(|b| b.get("language").is_some() || b.get("language_ranges").is_some())
            {
                return Err(invalid("reading_book version 1 cannot tag block languages"));
            }
            Ok(())
        }
        Some(2) => {
            let book = book_language(reading)?;
            for block in blocks {
                block_runs(book, block)?;
            }
            Ok(())
        }
        _ => Err(invalid("expected reading_book version 1 or 2")),
    }
}

/// Keep a projected block's language ranges consistent with replaced text.
/// `edits` are ascending, non-overlapping `(original range, replacement byte
/// length)`. Unedited bytes keep their language; a replacement strictly inside a
/// tagged range keeps that range's language; a range endpoint inside an edit
/// moves to the edit's start. Emptied ranges are dropped, and an emptied list is
/// removed (an empty `language_ranges` is redundant).
pub fn project_ranges(block: &mut Value, edits: &[(TextRange, usize)]) {
    let Some(ranges) = block
        .get("language_ranges")
        .and_then(Value::as_array)
        .cloned()
    else {
        return;
    };
    let map = |pos: u64| -> u64 {
        let pos = pos as usize;
        let mut delta: i128 = 0;
        for (edit, replacement) in edits {
            if pos <= edit.start {
                break;
            }
            if pos < edit.end {
                return (edit.start as i128 + delta) as u64;
            }
            delta += *replacement as i128 - (edit.end - edit.start) as i128;
        }
        (pos as i128 + delta) as u64
    };
    let projected = ranges
        .into_iter()
        .filter_map(|mut item| {
            let start = map(item["range"]["start"].as_u64()?);
            let end = map(item["range"]["end"].as_u64()?);
            item["range"] = serde_json::json!({"start":start,"end":end});
            (start < end).then_some(item)
        })
        .collect::<Vec<_>>();
    let object = block.as_object_mut().expect("block is an object");
    if projected.is_empty() {
        object.remove("language_ranges");
    } else {
        object.insert("language_ranges".into(), Value::Array(projected));
    }
}

fn book_language(reading: &Value) -> Result<&str> {
    reading["language"]
        .as_str()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| invalid("reading book language must be a nonempty string"))
}

/// Every language spoken anywhere in the reading: the book language plus each
/// block and in-block language tag. A version-1 reading has only its book
/// language (none if a legacy accepted reading lacks it).
pub fn book_languages(reading: &Value) -> Result<BTreeSet<String>> {
    if reading["schema_version"] != 2 {
        return Ok(reading["language"]
            .as_str()
            .map(str::to_owned)
            .into_iter()
            .collect());
    }
    let book = book_language(reading)?;
    let mut languages = BTreeSet::from([book.to_owned()]);
    for block in reading["blocks"]
        .as_array()
        .ok_or_else(|| invalid("missing reading blocks"))?
    {
        for run in block_runs(book, block)? {
            languages.insert(run.language);
        }
    }
    Ok(languages)
}

/// The single effective language of `range` in `block`, or None when the range
/// straddles a language boundary.
pub fn range_language(
    book_language: &str,
    block: &Value,
    range: &TextRange,
) -> Result<Option<String>> {
    let parts = split_by_language(range, &block_runs(book_language, block)?);
    Ok(match parts.as_slice() {
        [only] if only.range == *range => Some(only.language.clone()),
        _ => None,
    })
}

/// A Script version 2 utterance must carry the one effective language of its
/// range in the reading it binds. Version 1 utterances carry none.
pub fn check_script_utterance(reading: &Value, script: &Value, utterance: &Value) -> Result<()> {
    if script["schema_version"] != 2 {
        return Ok(());
    }
    let block = reading["blocks"]
        .as_array()
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|b| b["block_id"] == utterance["block_id"])
        })
        .ok_or_else(|| Error::domain("invalid_script", "unknown block"))?;
    let range: TextRange = serde_json::from_value(utterance["range"].clone())?;
    let expected = range_language(book_language(reading)?, block, &range)?;
    if expected.is_none() || utterance["language"].as_str() != expected.as_deref() {
        return Err(Error::domain(
            "invalid_script",
            "utterance language is not the single effective language of its reading range",
        ));
    }
    Ok(())
}

/// The language a voice is asked to speak for one Script utterance: the Script
/// version 2 utterance language, otherwise the voice-library language already in
/// `binding`.
pub fn utterance_binding(
    mut binding: Value,
    script: &Value,
    script_utterance_id: &str,
) -> Result<Value> {
    if script["schema_version"] == 2 {
        let language = script["utterances"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|u| u["utterance_id"] == script_utterance_id)
            })
            .and_then(|u| u["language"].as_str())
            .ok_or_else(|| Error::domain("invalid_script", "version 2 utterance needs language"))?;
        binding["language"] = Value::String(language.into());
    }
    Ok(binding)
}

/// Outcome of the book-voice language policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoicePolicyStatus {
    /// The voice adapter advertises every language present in the book.
    Supported,
    /// At least one language present in the book is not advertised; voice work is withheld.
    Unsupported,
    /// No capabilities of the pinned voice adapter are known; nothing is withheld.
    Unverified,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceLanguagePolicy {
    pub status: VoicePolicyStatus,
    pub book_languages: Vec<String>,
    pub advertised_languages: Option<Vec<String>>,
    pub missing_languages: Vec<String>,
}
impl VoiceLanguagePolicy {
    pub fn blocks_voice_work(&self) -> bool {
        self.status == VoicePolicyStatus::Unsupported
    }
}

/// Book-voice language policy. The engine stays fixed per book, so the pinned
/// voice adapter must advertise every language present in the book for both
/// `voice.prepare` and `voice.synthesize`. Tags compare as BCP 47 tags (ASCII
/// case-insensitive) with no prefix fallback: the contract defines none, and a
/// fallback would be exactly the silent substitution the protocol forbids.
pub fn voice_language_policy(
    book_languages: &BTreeSet<String>,
    voice_profile: &Value,
    capabilities: Option<&Value>,
) -> VoiceLanguagePolicy {
    let book: Vec<String> = book_languages.iter().cloned().collect();
    let unverified = || VoiceLanguagePolicy {
        status: VoicePolicyStatus::Unverified,
        book_languages: book.clone(),
        advertised_languages: None,
        missing_languages: vec![],
    };
    let Some(capabilities) = capabilities else {
        return unverified();
    };
    if capabilities["adapter_id"] != voice_profile["adapter_id"] {
        return unverified();
    }
    let advertised = |operation: &str| -> BTreeSet<String> {
        capabilities["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["operation_id"] == operation)
            .flat_map(|o| o["languages"].as_array().into_iter().flatten())
            .filter_map(|l| l.as_str().map(|l| l.to_ascii_lowercase()))
            .collect()
    };
    let common: BTreeSet<String> = advertised("voice.prepare")
        .intersection(&advertised("voice.synthesize"))
        .cloned()
        .collect();
    let missing: Vec<String> = book
        .iter()
        .filter(|l| !common.contains(&l.to_ascii_lowercase()))
        .cloned()
        .collect();
    VoiceLanguagePolicy {
        status: if missing.is_empty() {
            VoicePolicyStatus::Supported
        } else {
            VoicePolicyStatus::Unsupported
        },
        book_languages: book,
        advertised_languages: Some(common.into_iter().collect()),
        missing_languages: missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(start: usize, end: usize) -> TextRange {
        TextRange { start, end }
    }
    fn run(start: usize, end: usize, language: &str) -> LanguageRun {
        LanguageRun {
            range: r(start, end),
            language: language.into(),
        }
    }
    // « Good evening, Madam » is bytes 0..25 of this 43-byte block.
    const MIXED: &str = "« Good evening, Madam », dit l’inconnu.";

    #[test]
    fn block_runs_table() {
        let cases: Vec<(Value, std::result::Result<Vec<LanguageRun>, &str>)> = vec![
            (json!({"text":"Bonjour."}), Ok(vec![run(0, 8, "fr")])),
            (json!({"text":""}), Ok(vec![])),
            (
                json!({"text":"Hello.","language":"en"}),
                Ok(vec![run(0, 6, "en")]),
            ),
            (
                json!({"text":MIXED,"language_ranges":[{"range":{"start":0,"end":25},"language":"en"}]}),
                Ok(vec![run(0, 25, "en"), run(25, 43, "fr")]),
            ),
            (
                json!({"text":"ab cd ef","language_ranges":[{"range":{"start":3,"end":5},"language":"en"}]}),
                Ok(vec![run(0, 3, "fr"), run(3, 5, "en"), run(5, 8, "fr")]),
            ),
            // Adjacent same-language ranges merge into one run.
            (
                json!({"text":"abcd","language_ranges":[{"range":{"start":0,"end":2},"language":"en"},{"range":{"start":2,"end":4},"language":"en"}]}),
                Ok(vec![run(0, 4, "en")]),
            ),
            (
                json!({"text":"Hello world","language":"en","language_ranges":[{"range":{"start":6,"end":11},"language":"fr"}]}),
                Ok(vec![run(0, 6, "en"), run(6, 11, "fr")]),
            ),
            (json!({"text":"x","language":"fr"}), Err("redundant block")),
            (
                json!({"text":"x","language":""}),
                Err("empty block language"),
            ),
            (
                json!({"text":"x","language_ranges":[]}),
                Err("empty ranges"),
            ),
            (
                json!({"text":"abc","language_ranges":[{"range":{"start":0,"end":1},"language":"fr"}]}),
                Err("redundant range"),
            ),
            (
                json!({"text":"abc","language_ranges":[{"range":{"start":1,"end":1},"language":"en"}]}),
                Err("empty range"),
            ),
            (
                json!({"text":"abc","language_ranges":[{"range":{"start":0,"end":4},"language":"en"}]}),
                Err("out of bounds"),
            ),
            (
                json!({"text":"abcd","language_ranges":[{"range":{"start":2,"end":4},"language":"en"},{"range":{"start":0,"end":1},"language":"de"}]}),
                Err("descending"),
            ),
            (
                json!({"text":"abcd","language_ranges":[{"range":{"start":0,"end":3},"language":"en"},{"range":{"start":2,"end":4},"language":"de"}]}),
                Err("overlap"),
            ),
            (
                json!({"text":"é","language_ranges":[{"range":{"start":0,"end":1},"language":"en"}]}),
                Err("inside a character"),
            ),
            (
                json!({"text":"abc","language_ranges":[{"range":{"start":0,"end":1},"language":"en","extra":1}]}),
                Err("unknown field"),
            ),
        ];
        for (block, expected) in cases {
            match (block_runs("fr", &block), expected) {
                (Ok(actual), Ok(expected)) => assert_eq!(actual, expected, "{block}"),
                (Err(_), Err(_)) => {}
                (actual, expected) => panic!("{block}: {actual:?} vs {expected:?}"),
            }
        }
    }

    #[test]
    fn splitting_preserves_every_byte_in_order() {
        let block = json!({"text":"ab « Hi there » cd é fin","language_ranges":[{"range":{"start":3,"end":17},"language":"en"},{"range":{"start":21,"end":23},"language":"de"}]});
        let text = block["text"].as_str().unwrap();
        let runs = block_runs("fr", &block).unwrap();
        let mut boundaries = BTreeSet::new();
        for i in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
            boundaries.insert(i);
        }
        // Every span on character boundaries, including spans crossing 0, 1 or 2 boundaries.
        for &start in &boundaries {
            for &end in boundaries.iter().filter(|e| **e > start) {
                let span = r(start, end);
                let parts = split_by_language(&span, &runs);
                let joined: String = parts
                    .iter()
                    .map(|p| &text[p.range.start..p.range.end])
                    .collect();
                assert_eq!(joined, &text[start..end]);
                assert_eq!(parts.first().unwrap().range.start, start);
                assert_eq!(parts.last().unwrap().range.end, end);
                for pair in parts.windows(2) {
                    assert_eq!(pair[0].range.end, pair[1].range.start);
                    assert_ne!(pair[0].language, pair[1].language);
                }
                assert_eq!(
                    range_language("fr", &block, &span).unwrap().is_some(),
                    parts.len() == 1
                );
            }
        }
        let parts = split_by_language(&r(0, text.len()), &runs);
        assert_eq!(
            parts
                .iter()
                .map(|p| p.language.as_str())
                .collect::<Vec<_>>(),
            ["fr", "en", "fr", "de", "fr"]
        );
    }

    #[test]
    fn book_languages_and_version_gate() {
        let v2 = json!({"schema_version":2,"language":"fr","blocks":[{"text":"a"},{"text":"b","language":"en"},{"text":"cd","language_ranges":[{"range":{"start":0,"end":1},"language":"de"}]}]});
        assert_eq!(
            book_languages(&v2).unwrap().into_iter().collect::<Vec<_>>(),
            ["de", "en", "fr"]
        );
        validate_reading(&v2).unwrap();
        let mut v1 = v2.clone();
        v1["schema_version"] = json!(1);
        assert!(validate_reading(&v1).is_err());
        v1["blocks"] = json!([{"text":"a"}]);
        validate_reading(&v1).unwrap();
        v1["schema_version"] = json!(3);
        assert!(validate_reading(&v1).is_err());
    }

    #[test]
    fn voice_language_policy_table() {
        let profile = json!({"adapter_id":"whisperbook-voice"});
        let caps = |prepare: &[&str], synthesize: &[&str]| {
            json!({"adapter_id":"whisperbook-voice","operations":[
                {"operation_id":"voice.prepare","languages":prepare},
                {"operation_id":"voice.synthesize","languages":synthesize}]})
        };
        let langs = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        let cases = [
            (langs(&["fr"]), None, VoicePolicyStatus::Unverified, vec![]),
            (
                langs(&["en", "fr"]),
                Some(caps(&["en", "fr"], &["en", "fr"])),
                VoicePolicyStatus::Supported,
                vec![],
            ),
            (
                langs(&["en", "fr"]),
                Some(caps(&["fr"], &["en", "fr"])),
                VoicePolicyStatus::Unsupported,
                vec!["en"],
            ),
            (
                langs(&["en", "fr"]),
                Some(caps(&["en", "fr"], &["fr"])),
                VoicePolicyStatus::Unsupported,
                vec!["en"],
            ),
            (
                langs(&["fr-FR"]),
                Some(caps(&["FR-fr"], &["fr-fr"])),
                VoicePolicyStatus::Supported,
                vec![],
            ),
            // No prefix fallback in either direction.
            (
                langs(&["fr"]),
                Some(caps(&["fr-FR"], &["fr-FR"])),
                VoicePolicyStatus::Unsupported,
                vec!["fr"],
            ),
            (
                langs(&["en-GB"]),
                Some(caps(&["en"], &["en"])),
                VoicePolicyStatus::Unsupported,
                vec!["en-GB"],
            ),
            (
                langs(&["fr"]),
                Some(json!({"adapter_id":"other-voice","operations":[]})),
                VoicePolicyStatus::Unverified,
                vec![],
            ),
        ];
        for (book, capabilities, status, missing) in cases {
            let policy = voice_language_policy(&book, &profile, capabilities.as_ref());
            assert_eq!(policy.status, status, "{book:?} {capabilities:?}");
            assert_eq!(policy.missing_languages, missing);
            assert_eq!(
                policy.blocks_voice_work(),
                status == VoicePolicyStatus::Unsupported
            );
        }
    }

    #[test]
    fn projected_language_ranges_follow_replaced_text() {
        let ranges = |list: &[(usize, usize)]| {
            json!(list
                .iter()
                .map(|(s, e)| json!({"range":{"start":s,"end":e},"language":"en"}))
                .collect::<Vec<_>>())
        };
        type Spans = &'static [(usize, usize)];
        /// (ranges, edits, expected ranges or None when removed)
        type Case = (Spans, Vec<(TextRange, usize)>, Option<Spans>);
        let cases: Vec<Case> = vec![
            (&[(0, 25)], vec![(r(16, 21), 6)], Some(&[(0, 26)])), // inside: keeps language
            (&[(10, 20)], vec![(r(0, 4), 1)], Some(&[(7, 17)])),  // before: shifts
            (&[(0, 10)], vec![(r(12, 14), 9)], Some(&[(0, 10)])), // after: unchanged
            (
                &[(0, 10), (12, 20)],
                vec![(r(8, 14), 3)],
                Some(&[(0, 8), (8, 17)]),
            ),
            (&[(4, 6)], vec![(r(2, 8), 1)], None), // swallowed by the edit
            (
                &[(0, 5), (10, 15)],
                vec![(r(1, 2), 0), (r(11, 12), 3)],
                Some(&[(0, 4), (9, 16)]),
            ),
        ];
        for (before, edits, expected) in cases {
            let mut block = json!({"text":"x","language_ranges":ranges(before)});
            project_ranges(&mut block, &edits);
            match expected {
                Some(after) => assert_eq!(block["language_ranges"], ranges(after), "{before:?}"),
                None => assert!(block.get("language_ranges").is_none(), "{before:?}"),
            }
        }
        let mut untagged = json!({"text":"x"});
        project_ranges(&mut untagged, &[(r(0, 1), 3)]);
        assert_eq!(untagged, json!({"text":"x"}));
    }

    #[test]
    fn utterance_binding_follows_script_version() {
        let binding = json!({"engine_id":"e","language":"fr"});
        let v1 = json!({"schema_version":1,"utterances":[{"utterance_id":"u1"}]});
        assert_eq!(
            utterance_binding(binding.clone(), &v1, "u1").unwrap()["language"],
            "fr"
        );
        let v2 = json!({"schema_version":2,"utterances":[{"utterance_id":"u1","language":"en"}]});
        assert_eq!(
            utterance_binding(binding.clone(), &v2, "u1").unwrap()["language"],
            "en"
        );
        assert!(utterance_binding(binding, &v2, "u2").is_err());
    }
}
