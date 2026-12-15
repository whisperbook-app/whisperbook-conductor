//! Pure chapter script planner for Contracts v2.0.
//!
//! Produces v2 `whisperbook.script` artifacts with:
//! - native per-block & inline language splitting,
//! - unmerged utterance 0 (for <5s TTFA) + 400-byte merging + 4096-byte auto-split,
//! - context-aware `pause_after_ms` (ADR 0025: 150 / 250 / 450 / 800 / 850 / 1000 ms),
//! - optional `pronunciations` attachment,
//! - chapter-local block indexing (`O(chapter_blocks)`).

use crate::{
    artifact::{key, ArtifactRef, ARTIFACT_SCHEMA_VERSION},
    language::{block_runs, split_by_language},
    passages::{merge_pieces, split_oversized_range, MergedPassage, SpanPiece},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextRange {
    pub start: usize,
    pub end: usize,
}

impl TextRange {
    pub fn slice<'a>(&self, text: &'a str) -> Result<&'a str> {
        if self.start > self.end
            || self.end > text.len()
            || !text.is_char_boundary(self.start)
            || !text.is_char_boundary(self.end)
        {
            return Err(Error::domain(
                "invalid_range",
                format!(
                    "range {}..{} invalid for text length {}",
                    self.start,
                    self.end,
                    text.len()
                ),
            ));
        }
        Ok(&text[self.start..self.end])
    }
}

/// Context-aware pause duration after an utterance (ADR 0025).
/// - Rapid dialogue turn (two distinct character speakers in same block): `150 ms`
/// - Same-block narration/dialogue continuation: `250 ms`
/// - Paragraph break (different block): `450 ms`
/// - Blockquote / verse paragraph transition: `800 ms`
/// - Heading transition (after or before heading): `850 ms`
/// - Scene break divider (`***`, `---`) or end of chapter: `1000 ms`
pub fn compute_pause_after_ms(curr: &MergedPassage, next: Option<&MergedPassage>) -> u64 {
    let trimmed = curr.text.trim();
    if is_scene_break(trimmed) {
        return 1000;
    }
    let Some(next) = next else {
        return 1000;
    };
    if curr.block_role == "heading" || next.block_role == "heading" {
        return 850;
    }
    if curr.block_id != next.block_id {
        if matches!(curr.block_role.as_str(), "blockquote" | "verse")
            || matches!(next.block_role.as_str(), "blockquote" | "verse")
        {
            return 800;
        }
        return 450;
    }
    // Same block: rapid dialogue turn vs narration/dialogue transition.
    if curr.speaker_kind == "candidate"
        && next.speaker_kind == "candidate"
        && curr.candidate_id != next.candidate_id
    {
        return 150;
    }
    250
}

fn is_scene_break(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| matches!(c, '*' | '-' | '—' | '–' | '~' | '#' | ' ' | '\t'))
        && trimmed.chars().any(|c| !c.is_whitespace())
}

pub struct PlanInput<'a> {
    pub reading_ref: &'a ArtifactRef,
    pub reading: &'a Value,
    pub segmentation_ref: &'a ArtifactRef,
    pub segmentation: &'a Value,
    pub attribution_ref: &'a ArtifactRef,
    pub attribution: &'a Value,
    pub voice_assignment_ref: &'a ArtifactRef,
    pub voice_assignment: &'a Value,
    pub accepted_cast: Option<&'a Value>,
    pub pronunciations_ref: Option<&'a ArtifactRef>,
    pub constraints: Option<&'a Value>,
}

#[derive(Debug, Clone)]
pub struct PlannedChapter {
    pub chapter_id: String,
    pub utterances: Vec<Value>,
}

