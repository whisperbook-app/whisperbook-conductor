//! Pure stateless `conductor.plan_window` planner for Contracts v2.0.
//!
//! Emits a bounded v2 `whisperbook.script` (`<= 131,072` bytes, `<= 64` utterances)
//! and its v2 `whisperbook.script_fragment` manifest.

use crate::{
    artifact::{canonical, key, ArtifactRef, Store, ARTIFACT_SCHEMA_VERSION},
    planner::{build_script_doc, plan_chapter, PlanInput},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_WINDOW_UTTERANCES: usize = 64;
pub const MAX_SCRIPT_BYTES: usize = 131_072;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowCursor {
    pub plan_key: String,
    pub ordinal: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanWindowPayload {
    pub reading_book: ArtifactRef,
    pub segmentation: ArtifactRef,
    pub attribution: ArtifactRef,
    pub voice_assignment: ArtifactRef,
    #[serde(default)]
    pub start_ordinal: Option<u64>,
    #[serde(default)]
    pub cursor: Option<WindowCursor>,
    #[serde(default)]
    pub max_utterances: Option<u64>,
    #[serde(default)]
    pub max_script_bytes: Option<u64>,
    #[serde(default)]
    pub accepted_cast: Option<ArtifactRef>,
    #[serde(default)]
    pub pronunciations: Option<ArtifactRef>,
    #[serde(default)]
    pub constraints: Option<ArtifactRef>,
}

/// Canonical `plan_key` of a chapter window sequence (Contracts v2.0).
pub fn window_plan_key(
    reading_book: &ArtifactRef,
    segmentation: &ArtifactRef,
    attribution: &ArtifactRef,
    voice_assignment: &ArtifactRef,
    pronunciations: Option<&ArtifactRef>,
    accepted_cast: Option<&ArtifactRef>,
    constraints: Option<&ArtifactRef>,
) -> Result<String> {
    let mut obj = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "reading_book": reading_book,
        "segmentation": segmentation,
        "attribution": attribution,
        "voice_assignment": voice_assignment,
    });
    if let Some(p) = pronunciations {
        obj["pronunciations"] = json!(p);
    }
    if let Some(c) = accepted_cast {
        obj["accepted_cast"] = json!(c);
    }
    if let Some(c) = constraints {
        obj["constraints"] = json!(c);
    }
    key(&obj)
}

pub struct WindowOutput {
    pub script_ref: ArtifactRef,
    pub script_doc: Value,
    pub fragment_ref: ArtifactRef,
    pub fragment_doc: Value,
}

