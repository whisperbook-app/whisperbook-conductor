//! Pure Cast analysis planning: the normative chapter_slice projection, request
//! derivation identities, the whole-book/slice mode decision, wanted requests and
//! result adoption decisions. No store, clock or database; the authority runs it.
use crate::{
    artifact::{key, reference, ArtifactRef},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub const CHAPTER_SLICE_FEATURE: &str = "cast.chapter_slice.v1";
/// The only reading block fields a slice carries (docs/payloads.md).
const SLICE_BLOCK_KEYS: [&str; 5] = ["block_id", "text", "role", "language", "language_ranges"];

fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_artifact", message)
}

/// The normative `chapter_slice` (extent `chapter`) of one chapter of a reading_book.
pub fn chapter_slice(reading: &Value, chapter_id: &str) -> Result<Value> {
    project(reading, chapter_id, None)
}
/// The normative `chapter_slice` (extent `excerpt`) of the contiguous run
/// `first..=last` of a chapter's block_ids.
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
    let mut blocks = BTreeMap::new();
    for block in reading["blocks"]
        .as_array()
        .ok_or_else(|| invalid("missing reading blocks"))?
    {
        let id = block["block_id"]
            .as_str()
            .ok_or_else(|| invalid("block_id must be a string"))?;
        if blocks.insert(id, block).is_some() {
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
    Ok(
        json!({"schema_id":"whisperbook.chapter_slice","schema_version":1,"chapter_id":chapter_id,"title":title,"language":language,"extent":if run.is_none(){"chapter"}else{"excerpt"},"blocks":projected}),
    )
}

/// True only when recomputing the chapter's slice from `reading` reproduces the
/// exact referenced bytes. A missing chapter is never a match.
pub fn slice_binds(reading: &Value, chapter_id: &str, slice_ref: &Value) -> Result<bool> {
    match chapter_slice(reading, chapter_id) {
        Ok(slice) => Ok(serde_json::to_value(reference(&slice)?)? == *slice_ref),
        Err(e) if e.code() == "unknown_chapter" => Ok(false),
        Err(e) => Err(e),
    }
}

/// Generic derivation identity: SHA-256 of the JCS projection
/// `{operation_id,operation_version,payload,execution_profile,required_features}`.
pub fn derivation_projection(
    operation_id: &str,
    payload: &Value,
    execution_profile: &Value,
    required_features: &[String],
) -> Value {
    let mut features = required_features.to_vec();
    features.sort();
    features.dedup();
    json!({"operation_id":operation_id,"operation_version":1,"payload":payload,"execution_profile":execution_profile,"required_features":features})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    WholeBook,
    ChapterSlice,
}

/// Slice mode needs the whole analysis chain to understand slices: segment,
/// mentions and attribute advertise the feature, accept `chapter_slice` v1 and
/// the version-2 inputs they will receive, and emit version 2; reconcile accepts
/// version-2 mention sets. Anything less keeps today's whole-book requests, so
/// one book never mixes modes inside its dependency chain.
pub fn analysis_mode(capabilities: &Value) -> AnalysisMode {
    /// (operation, required input versions, required version-2 output).
    type Need = (
        &'static str,
        &'static [(&'static str, u64)],
        Option<(&'static str, u64)>,
    );
    const NEEDS: [Need; 4] = [
        (
            "cast.segment",
            &[("whisperbook.chapter_slice", 1)],
            Some(("whisperbook.segmentation", 2)),
        ),
        (
            "cast.mentions",
            &[
                ("whisperbook.chapter_slice", 1),
                ("whisperbook.segmentation", 2),
            ],
            Some(("whisperbook.mentions", 2)),
        ),
        (
            "cast.attribute",
            &[
                ("whisperbook.chapter_slice", 1),
                ("whisperbook.segmentation", 2),
            ],
            Some(("whisperbook.attribution", 2)),
        ),
        ("cast.reconcile", &[("whisperbook.mentions", 2)], None),
    ];
    let has = |list: &Value, schema: &str, version: u64| {
        list.as_array().into_iter().flatten().any(|entry| {
            entry["schema_id"] == schema
                && entry["versions"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|n| n == version))
        })
    };
    let supported = NEEDS.iter().all(|(operation, inputs, output)| {
        capabilities["operations"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|op| {
                op["operation_id"] == *operation
                    && op["operation_versions"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|n| n == 1))
                    && (output.is_none()
                        || op["features"]
                            .as_array()
                            .is_some_and(|f| f.iter().any(|f| f == CHAPTER_SLICE_FEATURE)))
                    && inputs.iter().all(|(schema, version)| {
                        has(&op["input_schema_versions"], schema, *version)
                    })
                    && output.is_none_or(|(schema, version)| {
                        has(&op["output_schema_versions"], schema, version)
                    })
            })
    });
    if supported {
        AnalysisMode::ChapterSlice
    } else {
        AnalysisMode::WholeBook
    }
}

