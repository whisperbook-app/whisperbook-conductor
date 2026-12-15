//! Strict Contracts v2.0 artifact validation for script, render_request, take,
//! audio (Ogg/Opus, WAV PCM-16, PCM s16le), timing, and pronunciation_intents.

use crate::{
    artifact::{validate_ref, ArtifactRef, Store, ARTIFACT_SCHEMA_VERSION},
    planner::TextRange,
    Error, Result,
};
use serde::Deserialize;
use serde_json::{Map, Value};

fn invalid(code: &str, message: impl Into<String>) -> Error {
    Error::domain(code, message)
}

fn nonempty(value: &str, code: &str, name: &str) -> Result<()> {
    if value.is_empty() {
        return Err(invalid(code, format!("{name} must not be empty")));
    }
    Ok(())
}

pub fn reference(artifact: &ArtifactRef, schema: &str, media: &str) -> Result<()> {
    validate_ref(artifact)?;
    if artifact.schema_id != schema
        || artifact.schema_version != ARTIFACT_SCHEMA_VERSION
        || artifact.media_type != media
    {
        return Err(invalid(
            "invalid_artifact",
            format!("expected {schema} v{ARTIFACT_SCHEMA_VERSION} ({media})"),
        ));
    }
    Ok(())
}

pub fn audio(artifact: &ArtifactRef, encoding: &str) -> Result<()> {
    let media = match encoding {
        "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "pcm_s16le" => "audio/pcm",
        _ => {
            return Err(invalid(
                "unsupported_audio",
                "encoding must be opus, wav, or pcm_s16le",
            ));
        }
    };
    reference(artifact, "whisperbook.audio_bytes", media)
}

pub fn json(
    store: &Store,
    artifact: &ArtifactRef,
    schema: &str,
    grants: &[ArtifactRef],
) -> Result<Value> {
    reference(artifact, schema, "application/json")?;
    store.json(artifact, grants)
}

#[derive(Deserialize)]
struct ScriptDoc {
    schema_id: String,
    schema_version: u32,
    reading_book: ArtifactRef,
    segmentation: ArtifactRef,
    attribution: ArtifactRef,
    voice_assignment: ArtifactRef,
    #[serde(default)]
    pronunciations: Option<ArtifactRef>,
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
    speaker_kind: String,
    #[serde(default)]
    candidate_id: Option<String>,
    voice_id: String,
    pause_after_ms: u64,
    language: String,
    #[serde(default)]
    read_as: Option<String>,
}