/// Execute `conductor.plan_window` against verified artifacts in `store`.
pub fn execute_plan_window(
    store: &Store,
    payload: &Value,
    grants: &[ArtifactRef],
) -> Result<WindowOutput> {
    let p: PlanWindowPayload = serde_json::from_value(payload.clone())
        .map_err(|e| Error::domain("invalid_input", format!("invalid plan_window payload: {e}")))?;

    let start_ordinal = match (p.start_ordinal, &p.cursor) {
        (Some(start), None) => start,
        (None, Some(cursor)) => cursor.ordinal,
        _ => {
            return Err(Error::domain(
                "invalid_input",
                "plan_window requires exactly one of start_ordinal or cursor",
            ));
        }
    };
    let max_utterances = p.max_utterances.unwrap_or(MAX_WINDOW_UTTERANCES as u64) as usize;
    let max_script_bytes = p.max_script_bytes.unwrap_or(MAX_SCRIPT_BYTES as u64) as usize;
    if max_utterances == 0
        || max_utterances > MAX_WINDOW_UTTERANCES
        || max_script_bytes == 0
        || max_script_bytes > MAX_SCRIPT_BYTES
    {
        return Err(Error::domain(
            "invalid_input",
            "max_utterances (1..=64) or max_script_bytes (1..=131072) out of range",
        ));
    }

    let reading =
        crate::validation::json(store, &p.reading_book, "whisperbook.reading_book", grants)?;
    crate::language::validate_reading(&reading)?;
    let segmentation =
        crate::validation::json(store, &p.segmentation, "whisperbook.segmentation", grants)?;
    let attribution =
        crate::validation::json(store, &p.attribution, "whisperbook.attribution", grants)?;
    let voice_assignment = crate::validation::json(
        store,
        &p.voice_assignment,
        "whisperbook.voice_assignment",
        grants,
    )?;
    let accepted_cast = p
        .accepted_cast
        .as_ref()
        .map(|r| crate::validation::json(store, r, "whisperbook.cast_snapshot", grants))
        .transpose()?;
    if let Some(pron_ref) = &p.pronunciations {
        let pron =
            crate::validation::json(store, pron_ref, "whisperbook.pronunciation_intents", grants)?;
        crate::validation::pronunciations(&pron)?;
    }
    let constraints = p
        .constraints
        .as_ref()
        .map(|r| crate::validation::json(store, r, "whisperbook.corrections", grants))
        .transpose()?;

    let plan_key = window_plan_key(
        &p.reading_book,
        &p.segmentation,
        &p.attribution,
        &p.voice_assignment,
        p.pronunciations.as_ref(),
        p.accepted_cast.as_ref(),
        p.constraints.as_ref(),
    )?;
    if let Some(cursor) = &p.cursor {
        if cursor.plan_key != plan_key {
            return Err(Error::domain(
                "conflict",
                "window cursor plan_key differs from current inputs",
            ));
        }
    }

    let plan_input = PlanInput {
        reading_ref: &p.reading_book,
        reading: &reading,
        segmentation_ref: &p.segmentation,
        segmentation: &segmentation,
        attribution_ref: &p.attribution,
        attribution: &attribution,
        voice_assignment_ref: &p.voice_assignment,
        voice_assignment: &voice_assignment,
        accepted_cast: accepted_cast.as_ref(),
        pronunciations_ref: p.pronunciations.as_ref(),
        constraints: constraints.as_ref(),
    };
    let planned = plan_chapter(&plan_input)?;
    let total = planned.utterances.len() as u64;
    if start_ordinal > total {
        return Err(Error::domain(
            "invalid_input",
            format!("start_ordinal {start_ordinal} exceeds total_utterances {total}"),
        ));
    }

    // Build bounded slice incrementally without O(k^2) re-canonicalization of the whole script:
    // compute base empty script byte length once, then add each utterance's JCS byte length + comma.
    let base_doc = build_script_doc(&plan_input, &planned.chapter_id, vec![]);
    let base_bytes = canonical(&base_doc)?.len();
    if base_bytes > max_script_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            "script envelope alone exceeds max_script_bytes",
        ));
    }

    let mut slice_utterances = Vec::new();
    let mut running_bytes = base_bytes;
    let start_idx = start_ordinal as usize;
    let remaining = &planned.utterances[start_idx..];

    for item in remaining.iter().take(max_utterances) {
        let item_len = canonical(item)?.len();
        let added = if slice_utterances.is_empty() {
            item_len
        } else {
            item_len + 1 // comma separator in JCS array
        };
        if running_bytes + added > max_script_bytes {
            if slice_utterances.is_empty() {
                return Err(Error::domain(
                    "resource_exhausted",
                    "single utterance exceeds max_script_bytes",
                ));
            }
            break;
        }
        running_bytes += added;
        slice_utterances.push(item.clone());
    }

    let end_ordinal = start_ordinal + slice_utterances.len() as u64;
    let script_doc = build_script_doc(&plan_input, &planned.chapter_id, slice_utterances);
    let script_ref = store.write_json(&script_doc)?;
    if script_ref.byte_length as usize > max_script_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            "emitted script exceeded max_script_bytes",
        ));
    }

    let (status, next_cursor) = if end_ordinal >= total {
        ("final", Value::Null)
    } else {
        (
            "partial",
            json!({
                "plan_key": plan_key,
                "ordinal": end_ordinal,
            }),
        )
    };

    let mut inputs_obj = json!({
        "reading_book": p.reading_book,
        "segmentation": p.segmentation,
        "attribution": p.attribution,
        "voice_assignment": p.voice_assignment,
    });
    if let Some(pron) = p.pronunciations {
        inputs_obj["pronunciations"] = json!(pron);
    }

    let fragment_doc = json!({
        "schema_id": "whisperbook.script_fragment",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "inputs": inputs_obj,
        "plan_key": plan_key,
        "chapter_id": planned.chapter_id,
        "start_ordinal": start_ordinal,
        "end_ordinal": end_ordinal,
        "total_utterances": total,
        "status": status,
        "next_cursor": next_cursor,
        "script": script_ref,
    });
    let fragment_ref = store.write_json(&fragment_doc)?;

    Ok(WindowOutput {
        script_ref,
        script_doc,
        fragment_ref,
        fragment_doc,
    })
}