/// One wanted Cast request. `input_artifacts` holds the payload's direct
/// references; the runner adds their transitive closure before dispatch.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnalysisRequest {
    pub operation_id: String,
    pub operation_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapter_id: Option<String>,
    pub derivation_key: String,
    pub payload: Value,
    pub required_features: Vec<String>,
    pub execution_profile: Value,
    pub input_artifacts: Vec<ArtifactRef>,
}
fn request(
    operation_id: &str,
    chapter_id: Option<&str>,
    payload: Value,
    required_features: &[String],
    execution_profile: &Value,
) -> Result<AnalysisRequest> {
    let projection =
        derivation_projection(operation_id, &payload, execution_profile, required_features);
    let mut input_artifacts = vec![];
    collect_refs(&payload, &mut input_artifacts)?;
    Ok(AnalysisRequest {
        operation_id: operation_id.into(),
        operation_version: 1,
        chapter_id: chapter_id.map(Into::into),
        derivation_key: key(&projection)?,
        payload,
        required_features: projection["required_features"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(Into::into))
            .collect(),
        execution_profile: execution_profile.clone(),
        input_artifacts,
    })
}
fn collect_refs(value: &Value, out: &mut Vec<ArtifactRef>) -> Result<()> {
    match value {
        Value::Object(map) if map.contains_key("sha256") && map.contains_key("schema_id") => {
            let r: ArtifactRef = serde_json::from_value(value.clone())?;
            if !out.contains(&r) {
                out.push(r);
            }
        }
        Value::Object(map) => map.values().try_for_each(|v| collect_refs(v, out))?,
        Value::Array(list) => list.iter().try_for_each(|v| collect_refs(v, out))?,
        _ => {}
    }
    Ok(())
}

/// A result adopted by the Conductor for exactly one derivation key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedAnalysis {
    pub operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_id: Option<String>,
    pub output: ArtifactRef,
}

/// Inputs of one planning pass; everything is already accepted durable state.
pub struct AnalysisInputs<'a> {
    pub mode: AnalysisMode,
    pub execution_profile: &'a Value,
    pub reading_ref: &'a ArtifactRef,
    pub reading: &'a Value,
    /// Active corrections attached inside each chapter, in durable order.
    pub chapter_constraints: &'a BTreeMap<String, Vec<Value>>,
    pub adopted: &'a BTreeMap<String, AdoptedAnalysis>,
}

/// Every chapter whose segmentation and attribution are adopted for the current text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChapterAnalysis {
    pub chapter_id: String,
    pub segmentation: ArtifactRef,
    pub mentions: ArtifactRef,
    pub cast_candidates: ArtifactRef,
    pub attribution: ArtifactRef,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnalysisPlan {
    pub mode: AnalysisMode,
    /// Every request whose inputs exist, adopted or not, in dependency order.
    pub wanted: Vec<AnalysisRequest>,
    /// Conductor-built input artifacts (slices, chapter constraints) to store.
    #[serde(skip)]
    pub artifacts: Vec<Value>,
    pub ready: Vec<ChapterAnalysis>,
}
impl AnalysisPlan {
    /// Wanted requests without an adopted result: the work to schedule.
    pub fn pending<'a>(
        &'a self,
        adopted: &'a BTreeMap<String, AdoptedAnalysis>,
    ) -> impl Iterator<Item = &'a AnalysisRequest> {
        self.wanted
            .iter()
            .filter(move |r| !adopted.contains_key(&r.derivation_key))
    }
}

