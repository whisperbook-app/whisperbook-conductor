//! Pure Cast analysis planning: the normative chapter_slice projection, request
//! derivation identities, the whole-book/slice mode decision, wanted requests and
//! result adoption decisions. No store, clock or database; the authority runs it.
use crate::{
    artifact::{key, reference, ArtifactRef},
    capabilities::Capabilities,
    planner::TextRange,
    protocol::Request,
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisMode {
    WholeBook,
    ChapterSlice,
    /// The pinned Cast processor cannot read what this book would send it;
    /// nothing is planned (docs/conductor-api.md#cast-analysis).
    Unavailable,
}

/// An input artifact version a whole-book request needs and the processor does not advertise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingInput {
    pub operation_id: String,
    pub schema_id: String,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModeDecision {
    pub mode: AnalysisMode,
    /// Nonempty exactly when `mode` is `unavailable`.
    pub missing_input_versions: Vec<MissingInput>,
}

/// (operation, input versions it must accept, version-2 output it must emit).
type Need = (
    &'static str,
    &'static [(&'static str, u64)],
    Option<(&'static str, u64)>,
);
const SLICE_NEEDS: [Need; 4] = [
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
            // It dereferences cast_candidates.mention_sets.
            ("whisperbook.mentions", 2),
        ],
        Some(("whisperbook.attribution", 2)),
    ),
    ("cast.reconcile", &[("whisperbook.mentions", 2)], None),
];

/// The analysis mode for the pinned Cast processor and the accepted reading's
/// schema version (docs/conductor-api.md#cast-analysis):
/// `chapter_slice` when segment, mentions and attribute honour
/// `cast.chapter_slice.v1` (on the pinned entry when it lists `features`), read
/// `chapter_slice` v1 and version-2 segmentation (and attribute version-2
/// mentions) and emit version 2, and reconcile reads version-2 mentions;
/// otherwise `whole_book` when segment, mentions and attribute read the
/// accepted reading_book version (mentions and attribute also segmentation v1)
/// and reconcile reads version-1 mentions; otherwise `unavailable`, listing the
/// whole-book input versions the processor does not advertise.
pub fn analysis_mode(
    capabilities: &Capabilities,
    profile: &Value,
    reading_version: u64,
) -> ModeDecision {
    let slice = SLICE_NEEDS.iter().all(|(operation, inputs, output)| {
        capabilities.operation(operation).is_some_and(|op| {
            inputs.iter().all(|(schema, v)| op.accepts(schema, *v))
                && output.is_none_or(|(schema, v)| {
                    op.emits(schema, v) && op.supports(op.entry(profile), CHAPTER_SLICE_FEATURE)
                })
        })
    });
    if slice {
        return ModeDecision {
            mode: AnalysisMode::ChapterSlice,
            missing_input_versions: vec![],
        };
    }
    let whole: [(&str, &str, u64); 6] = [
        ("cast.segment", "whisperbook.reading_book", reading_version),
        ("cast.mentions", "whisperbook.reading_book", reading_version),
        ("cast.mentions", "whisperbook.segmentation", 1),
        ("cast.reconcile", "whisperbook.mentions", 1),
        (
            "cast.attribute",
            "whisperbook.reading_book",
            reading_version,
        ),
        ("cast.attribute", "whisperbook.segmentation", 1),
    ];
    let missing = whole
        .iter()
        .filter(|(operation, schema, v)| {
            !capabilities
                .operation(operation)
                .is_some_and(|op| op.accepts(schema, *v))
        })
        .map(|(operation, schema, version)| MissingInput {
            operation_id: (*operation).into(),
            schema_id: (*schema).into(),
            version: *version,
        })
        .collect::<Vec<_>>();
    ModeDecision {
        mode: if missing.is_empty() {
            AnalysisMode::WholeBook
        } else {
            AnalysisMode::Unavailable
        },
        missing_input_versions: missing,
    }
}

