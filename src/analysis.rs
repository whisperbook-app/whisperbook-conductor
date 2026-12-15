//! Pure Cast v2 chapter-slice analysis planning (Contracts v2.0).
//!
//! Clean-slate v2:
//! - Chapter-slice mode only (`chapter_slice` or `unavailable`).
//! - Always chapter-prefix reconcile (spoiler-free, unified with anchored character identity).
//! - Preserves `style_ranges` on `chapter_slice` blocks for italic/thought detection.
//! - Multi-span passage speaker corrections map to every constituent Cast span.
//! - Strips advisory `runtime_hints` from derivation identity.

use crate::{
    artifact::{key, reference, ArtifactRef, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION},
    capabilities::Capabilities,
    planner::TextRange,
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use whisperbook_wire::{ExecutionProfile, Request};

/// Fields projected onto each `chapter_slice` v2 block (`chapter_slice.schema.json`).
const SLICE_BLOCK_KEYS: [&str; 6] = [
    "block_id",
    "text",
    "role",
    "language",
    "language_ranges",
    "style_ranges",
];

fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_artifact", message)
}

/// Normative v2 `whisperbook.chapter_slice` (extent `chapter`) of one chapter.
pub fn chapter_slice(reading: &Value, chapter_id: &str) -> Result<Value> {
    project(reading, chapter_id, None)
}

/// Normative v2 `whisperbook.chapter_slice` (extent `excerpt`) of a contiguous block run.
pub fn excerpt_slice(reading: &Value, chapter_id: &str, first: &str, last: &str) -> Result<Value> {
    project(reading, chapter_id, Some((first, last)))
}

fn project(reading: &Value, chapter_id: &str, run: Option<(&str, &str)>) -> Result<Value> {
    let chapters = reading["chapters"]
        .as_array()
        .ok_or_else(|| invalid("missing reading chapters"))?;
    let matching = chapters
        .iter()
        .filter(|c| c["chapter_id"] == chapter_id)
        .collect::<Vec<_>>();
    let [chapter] = matching.as_slice() else {
        return Err(Error::domain(
            "unknown_chapter",
            format!("chapter {chapter_id} must occur exactly once"),
        ));
    };
    let ids = chapter["block_ids"]
        .as_array()
        .ok_or_else(|| invalid("missing chapter block_ids"))?
        .iter()
        .map(|id| {
            id.as_str()
                .ok_or_else(|| invalid("block_id must be a string"))
        })
        .collect::<Result<Vec<_>>>()?;
    let ids = match run {
        None => &ids[..],
        Some((first, last)) => {
            let position = |id: &str| {
                ids.iter()
                    .position(|b| *b == id)
                    .ok_or_else(|| invalid("excerpt block is outside the chapter"))
            };
            let (a, b) = (position(first)?, position(last)?);
            if a > b {
                return Err(invalid("excerpt must be a nonempty contiguous run"));
            }
            &ids[a..=b]
        }
    };
    let id_set: HashSet<&str> = ids.iter().copied().collect();
    let mut blocks = BTreeMap::new();
    for block in reading["blocks"]
        .as_array()
        .ok_or_else(|| invalid("missing reading blocks"))?
    {
        let id = block["block_id"]
            .as_str()
            .ok_or_else(|| invalid("block_id must be a string"))?;
        if id_set.contains(id) && blocks.insert(id, block).is_some() {
            return Err(invalid("duplicate reading block"));
        }
    }
    let projected = ids
        .iter()
        .map(|id| {
            let block = blocks
                .get(id)
                .ok_or_else(|| invalid("chapter names an absent block"))?;
            let mut item = Map::new();
            for field in SLICE_BLOCK_KEYS {
                if let Some(value) = block.get(field) {
                    item.insert(field.into(), value.clone());
                }
            }
            Ok(Value::Object(item))
        })
        .collect::<Result<Vec<_>>>()?;
    let title = chapter["title"]
        .as_str()
        .ok_or_else(|| invalid("chapter title must be a string"))?;
    let language = reading["language"]
        .as_str()
        .ok_or_else(|| invalid("reading language must be a string"))?;
    Ok(json!({
        "schema_id": "whisperbook.chapter_slice",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "chapter_id": chapter_id,
        "title": title,
        "language": language,
        "extent": if run.is_none() { "chapter" } else { "excerpt" },
        "blocks": projected,
    }))
}