/// Wanted analysis of the accepted reading: per chapter segment then mentions,
/// one book-wide reconcile over every chapter's mention set (as hosts do today),
/// then per chapter attribute. A request is wanted once its inputs are adopted.
/// Its key is computed from current inputs only, so an unchanged chapter of a
/// new revision finds its earlier results by key and needs no new work.
pub fn plan(input: &AnalysisInputs<'_>) -> Result<AnalysisPlan> {
    let slice_mode = input.mode == AnalysisMode::ChapterSlice;
    let features = if slice_mode {
        vec![CHAPTER_SLICE_FEATURE.to_owned()]
    } else {
        vec![]
    };
    let profile = input.execution_profile;
    let mut plan = AnalysisPlan {
        mode: input.mode,
        wanted: vec![],
        artifacts: vec![],
        ready: vec![],
    };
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
    let mut analysed = vec![];
    for chapter in &chapters {
        let (basis_field, basis) = if slice_mode {
            let slice = chapter_slice(input.reading, chapter)?;
            let r = reference(&slice)?;
            plan.artifacts.push(slice);
            ("chapter_slice", r)
        } else {
            ("reading_book", input.reading_ref.clone())
        };
        let segment = request(
            "cast.segment",
            Some(chapter),
            json!({basis_field:basis,"chapter_id":chapter}),
            &features,
            profile,
        )?;
        let segmentation = input.adopted.get(&segment.derivation_key).cloned();
        plan.wanted.push(segment);
        let Some(segmentation) = segmentation else {
            continue;
        };
        let mentions = request(
            "cast.mentions",
            Some(chapter),
            json!({basis_field:basis,"segmentation":segmentation.output}),
            &features,
            profile,
        )?;
        let mention_set = input.adopted.get(&mentions.derivation_key).cloned();
        plan.wanted.push(mentions);
        if let Some(mention_set) = mention_set {
            analysed.push((
                chapter,
                basis_field,
                basis,
                segmentation.output,
                mention_set.output,
            ));
        }
    }
    if chapters.is_empty() || analysed.len() != chapters.len() {
        return Ok(plan);
    }
    let reconcile = request(
        "cast.reconcile",
        None,
        json!({"mention_sets":analysed.iter().map(|a|&a.4).collect::<Vec<_>>()}),
        &[],
        profile,
    )?;
    let candidates = input.adopted.get(&reconcile.derivation_key).cloned();
    plan.wanted.push(reconcile);
    let Some(candidates) = candidates else {
        return Ok(plan);
    };
    for (chapter, basis_field, basis, segmentation, mentions) in analysed {
        let mut payload = json!({basis_field:basis,"segmentation":segmentation,"cast_candidates":candidates.output});
        // Speaker knowledge placed in this chapter only; see docs/protocol.md.
        if let Some(corrections) = input
            .chapter_constraints
            .get(*chapter)
            .filter(|list| slice_mode && !list.is_empty())
        {
            let constraints = json!({"schema_id":"whisperbook.corrections","schema_version":1,"corrections":corrections});
            payload["constraints"] = json!(reference(&constraints)?);
            plan.artifacts.push(constraints);
        }
        let attribute = request("cast.attribute", Some(chapter), payload, &features, profile)?;
        if let Some(attribution) = input.adopted.get(&attribute.derivation_key) {
            plan.ready.push(ChapterAnalysis {
                chapter_id: (*chapter).into(),
                segmentation: segmentation.clone(),
                mentions: mentions.clone(),
                cast_candidates: candidates.output.clone(),
                attribution: attribution.output.clone(),
            });
        }
        plan.wanted.push(attribute);
    }
    Ok(plan)
}

