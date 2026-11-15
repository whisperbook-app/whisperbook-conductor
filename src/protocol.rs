//! Portable processor wire adapter; this module does not open a book database.
use crate::{
    artifact::{canonical, reference, ArtifactRef, Store},
    planner::{self, PlanPayload},
    window_plan::{self, PlanWindowPayload},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
pub const WINDOW_FEATURE: &str = "conductor.script_windows.v1";
/// Capability-only token, advertised by `conductor.plan_window` alone and
/// never accepted in a request's `required_features`.
pub const DEREFERENCED_FEATURE: &str = crate::capabilities::GRANTS_DEREFERENCED_FEATURE;
pub const UTTERANCE_ANCHOR_FEATURE: &str = "conductor.utterance_anchor.v1";
pub const FEATURES: [&str; 9] = [
    "conductor.chapter_selection.v1",
    "conductor.undo_correction.v1",
    "conductor.snapshot.v2",
    crate::analysis::CHAPTER_SLICE_FEATURE,
    crate::language::BLOCK_LANGUAGE_FEATURE,
    // conductor.plan needs grants for its payload references only. The token
    // is neither advertised for it nor accepted in its required_features.
    DEREFERENCED_FEATURE,
    // set_cast_processor, adopt_analysis and work `analysis`.
    "conductor.cast_analysis.v1",
    // set_voice_capabilities, voice_language_policy and read_as in effective Scripts.
    "conductor.voice_languages.v1",
    // Capability only: enable_character_identity switches a book to identity by
    // anchored lines (docs/adr/0006, 0018). The token says a book can be
    // switched, not that any is. On a switched book only: derived candidates
    // until heard, accept_cast confirmed_merge, merge_characters,
    // separate_characters, snapshot and head character_identity, snapshot
    // identity_proposals and one reconcile per chapter prefix.
    "conductor.character_identity.v1",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionProfile {
    pub profile_id: String,
    pub adapter_id: String,
    pub adapter_version: String,
    pub model_assets: Vec<ArtifactRef>,
    pub settings: serde_json::Map<String, Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub operation_id: String,
    pub operation_version: u32,
    pub payload: Value,
    pub input_artifacts: Vec<ArtifactRef>,
    pub required_features: Vec<String>,
    pub execution_profile: ExecutionProfile,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_input_bytes: Option<u64>,
    pub max_output_bytes: Option<u64>,
    pub max_wall_ms: Option<u64>,
    pub max_memory_bytes: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    pub execution_id: String,
    pub attempt_id: String,
    pub request: Request,
    #[serde(default)]
    pub limits: Limits,
}
pub struct ExecutionContext<'a> {
    pub store: &'a Store,
    pub cancelled: Arc<AtomicBool>,
    pub limits: Limits,
}
impl<'a> ExecutionContext<'a> {
    pub fn new(store: &'a Store, limits: Limits) -> Self {
        Self {
            store,
            cancelled: Arc::new(AtomicBool::new(false)),
            limits,
        }
    }
    fn check(&self, start: std::time::Instant) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(Error::domain("cancelled", "execution cancelled"));
        }
        if self
            .limits
            .max_wall_ms
            .is_some_and(|ms| start.elapsed().as_millis() > ms as u128)
        {
            return Err(Error::domain("resource_exhausted", "wall time limit"));
        }
        Ok(())
    }
}
// Implementation patches retain the published pure-planner execution identity.
// This version participates in pinned derivations and proposal provenance.
const EXECUTION_VERSION: &str = "1.0.0";
pub fn describe() -> Value {
    let schema = |name: &str| {
        let id = format!("whisperbook.{name}");
        json!({"versions":crate::artifact::schema_versions(&id),"schema_id":id})
    };
    // Window planning accepts and emits version-1 artifacts only.
    let window_schema =
        |name: &str| json!({"schema_id":format!("whisperbook.{name}"),"versions":[1]});
    let profile = json!({"profile_id":"default","adapter_id":"whisperbook-conductor","adapter_version":EXECUTION_VERSION,"model_assets":[],"settings":{}});
    // Only conductor.plan_window advertises the grant capability.
    let mut book_features = FEATURES.to_vec();
    book_features.retain(|feature| *feature != DEREFERENCED_FEATURE);
    book_features.push(WINDOW_FEATURE);
    book_features.push(UTTERANCE_ANCHOR_FEATURE);
    let mut window_profile = profile.clone();
    window_profile["features"] = json!([WINDOW_FEATURE, DEREFERENCED_FEATURE]);
    json!({"wire_version":"1.2.0","adapter_id":"whisperbook-conductor","adapter_version":EXECUTION_VERSION,"diagnostic":false,"operations":[
        {"operation_id":"conductor.plan","operation_versions":[1],"input_schema_versions":[schema("reading_book"),schema("segmentation"),schema("attribution"),schema("voice_assignment")],"output_schema_versions":[schema("script")],"features":book_features,"languages":["en","fr"],"media_types":["application/json"],"profiles":[profile]},
        {"operation_id":"conductor.plan_window","operation_versions":[1],"input_schema_versions":[window_schema("reading_book"),window_schema("segmentation"),window_schema("attribution"),window_schema("voice_assignment")],"output_schema_versions":[window_schema("script_fragment"),window_schema("script")],"features":[WINDOW_FEATURE,DEREFERENCED_FEATURE],"languages":["en","fr"],"media_types":["application/json"],"profiles":[window_profile]}
    ]})
}
pub fn execute(invocation: &Invocation, store: &Store) -> Vec<Value> {
    let context = ExecutionContext::new(store, invocation.limits.clone());
    execute_with_context(invocation, &context)
}
pub fn execute_with_context(inv: &Invocation, ctx: &ExecutionContext<'_>) -> Vec<Value> {
    let base = |sequence: u64, event_type: &str| json!({"execution_id":inv.execution_id,"attempt_id":inv.attempt_id,"sequence":sequence,"type":event_type});
    let outcome = (|| {
        let started = std::time::Instant::now();
        ctx.check(started)?;
        if inv.execution_id.is_empty() || inv.attempt_id.is_empty() {
            return Err(Error::domain(
                "invalid_input",
                "execution and attempt IDs must not be empty",
            ));
        }
        let req = &inv.request;
        let is_window = req.operation_id == "conductor.plan_window";
        if is_window
            && !req
                .required_features
                .iter()
                .any(|feature| feature == WINDOW_FEATURE)
        {
            return Err(Error::domain(
                "invalid_input",
                "plan_window requires conductor.script_windows.v1",
            ));
        }
        if (!is_window && req.operation_id != "conductor.plan")
            || req.operation_version != 1
            || req.required_features.iter().any(|feature| {
                if is_window {
                    feature != WINDOW_FEATURE
                } else {
                    feature == DEREFERENCED_FEATURE || !FEATURES.contains(&feature.as_str())
                }
            })
        {
            return Err(Error::domain(
                "unsupported",
                "operation/version/required features unsupported",
            ));
        }
        let profile = &req.execution_profile;
        if profile.adapter_id != "whisperbook-conductor"
            || profile.adapter_version != EXECUTION_VERSION
            || profile.profile_id != "default"
            || !profile.model_assets.is_empty()
            || !profile.settings.is_empty()
        {
            return Err(Error::domain(
                "unsupported",
                "only the advertised default pure planner profile is implemented",
            ));
        }
        if ctx.limits.max_memory_bytes.is_some() {
            return Err(Error::domain(
                "unsupported",
                "per-execution memory enforcement is owned by the host process adapter",
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut input_bytes = 0u64;
        for r in &req.input_artifacts {
            if seen.insert(r) {
                input_bytes = input_bytes
                    .checked_add(r.byte_length)
                    .ok_or_else(|| Error::domain("resource_exhausted", "input size overflow"))?;
            }
        }
        if ctx
            .limits
            .max_input_bytes
            .is_some_and(|limit| input_bytes > limit)
        {
            return Err(Error::domain("resource_exhausted", "input byte limit"));
        }
        if is_window {
            let p: PlanWindowPayload = serde_json::from_value(req.payload.clone())?;
            // Decide unsupported versions from references before opening any bytes.
            for input in [
                &p.reading_book,
                &p.segmentation,
                &p.attribution,
                &p.voice_assignment,
            ] {
                if input.schema_version != 1 {
                    return Err(Error::domain(
                        "unsupported",
                        "plan_window supports only version-1 inputs",
                    ));
                }
            }
            p.validate()?;
            // This operation advertises dereferenced grants as a capability,
            // never a required-feature selector. The pure window planner
            // reads exactly these four JSON artifacts. Store::json verifies
            // each complete grant/ref, digest, byte length, envelope and JCS
            // once; nested references are semantic inputs, not extra reads.
            ctx.check(started)?;
            let planned = window_plan::plan_window(
                &p,
                &ctx.store.json(&p.reading_book, &req.input_artifacts)?,
                &ctx.store.json(&p.segmentation, &req.input_artifacts)?,
                &ctx.store.json(&p.attribution, &req.input_artifacts)?,
                &ctx.store.json(&p.voice_assignment, &req.input_artifacts)?,
            )?;
            let script_ref = reference(&planned.script)?;
            let fragment = planned.fragment(&script_ref);
            let output_bytes = script_ref
                .byte_length
                .checked_add(canonical(&fragment)?.len() as u64)
                .ok_or_else(|| Error::domain("resource_exhausted", "output size overflow"))?;
            if ctx
                .limits
                .max_output_bytes
                .is_some_and(|limit| output_bytes > limit)
            {
                return Err(Error::domain("resource_exhausted", "output byte limit"));
            }
            ctx.check(started)?;
            ctx.store.write_json(&planned.script)?;
            let fragment_ref = ctx.store.write_json(&fragment)?;
            let complete =
                planned.start_ordinal == 0 && planned.end_ordinal == planned.total_utterances;
            return Ok((vec![fragment_ref, script_ref], complete));
        }
        let p: PlanPayload = serde_json::from_value(req.payload.clone())?;
        // conductor.plan needs grants for its payload references only; a
        // version-2 input's chapter_slice is verified by recomputation. A
        // nested reference the request does grant is verified as before, so
        // a full-closure grant list keeps its full-closure checks.
        ctx.store
            .verify_granted_closure(&req.payload, &req.input_artifacts)?;
        ctx.check(started)?;
        let script = planner::plan_with(
            &p,
            &ctx.store.json(&p.reading_book, &req.input_artifacts)?,
            &ctx.store.json(&p.segmentation, &req.input_artifacts)?,
            &ctx.store.json(&p.attribution, &req.input_artifacts)?,
            &ctx.store.json(&p.voice_assignment, &req.input_artifacts)?,
            planner::PlanFeatures::from_required(&req.required_features),
        )?;
        let bytes = canonical(&script)?;
        if ctx
            .limits
            .max_output_bytes
            .is_some_and(|limit| bytes.len() as u64 > limit)
        {
            return Err(Error::domain("resource_exhausted", "output byte limit"));
        }
        ctx.check(started)?;
        let output = ctx.store.write_json(&script)?;
        Ok((vec![output], true))
    })();
    match outcome {
        Ok((outputs, complete)) => {
            let mut events = outputs
                .iter()
                .enumerate()
                .map(|(sequence, output)| {
                    let mut artifact = base(sequence as u64, "artifact");
                    artifact["artifact"] = json!(output);
                    artifact
                })
                .collect::<Vec<_>>();
            let mut done = base(events.len() as u64, "completed");
            done["result"] = json!({"input_dependencies":inv.request.input_artifacts,"output_refs":outputs,"coverage":{"status":if complete {"complete"} else {"partial"}},"implementation_provenance":{"adapter_id":"whisperbook-conductor","adapter_version":EXECUTION_VERSION,"execution_profile":inv.request.execution_profile,"diagnostic":false},"quality_observations":[{"code":"semantic_plan","message":"Ordered semantic script; no speech or model quality assertion.","severity":"info"}]});
            events.push(done);
            events
        }
        Err(error) => {
            let mut event = base(
                0,
                if error.code() == "cancelled" {
                    "cancelled"
                } else {
                    "failed"
                },
            );
            let code = match error.code() {
                "unsupported" | "unsupported_feature" => "unsupported",
                "stale_window" => "conflict",
                "resource_exhausted" => "resource_exhausted",
                "cancelled" => "cancelled",
                "artifact_integrity" | "digest_collision" => "integrity_failure",
                "artifact_io" | "storage_error" => "unavailable",
                _ => "invalid_input",
            };
            event["error"] = json!({"code":code,"message":error.to_string(),"retryable":false});
            vec![event]
        }
    }
}

#[cfg(test)]
#[path = "protocol_grants_tests.rs"]
mod grants_tests;