/// Plan the complete canonical v2 utterance sequence of one chapter.
pub fn plan_chapter(input: &PlanInput<'_>) -> Result<PlannedChapter> {
    let chapter_id = str_field(input.segmentation, "chapter_id")?;
    let book_lang = str_field(input.reading, "language")?;

    // Check attribution binds the segmentation and voice_assignment binds cast_candidates.
    let attr_seg: ArtifactRef = serde_json::from_value(input.attribution["segmentation"].clone())?;
    if &attr_seg != input.segmentation_ref {
        return Err(Error::domain(
            "dependency_mismatch",
            "attribution does not reference segmentation",
        ));
    }
    let attr_cast: ArtifactRef =
        serde_json::from_value(input.attribution["cast_candidates"].clone())?;
    let va_cast: ArtifactRef =
        serde_json::from_value(input.voice_assignment["cast_candidates"].clone())?;
    if attr_cast != va_cast {
        return Err(Error::domain(
            "dependency_mismatch",
            "voice_assignment does not bind attribution cast_candidates",
        ));
    }

    // Chapter-local block lookup: index only blocks listed by the target chapter.
    let chapter = arr_field(input.reading, "chapters")?
        .iter()
        .find(|c| c["chapter_id"] == chapter_id)
        .ok_or_else(|| Error::domain("unknown_chapter", format!("missing chapter {chapter_id}")))?;
    let chapter_block_ids: Vec<&str> = arr_field(chapter, "block_ids")?
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| Error::domain("invalid_artifact", "block_id must be string"))
        })
        .collect::<Result<_>>()?;
    let chapter_block_set: HashSet<&str> = chapter_block_ids.iter().copied().collect();
    let block_order: HashMap<&str, usize> = chapter_block_ids
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect();

    let mut blocks: HashMap<&str, &Value> = HashMap::with_capacity(chapter_block_set.len());
    for block in arr_field(input.reading, "blocks")? {
        let id = str_field(block, "block_id")?;
        if chapter_block_set.contains(id) && blocks.insert(id, block).is_some() {
            return Err(Error::domain("invalid_artifact", "duplicate reading block"));
        }
    }

    // Build speaker attributions by span_id.
    let mut attributed: HashMap<&str, &Value> = HashMap::new();
    for item in arr_field(input.attribution, "decisions")? {
        let span_id = str_field(item, "span_id")?;
        if attributed.insert(span_id, item).is_some() {
            return Err(Error::domain(
                "invalid_artifact",
                format!("duplicate attribution for span {span_id}"),
            ));
        }
    }

    // Build voice assignment lookup (candidate_id -> voice_id) + narrator voice.
    let narrator_voice = str_field(input.voice_assignment, "narrator_voice_id")?;
    let mut candidate_voices: HashMap<&str, &str> = HashMap::new();
    for item in arr_field(input.voice_assignment, "assignments")? {
        if item["speaker_kind"] == "candidate" {
            let cid = str_field(item, "candidate_id")?;
            let vid = str_field(item, "voice_id")?;
            candidate_voices.insert(cid, vid);
        }
    }

    // Optional accepted_cast voice overrides (candidate_id -> logical_character_id -> voice_id).
    let mut cast_voice_overrides: HashMap<String, String> = HashMap::new();
    if let Some(cast) = input.accepted_cast {
        let mut char_voices: HashMap<&str, &str> = HashMap::new();
        for ch in arr_field(cast, "characters")? {
            if let (Some(id), Some(voice)) = (
                ch["logical_character_id"].as_str(),
                ch.get("voice_id").and_then(Value::as_str),
            ) {
                char_voices.insert(id, voice);
            }
        }
        let mut redirects: HashMap<&str, &str> = HashMap::new();
        for r in arr_field(cast, "redirects")? {
            if let (Some(from), Some(to)) = (
                r["from_logical_character_id"].as_str(),
                r["to_logical_character_id"].as_str(),
            ) {
                redirects.insert(from, to);
            }
        }
        for b in arr_field(cast, "bindings")? {
            let matches_artifact = b
                .get("cast_candidates")
                .and_then(|v| serde_json::from_value::<ArtifactRef>(v.clone()).ok())
                .is_none_or(|r| r == va_cast);
            if !matches_artifact {
                continue;
            }
            if let (Some(cid), Some(mut lcid)) = (
                b["candidate_id"].as_str(),
                b["logical_character_id"].as_str(),
            ) {
                for _ in 0..=redirects.len() {
                    if let Some(&next) = redirects.get(lcid) {
                        lcid = next;
                    } else {
                        break;
                    }
                }
                if let Some(&voice) = char_voices.get(lcid) {
                    cast_voice_overrides.insert(cid.to_owned(), voice.to_owned());
                }
            }
        }
    }

    // Optional span constraints (speaker/voice/inclusion overrides).
    let mut speaker_overrides: HashMap<&str, &str> = HashMap::new();
    let mut voice_overrides: HashMap<&str, &str> = HashMap::new();
    let mut excluded_spans: HashSet<&str> = HashSet::new();
    if let Some(constraints) = input.constraints {
        for c in arr_field(constraints, "corrections")? {
            let target = str_field(c, "logical_target_id")?;
            let kind = str_field(c, "kind")?;
            let value = str_field(c, "value")?;
            match kind {
                "speaker" => {
                    speaker_overrides.insert(target, value);
                }
                "voice" => {
                    voice_overrides.insert(target, value);
                }
                "inclusion" if matches!(value, "skip" | "false") => {
                    excluded_spans.insert(target);
                }
                _ => {}
            }
        }
    }

    // Collect and validate spans in reading order.
    let mut spans: Vec<(&Value, usize, TextRange)> = Vec::new();
    let mut seen_span_ids = BTreeSet::new();
    let mut ranges_by_block: BTreeMap<&str, Vec<TextRange>> = BTreeMap::new();
    for span in arr_field(input.segmentation, "spans")? {
        let span_id = str_field(span, "span_id")?;
        if !seen_span_ids.insert(span_id) {
            return Err(Error::domain("invalid_artifact", "duplicate span_id"));
        }
        let block_id = str_field(span, "block_id")?;
        let Some(&b_order) = block_order.get(block_id) else {
            return Err(Error::domain(
                "invalid_artifact",
                format!("span block {block_id} is outside chapter {chapter_id}"),
            ));
        };
        let block = blocks
            .get(block_id)
            .ok_or_else(|| Error::domain("invalid_artifact", "missing block in reading_book"))?;
        let range: TextRange = serde_json::from_value(span["range"].clone())?;
        let text = str_field(block, "text")?;
        range.slice(text)?;
        ranges_by_block
            .entry(block_id)
            .or_default()
            .push(range.clone());
        spans.push((span, b_order, range));
    }

    for list in ranges_by_block.values_mut() {
        list.sort_by_key(|r| r.start);
        for pair in list.windows(2) {
            if pair[0].end > pair[1].start {
                return Err(Error::domain(
                    "invalid_artifact",
                    "overlapping spans in segmentation",
                ));
            }
        }
    }
    spans.sort_by_key(|(_, b_order, range)| (*b_order, range.start));

    // Precompute language runs per block in this chapter.
    let mut block_lang_runs = HashMap::with_capacity(blocks.len());
    for (&id, &block) in &blocks {
        block_lang_runs.insert(id, block_runs(book_lang, block)?);
    }

    let mut pieces: Vec<SpanPiece> = Vec::new();
    for (span, _, range) in spans {
        let span_id = str_field(span, "span_id")?;
        if excluded_spans.contains(span_id) {
            continue;
        }
        let block_id = str_field(span, "block_id")?;
        let block = blocks[block_id];
        let block_role = block["role"].as_str().unwrap_or("narration");
        let block_text = str_field(block, "text")?;
        if range.slice(block_text)?.trim().is_empty() {
            continue;
        }

        let (speaker_kind, candidate_id) = if let Some(&spk) = speaker_overrides.get(span_id) {
            if matches!(spk, "narrator" | "unknown") {
                (spk.to_owned(), None)
            } else {
                ("candidate".to_owned(), Some(spk.to_owned()))
            }
        } else if let Some(attr) = attributed.get(span_id) {
            let kind = str_field(attr, "speaker_kind")?.to_owned();
            let cid = attr
                .get("candidate_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            (kind, cid)
        } else {
            ("narrator".to_owned(), None)
        };

        let voice_id = if let Some(&v) = voice_overrides.get(span_id) {
            v.to_owned()
        } else if speaker_kind == "candidate" {
            let cid = candidate_id
                .as_deref()
                .ok_or_else(|| Error::domain("invalid_artifact", "candidate speaker missing id"))?;
            cast_voice_overrides
                .get(cid)
                .cloned()
                .or_else(|| candidate_voices.get(cid).map(|v| (*v).to_owned()))
                .unwrap_or_else(|| narrator_voice.to_owned())
        } else {
            narrator_voice.to_owned()
        };

        // Split by language boundaries first, then auto-split any span > 4096 bytes.
        let runs = &block_lang_runs[block_id];
        for lang_run in split_by_language(&range, runs) {
            for sub in split_oversized_range(block_text, &lang_run.range) {
                pieces.push(SpanPiece {
                    block_id: block_id.to_owned(),
                    block_role: block_role.to_owned(),
                    range: sub,
                    speaker_kind: speaker_kind.clone(),
                    candidate_id: candidate_id.clone(),
                    voice_id: voice_id.clone(),
                    language: lang_run.language.clone(),
                });
            }
        }
    }

    let merged = merge_pieces(pieces, |id| blocks.get(id).and_then(|b| b["text"].as_str()));

    let mut utterances = Vec::with_capacity(merged.len());
    for (idx, passage) in merged.iter().enumerate() {
        let pause_after_ms = compute_pause_after_ms(passage, merged.get(idx + 1));
        let uid_digest = key(&json!({
            "chapter_id": chapter_id,
            "block_id": passage.block_id,
            "range": passage.range,
        }))?;
        let utterance_id = format!("utt-{}", &uid_digest[..16]);
        let mut item = json!({
            "utterance_id": utterance_id,
            "block_id": passage.block_id,
            "range": passage.range,
            "text": passage.text,
            "speaker_kind": passage.speaker_kind,
            "voice_id": passage.voice_id,
            "pause_after_ms": pause_after_ms,
            "language": passage.language,
        });
        if passage.speaker_kind == "candidate" {
            if let Some(cid) = &passage.candidate_id {
                item["candidate_id"] = json!(cid);
            }
        }
        utterances.push(item);
    }

    Ok(PlannedChapter {
        chapter_id: chapter_id.to_owned(),
        utterances,
    })
}

/// Build a complete v2 `whisperbook.script` JSON artifact from a `PlannedChapter` (or subset).
pub fn build_script_doc(input: &PlanInput<'_>, chapter_id: &str, utterances: Vec<Value>) -> Value {
    let mut doc = json!({
        "schema_id": "whisperbook.script",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "reading_book": input.reading_ref,
        "segmentation": input.segmentation_ref,
        "attribution": input.attribution_ref,
        "voice_assignment": input.voice_assignment_ref,
        "chapter_id": chapter_id,
        "utterances": utterances,
    });
    if let Some(p) = input.pronunciations_ref {
        doc["pronunciations"] = json!(p);
    }
    doc
}

/// Plan a full chapter v2 `whisperbook.script`.
pub fn plan(input: &PlanInput<'_>) -> Result<Value> {
    let planned = plan_chapter(input)?;
    Ok(build_script_doc(
        input,
        &planned.chapter_id,
        planned.utterances,
    ))
}

fn str_field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing string field {name}")))
}

fn arr_field<'a>(value: &'a Value, name: &str) -> Result<&'a Vec<Value>> {
    value[name]
        .as_array()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing array field {name}")))
}