pub fn script(doc: &Value) -> Result<()> {
    let s: ScriptDoc = serde_json::from_value(doc.clone())
        .map_err(|e| invalid("invalid_script", e.to_string()))?;
    if s.schema_id != "whisperbook.script" || s.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(invalid("invalid_script", "expected script v2"));
    }
    reference(
        &s.reading_book,
        "whisperbook.reading_book",
        "application/json",
    )?;
    reference(
        &s.segmentation,
        "whisperbook.segmentation",
        "application/json",
    )?;
    reference(
        &s.attribution,
        "whisperbook.attribution",
        "application/json",
    )?;
    reference(
        &s.voice_assignment,
        "whisperbook.voice_assignment",
        "application/json",
    )?;
    if let Some(p) = &s.pronunciations {
        reference(p, "whisperbook.pronunciation_intents", "application/json")?;
    }
    nonempty(&s.chapter_id, "invalid_script", "chapter_id")?;
    for u in s.utterances {
        nonempty(&u.utterance_id, "invalid_script", "utterance_id")?;
        nonempty(&u.block_id, "invalid_script", "block_id")?;
        nonempty(&u.voice_id, "invalid_script", "voice_id")?;
        nonempty(&u.language, "invalid_script", "language")?;
        if let Some(read_as) = &u.read_as {
            nonempty(read_as, "invalid_script", "read_as")?;
        }
        let _ = (u.range.start, u.range.end, u.text.len(), u.pause_after_ms);
        match (u.speaker_kind.as_str(), u.candidate_id.as_deref()) {
            ("candidate", Some(id)) if !id.is_empty() => {}
            ("narrator" | "unknown", None) => {}
            _ => {
                return Err(invalid(
                    "invalid_script",
                    "invalid speaker_kind/candidate_id",
                ))
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct RenderDoc {
    schema_id: String,
    schema_version: u32,
    script: ArtifactRef,
    realized_text_map: ArtifactRef,
    utterance_id: String,
    engine_text: String,
    voice_id: String,
    engine_id: String,
    preset_id: String,
    language: String,
    model_assets: Vec<ArtifactRef>,
    semantic_settings: Map<String, Value>,
    #[serde(default)]
    pronunciations: Option<ArtifactRef>,
    #[serde(default)]
    mastering: Option<Value>,
    variant_id: String,
    #[serde(default)]
    context: Option<Vec<RenderContext>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderContext {
    text: String,
    position: String,
    language: String,
}

pub fn render(doc: &Value) -> Result<()> {
    let r: RenderDoc = serde_json::from_value(doc.clone())
        .map_err(|e| invalid("invalid_render", e.to_string()))?;
    if r.schema_id != "whisperbook.render_request" || r.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(invalid("invalid_render", "expected render_request v2"));
    }
    reference(&r.script, "whisperbook.script", "application/json")?;
    reference(
        &r.realized_text_map,
        "whisperbook.realized_text_map",
        "application/json",
    )?;
    if let Some(p) = &r.pronunciations {
        reference(p, "whisperbook.pronunciation_intents", "application/json")?;
    }
    for (name, value) in [
        ("utterance_id", r.utterance_id.as_str()),
        ("voice_id", r.voice_id.as_str()),
        ("engine_id", r.engine_id.as_str()),
        ("preset_id", r.preset_id.as_str()),
        ("language", r.language.as_str()),
        ("variant_id", r.variant_id.as_str()),
    ] {
        nonempty(value, "invalid_render", name)?;
    }
    let _ = (r.engine_text.len(), r.semantic_settings.len(), r.mastering);
    for asset in r.model_assets {
        validate_ref(&asset)?;
    }
    if let Some(context) = r.context {
        for item in context {
            if !["before", "after"].contains(&item.position.as_str()) {
                return Err(invalid("invalid_render", "invalid context position"));
            }
            nonempty(&item.language, "invalid_render", "context.language")?;
            let _ = item.text.len();
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct RealizationDoc {
    schema_id: String,
    schema_version: u32,
    script: ArtifactRef,
    utterance_id: String,
    engine_text: String,
    segments: Vec<RealizationSegment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RealizationSegment {
    reading_range: TextRange,
    engine_range: TextRange,
}

pub fn realization(doc: &Value) -> Result<()> {
    let m: RealizationDoc = serde_json::from_value(doc.clone())
        .map_err(|e| invalid("invalid_realization_map", e.to_string()))?;
    if m.schema_id != "whisperbook.realized_text_map" || m.schema_version != ARTIFACT_SCHEMA_VERSION
    {
        return Err(invalid(
            "invalid_realization_map",
            "expected realized_text_map v2",
        ));
    }
    reference(&m.script, "whisperbook.script", "application/json")?;
    nonempty(&m.utterance_id, "invalid_realization_map", "utterance_id")?;
    for seg in &m.segments {
        if seg.reading_range.end <= seg.reading_range.start
            || seg.engine_range.end <= seg.engine_range.start
            || seg.engine_range.end > m.engine_text.len()
            || !m.engine_text.is_char_boundary(seg.engine_range.start)
            || !m.engine_text.is_char_boundary(seg.engine_range.end)
        {
            return Err(invalid(
                "invalid_realization_map",
                "invalid segment reading_range or engine_range",
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineTiming {
    pub method: String,
    pub confidence: f64,
    pub granularity: String,
    pub intervals: Vec<TimingInterval>,
}

#[derive(Deserialize)]
struct TakeDoc {
    schema_id: String,
    schema_version: u32,
    render_request: ArtifactRef,
    audio: ArtifactRef,
    take_id: String,
    sample_rate: u64,
    channels: u64,
    sample_frames: u64,
    encoding: String,
    #[serde(default)]
    pre_skip_frames: Option<u64>,
    #[serde(default)]
    loudness_lufs: Option<f64>,
    #[serde(default)]
    inline_timing: Option<InlineTiming>,
    variant_id: String,
}

pub fn take(doc: &Value) -> Result<()> {
    let t: TakeDoc =
        serde_json::from_value(doc.clone()).map_err(|e| invalid("invalid_take", e.to_string()))?;
    if t.schema_id != "whisperbook.take" || t.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(invalid("invalid_take", "expected take v2"));
    }
    reference(
        &t.render_request,
        "whisperbook.render_request",
        "application/json",
    )?;
    audio(&t.audio, &t.encoding)?;
    nonempty(&t.take_id, "invalid_take", "take_id")?;
    nonempty(&t.variant_id, "invalid_take", "variant_id")?;
    if t.sample_rate == 0 || t.channels == 0 || t.sample_frames == 0 {
        return Err(invalid("invalid_audio", "invalid take sample metadata"));
    }
    if let Some(lufs) = t.loudness_lufs {
        if !lufs.is_finite() || !(-70.0..=0.0).contains(&lufs) {
            return Err(invalid("invalid_take", "loudness_lufs outside [-70, 0]"));
        }
    }
    let _ = t.pre_skip_frames;
    if let Some(inline) = &t.inline_timing {
        nonempty(&inline.method, "invalid_timing", "inline_timing.method")?;
        if !matches!(inline.granularity.as_str(), "sentence" | "word") {
            return Err(invalid(
                "invalid_timing",
                "inline_timing.granularity must be sentence or word",
            ));
        }
        if !inline.confidence.is_finite() || !(0.0..=1.0).contains(&inline.confidence) {
            return Err(invalid(
                "invalid_timing",
                "inline_timing.confidence outside [0, 1]",
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct TimingDoc {
    schema_id: String,
    schema_version: u32,
    take: ArtifactRef,
    audio: ArtifactRef,
    render_request: ArtifactRef,
    sample_rate: u64,
    method: String,
    confidence: f64,
    granularity: String,
    intervals: Vec<TimingInterval>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimingInterval {
    pub text_range: TextRange,
    pub start_frame: u64,
    pub end_frame: u64,
}

pub fn timing(doc: &Value) -> Result<()> {
    let t: TimingDoc = serde_json::from_value(doc.clone())
        .map_err(|e| invalid("invalid_timing", e.to_string()))?;
    if t.schema_id != "whisperbook.timing" || t.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(invalid("invalid_timing", "expected timing v2"));
    }
    reference(&t.take, "whisperbook.take", "application/json")?;
    validate_ref(&t.audio)?;
    if t.audio.schema_id != "whisperbook.audio_bytes" {
        return Err(invalid("invalid_timing", "expected audio_bytes"));
    }
    reference(
        &t.render_request,
        "whisperbook.render_request",
        "application/json",
    )?;
    nonempty(&t.method, "invalid_timing", "method")?;
    if !matches!(t.granularity.as_str(), "sentence" | "word") {
        return Err(invalid(
            "invalid_timing",
            "granularity must be sentence or word",
        ));
    }
    if t.sample_rate == 0 || !t.confidence.is_finite() || !(0.0..=1.0).contains(&t.confidence) {
        return Err(invalid("invalid_timing", "invalid timing metadata"));
    }
    let _ = t.intervals.len();
    Ok(())
}

/// Validate ordered timing intervals against `engine_text` and total audio `frames`.
pub fn validate_timing_intervals(
    intervals: &[Value],
    engine_text: &str,
    frames: u64,
) -> Result<()> {
    let mut last_frame = 0u64;
    let mut last_text = 0usize;
    for interval in intervals {
        let text: TextRange = serde_json::from_value(interval["text_range"].clone())
            .map_err(|e| invalid("invalid_timing", e.to_string()))?;
        text.slice(engine_text)?;
        let start = interval["start_frame"]
            .as_u64()
            .ok_or_else(|| invalid("invalid_timing", "missing start_frame"))?;
        let end = interval["end_frame"]
            .as_u64()
            .ok_or_else(|| invalid("invalid_timing", "missing end_frame"))?;
        if start < last_frame
            || start >= end
            || end > frames
            || text.start < last_text
            || text.start >= text.end
        {
            return Err(invalid(
                "invalid_timing",
                "overlapping or out-of-bounds timing interval",
            ));
        }
        last_frame = end;
        last_text = text.end;
    }
    Ok(())
}

pub fn pronunciations(doc: &Value) -> Result<()> {
    if doc["schema_id"] != "whisperbook.pronunciation_intents"
        || doc["schema_version"] != ARTIFACT_SCHEMA_VERSION
    {
        return Err(invalid(
            "invalid_artifact",
            "expected pronunciation_intents v2",
        ));
    }
    let entries = doc["entries"]
        .as_array()
        .ok_or_else(|| invalid("invalid_artifact", "pronunciation_intents missing entries"))?;
    for entry in entries {
        let obj = entry
            .as_object()
            .ok_or_else(|| invalid("invalid_artifact", "pronunciation entry must be object"))?;
        for req in ["intent_id", "written", "language", "scope"] {
            let val = obj.get(req).and_then(Value::as_str).unwrap_or_default();
            nonempty(val, "invalid_artifact", req)?;
        }
        let has_spoken = obj
            .get("spoken")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let has_ipa = obj
            .get("ipa")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_spoken && !has_ipa {
            return Err(invalid(
                "invalid_artifact",
                "pronunciation entry must provide spoken or ipa",
            ));
        }
        match obj["scope"].as_str() {
            Some("book") => {}
            Some("anchor") if obj.get("anchor").is_some() => {}
            _ => {
                return Err(invalid(
                    "invalid_artifact",
                    "invalid pronunciation entry scope",
                ));
            }
        }
    }
    Ok(())
}

/// Validate audio byte payload for `opus` (Ogg/Opus), `wav` (RIFF PCM 16-bit), or `pcm_s16le`.
pub fn validate_audio_bytes(
    bytes: &[u8],
    encoding: &str,
    frames: u64,
    rate: u64,
    channels: u64,
    pre_skip_frames: Option<u64>,
) -> Result<()> {
    match encoding {
        "pcm_s16le" => {
            if frames.checked_mul(channels).and_then(|n| n.checked_mul(2))
                != Some(bytes.len() as u64)
            {
                return Err(invalid(
                    "invalid_audio",
                    "PCM frame metadata differs from bytes",
                ));
            }
            Ok(())
        }
        "wav" => validate_wav_bytes(bytes, frames, rate, channels),
        "opus" => validate_ogg_opus_bytes(bytes, channels, pre_skip_frames),
        _ => Err(invalid(
            "unsupported_audio",
            "only opus, wav, and pcm_s16le audio encodings are supported",
        )),
    }
}

fn validate_wav_bytes(bytes: &[u8], frames: u64, rate: u64, channels: u64) -> Result<()> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid("invalid_audio", "invalid RIFF/WAVE header"));
    }
    if u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize + 8 != bytes.len() {
        return Err(invalid("invalid_audio", "RIFF length mismatch"));
    }
    let mut offset = 12;
    let mut format = None;
    let mut data_len = None;
    while offset + 8 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(len)
            .ok_or_else(|| invalid("invalid_audio", "WAV size overflow"))?;
        if end > bytes.len() {
            return Err(invalid("invalid_audio", "truncated WAV chunk"));
        }
        if &bytes[offset..offset + 4] == b"fmt " {
            if len < 16 {
                return Err(invalid("invalid_audio", "short WAV fmt"));
            }
            format = Some((
                u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap()),
                u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap()) as u64,
                u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap()) as u64,
                u16::from_le_bytes(bytes[start + 12..start + 14].try_into().unwrap()) as u64,
                u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap()) as u64,
            ));
        }
        if &bytes[offset..offset + 4] == b"data" && data_len.replace(len).is_some() {
            return Err(invalid("invalid_audio", "multiple WAV data chunks"));
        }
        offset = end + (len % 2);
    }
    let Some((code, ch, sr, align, bits)) = format else {
        return Err(invalid("invalid_audio", "missing WAV fmt"));
    };
    if code != 1
        || ch != channels
        || sr != rate
        || bits != 16
        || align != channels * 2
        || data_len.map(|n| n as u64) != frames.checked_mul(align)
    {
        return Err(invalid("invalid_audio", "WAV PCM metadata mismatch"));
    }
    Ok(())
}

/// Validate RFC 7845 Ogg/Opus framing: OggS pages, OpusHead header (version, channels, pre-skip),
/// OpusTags page, and at least one audio data page.
fn validate_ogg_opus_bytes(
    bytes: &[u8],
    channels: u64,
    expected_pre_skip: Option<u64>,
) -> Result<()> {
    let mut offset = 0usize;
    let mut page_idx = 0usize;
    let mut saw_opus_head = false;
    let mut saw_opus_tags = false;
    let mut saw_audio_page = false;

    while offset < bytes.len() {
        if offset + 27 > bytes.len() || &bytes[offset..offset + 4] != b"OggS" {
            return Err(invalid(
                "invalid_audio",
                "invalid OggS page capture pattern",
            ));
        }
        let seg_count = bytes[offset + 26] as usize;
        let seg_table_end = offset + 27 + seg_count;
        if seg_table_end > bytes.len() {
            return Err(invalid("invalid_audio", "truncated Ogg segment table"));
        }
        let body_len: usize = bytes[offset + 27..seg_table_end]
            .iter()
            .map(|&b| b as usize)
            .sum();
        let body_end = seg_table_end
            .checked_add(body_len)
            .ok_or_else(|| invalid("invalid_audio", "Ogg page length overflow"))?;
        if body_end > bytes.len() {
            return Err(invalid("invalid_audio", "truncated Ogg page body"));
        }
        let body = &bytes[seg_table_end..body_end];
        if page_idx == 0 {
            if body.len() < 19 || &body[0..8] != b"OpusHead" {
                return Err(invalid(
                    "invalid_audio",
                    "first Ogg page must contain OpusHead",
                ));
            }
            let version = body[8];
            let head_channels = body[9] as u64;
            let pre_skip = u16::from_le_bytes([body[10], body[11]]) as u64;
            if (version & 0xF0) != 0 || version == 0 {
                return Err(invalid("invalid_audio", "unsupported OpusHead version"));
            }
            if head_channels != channels {
                return Err(invalid(
                    "invalid_audio",
                    "OpusHead channel count differs from take metadata",
                ));
            }
            if let Some(exp) = expected_pre_skip {
                if pre_skip != exp {
                    return Err(invalid(
                        "invalid_audio",
                        "OpusHead pre_skip differs from take metadata",
                    ));
                }
            }
            saw_opus_head = true;
        } else if page_idx == 1 {
            if body.len() < 8 || &body[0..8] != b"OpusTags" {
                return Err(invalid(
                    "invalid_audio",
                    "second Ogg page must contain OpusTags",
                ));
            }
            saw_opus_tags = true;
        } else if !body.is_empty() {
            saw_audio_page = true;
        }
        offset = body_end;
        page_idx += 1;
    }

    if !saw_opus_head || !saw_opus_tags || !saw_audio_page {
        return Err(invalid(
            "invalid_audio",
            "Ogg/Opus stream missing OpusHead, OpusTags, or audio frames",
        ));
    }
    Ok(())
}