/// One wanted Cast request in the contract's work shape
/// `{chapter_id|null, derivation_key, request}`. `request.input_artifacts`
/// holds the payload's direct references; the runner replaces it with the
/// dereferenced set or the transitive closure before handing it out.
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisRequest {
    pub chapter_id: Option<String>,
    pub derivation_key: String,
    pub request: Request,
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
    let input_artifacts = crate::grants::payload_refs(&payload)?;
    Ok(AnalysisRequest {
        chapter_id: chapter_id.map(Into::into),
        derivation_key: key(&projection)?,
        request: Request {
            operation_id: operation_id.into(),
            operation_version: 1,
            payload,
            input_artifacts,
            required_features: serde_json::from_value(projection["required_features"].clone())?,
            execution_profile: serde_json::from_value(execution_profile.clone())?,
        },
    })
}

/// A result adopted by the Conductor for exactly one derivation key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedAnalysis {
    pub operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_id: Option<String>,
    pub output: ArtifactRef,
}

/// An active correction attached to one reading block range, in durable order.
#[derive(Debug, Clone)]
pub struct PlacedCorrection {
    pub block_id: String,
    pub range: TextRange,
    pub correction: Value,
}

/// Inputs of one planning pass; everything is already accepted durable state.
pub struct AnalysisInputs<'a> {
    pub mode: AnalysisMode,
    pub execution_profile: &'a Value,
    pub reading_ref: &'a ArtifactRef,
    pub reading: &'a Value,
    pub corrections: &'a [PlacedCorrection],
    pub adopted: &'a BTreeMap<String, AdoptedAnalysis>,
    /// Reads an adopted artifact (segmentation, to place speaker corrections on spans).
    pub load: &'a dyn Fn(&ArtifactRef) -> Result<Value>,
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

#[derive(Debug, Clone, Serialize)]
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

/// Which reconcile a book wants (docs/conductor-api.md#cast-analysis).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconcile {
    /// A book switched to character identity: for each chapter N in reading
    /// order, one reconcile over the mention sets of chapters 1..=N, and N is
    /// attributed against it.
    ChapterPrefix,
    /// A book that is not switched: one reconcile over every chapter's
    /// mention set once all exist, and every chapter is attributed against it.
    BookWide,
}

/// Wanted analysis of a book switched to character identity: `plan_reconciled`
/// with one reconcile per chapter prefix.
pub fn plan(input: &AnalysisInputs<'_>) -> Result<AnalysisPlan> {
    plan_reconciled(input, Reconcile::ChapterPrefix)
}

