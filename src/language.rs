//! Pure language decisions for feature `reading.block_language.v1`: effective
//! language runs of a reading block, span splitting at language boundaries and
//! the book-voice language policy. No store, clock or database.
use crate::{
    capabilities::{language_matches, Capabilities},
    planner::TextRange,
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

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

/// Apply accepted text replacements to one reading block, keeping its languages
/// (docs/payloads.md, `conformance/language-projection.json`). `edits` are
/// `(original range, replacement)` on original positions, ascending and
/// non-overlapping. Unedited bytes keep their language; replacement text takes
/// the effective language of the last byte it replaces, and an insertion that
/// of the byte that follows it, or the block language at the end of the block.
/// The result is written canonically: adjacent same-language runs merge, a
/// range equal to the block language is dropped and an empty list is removed.
/// A block without language fields only has its text replaced.
pub fn project_block(
    book_language: &str,
    block: &Value,
    edits: &[(TextRange, String)],
) -> Result<Value> {
    let text = block["text"]
        .as_str()
        .ok_or_else(|| invalid("reading block text must be a string"))?;
    let block_language = block["language"].as_str().unwrap_or(book_language);
    let runs = block_runs(book_language, block)?;
    let language_at = |pos: usize| -> String {
        runs.iter()
            .find(|r| r.range.start <= pos && pos < r.range.end)
            .map_or(block_language, |r| r.language.as_str())
            .to_owned()
    };
    // (byte length, language) pieces of the projected text, in order.
    let mut pieces: Vec<(usize, String)> = vec![];
    let mut projected = String::with_capacity(text.len());
    let mut cursor = 0;
    let keep = |pieces: &mut Vec<(usize, String)>, range: TextRange| {
        for part in split_by_language(&range, &runs) {
            pieces.push((part.range.end - part.range.start, part.language));
        }
    };
    for (range, replacement) in edits {
        if range.start < cursor || range.slice(text).is_err() {
            return Err(invalid(
                "text edits must be ascending, non-overlapping character ranges",
            ));
        }
        keep(
            &mut pieces,
            TextRange {
                start: cursor,
                end: range.start,
            },
        );
        projected.push_str(&text[cursor..range.start]);
        let language = if range.end > range.start {
            language_at(range.end - 1)
        } else if range.start < text.len() {
            language_at(range.start)
        } else {
            block_language.to_owned()
        };
        pieces.push((replacement.len(), language));
        projected.push_str(replacement);
        cursor = range.end;
    }
    keep(
        &mut pieces,
        TextRange {
            start: cursor,
            end: text.len(),
        },
    );
    projected.push_str(&text[cursor..]);
    let mut ranges = vec![];
    let mut offset = 0;
    let mut run: Option<(usize, usize, String)> = None;
    for (length, language) in pieces.into_iter().filter(|(length, _)| *length > 0) {
        run = match run {
            Some((start, end, current)) if current == language => {
                Some((start, end + length, current))
            }
            other => {
                if let Some(done) = other {
                    ranges.push(done);
                }
                Some((offset, offset + length, language))
            }
        };
        offset += length;
    }
    ranges.extend(run);
    let ranges = ranges
        .into_iter()
        .filter(|(_, _, language)| language != block_language)
        .map(
            |(start, end, language)| json!({"range":{"start":start,"end":end},"language":language}),
        )
        .collect::<Vec<_>>();
    let mut out = block.clone();
    let object = out
        .as_object_mut()
        .ok_or_else(|| invalid("reading block must be an object"))?;
    object.insert("text".into(), Value::String(projected));
    if ranges.is_empty() {
        object.remove("language_ranges");
    } else {
        object.insert("language_ranges".into(), Value::Array(ranges));
    }
    Ok(out)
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

/// When the book voice cannot speak a passage's language, the Conductor reads
/// it in the book language: `read_as` exists only under a `supported` policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAs {
    pub book_language: String,
    pub voice_languages: Vec<String>,
}
impl ReadAs {
    /// The render language to set for a text language, if it differs.
    pub fn read_as(&self, text_language: &str) -> Option<&str> {
        (!language_matches(text_language, &self.voice_languages))
            .then_some(self.book_language.as_str())
    }
}

/// The Script version 2 utterance `read_as` an effective Script carries: the
/// book language when the voice does not advertise the utterance language.
pub fn utterance_read_as<'a>(
    script: &Value,
    utterance: &Value,
    rule: Option<&'a ReadAs>,
) -> Option<&'a str> {
    if script["schema_version"] != 2 {
        return None;
    }
    rule.and_then(|rule| rule.read_as(utterance["language"].as_str()?))
}