/// Group active attached corrections by the chapter containing their block.
pub fn chapter_constraints(
    reading: &Value,
    placed: &[(String, Value)],
) -> BTreeMap<String, Vec<Value>> {
    let mut grouped: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for chapter in reading["chapters"].as_array().into_iter().flatten() {
        let Some(id) = chapter["chapter_id"].as_str() else {
            continue;
        };
        for (block, correction) in placed {
            if chapter["block_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|b| b == block))
            {
                grouped
                    .entry(id.into())
                    .or_default()
                    .push(correction.clone());
            }
        }
    }
    grouped
}

#[derive(Debug, Clone, PartialEq)]
pub enum AdoptionDecision {
    Adopt(AdoptedAnalysis),
    /// The result belongs to text or inputs the book no longer wants. Never re-placed.
    Stale(String),
}

/// Decide whether a processor result is adopted for the accepted reading.
/// The key must be currently wanted; a version-2 result must name the slice
/// that recomputing its chapter from `reading` yields; a version-1 result must
/// name `reading_ref`; and its declared inputs must be the requested ones.
pub fn adoption_decision(
    plan: &AnalysisPlan,
    reading_ref: &ArtifactRef,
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
    if wanted.operation_id != operation_id {
        return Err(Error::domain(
            "dependency_mismatch",
            "derivation key belongs to another operation",
        ));
    }
    let slice_mode = plan.mode == AnalysisMode::ChapterSlice;
    let (schema, version, links): (&str, u32, &[&str]) = match operation_id {
        "cast.segment" => ("whisperbook.segmentation", 2, &[]),
        "cast.mentions" => ("whisperbook.mentions", 2, &["segmentation"]),
        "cast.reconcile" => ("whisperbook.cast_candidates", 1, &["mention_sets"]),
        "cast.attribute" => (
            "whisperbook.attribution",
            2,
            &["segmentation", "cast_candidates"],
        ),
        _ => {
            return Err(Error::domain(
                "unsupported",
                "not a Cast analysis operation",
            ))
        }
    };
    let version = if slice_mode { version } else { 1 };
    if output.schema_id != schema
        || output.schema_version != version
        || document["schema_id"] != schema
        || document["schema_version"] != version
    {
        return Err(invalid(format!("expected {schema} version {version}")));
    }
    if let Some(chapter) = &wanted.chapter_id {
        if operation_id != "cast.attribute" && document["chapter_id"] != json!(chapter) {
            return Err(Error::domain(
                "dependency_mismatch",
                "result names another chapter",
            ));
        }
        let current = if slice_mode {
            slice_binds(reading, chapter, &document["chapter_slice"])?
                && document.get("reading_book").is_none()
        } else {
            document["reading_book"] == json!(reading_ref)
        };
        if !current {
            return Ok(AdoptionDecision::Stale(format!(
                "result was derived from another text of chapter {chapter}"
            )));
        }
    }
    for link in links {
        if document[*link] != wanted.payload[*link] {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn op(id: &str, features: &[&str], inputs: Value, outputs: Value) -> Value {
        json!({"operation_id":id,"operation_versions":[1],"features":features,"input_schema_versions":inputs,"output_schema_versions":outputs})
    }
    fn full() -> Vec<Value> {
        let s = |id: &str, v: &[u64]| json!({"schema_id":id,"versions":v});
        let f = &[CHAPTER_SLICE_FEATURE];
        vec![
            op(
                "cast.segment",
                f,
                json!([
                    s("whisperbook.chapter_slice", &[1]),
                    s("whisperbook.reading_book", &[1, 2])
                ]),
                json!([s("whisperbook.segmentation", &[1, 2])]),
            ),
            op(
                "cast.mentions",
                f,
                json!([
                    s("whisperbook.chapter_slice", &[1]),
                    s("whisperbook.segmentation", &[1, 2])
                ]),
                json!([s("whisperbook.mentions", &[1, 2])]),
            ),
            op(
                "cast.attribute",
                f,
                json!([
                    s("whisperbook.chapter_slice", &[1]),
                    s("whisperbook.segmentation", &[1, 2])
                ]),
                json!([s("whisperbook.attribution", &[1, 2])]),
            ),
            op(
                "cast.reconcile",
                &[],
                json!([s("whisperbook.mentions", &[1, 2])]),
                json!([s("whisperbook.cast_candidates", &[1])]),
            ),
        ]
    }

    #[test]
    fn analysis_mode_table() {
        let with = |ops: Vec<Value>| json!({"operations":ops});
        let edit = |index: usize, field: &str, value: Value| {
            let mut ops = full();
            ops[index][field] = value;
            with(ops)
        };
        let cases = [
            ("all advertised", with(full()), AnalysisMode::ChapterSlice),
            ("no operations", with(vec![]), AnalysisMode::WholeBook),
            (
                "segment lacks feature",
                edit(0, "features", json!([])),
                AnalysisMode::WholeBook,
            ),
            (
                "mentions lacks feature",
                edit(1, "features", json!([])),
                AnalysisMode::WholeBook,
            ),
            (
                "attribute lacks feature",
                edit(2, "features", json!([])),
                AnalysisMode::WholeBook,
            ),
            (
                "segment cannot read slices",
                edit(
                    0,
                    "input_schema_versions",
                    json!([{"schema_id":"whisperbook.reading_book","versions":[1]}]),
                ),
                AnalysisMode::WholeBook,
            ),
            (
                "attribute emits only v1",
                edit(
                    2,
                    "output_schema_versions",
                    json!([{"schema_id":"whisperbook.attribution","versions":[1]}]),
                ),
                AnalysisMode::WholeBook,
            ),
            (
                "reconcile rejects v2 mention sets",
                edit(
                    3,
                    "input_schema_versions",
                    json!([{"schema_id":"whisperbook.mentions","versions":[1]}]),
                ),
                AnalysisMode::WholeBook,
            ),
            (
                "unknown operation version",
                edit(1, "operation_versions", json!([2])),
                AnalysisMode::WholeBook,
            ),
            (
                "reconcile missing",
                with(full().into_iter().take(3).collect()),
                AnalysisMode::WholeBook,
            ),
        ];
        for (name, capabilities, expected) in cases {
            assert_eq!(analysis_mode(&capabilities), expected, "{name}");
        }
    }

    #[test]
    fn projection_errors_are_explicit() {
        let reading = json!({"language":"fr","chapters":[{"chapter_id":"c1","title":"T","block_ids":["b1","b2"]},{"chapter_id":"c1","title":"dup","block_ids":[]},{"chapter_id":"c2","title":"T","block_ids":["missing"]}],"blocks":[{"block_id":"b1","text":"a","role":"narration","source_ranges":[]},{"block_id":"b2","text":"b","role":"narration","source_ranges":[]}]});
        assert_eq!(
            chapter_slice(&reading, "c1").unwrap_err().code(),
            "unknown_chapter"
        );
        assert_eq!(
            chapter_slice(&reading, "c9").unwrap_err().code(),
            "unknown_chapter"
        );
        assert!(chapter_slice(&reading, "c2").is_err());
        let mut fixed = reading.clone();
        fixed["chapters"].as_array_mut().unwrap().remove(1);
        let slice = chapter_slice(&fixed, "c1").unwrap();
        // No source ranges, map or parent reference survive projection.
        assert_eq!(
            slice["blocks"][0],
            json!({"block_id":"b1","text":"a","role":"narration"})
        );
        assert!(excerpt_slice(&fixed, "c1", "b2", "b1").is_err());
        assert_eq!(
            excerpt_slice(&fixed, "c1", "b2", "b2").unwrap()["extent"],
            "excerpt"
        );
        assert!(!slice_binds(&fixed, "c9", &json!(reference(&slice).unwrap())).unwrap());
        assert!(slice_binds(&fixed, "c1", &json!(reference(&slice).unwrap())).unwrap());
    }

    #[test]
    fn chapter_constraints_group_by_containing_chapter() {
        let reading = json!({"chapters":[{"chapter_id":"c1","block_ids":["b1"]},{"chapter_id":"c2","block_ids":["b2","b3"]}]});
        let placed = vec![
            ("b3".to_owned(), json!({"correction_id":"x"})),
            ("b1".to_owned(), json!({"correction_id":"y"})),
            ("b2".to_owned(), json!({"correction_id":"z"})),
            ("gone".to_owned(), json!({"correction_id":"w"})),
        ];
        let grouped = chapter_constraints(&reading, &placed);
        assert_eq!(grouped["c1"], vec![json!({"correction_id":"y"})]);
        assert_eq!(
            grouped["c2"],
            vec![json!({"correction_id":"x"}), json!({"correction_id":"z"})]
        );
        assert_eq!(grouped.len(), 2);
    }
}
