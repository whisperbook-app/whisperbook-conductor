//! Contracts v2.0 processor protocol surface for `whisperbook-conductor`.
//!
//! Advertises and executes `conductor.plan` (v2) and `conductor.plan_window` (v2)
//! using shared `whisperbook-wire` DTOs, cooperative cancellation, and live events.

use crate::{
    artifact::{ArtifactRef, Store, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION, WIRE_VERSION},
    planner::PlanInput,
    window_plan::execute_plan_window,
    Error, Result,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use whisperbook_wire::{
    cabi::ExecutionContext, CancellationToken, Capabilities, CollectingSink, Coverage,
    CoverageStatus, Event, EventEmitter, EventSink, ExecutionResult, Invocation,
    OperationCapability, ProfileEntry, Provenance, SchemaVersions, TransportKind, WireError,
};

pub const ADAPTER_ID: &str = "whisperbook-conductor";
pub const ADAPTER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROFILE_ID: &str = "conductor-v2";

pub fn default_profile() -> ProfileEntry {
    ProfileEntry {
        profile_id: PROFILE_ID.into(),
        adapter_id: ADAPTER_ID.into(),
        adapter_version: ADAPTER_VERSION.into(),
        model_assets: vec![],
        semantic_settings: Map::new(),
        default_runtime_hints: None,
        languages: Some(vec!["en".into(), "fr".into()]),
        features: Some(vec![]),
        pack: None,
        option_values: None,
        licences: None,
    }
}

pub fn describe() -> Capabilities {
    let sv = |id: &str| SchemaVersions {
        schema_id: format!("whisperbook.{id}"),
        versions: vec![ARTIFACT_SCHEMA_VERSION],
    };
    Capabilities {
        wire_version: WIRE_VERSION.into(),
        adapter_id: ADAPTER_ID.into(),
        adapter_version: ADAPTER_VERSION.into(),
        transport: Some(TransportKind::InProcess),
        diagnostic: false,
        operations: vec![
            OperationCapability {
                operation_id: "conductor.plan".into(),
                operation_versions: vec![OPERATION_VERSION],
                input_schema_versions: vec![
                    sv("reading_book"),
                    sv("segmentation"),
                    sv("attribution"),
                    sv("voice_assignment"),
                    sv("cast_snapshot"),
                    sv("pronunciation_intents"),
                    sv("corrections"),
                ],
                output_schema_versions: vec![sv("script")],
                features: vec![],
                languages: vec!["en".into(), "fr".into()],
                media_types: vec!["application/json".into()],
                profiles: vec![default_profile()],
            },
            OperationCapability {
                operation_id: "conductor.plan_window".into(),
                operation_versions: vec![OPERATION_VERSION],
                input_schema_versions: vec![
                    sv("reading_book"),
                    sv("segmentation"),
                    sv("attribution"),
                    sv("voice_assignment"),
                    sv("cast_snapshot"),
                    sv("pronunciation_intents"),
                    sv("corrections"),
                ],
                output_schema_versions: vec![sv("script"), sv("script_fragment")],
                features: vec![],
                languages: vec!["en".into(), "fr".into()],
                media_types: vec!["application/json".into()],
                profiles: vec![default_profile()],
            },
        ],
    }
}

/// Uniform Contracts v2.0 handler used by `whisperbook_wire::run_cli` and
/// `whisperbook_wire::cabi::run_cabi_call_with_events`.
pub fn handle_execution(ctx: &mut ExecutionContext<'_>) -> whisperbook_wire::Result<()> {
    let store = Store::new(ctx.store.root());
    execute_inner(&store, &ctx.invocation, &mut ctx.emitter, &ctx.cancel).map_err(Error::into_wire)
}

pub fn execute(store: &Store, invocation: &Invocation) -> Vec<Event> {
    let mut sink = CollectingSink::default();
    let cancel = CancellationToken::from_limits(invocation.limits.as_ref());
    execute_with_events(store, invocation, &mut sink, &cancel);
    sink.into_events()
}

pub fn execute_with_events(
    store: &Store,
    invocation: &Invocation,
    sink: &mut dyn EventSink,
    cancel: &CancellationToken,
) {
    let mut emitter = EventEmitter::new(sink, &invocation.execution_id, &invocation.attempt_id);
    if let Err(err) = execute_inner(store, invocation, &mut emitter, cancel) {
        if !emitter.has_terminal() {
            let _ = emitter.terminal_error(&err.into_wire());
        }
    }
}

fn execute_inner(
    store: &Store,
    invocation: &Invocation,
    emitter: &mut EventEmitter<'_>,
    cancel: &CancellationToken,
) -> Result<()> {
    cancel.check()?;

    let req = &invocation.request;
    if req.operation_version != OPERATION_VERSION {
        return Err(Error::Wire(WireError::unsupported(format!(
            "unsupported operation_version {}; expected {OPERATION_VERSION}",
            req.operation_version
        ))));
    }
    if !req.required_features.is_empty() {
        return Err(Error::Wire(WireError::unsupported(
            "unexpected required_features on conductor v2 operation",
        )));
    }
    let profile = &req.execution_profile;
    if profile.adapter_id != ADAPTER_ID
        || profile.adapter_version != ADAPTER_VERSION
        || profile.profile_id != PROFILE_ID
        || !profile.model_assets.is_empty()
        || !profile.semantic_settings.is_empty()
    {
        return Err(Error::Wire(WireError::unsupported(
            "execution_profile does not match advertised conductor-v2 profile",
        )));
    }

    let outputs = match req.operation_id.as_str() {
        "conductor.plan" => run_plan(store, &req.payload, &req.input_artifacts, emitter, cancel)?,
        "conductor.plan_window" => {
            run_plan_window(store, &req.payload, &req.input_artifacts, emitter, cancel)?
        }
        other => {
            return Err(Error::domain(
                "unsupported_operation",
                format!("unknown conductor operation {other}"),
            ));
        }
    };

    let result = ExecutionResult {
        input_dependencies: req.input_artifacts.clone(),
        output_refs: outputs,
        coverage: Coverage {
            status: CoverageStatus::Complete,
            source_ranges: None,
            missing_ranges: None,
        },
        implementation_provenance: Provenance {
            adapter_id: ADAPTER_ID.into(),
            adapter_version: ADAPTER_VERSION.into(),
            execution_profile: profile.to_semantic(),
            diagnostic: false,
        },
        quality_observations: vec![],
    };
    emitter.completed(result)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanPayload {
    reading_book: ArtifactRef,
    segmentation: ArtifactRef,
    attribution: ArtifactRef,
    voice_assignment: ArtifactRef,
    #[serde(default)]
    accepted_cast: Option<ArtifactRef>,
    #[serde(default)]
    pronunciations: Option<ArtifactRef>,
    #[serde(default)]
    constraints: Option<ArtifactRef>,
    #[serde(default)]
    context: Option<Vec<ArtifactRef>>,
}

fn run_plan(
    store: &Store,
    payload: &Value,
    grants: &[ArtifactRef],
    emitter: &mut EventEmitter<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<ArtifactRef>> {
    let p: PlanPayload = serde_json::from_value(payload.clone()).map_err(|e| {
        Error::domain(
            "invalid_input",
            format!("invalid conductor.plan payload: {e}"),
        )
    })?;
    emitter.progress(1, 3, Some("loading v2 chapter inputs".into()))?;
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
    if let Some(ctx) = &p.context {
        for r in ctx {
            if r.media_type == "application/json" {
                store.json_shared(r, grants)?;
            } else {
                store.verify_bytes(r, grants)?;
            }
        }
    }
    cancel.check()?;

    emitter.progress(2, 3, Some("planning v2 chapter script".into()))?;
    let script_doc = crate::planner::plan(&PlanInput {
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
    })?;
    let script_ref = store.write_json(&script_doc)?;
    emitter.artifact(script_ref.clone())?;
    emitter.progress(3, 3, Some("script planned".into()))?;
    Ok(vec![script_ref])
}

fn run_plan_window(
    store: &Store,
    payload: &Value,
    grants: &[ArtifactRef],
    emitter: &mut EventEmitter<'_>,
    cancel: &CancellationToken,
) -> Result<Vec<ArtifactRef>> {
    emitter.progress(1, 2, Some("planning bounded v2 script window".into()))?;
    cancel.check()?;
    let out = execute_plan_window(store, payload, grants)?;
    emitter.artifact(out.script_ref.clone())?;
    emitter.artifact(out.fragment_ref.clone())?;
    emitter.progress(2, 2, Some("script window planned".into()))?;
    Ok(vec![out.script_ref, out.fragment_ref])
}

/// Helper for tests and local calls to get the JSON representation of `describe()`.
pub fn describe_value() -> Value {
    serde_json::to_value(describe()).unwrap_or_else(|_| json!({}))
}
