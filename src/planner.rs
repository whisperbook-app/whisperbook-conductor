//! Pure semantic planning: no processors, stores, clocks or model assumptions.
use crate::{artifact::ArtifactRef, Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

// Window planning (src/window_plan.rs) yields the sequence of `plan_with` and
// reaches the pure slice and language rules through this module alone.
pub use crate::{
    analysis::slice_binds,
    language::{block_runs, split_by_language, LanguageRun},
};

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
/// Negotiated conductor.plan semantics, from the request's required features.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanFeatures {
    /// `cast.chapter_slice.v1`: accept version-2 segmentation and attribution.
    pub chapter_slice: bool,
    /// `reading.block_language.v1`: accept reading_book v2, emit Script v2.
    pub block_language: bool,
    /// `conductor.passages.v1`: one utterance per passage (src/passages.rs).
    pub passages: bool,
}
impl PlanFeatures {
    pub fn from_required(features: &[String]) -> Self {
        let has = |token: &str| features.iter().any(|f| f == token);
        Self {
            chapter_slice: has(crate::analysis::CHAPTER_SLICE_FEATURE),
            block_language: has(crate::language::BLOCK_LANGUAGE_FEATURE),
            passages: has(crate::passages::PASSAGES_FEATURE),
        }
    }
}
/// One span, or one language part of a span, before rows are grouped into passages.
struct Planned<'a> {
    position: usize,
    span_id: &'a str,
    block: &'a str,
    range: TextRange,
    kind: &'a str,
    candidate: Option<&'a str>,
    voice: &'a str,
    pause: u32,
    language: Option<String>,
}
impl Planned<'_> {
    fn row(&self) -> crate::passages::Row<'_> {
        crate::passages::Row {
            position: self.position,
            range: &self.range,
            kind: self.kind,
            candidate: self.candidate,
            voice: self.voice,
            language: self.language.as_deref(),
        }
    }
}
/// Version-1 planning, exactly as before any feature existed.
pub fn plan(
    payload: &PlanPayload,
    reading: &Value,
    segmentation: &Value,
    attribution: &Value,
    voices: &Value,
) -> Result<Value> {
    plan_with(
        payload,
        reading,
        segmentation,
        attribution,
        voices,
        PlanFeatures::default(),
    )
}
pub fn plan_with(
    payload: &PlanPayload,
    reading: &Value,
    segmentation: &Value,
    attribution: &Value,
    voices: &Value,
    features: PlanFeatures,
) -> Result<Value> {
    for (doc, name, v2) in [
        (reading, "reading_book", features.block_language),
        (segmentation, "segmentation", features.chapter_slice),
        (attribution, "attribution", features.chapter_slice),
        (voices, "voice_assignment", false),
    ] {
        if doc["schema_id"] != format!("whisperbook.{name}")
            || !(doc["schema_version"] == 1 || v2 && doc["schema_version"] == 2)
        {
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
    // Version 1 binds the whole reading_book; version 2 binds the chapter slice,
    // which must be exactly the projection of this reading_book's chapter.
    let check_basis = |doc: &Value| -> Result<()> {
        if doc["schema_version"] != 2 {
            return check_ref(doc, "reading_book", &payload.reading_book);
        }
        if doc.get("reading_book").is_some()
            || !crate::analysis::slice_binds(
                reading,
                string(segmentation, "chapter_id")?,
                &doc["chapter_slice"],
            )?
        {
            return Err(Error::domain(
                "stale_analysis",
                "chapter_slice is not the projection of this reading_book's chapter",
            ));
        }
        Ok(())
    };
    check_basis(segmentation)?;
    check_basis(attribution)?;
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
    let mut runs = BTreeMap::new();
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
        if !features.block_language {
            ordered.push(Planned {
                position,
                span_id,
                block,
                range,
                kind,
                candidate,
                voice,
                pause: 250,
                language: None,
            });
            continue;
        }
        // One utterance per language run. A span without a boundary keeps its
        // version-1 identity; parts keep the span's pause only at its end.
        if !runs.contains_key(block) {
            let source = array(reading, "blocks")?
                .iter()
                .find(|b| b["block_id"] == block)
                .ok_or_else(|| Error::domain("invalid_artifact", "span block missing"))?;
            let book_language = string(reading, "language")?;
            runs.insert(block, crate::language::block_runs(book_language, source)?);
        }
        let parts = crate::language::split_by_language(&range, &runs[block]);
        let last = parts.len().saturating_sub(1);
        for (index, part) in parts.into_iter().enumerate() {
            ordered.push(Planned {
                position,
                span_id,
                block,
                range: part.range,
                kind,
                candidate,
                voice,
                pause: if index == last { 250 } else { 0 },
                language: Some(part.language),
            });
        }
    }
    if decisions.len() != span_ids.len() {
        return Err(Error::domain(
            "invalid_artifact",
            "attribution contains an unknown span",
        ));
    }
    ordered.sort_by_key(|p| (p.position, p.range.start));
    for pair in ordered.windows(2) {
        if pair[0].position == pair[1].position && pair[0].range.end > pair[1].range.start {
            return Err(Error::domain("invalid_range", "overlapping utterances"));
        }
    }
    // Under conductor.passages.v1, one utterance per passage: one speaker's consecutive rows
    // in a block (src/passages.rs). Without it, one per row.
    let rows: Vec<_> = ordered.iter().map(Planned::row).collect();
    let mut utterances = Vec::new();
    for group in crate::passages::grouped(&rows, features.passages) {
        let members = &ordered[group];
        let (first, last) = (&members[0], &members[members.len() - 1]);
        let range = TextRange {
            start: first.range.start,
            end: last.range.end,
        };
        let mut spans: Vec<&str> = members.iter().map(|m| m.span_id).collect();
        spans.dedup();
        let id = crate::passages::passage_id(chapter_id, first.block, &spans, &range)?;
        let mut utterance = json!({"utterance_id":id,"block_id":first.block,"range":range,"text":range.slice(blocks[first.block])?,"speaker_kind":first.kind,"voice_id":first.voice,"pause_after_ms":last.pause});
        if let Some(candidate) = first.candidate {
            utterance["candidate_id"] = json!(candidate);
        }
        if let Some(language) = &first.language {
            utterance["language"] = json!(language);
        }
        utterances.push(utterance);
    }
    let mut script = json!({"schema_id":"whisperbook.script","schema_version":if features.block_language {2} else {1},"reading_book":payload.reading_book,"segmentation":payload.segmentation,"attribution":payload.attribution,"voice_assignment":payload.voice_assignment,"chapter_id":chapter_id,"utterances":utterances});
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