/// The render language a voice is asked to speak for one Script utterance:
/// for Script version 2 `read_as` when the rule sets it, else the utterance
/// language; for version 1 the voice-library language already in `binding`.
pub fn utterance_binding(
    mut binding: Value,
    script: &Value,
    script_utterance_id: &str,
    rule: Option<&ReadAs>,
) -> Result<Value> {
    if script["schema_version"] == 2 {
        let utterance = script["utterances"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|u| u["utterance_id"] == script_utterance_id)
            })
            .filter(|u| u["language"].is_string())
            .ok_or_else(|| Error::domain("invalid_script", "version 2 utterance needs language"))?;
        let language = utterance_read_as(script, utterance, rule)
            .or(utterance["language"].as_str())
            .unwrap_or_default();
        binding["language"] = Value::String(language.into());
    }
    Ok(binding)
}

/// Outcome of the book-voice language policy (docs/conductor-api.md#voice-languages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoicePolicyStatus {
    /// The book language is advertised; other passages are read as it.
    Supported,
    /// The book language itself is not advertised; voice work is withheld.
    Unsupported,
    /// No matching capabilities are recorded; nothing is withheld or read_as.
    Unverified,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceLanguagePolicy {
    pub status: VoicePolicyStatus,
    pub book_language: String,
    pub text_languages: Vec<String>,
    pub voice_languages: Option<Vec<String>>,
    pub missing_languages: Vec<String>,
    pub read_as_by_chapter: BTreeMap<String, u64>,
}
impl VoiceLanguagePolicy {
    pub fn blocks_voice_work(&self) -> bool {
        self.status == VoicePolicyStatus::Unsupported
    }
    pub fn read_as_rule(&self) -> Option<ReadAs> {
        match (&self.status, &self.voice_languages) {
            (VoicePolicyStatus::Supported, Some(languages)) => Some(ReadAs {
                book_language: self.book_language.clone(),
                voice_languages: languages.clone(),
            }),
            _ => None,
        }
    }
}

/// The languages the pinned voice profile speaks, from a recorded `describe`
/// document: the pinned entry's `languages`, else its operation's, for both
/// voice.prepare and voice.synthesize (tags kept in voice.prepare's spelling).
/// None when the document does not advertise the pinned profile on both.
pub fn voice_languages(capabilities: &Value, voice_profile: &Value) -> Option<Vec<String>> {
    let caps = Capabilities::parse(capabilities).ok()?;
    if caps.adapter_id != voice_profile["adapter_id"].as_str()?
        || caps.adapter_version != voice_profile["adapter_version"].as_str()?
    {
        return None;
    }
    let speaks = |operation: &str| -> Option<Vec<String>> {
        let op = caps.operation(operation)?;
        Some(op.entry_languages(op.entry(voice_profile)?).to_vec())
    };
    let synthesize = speaks("voice.synthesize")?;
    let languages = speaks("voice.prepare")?
        .into_iter()
        .filter(|l| language_matches(l, &synthesize))
        .collect::<BTreeSet<_>>();
    Some(languages.into_iter().collect())
}

/// Book-voice language policy. The engine stays fixed per book: without
/// recorded languages it is `unverified`; when they lack the book language it
/// is `unsupported` (no fallback); otherwise `supported`, and every Script
/// version 2 utterance in a language the voice lacks is read in the book
/// language, counted per chapter with an accepted Script.
pub fn voice_language_policy(
    reading: &Value,
    voice_languages: Option<&[String]>,
    scripts: &BTreeMap<String, Value>,
) -> Result<VoiceLanguagePolicy> {
    book_language(reading)?;
    voice_language_policy_of(reading, &book_languages(reading)?, voice_languages, scripts)
}