/// Wanted analysis of the accepted reading: per chapter segment then mentions;
/// then reconcile and, per chapter, attribute.
///
/// `Reconcile::ChapterPrefix`: per chapter N in reading order, one reconcile
/// over the mention sets of chapters 1..=N and the attribution of N with those
/// candidates. Chapter N's attribution therefore uses nothing from beyond
/// chapter N (the spoiler rule), and an edit in a later chapter changes no
/// earlier chapter's key. Chapter N's reconcile waits for the mentions of
/// every chapter up to N.
///
/// `Reconcile::BookWide`: one reconcile (`chapter_id` null) over the mention
/// sets of every chapter, in reading order, once all exist; every chapter is
/// attributed with its candidates, so an edit in any chapter changes every
/// attribution key.
///
/// A request is wanted once its inputs are adopted. Keys are computed from
/// current inputs only, so an unchanged chapter of a new revision finds its
/// earlier results, and a result adopted under one reconcile stays adopted
/// under the other when its key is still wanted.
pub fn plan_reconciled(input: &AnalysisInputs<'_>, reconcile: Reconcile) -> Result<AnalysisPlan> {
    let mut plan = AnalysisPlan {
        mode: input.mode,
        wanted: vec![],
        artifacts: vec![],
        ready: vec![],
    };
    if input.mode == AnalysisMode::Unavailable {
        return Ok(plan);
    }
    let slice_mode = input.mode == AnalysisMode::ChapterSlice;
    let features = if slice_mode {
        vec![CHAPTER_SLICE_FEATURE.to_owned()]
    } else {
        vec![]
    };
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
            analysed.insert(
                *chapter,
                Analysed {
                    basis_field,
                    basis,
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
    // The attribution of one chapter with the candidates of an adopted reconcile.
    let attribute = |plan: &mut AnalysisPlan,
                     chapter: &str,
                     a: &Analysed,
                     candidates: &ArtifactRef| {
        let mut payload = json!({a.basis_field:a.basis,"segmentation":a.segmentation,"cast_candidates":candidates});
        // Slice mode only: this chapter's speaker corrections, each placed on
        // the one span that governs it (docs/protocol.md). A chapter with none
        // passes no constraints; whole-book requests never carry them.
        if slice_mode && has_speaker {
            let constraints = span_constraints(&(input.load)(&a.segmentation)?, input.corrections);
            if !constraints.is_empty() {
                let constraints = json!({"schema_id":"whisperbook.corrections","schema_version":1,"corrections":constraints});
                payload["constraints"] = json!(reference(&constraints)?);
                plan.artifacts.push(constraints);
            }
        }
        let attribute = request("cast.attribute", Some(chapter), payload, &features, profile)?;
        if let Some(attribution) = input.adopted.get(&attribute.derivation_key) {
            plan.ready.push(ChapterAnalysis {
                chapter_id: chapter.into(),
                segmentation: a.segmentation.clone(),
                mentions: a.mentions.clone(),
                cast_candidates: candidates.clone(),
                attribution: attribution.output.clone(),
            });
        }
        plan.wanted.push(attribute);
        Ok::<(), Error>(())
    };
    match reconcile {
        Reconcile::ChapterPrefix => {
            let mut prefix = vec![];
            for chapter in &chapters {
                // Chapters up to and including this one, in reading order; a chapter
                // whose mentions are missing holds back every later chapter.
                let Some(a) = analysed.remove(chapter) else {
                    break;
                };
                prefix.push(a.mentions.clone());
                let reconcile = request(
                    "cast.reconcile",
                    Some(chapter),
                    json!({"mention_sets":prefix}),
                    &[],
                    profile,
                )?;
                let candidates = input.adopted.get(&reconcile.derivation_key).cloned();
                plan.wanted.push(reconcile);
                let Some(candidates) = candidates else {
                    continue;
                };
                attribute(&mut plan, chapter, &a, &candidates.output)?;
            }
        }
        Reconcile::BookWide => {
            // Every chapter's mentions, or no reconcile yet.
            if chapters.is_empty() || analysed.len() != chapters.len() {
                return Ok(plan);
            }
            let sets = chapters
                .iter()
                .map(|chapter| &analysed[chapter].mentions)
                .collect::<Vec<_>>();
            let reconcile = request(
                "cast.reconcile",
                None,
                json!({"mention_sets":sets}),
                &[],
                profile,
            )?;
            let candidates = input.adopted.get(&reconcile.derivation_key).cloned();
            plan.wanted.push(reconcile);
            let Some(candidates) = candidates else {
                return Ok(plan);
            };
            for chapter in &chapters {
                attribute(&mut plan, chapter, &analysed[chapter], &candidates.output)?;
            }
        }
    }
    Ok(plan)
}
/// One chapter whose segmentation and mentions are adopted.
struct Analysed {
    basis_field: &'static str,
    basis: ArtifactRef,
    segmentation: ArtifactRef,
    mentions: ArtifactRef,
}

/// Slice-mode constraints of one chapter: its speaker corrections only, each
/// with `logical_target_id` set to the span id of the one segmentation span
/// containing the correction's placement. Other kinds are never sent, and a
/// correction no single span contains is not sent: the Conductor applies every
/// accepted speaker correction to its own utterances regardless.
pub fn span_constraints(segmentation: &Value, corrections: &[PlacedCorrection]) -> Vec<Value> {
    let spans = segmentation["spans"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    corrections
        .iter()
        .filter(|c| c.correction["kind"] == "speaker")
        .filter_map(|c| {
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
            let [span] = containing.as_slice() else {
                return None;
            };
            let mut correction = c.correction.clone();
            correction["logical_target_id"] = span["span_id"].clone();
            Some(correction)
        })
        .collect()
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
/// name `reading_ref`; and its declared inputs must be the requested ones,
/// `mention_sets` compared as a set (Cast writes it in ascending digest order).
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
    if wanted.request.operation_id != operation_id {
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
    // A reconcile request names the chapter whose prefix it covers; its output
    // carries no chapter or text of its own, only the requested mention sets.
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
/// A reference array as a set of exact references; None if it repeats one.
fn as_set(list: &Value) -> Option<BTreeSet<ArtifactRef>> {
    let items: Vec<ArtifactRef> = serde_json::from_value(list.clone()).ok()?;
    let set = items.iter().cloned().collect::<BTreeSet<_>>();
    (set.len() == items.len()).then_some(set)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, v: &[u64]) -> Value {
        json!({"schema_id":format!("whisperbook.{id}"),"versions":v})
    }
    fn profile() -> Value {
        json!({"profile_id":"p","adapter_id":"cast","adapter_version":"1","model_assets":[],"settings":{}})
    }
    fn op(id: &str, features: &[&str], inputs: Value, outputs: Value) -> Value {
        json!({"operation_id":id,"operation_versions":[1],"features":features,"input_schema_versions":inputs,"output_schema_versions":outputs,"languages":["fr"],"media_types":[],"profiles":[profile()]})
    }
    fn full() -> Vec<Value> {
        let f = &[CHAPTER_SLICE_FEATURE];
        vec![
            op(
                "cast.segment",
                f,
                json!([s("chapter_slice", &[1]), s("reading_book", &[1, 2])]),
                json!([s("segmentation", &[1, 2])]),
            ),
            op(
                "cast.mentions",
                f,
                json!([
                    s("chapter_slice", &[1]),
                    s("reading_book", &[1, 2]),
                    s("segmentation", &[1, 2])
                ]),
                json!([s("mentions", &[1, 2])]),
            ),
            op(
                "cast.attribute",
                f,
                json!([
                    s("chapter_slice", &[1]),
                    s("reading_book", &[1, 2]),
                    s("segmentation", &[1, 2]),
                    s("mentions", &[1, 2])
                ]),
                json!([s("attribution", &[1, 2])]),
            ),
            op(
                "cast.reconcile",
                &[],
                json!([s("mentions", &[1, 2])]),
                json!([s("cast_candidates", &[1])]),
            ),
        ]
    }
    fn caps(ops: Vec<Value>) -> Capabilities {
        Capabilities::parse(&json!({"wire_version":"1.2.0","adapter_id":"cast","adapter_version":"1","diagnostic":false,"operations":ops})).unwrap()
    }

    #[test]
    fn analysis_mode_table() {
        let edit = |index: usize, field: &str, value: Value| {
            let mut ops = full();
            ops[index][field] = value;
            ops
        };
        let entry_features = |features: Value| {
            let mut ops = full();
            for op in &mut ops {
                op["profiles"][0]["features"] = features.clone();
            }
            ops
        };
        let v1_only = || {
            let mut ops = full();
            for op in &mut ops {
                op["features"] = json!([]);
                for input in op["input_schema_versions"].as_array_mut().unwrap() {
                    if input["schema_id"] == "whisperbook.reading_book" {
                        input["versions"] = json!([1]);
                    }
                }
            }
            ops
        };
        use AnalysisMode::*;
        let cases: Vec<(&str, Vec<Value>, u64, AnalysisMode)> = vec![
            ("all advertised", full(), 2, ChapterSlice),
            ("no operations", vec![], 1, Unavailable),
            (
                "segment lacks feature",
                edit(0, "features", json!([])),
                1,
                WholeBook,
            ),
            (
                "mentions lacks feature",
                edit(1, "features", json!([])),
                2,
                WholeBook,
            ),
            (
                "attribute lacks feature",
                edit(2, "features", json!([])),
                1,
                WholeBook,
            ),
            (
                "pinned entry lists features without the slice token",
                entry_features(json!([])),
                1,
                WholeBook,
            ),
            (
                "pinned entry honours the slice token",
                entry_features(json!([CHAPTER_SLICE_FEATURE])),
                1,
                ChapterSlice,
            ),
            (
                "segment cannot read slices",
                edit(
                    0,
                    "input_schema_versions",
                    json!([s("reading_book", &[1, 2])]),
                ),
                2,
                WholeBook,
            ),
            (
                "attribute cannot read version-2 mention sets",
                edit(
                    2,
                    "input_schema_versions",
                    json!([
                        s("chapter_slice", &[1]),
                        s("reading_book", &[1, 2]),
                        s("segmentation", &[1, 2])
                    ]),
                ),
                1,
                WholeBook,
            ),
            (
                "attribute emits only v1",
                edit(2, "output_schema_versions", json!([s("attribution", &[1])])),
                1,
                WholeBook,
            ),
            (
                "reconcile rejects v2 mention sets",
                edit(3, "input_schema_versions", json!([s("mentions", &[1])])),
                1,
                WholeBook,
            ),
            (
                "unknown operation version",
                edit(1, "operation_versions", json!([2])),
                1,
                Unavailable,
            ),
            (
                "reconcile missing",
                full().into_iter().take(3).collect(),
                1,
                Unavailable,
            ),
            ("v1 reading, no slices", v1_only(), 1, WholeBook),
            (
                "v2 reading, neither slices nor reading_book 2",
                v1_only(),
                2,
                Unavailable,
            ),
        ];
        for (name, ops, version, expected) in cases {
            let decision = analysis_mode(&caps(ops), &profile(), version);
            assert_eq!(decision.mode, expected, "{name}");
            assert_eq!(
                decision.missing_input_versions.is_empty(),
                expected != Unavailable,
                "{name}"
            );
        }
        let decision = analysis_mode(&caps(v1_only()), &profile(), 2);
        assert_eq!(
            decision
                .missing_input_versions
                .iter()
                .map(|m| (m.operation_id.as_str(), m.schema_id.as_str(), m.version))
                .collect::<Vec<_>>(),
            [
                ("cast.segment", "whisperbook.reading_book", 2),
                ("cast.mentions", "whisperbook.reading_book", 2),
                ("cast.attribute", "whisperbook.reading_book", 2),
            ]
        );
    }

    #[test]
    fn span_constraints_table() {
        let segmentation = json!({"spans":[
            {"span_id":"s1","block_id":"b1","range":{"start":0,"end":10},"kind":"narration"},
            {"span_id":"s2","block_id":"b1","range":{"start":10,"end":20},"kind":"dialogue"},
            {"span_id":"s3","block_id":"b2","range":{"start":0,"end":5},"kind":"narration"}]});
        let placed = |id: &str, kind: &str, block: &str, start: usize, end: usize| {
            PlacedCorrection {
                block_id: block.into(),
                range: TextRange { start, end },
                correction: json!({"correction_id":id,"logical_target_id":"lu-x","kind":kind,"value":"lc-a"}),
            }
        };
        let corrections = [
            placed("inside-s2", "speaker", "b1", 12, 15),
            placed("text", "text", "b1", 12, 15),
            placed("inclusion", "inclusion", "b2", 0, 5),
            placed("across-spans", "speaker", "b1", 5, 15),
            placed("other-chapter", "speaker", "b9", 0, 1),
            placed("exact-s3", "speaker", "b2", 0, 5),
        ];
        let result = span_constraints(&segmentation, &corrections);
        assert_eq!(
            result
                .iter()
                .map(|c| (
                    c["correction_id"].as_str().unwrap(),
                    c["logical_target_id"].as_str().unwrap()
                ))
                .collect::<Vec<_>>(),
            [("inside-s2", "s2"), ("exact-s3", "s3")]
        );
        // Everything else in the correction is carried by value, unchanged.
        assert_eq!(result[0]["value"], "lc-a");
        assert!(span_constraints(&segmentation, &[]).is_empty());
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
}
