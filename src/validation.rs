//! Typed artifact envelopes at the adoption boundary. Digest integrity alone
//! cannot prove that a reference has the schema required by its parent field.
use crate::{
    artifact::{ArtifactRef, Store},
    planner::TextRange,
    Error, Result,
};
use serde::Deserialize;
use serde_json::Value;

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
fn invalid(message: impl Into<String>) -> Error {
    Error::domain("invalid_artifact", message)
}
fn nonempty(value: &str, field: &str) -> Result<()> {
    if value.is_empty() {
        Err(invalid(format!("{field} must not be empty")))
    } else {
        Ok(())
    }
}
fn safe(value: u64, field: &str) -> Result<()> {
    if value > MAX_SAFE_INTEGER {
        Err(invalid(format!("{field} exceeds portable integer range")))
    } else {
        Ok(())
    }
}
fn range(value: &TextRange) -> Result<()> {
    if value.start > value.end {
        return Err(invalid("range start exceeds end"));
    }
    safe(value.start as u64, "range.start")?;
    safe(value.end as u64, "range.end")
}
pub(crate) fn reference(reference: &ArtifactRef, schema: &str, media: &str) -> Result<()> {
    reference.validate()?;
    if reference.schema_id != schema
        || !crate::artifact::schema_versions(schema).contains(&reference.schema_version)
        || reference.media_type != media
    {
        return Err(invalid(format!(
            "expected {schema} {media}, received {} v{} {}",
            reference.schema_id, reference.schema_version, reference.media_type
        )));
    }
    Ok(())
}
pub(crate) fn json(
    store: &Store,
    reference: &ArtifactRef,
    schema: &str,
    grants: &[ArtifactRef],
) -> Result<Value> {
    reference_check_json(reference, schema)?;
    store.json(reference, grants)
}
fn reference_check_json(reference_value: &ArtifactRef, schema: &str) -> Result<()> {
    reference(reference_value, schema, "application/json")
}
#[derive(Deserialize)]
struct Header {
    schema_id: String,
    schema_version: u32,
}
fn header(value: &Value, schema: &str) -> Result<u32> {
    let header: Header = serde_json::from_value(value.clone())?;
    if header.schema_id != schema
        || !crate::artifact::schema_versions(schema).contains(&header.schema_version)
    {
        return Err(invalid(format!("expected known {schema} envelope")));
    }
    Ok(header.schema_version)
}
#[derive(Deserialize)]
struct Take {
    render_request: ArtifactRef,
    audio: ArtifactRef,
    take_id: String,
    sample_rate: u64,
    channels: u64,
    sample_frames: u64,
    encoding: Encoding,
    variant_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Encoding {
    PcmS16le,
    Wav,
}
pub(crate) fn audio(reference_value: &ArtifactRef, encoding: &str) -> Result<()> {
    let media = match encoding {
        "pcm_s16le" => "audio/pcm",
        "wav" => "audio/wav",
        _ => return Err(invalid("encoding must be pcm_s16le or wav")),
    };
    reference(reference_value, "whisperbook.audio_bytes", media)
}
pub(crate) fn take(value: &Value) -> Result<()> {
    header(value, "whisperbook.take")?;
    let take: Take = serde_json::from_value(value.clone())?;
    reference_check_json(&take.render_request, "whisperbook.render_request")?;
    audio(
        &take.audio,
        match take.encoding {
            Encoding::PcmS16le => "pcm_s16le",
            Encoding::Wav => "wav",
        },
    )?;
    nonempty(&take.take_id, "take_id")?;
    nonempty(&take.variant_id, "variant_id")?;
    for (name, n) in [
        ("sample_rate", take.sample_rate),
        ("channels", take.channels),
        ("sample_frames", take.sample_frames),
    ] {
        safe(n, name)?;
    }
    if take.sample_rate == 0 || take.channels == 0 {
        return Err(invalid("sample_rate/channels must be positive"));
    }
    Ok(())
}
#[derive(Deserialize)]
struct Render {
    script: ArtifactRef,
    realized_text_map: ArtifactRef,
    utterance_id: String,
    engine_text: String,
    voice_id: String,
    engine_id: String,
    preset_id: String,
    language: String,
    model_assets: Vec<ArtifactRef>,
    settings: serde_json::Map<String, Value>,
    variant_id: String,
    #[serde(default)]
    context: Vec<Context>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Context {
    text: String,
    position: ContextPosition,
    language: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ContextPosition {
    Before,
    After,
}
pub(crate) fn render(value: &Value) -> Result<()> {
    header(value, "whisperbook.render_request")?;
    let render: Render = serde_json::from_value(value.clone())?;
    reference_check_json(&render.script, "whisperbook.script")?;
    reference_check_json(&render.realized_text_map, "whisperbook.realized_text_map")?;
    for (field, text) in [
        ("utterance_id", &render.utterance_id),
        ("voice_id", &render.voice_id),
        ("engine_id", &render.engine_id),
        ("preset_id", &render.preset_id),
        ("language", &render.language),
        ("variant_id", &render.variant_id),
    ] {
        nonempty(text, field)?;
    }
    for asset in render.model_assets {
        asset.validate()?;
    }
    for context in render.context {
        nonempty(&context.language, "context.language")?;
        drop(context.text);
        match context.position {
            ContextPosition::Before | ContextPosition::After => {}
        }
    }
    drop(render.engine_text);
    drop(render.settings);
    Ok(())
}
#[derive(Deserialize)]
struct Script {
    reading_book: ArtifactRef,
    segmentation: ArtifactRef,
    attribution: ArtifactRef,
    voice_assignment: ArtifactRef,
    chapter_id: String,
    utterances: Vec<ScriptUtterance>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptUtterance {
    utterance_id: String,
    block_id: String,
    range: TextRange,
    text: String,
    speaker_kind: SpeakerKind,
    #[serde(default)]
    candidate_id: Option<String>,
    voice_id: String,
    pause_after_ms: u64,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    read_as: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SpeakerKind {
    Candidate,
    Narrator,
    Unknown,
}
pub(crate) fn script(value: &Value) -> Result<()> {
    let version = header(value, "whisperbook.script")?;
    let script: Script = serde_json::from_value(value.clone())?;
    for (r, schema) in [
        (&script.reading_book, "whisperbook.reading_book"),
        (&script.segmentation, "whisperbook.segmentation"),
        (&script.attribution, "whisperbook.attribution"),
        (&script.voice_assignment, "whisperbook.voice_assignment"),
    ] {
        reference_check_json(r, schema)?;
    }
    nonempty(&script.chapter_id, "chapter_id")?;
    let mut ids = std::collections::BTreeSet::new();
    for utterance in script.utterances {
        for (field, text) in [
            ("utterance_id", &utterance.utterance_id),
            ("block_id", &utterance.block_id),
            ("voice_id", &utterance.voice_id),
        ] {
            nonempty(text, field)?;
        }
        if !ids.insert(utterance.utterance_id) {
            return Err(invalid("duplicate utterance_id"));
        }
        range(&utterance.range)?;
        safe(utterance.pause_after_ms, "pause_after_ms")?;
        // Version 2 (reading.block_language.v1) carries exactly one language per utterance.
        match (version, &utterance.language) {
            (1, Some(_)) => return Err(invalid("script version 1 cannot carry language")),
            (2, None) => return Err(invalid("script version 2 requires utterance language")),
            (_, Some(language)) => nonempty(language, "language")?,
            _ => {}
        }
        // read_as is the render language when it differs from the text language.
        if let Some(read_as) = &utterance.read_as {
            nonempty(read_as, "read_as")?;
            if version != 2 || Some(read_as) == utterance.language.as_ref() {
                return Err(invalid(
                    "read_as needs a version 2 utterance in another language",
                ));
            }
        }
        match (utterance.speaker_kind, utterance.candidate_id) {
            (SpeakerKind::Candidate, Some(id)) => nonempty(&id, "candidate_id")?,
            (SpeakerKind::Candidate, None) => {
                return Err(invalid("candidate speaker requires candidate_id"))
            }
            (_, Some(_)) => return Err(invalid("only candidate speaker may carry candidate_id")),
            _ => {}
        }
        drop(utterance.text);
    }
    for (field, schema) in [
        ("accepted_cast", "whisperbook.cast_snapshot"),
        ("pronunciations", "whisperbook.pronunciation_intents"),
        ("constraints", "whisperbook.corrections"),
    ] {
        if let Some(value) = value.get(field) {
            let r: ArtifactRef = serde_json::from_value(value.clone())?;
            reference_check_json(&r, schema)?;
        }
    }
    if let Some(context) = value.get("context") {
        for r in serde_json::from_value::<Vec<ArtifactRef>>(context.clone())? {
            r.validate()?;
        }
    }
    Ok(())
}
#[derive(Deserialize)]
struct Realization {
    script: ArtifactRef,
    utterance_id: String,
    engine_text: String,
    segments: Vec<MapSegment>,
    realization_version: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapSegment {
    reading_range: TextRange,
    engine_range: TextRange,
}
pub(crate) fn realization(value: &Value) -> Result<()> {
    header(value, "whisperbook.realized_text_map")?;
    let map: Realization = serde_json::from_value(value.clone())?;
    reference_check_json(&map.script, "whisperbook.script")?;
    nonempty(&map.utterance_id, "utterance_id")?;
    nonempty(&map.realization_version, "realization_version")?;
    for segment in map.segments {
        range(&segment.reading_range)?;
        range(&segment.engine_range)?;
    }
    drop(map.engine_text);
    Ok(())
}
#[derive(Deserialize)]
struct Timing {
    take: ArtifactRef,
    audio: ArtifactRef,
    render_request: ArtifactRef,
    sample_rate: u64,
    method: String,
    confidence: f64,
    granularity: Granularity,
    intervals: Vec<Interval>,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Granularity {
    Sentence,
    Word,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Interval {
    text_range: TextRange,
    start_frame: u64,
    end_frame: u64,
}
pub(crate) fn timing(value: &Value) -> Result<()> {
    header(value, "whisperbook.timing")?;
    let timing: Timing = serde_json::from_value(value.clone())?;
    reference_check_json(&timing.take, "whisperbook.take")?;
    reference_check_json(&timing.render_request, "whisperbook.render_request")?;
    timing.audio.validate()?;
    if timing.audio.schema_id != "whisperbook.audio_bytes"
        || timing.audio.schema_version != 1
        || !["audio/pcm", "audio/wav"].contains(&timing.audio.media_type.as_str())
    {
        return Err(invalid(
            "timing audio must reference supported audio_bytes v1",
        ));
    }
    safe(timing.sample_rate, "sample_rate")?;
    if timing.sample_rate == 0 {
        return Err(invalid("sample_rate must be positive"));
    }
    nonempty(&timing.method, "method")?;
    if !(0.0..=1.0).contains(&timing.confidence) {
        return Err(invalid("confidence outside [0,1]"));
    }
    for interval in timing.intervals {
        range(&interval.text_range)?;
        safe(interval.start_frame, "start_frame")?;
        safe(interval.end_frame, "end_frame")?;
    }
    match timing.granularity {
        Granularity::Sentence | Granularity::Word => {}
    }
    Ok(())
}