/// `voice_language_policy` of a reading whose `book_languages` are known:
/// `reading` is read for its book language only.
pub fn voice_language_policy_of(
    reading: &Value,
    text_languages: &BTreeSet<String>,
    voice_languages: Option<&[String]>,
    scripts: &BTreeMap<String, Value>,
) -> Result<VoiceLanguagePolicy> {
    let book_language = book_language(reading)?.to_owned();
    let mut policy = VoiceLanguagePolicy {
        status: VoicePolicyStatus::Unverified,
        book_language: book_language.clone(),
        text_languages: text_languages.iter().cloned().collect(),
        voice_languages: voice_languages.map(<[String]>::to_vec),
        missing_languages: vec![],
        read_as_by_chapter: BTreeMap::new(),
    };
    let Some(languages) = voice_languages else {
        return Ok(policy);
    };
    if !language_matches(&book_language, languages) {
        policy.status = VoicePolicyStatus::Unsupported;
        policy.missing_languages = vec![book_language];
        return Ok(policy);
    }
    policy.status = VoicePolicyStatus::Supported;
    let rule = policy.read_as_rule();
    for (chapter, script) in scripts {
        let count = script["utterances"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|u| utterance_read_as(script, u, rule.as_ref()).is_some())
            .count();
        policy
            .read_as_by_chapter
            .insert(chapter.clone(), count as u64);
    }
    Ok(policy)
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
        let reading = json!({"schema_version":2,"language":"fr","blocks":[{"text":"a"},{"text":"b","language":"en"}]});
        let script = json!({"schema_version":2,"utterances":[{"language":"fr"},{"language":"en"},{"language":"EN"}]});
        let v1_script = json!({"schema_version":1,"utterances":[{}]});
        let scripts = BTreeMap::from([("c1".to_owned(), script), ("c2".to_owned(), v1_script)]);
        let langs = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        use VoicePolicyStatus::*;
        type Case = (
            Option<Vec<String>>,
            VoicePolicyStatus,
            Vec<&'static str>,
            Vec<(&'static str, u64)>,
        );
        let cases: Vec<Case> = vec![
            (None, Unverified, vec![], vec![]),
            (
                Some(langs(&["en", "fr"])),
                Supported,
                vec![],
                vec![("c1", 0), ("c2", 0)],
            ),
            // The book language is enough: other passages are read in it.
            (
                Some(langs(&["fr"])),
                Supported,
                vec![],
                vec![("c1", 2), ("c2", 0)],
            ),
            (
                Some(langs(&["FR"])),
                Supported,
                vec![],
                vec![("c1", 2), ("c2", 0)],
            ),
            // Without the book language there is no fallback.
            (Some(langs(&["en"])), Unsupported, vec!["fr"], vec![]),
            (Some(langs(&["fr-FR"])), Unsupported, vec!["fr"], vec![]),
            (Some(vec![]), Unsupported, vec!["fr"], vec![]),
        ];
        for (voice, status, missing, read_as) in cases {
            let policy = voice_language_policy(&reading, voice.as_deref(), &scripts).unwrap();
            assert_eq!(policy.status, status, "{voice:?}");
            assert_eq!(policy.book_language, "fr");
            assert_eq!(policy.text_languages, ["en", "fr"]);
            assert_eq!(policy.missing_languages, missing, "{voice:?}");
            assert_eq!(
                policy
                    .read_as_by_chapter
                    .iter()
                    .map(|(c, n)| (c.as_str(), *n))
                    .collect::<Vec<_>>(),
                read_as,
                "{voice:?}"
            );
            assert_eq!(policy.blocks_voice_work(), status == Unsupported);
            assert_eq!(policy.read_as_rule().is_some(), status == Supported);
        }
    }

    #[test]
    fn voice_languages_come_from_the_pinned_entry() {
        let entry = |id: &str, languages: Option<&[&str]>| {
            let mut e = json!({"profile_id":id,"adapter_id":"voice","adapter_version":"1.1.0","model_assets":[],"settings":{}});
            if let Some(l) = languages {
                e["languages"] = json!(l);
            }
            e
        };
        let op = |id: &str, languages: &[&str], entries: Vec<Value>| json!({"operation_id":id,"operation_versions":[1],"input_schema_versions":[],"output_schema_versions":[],"features":[],"languages":languages,"media_types":[],"profiles":entries});
        let caps = |prepare: Value, synthesize: Value| json!({"wire_version":"1.2.0","adapter_id":"voice","adapter_version":"1.1.0","diagnostic":false,"operations":[prepare,synthesize]});
        let pinned = |id: &str| json!({"profile_id":id,"adapter_id":"voice","adapter_version":"1.1.0","model_assets":[],"settings":{}});
        let both = caps(
            op(
                "voice.prepare",
                &["en", "fr"],
                vec![entry("multi", None), entry("piper-fr", Some(&["fr"]))],
            ),
            op(
                "voice.synthesize",
                &["en", "fr"],
                vec![entry("multi", None), entry("piper-fr", Some(&["fr"]))],
            ),
        );
        assert_eq!(
            voice_languages(&both, &pinned("multi")).unwrap(),
            ["en", "fr"]
        );
        // The union over engines no longer hides a French-only profile.
        assert_eq!(voice_languages(&both, &pinned("piper-fr")).unwrap(), ["fr"]);
        assert_eq!(voice_languages(&both, &pinned("absent")), None);
        let mut other_version = pinned("multi");
        other_version["adapter_version"] = json!("1.0.0");
        assert_eq!(voice_languages(&both, &other_version), None);
        // Both operations must speak it.
        let narrow = caps(
            op("voice.prepare", &["en", "fr"], vec![entry("multi", None)]),
            op("voice.synthesize", &["fr"], vec![entry("multi", None)]),
        );
        assert_eq!(voice_languages(&narrow, &pinned("multi")).unwrap(), ["fr"]);
        assert_eq!(
            voice_languages(&json!({"operations":[]}), &pinned("multi")),
            None
        );
    }

    #[test]
    fn projected_block_keeps_unedited_languages() {
        let mixed = json!({"text":"ab « Hi » cd","language_ranges":[{"range":{"start":3,"end":11},"language":"en"}]});
        // A version-1 block only has its text replaced.
        let plain = project_block(
            "fr",
            &json!({"block_id":"b","text":"abc"}),
            &[(r(1, 2), "XY".into())],
        )
        .unwrap();
        assert_eq!(plain, json!({"block_id":"b","text":"aXYc"}));
        let shifted = project_block("fr", &mixed, &[(r(0, 2), "a".into())]).unwrap();
        assert_eq!(
            shifted["language_ranges"],
            json!([{"range":{"start":2,"end":10},"language":"en"}])
        );
        assert!(project_block(
            "fr",
            &mixed,
            &[(r(2, 4), "x".into()), (r(3, 5), "y".into())]
        )
        .is_err());
    }

    #[test]
    fn utterance_binding_follows_script_version_and_read_as() {
        let binding = json!({"engine_id":"e","language":"fr"});
        let v1 = json!({"schema_version":1,"utterances":[{"utterance_id":"u1"}]});
        let rule = ReadAs {
            book_language: "fr".into(),
            voice_languages: vec!["fr".into()],
        };
        assert_eq!(
            utterance_binding(binding.clone(), &v1, "u1", Some(&rule)).unwrap()["language"],
            "fr"
        );
        let v2 = json!({"schema_version":2,"utterances":[{"utterance_id":"u1","language":"en"}]});
        assert_eq!(
            utterance_binding(binding.clone(), &v2, "u1", None).unwrap()["language"],
            "en"
        );
        assert_eq!(
            utterance_binding(json!({"language":"de"}), &v2, "u1", Some(&rule)).unwrap()
                ["language"],
            "fr"
        );
        assert!(utterance_binding(binding, &v2, "u2", None).is_err());
    }
}
