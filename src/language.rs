//! Pure language decisions for Contracts v2.0 (native per-block languages & voice policy).

use crate::{
    artifact::ARTIFACT_SCHEMA_VERSION,
    capabilities::{language_matches, Capabilities},
    planner::TextRange,
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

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

/// Split one byte range at every language boundary.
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

/// Full language validation of an accepted v2 `reading_book`.
pub fn validate_reading(reading: &Value) -> Result<()> {
    if reading["schema_version"].as_u64() != Some(u64::from(ARTIFACT_SCHEMA_VERSION)) {
        return Err(invalid("expected reading_book version 2"));
    }
    let blocks = reading["blocks"]
        .as_array()
        .ok_or_else(|| invalid("missing reading blocks"))?;
    let book = book_language(reading)?;
    for block in blocks {
        block_runs(book, block)?;
    }
    Ok(())
}

/// Apply accepted text replacements to one reading block while preserving language tags.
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

/// Every language spoken anywhere in the v2 reading.
pub fn book_languages(reading: &Value) -> Result<BTreeSet<String>> {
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

/// The single effective language of `range` in `block`, or None when crossing a boundary.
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

/// A v2 Script utterance must carry the single effective language of its reading range.
pub fn check_script_utterance(reading: &Value, _script: &Value, utterance: &Value) -> Result<()> {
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

/// Fallback rule reading unsupported foreign passages in the book language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAs {
    pub book_language: String,
    pub voice_languages: Vec<String>,
}

impl ReadAs {
    pub fn read_as(&self, text_language: &str) -> Option<&str> {
        (!language_matches(text_language, &self.voice_languages))
            .then_some(self.book_language.as_str())
    }
}

pub fn utterance_read_as<'a>(
    _script: &Value,
    utterance: &Value,
    rule: Option<&'a ReadAs>,
) -> Option<&'a str> {
    rule.and_then(|rule| rule.read_as(utterance["language"].as_str()?))
}

pub fn utterance_binding(
    mut binding: Value,
    script: &Value,
    script_utterance_id: &str,
    rule: Option<&ReadAs>,
) -> Result<Value> {
    let utterance = script["utterances"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|u| u["utterance_id"] == script_utterance_id)
        })
        .filter(|u| u["language"].is_string())
        .ok_or_else(|| Error::domain("invalid_script", "v2 utterance needs language"))?;
    let language = utterance_read_as(script, utterance, rule)
        .or(utterance["language"].as_str())
        .unwrap_or_default();
    binding["language"] = Value::String(language.into());
    Ok(binding)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoicePolicyStatus {
    Supported,
    Unsupported,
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

/// Languages spoken by the pinned v2 voice profile across `voice.render` or
/// (`voice.prepare` + `voice.synthesize`).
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
    if let (Some(prepare), Some(synthesize)) = (speaks("voice.prepare"), speaks("voice.synthesize"))
    {
        let languages = prepare
            .into_iter()
            .filter(|l| language_matches(l, &synthesize))
            .collect::<BTreeSet<_>>();
        return Some(languages.into_iter().collect());
    }
    speaks("voice.render")
}

/// Whether the recorded capabilities advertise single-trip `voice.render` for the pinned profile.
pub fn supports_voice_render(capabilities: &Value, voice_profile: &Value) -> bool {
    let Ok(caps) = Capabilities::parse(capabilities) else {
        return false;
    };
    if Some(caps.adapter_id.as_str()) != voice_profile["adapter_id"].as_str()
        || Some(caps.adapter_version.as_str()) != voice_profile["adapter_version"].as_str()
    {
        return false;
    }
    caps.operation("voice.render")
        .is_some_and(|op| op.entry(voice_profile).is_some())
}

pub fn voice_language_policy(
    reading: &Value,
    voice_languages: Option<&[String]>,
    scripts: &BTreeMap<String, Value>,
) -> Result<VoiceLanguagePolicy> {
    book_language(reading)?;
    voice_language_policy_of(reading, &book_languages(reading)?, voice_languages, scripts)
}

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
