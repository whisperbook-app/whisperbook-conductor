//! Pure semantic planning: no processors, stores, clocks or model assumptions.
use crate::{
    artifact::{key, ArtifactRef},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TextRange {
    pub start: usize,
    pub end: usize,
}
impl TextRange {
    pub fn slice<'a>(&self, text: &'a str) -> Result<&'a str> {
        text.get(self.start..self.end).ok_or_else(|| {
            Error::domain(
                "invalid_range",
                "range must be ordered UTF-8 byte boundaries",
            )
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanPayload {
    pub reading_book: ArtifactRef,
    pub segmentation: ArtifactRef,
    pub attribution: ArtifactRef,
    pub voice_assignment: ArtifactRef,
    #[serde(default)]
    pub accepted_cast: Option<ArtifactRef>,
    #[serde(default)]
    pub pronunciations: Option<ArtifactRef>,
    #[serde(default)]
    pub constraints: Option<ArtifactRef>,
    #[serde(default)]
    pub context: Option<Vec<ArtifactRef>>,
}
fn array<'a>(v: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    v[field]
        .as_array()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing {field} array")))
}
fn string<'a>(v: &'a Value, field: &str) -> Result<&'a str> {
    v[field]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing {field} string")))
}
pub fn plan(
    payload: &PlanPayload,
    reading: &Value,
    segmentation: &Value,
    attribution: &Value,
    voices: &Value,
) -> Result<Value> {
    for (doc, name) in [
        (reading, "reading_book"),
        (segmentation, "segmentation"),
        (attribution, "attribution"),
        (voices, "voice_assignment"),
    ] {
        if doc["schema_id"] != format!("whisperbook.{name}") || doc["schema_version"] != 1 {
            return Err(Error::domain(
                "invalid_artifact",
                format!("expected {name} v1"),
            ));
        }
    }
    let check_ref = |doc: &Value, field: &str, expected: &ArtifactRef| -> Result<()> {
        if doc[field] != serde_json::to_value(expected)? {
            return Err(Error::domain(
                "dependency_mismatch",
                format!("{field} does not bind requested artifact"),
            ));
        }
        Ok(())
    };
    check_ref(segmentation, "reading_book", &payload.reading_book)?;
    check_ref(attribution, "reading_book", &payload.reading_book)?;
    check_ref(attribution, "segmentation", &payload.segmentation)?;
    if attribution["cast_candidates"] != voices["cast_candidates"] {
        return Err(Error::domain(
            "dependency_mismatch",
            "cast proposal differs",
        ));
    }
    let chapter_id = string(segmentation, "chapter_id")?;
    let chapter = array(reading, "chapters")?
        .iter()
        .find(|c| c["chapter_id"] == chapter_id)
        .ok_or_else(|| Error::domain("invalid_artifact", "chapter not present in reading book"))?;
    let order: BTreeMap<String, usize> = array(chapter, "block_ids")?
        .iter()
        .enumerate()
        .map(|(i, b)| {
            b.as_str()
                .map(|s| (s.into(), i))
                .ok_or_else(|| Error::domain("invalid_artifact", "block_id must be string"))
        })
        .collect::<Result<_>>()?;
    let mut blocks = BTreeMap::new();
    for block in array(reading, "blocks")? {
        let id = string(block, "block_id")?;
        if blocks.insert(id, string(block, "text")?).is_some() {
            return Err(Error::domain("invalid_artifact", "duplicate block id"));
        }
    }
    let mut decisions = BTreeMap::new();
    for decision in array(attribution, "decisions")? {
        let span = string(decision, "span_id")?;
        if decisions.insert(span, decision).is_some() {
            return Err(Error::domain("invalid_artifact", "duplicate attribution"));
        }
    }
    let mut assignments = BTreeMap::new();
    for assignment in array(voices, "assignments")? {
        let kind = string(assignment, "speaker_kind")?;
        if kind == "candidate" {
            let candidate = string(assignment, "candidate_id")?;
            if assignments
                .insert(candidate, string(assignment, "voice_id")?)
                .is_some()
            {
                return Err(Error::domain(
                    "invalid_artifact",
                    "duplicate voice assignment",
                ));
            }
        } else if kind != "narrator" && kind != "unknown" {
            return Err(Error::domain("invalid_artifact", "unknown speaker kind"));
        }
    }
    let narrator = string(voices, "narrator_voice_id")?;
    let mut ordered = vec![];
    let mut span_ids = BTreeSet::new();
    for span in array(segmentation, "spans")? {
        let block = string(span, "block_id")?;
        let span_id = string(span, "span_id")?;
        if !span_ids.insert(span_id) {
            return Err(Error::domain("invalid_artifact", "duplicate span id"));
        }
        let position = *order
            .get(block)
            .ok_or_else(|| Error::domain("invalid_artifact", "span is outside chapter"))?;
        let text = blocks
            .get(block)
            .ok_or_else(|| Error::domain("invalid_artifact", "span block missing"))?;
        let range: TextRange = serde_json::from_value(span["range"].clone())?;
        let snippet = range.slice(text)?;
        if snippet.is_empty() {
            return Err(Error::domain("invalid_range", "empty utterance"));
        }
        if span["kind"] != "narration" && span["kind"] != "dialogue" {
            return Err(Error::domain("invalid_artifact", "invalid span kind"));
        }
        let decision = decisions
            .get(span_id)
            .ok_or_else(|| Error::domain("incomplete_attribution", span_id))?;
        let kind = string(decision, "speaker_kind")?;
        let candidate = if kind == "candidate" {
            Some(string(decision, "candidate_id")?)
        } else {
            None
        };
        let voice = match kind {
            "candidate" => *assignments
                .get(candidate.unwrap())
                .ok_or_else(|| Error::domain("missing_voice", candidate.unwrap()))?,
            "narrator" | "unknown" => narrator,
            _ => return Err(Error::domain("invalid_artifact", "invalid speaker kind")),
        };
        let id = key(&json!({"chapter":chapter_id,"span":span_id,"block":block,"range":range}))?;
        let mut utterance = json!({"utterance_id":format!("u-{}",&id[..24]),"block_id":block,"range":range,"text":snippet,"speaker_kind":kind,"voice_id":voice,"pause_after_ms":250});
        if let Some(candidate) = candidate {
            utterance["candidate_id"] = json!(candidate);
        }
        ordered.push((position, range.start, range.end, utterance));
    }
    if decisions.len() != span_ids.len() {
        return Err(Error::domain(
            "invalid_artifact",
            "attribution contains an unknown span",
        ));
    }
    ordered.sort_by_key(|(p, s, _, _)| (*p, *s));
    for pair in ordered.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].2 > pair[1].1 {
            return Err(Error::domain("invalid_range", "overlapping utterances"));
        }
    }
    let mut script = json!({"schema_id":"whisperbook.script","schema_version":1,"reading_book":payload.reading_book,"segmentation":payload.segmentation,"attribution":payload.attribution,"voice_assignment":payload.voice_assignment,"chapter_id":chapter_id,"utterances":ordered.into_iter().map(|(_,_,_,u)|u).collect::<Vec<_>>()});
    for (field, value) in [
        ("accepted_cast", &payload.accepted_cast),
        ("pronunciations", &payload.pronunciations),
        ("constraints", &payload.constraints),
    ] {
        if let Some(value) = value {
            script[field] = serde_json::to_value(value)?;
        }
    }
    if let Some(context) = &payload.context {
        script["context"] = serde_json::to_value(context)?;
    }
    Ok(script)
}