/// True only when recomputing the chapter's slice from `reading` reproduces `slice_ref`.
pub fn slice_binds(reading: &Value, chapter_id: &str, slice_ref: &Value) -> Result<bool> {
    match chapter_slice(reading, chapter_id) {
        Ok(slice) => Ok(serde_json::to_value(reference(&slice)?)? == *slice_ref),
        Err(e) if e.code() == "unknown_chapter" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Strip advisory `runtime_hints` from an execution profile Value.
pub fn semantic_profile_value(profile: &Value) -> Value {
    json!({
        "profile_id": profile["profile_id"],
        "adapter_id": profile["adapter_id"],
        "adapter_version": profile["adapter_version"],
        "model_assets": profile["model_assets"],
        "semantic_settings": profile["semantic_settings"],
    })
}

/// Normative v2 derivation identity projection (uses `semantic_execution_profile`).
pub fn derivation_projection(
    operation_id: &str,
    payload: &Value,
    execution_profile: &Value,
    required_features: &[String],
) -> Value {
    let mut features = required_features.to_vec();
    features.sort();
    features.dedup();
    json!({
        "operation_id": operation_id,
        "operation_version": OPERATION_VERSION,
        "payload": payload,
        "execution_profile": semantic_profile_value(execution_profile),
        "required_features": features,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    ChapterSlice,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingInput {
    pub operation_id: String,
    pub schema_id: String,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModeDecision {
    pub mode: AnalysisMode,
    pub missing_input_versions: Vec<MissingInput>,
}

type Need = (
    &'static str,
    &'static [(&'static str, u64)],
    Option<(&'static str, u64)>,
);

const SLICE_NEEDS: [Need; 4] = [
    (
        "cast.segment",
        &[("whisperbook.chapter_slice", 2)],
        Some(("whisperbook.segmentation", 2)),
    ),
    (
        "cast.mentions",
        &[
            ("whisperbook.chapter_slice", 2),
            ("whisperbook.segmentation", 2),
        ],
        Some(("whisperbook.mentions", 2)),
    ),
    (
        "cast.attribute",
        &[
            ("whisperbook.chapter_slice", 2),
            ("whisperbook.segmentation", 2),
            ("whisperbook.cast_candidates", 2),
        ],
        Some(("whisperbook.attribution", 2)),
    ),
    (
        "cast.reconcile",
        &[("whisperbook.mentions", 2)],
        Some(("whisperbook.cast_candidates", 2)),
    ),
];

/// Evaluate whether the pinned Cast v2 processor supports chapter-slice v2 analysis.
pub fn analysis_mode(capabilities: &Capabilities, _profile: &Value) -> ModeDecision {
    let mut missing = Vec::new();
    for (operation, inputs, output) in SLICE_NEEDS {
        let op = capabilities.operation(operation);
        for &(schema, version) in inputs {
            if !op.is_some_and(|op| op.accepts(schema, version)) {
                missing.push(MissingInput {
                    operation_id: operation.into(),
                    schema_id: schema.into(),
                    version,
                });
            }
        }
        if let Some((schema, version)) = output {
            if !op.is_some_and(|op| op.emits(schema, version)) {
                missing.push(MissingInput {
                    operation_id: operation.into(),
                    schema_id: schema.into(),
                    version,
                });
            }
        }
    }
    ModeDecision {
        mode: if missing.is_empty() {
            AnalysisMode::ChapterSlice
        } else {
            AnalysisMode::Unavailable
        },
        missing_input_versions: missing,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AnalysisRequest {
    pub chapter_id: Option<String>,
    pub derivation_key: String,
    pub request: Request,
}

fn make_request(
    operation_id: &str,
    chapter_id: Option<&str>,
    payload: Value,
    required_features: &[String],
    execution_profile: &Value,
) -> Result<AnalysisRequest> {
    let projection =
        derivation_projection(operation_id, &payload, execution_profile, required_features);
    let input_artifacts = crate::grants::payload_refs(&payload)?;
    let profile: ExecutionProfile = serde_json::from_value(execution_profile.clone())?;
    Ok(AnalysisRequest {
        chapter_id: chapter_id.map(Into::into),
        derivation_key: key(&projection)?,
        request: Request {
            operation_id: operation_id.into(),
            operation_version: OPERATION_VERSION,
            payload,
            input_artifacts,
            required_features: serde_json::from_value(projection["required_features"].clone())?,
            execution_profile: profile,
        },
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedAnalysis {
    pub operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_id: Option<String>,
    pub output: ArtifactRef,
}

#[derive(Debug, Clone)]
pub struct PlacedCorrection {
    pub block_id: String,
    pub range: TextRange,
    pub correction: Value,
}

pub struct AnalysisInputs<'a> {
    pub mode: AnalysisMode,
    pub execution_profile: &'a Value,
    pub reading: &'a Value,
    pub corrections: &'a [PlacedCorrection],
    pub adopted: &'a BTreeMap<String, AdoptedAnalysis>,
    pub load: &'a dyn Fn(&ArtifactRef) -> Result<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChapterAnalysis {
    pub chapter_id: String,
    pub segmentation: ArtifactRef,
    pub mentions: ArtifactRef,
    pub cast_candidates: ArtifactRef,
    pub attribution: ArtifactRef,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnalysisPlan {
    pub mode: AnalysisMode,
    pub wanted: Vec<AnalysisRequest>,
    #[serde(skip)]
    pub artifacts: Vec<Value>,
    pub ready: Vec<ChapterAnalysis>,
}

impl AnalysisPlan {
    pub fn pending<'a>(
        &'a self,
        adopted: &'a BTreeMap<String, AdoptedAnalysis>,
    ) -> impl Iterator<Item = &'a AnalysisRequest> {
        self.wanted
            .iter()
            .filter(move |r| !adopted.contains_key(&r.derivation_key))
    }
}

struct Analysed {
    slice: ArtifactRef,
    segmentation: ArtifactRef,
    mentions: ArtifactRef,
}

/// Plan chapter-slice Cast v2 analysis using spoiler-free chapter-prefix reconciliation.
pub fn plan(input: &AnalysisInputs<'_>) -> Result<AnalysisPlan> {
    let mut plan = AnalysisPlan {
        mode: input.mode,
        wanted: vec![],
        artifacts: vec![],
        ready: vec![],
    };
    if input.mode == AnalysisMode::Unavailable {
        return Ok(plan);
    }
    let profile = input.execution_profile;
    let chapters = input.reading["chapters"]
        .as_array()
        .ok_or_else(|| invalid("missing reading chapters"))?
        .iter()
        .map(|c| {
            c["chapter_id"]
                .as_str()
                .ok_or_else(|| invalid("chapter_id must be a string"))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut analysed = BTreeMap::new();
    for chapter in &chapters {
        let slice = chapter_slice(input.reading, chapter)?;
        let slice_ref = reference(&slice)?;
        plan.artifacts.push(slice);

        let segment = make_request(
            "cast.segment",
            Some(chapter),
            json!({"chapter_slice": slice_ref, "chapter_id": chapter}),
            &[],
            profile,
        )?;
        let segmentation = input.adopted.get(&segment.derivation_key).cloned();
        plan.wanted.push(segment);
        let Some(segmentation) = segmentation else {
            continue;
        };

        let mentions = make_request(
            "cast.mentions",
            Some(chapter),
            json!({"chapter_slice": slice_ref, "segmentation": segmentation.output}),
            &[],
            profile,
        )?;
        let mention_set = input.adopted.get(&mentions.derivation_key).cloned();
        plan.wanted.push(mentions);
        if let Some(mention_set) = mention_set {
            analysed.insert(
                *chapter,
                Analysed {
                    slice: slice_ref,
                    segmentation: segmentation.output,
                    mentions: mention_set.output,
                },
            );
        }
    }

    let has_speaker = input
        .corrections
        .iter()
        .any(|c| c.correction["kind"] == "speaker");

    let mut prefix = vec![];
    for chapter in &chapters {
        let Some(a) = analysed.remove(chapter) else {
            break;
        };
        prefix.push(a.mentions.clone());
        let reconcile = make_request(
            "cast.reconcile",
            Some(chapter),
            json!({"mention_sets": prefix}),
            &[],
            profile,
        )?;
        let candidates = input.adopted.get(&reconcile.derivation_key).cloned();
        plan.wanted.push(reconcile);
        let Some(candidates) = candidates else {
            continue;
        };

        let mut payload = json!({
            "chapter_slice": a.slice,
            "segmentation": a.segmentation,
            "cast_candidates": candidates.output,
        });
        if has_speaker {
            let constraints = span_constraints(&(input.load)(&a.segmentation)?, input.corrections);
            if !constraints.is_empty() {
                let constraints_doc = json!({
                    "schema_id": "whisperbook.corrections",
                    "schema_version": ARTIFACT_SCHEMA_VERSION,
                    "corrections": constraints,
                });
                payload["constraints"] = json!(reference(&constraints_doc)?);
                plan.artifacts.push(constraints_doc);
            }
        }
        let attribute = make_request("cast.attribute", Some(chapter), payload, &[], profile)?;
        if let Some(attribution) = input.adopted.get(&attribute.derivation_key) {
            plan.ready.push(ChapterAnalysis {
                chapter_id: (*chapter).into(),
                segmentation: a.segmentation.clone(),
                mentions: a.mentions.clone(),
                cast_candidates: candidates.output.clone(),
                attribution: attribution.output.clone(),
            });
        }
        plan.wanted.push(attribute);
    }

    Ok(plan)
}

/// Map active speaker corrections onto Cast spans:
/// - If a single span contains the correction range, attach it to that span.
/// - If a merged-passage correction covers multiple constituent spans in the block,
///   attach a constraint for every span contained within the correction range so
///   passage-level speaker corrections propagate to Cast attribution!
pub fn span_constraints(segmentation: &Value, corrections: &[PlacedCorrection]) -> Vec<Value> {
    let spans = segmentation["spans"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for c in corrections
        .iter()
        .filter(|c| c.correction["kind"] == "speaker")
    {
        let containing = spans
            .iter()
            .filter(|s| {
                s["block_id"] == c.block_id.as_str()
                    && s["range"]["start"]
                        .as_u64()
                        .is_some_and(|start| start as usize <= c.range.start)
                    && s["range"]["end"]
                        .as_u64()
                        .is_some_and(|end| c.range.end <= end as usize)
            })
            .collect::<Vec<_>>();
        if let [span] = containing.as_slice() {
            let mut correction = c.correction.clone();
            correction["logical_target_id"] = span["span_id"].clone();
            out.push(correction);
            continue;
        }
        // Multi-span passage correction: emit constraint for every constituent span inside the range.
        let covered = spans
            .iter()
            .filter(|s| {
                s["block_id"] == c.block_id.as_str()
                    && s["range"]["start"]
                        .as_u64()
                        .is_some_and(|start| start as usize >= c.range.start)
                    && s["range"]["end"]
                        .as_u64()
                        .is_some_and(|end| end as usize <= c.range.end)
            })
            .collect::<Vec<_>>();
        for span in covered {
            let mut correction = c.correction.clone();
            correction["logical_target_id"] = span["span_id"].clone();
            out.push(correction);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum AdoptionDecision {
    Adopt(AdoptedAnalysis),
    Stale(String),
}

/// Decide whether a Cast v2 processor result may be adopted for the accepted reading.
pub fn adoption_decision(
    plan: &AnalysisPlan,
    reading: &Value,
    derivation_key: &str,
    operation_id: &str,
    output: &ArtifactRef,
    document: &Value,
) -> Result<AdoptionDecision> {
    let Some(wanted) = plan
        .wanted
        .iter()
        .find(|r| r.derivation_key == derivation_key)
    else {
        return Ok(AdoptionDecision::Stale(
            "no wanted analysis of the accepted reading has this derivation key".into(),
        ));
    };
    if wanted.request.operation_id != operation_id {
        return Err(Error::domain(
            "dependency_mismatch",
            "derivation key belongs to another operation",
        ));
    }
    let (schema, links): (&str, &[&str]) = match operation_id {
        "cast.segment" => ("whisperbook.segmentation", &[]),
        "cast.mentions" => ("whisperbook.mentions", &["segmentation"]),
        "cast.reconcile" => ("whisperbook.cast_candidates", &["mention_sets"]),
        "cast.attribute" => (
            "whisperbook.attribution",
            &["segmentation", "cast_candidates"],
        ),
        _ => {
            return Err(Error::domain(
                "unsupported",
                "not a Cast analysis operation",
            ));
        }
    };
    if output.schema_id != schema
        || output.schema_version != ARTIFACT_SCHEMA_VERSION
        || document["schema_id"] != schema
        || document["schema_version"] != ARTIFACT_SCHEMA_VERSION
    {
        return Err(invalid(format!(
            "expected {schema} version {ARTIFACT_SCHEMA_VERSION}"
        )));
    }
    if let Some(chapter) = wanted
        .chapter_id
        .as_ref()
        .filter(|_| operation_id != "cast.reconcile")
    {
        if operation_id != "cast.attribute" && document["chapter_id"] != json!(chapter) {
            return Err(Error::domain(
                "dependency_mismatch",
                "result names another chapter",
            ));
        }
        let current = slice_binds(reading, chapter, &document["chapter_slice"])?
            && document.get("reading_book").is_none();
        if !current {
            return Ok(AdoptionDecision::Stale(format!(
                "result was derived from another text of chapter {chapter}"
            )));
        }
    }
    for link in links {
        let (actual, requested) = (&document[*link], &wanted.request.payload[*link]);
        let same = if *link == "mention_sets" {
            as_set(actual).is_some_and(|set| Some(set) == as_set(requested))
        } else {
            actual == requested
        };
        if !same {
            return Err(Error::domain(
                "dependency_mismatch",
                format!("result {link} differs from the requested input"),
            ));
        }
    }
    Ok(AdoptionDecision::Adopt(AdoptedAnalysis {
        operation_id: operation_id.into(),
        chapter_id: wanted.chapter_id.clone(),
        output: output.clone(),
    }))
}

fn as_set(list: &Value) -> Option<HashSet<ArtifactRef>> {
    let items: Vec<ArtifactRef> = serde_json::from_value(list.clone()).ok()?;
    let set: HashSet<ArtifactRef> = items.iter().cloned().collect();
    (set.len() == items.len()).then_some(set)
}
