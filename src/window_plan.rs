//! Stateless fixed windows of the canonical conductor.plan utterance sequence.
//! The four input references decide that sequence: a version-2 reading_book
//! yields the Script version 2 sequence, split at language boundaries, and
//! version-2 segmentation and attribution are bound by recomputing their
//! chapter slice. Negotiation of the matching required features belongs to the
//! caller (src/protocol.rs). Only selected utterances are materialized;
//! validation and sorting borrow input text.
use crate::{
    artifact::{canonical, key, ArtifactRef},
    passages::{grouped, passage_id, Row},
    planner::{block_runs, slice_binds, split_by_language, TextRange},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_UTTERANCES: usize = 64;
pub const MAX_SCRIPT_BYTES: usize = 131_072;
const MAX_ORDINAL: u64 = 9_007_199_254_740_991;
fn default_utterances() -> usize {
    MAX_UTTERANCES
}
fn default_bytes() -> usize {
    MAX_SCRIPT_BYTES
}
// Absent controls are optional, but an explicitly supplied JSON null is not
// one of the two selector forms admitted by the operation schema.
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WindowCursor {
    pub plan_key: String,
    pub ordinal: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanWindowPayload {
    pub reading_book: ArtifactRef,
    pub segmentation: ArtifactRef,
    pub attribution: ArtifactRef,
    pub voice_assignment: ArtifactRef,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub start_ordinal: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub cursor: Option<WindowCursor>,
    #[serde(default = "default_utterances")]
    pub max_utterances: usize,
    #[serde(default = "default_bytes")]
    pub max_script_bytes: usize,
}
impl PlanWindowPayload {
    pub fn inputs(&self) -> Value {
        json!({"reading_book":self.reading_book,"segmentation":self.segmentation,
            "attribution":self.attribution,"voice_assignment":self.voice_assignment})
    }
    /// The key of the one-utterance-per-span sequence (semantics v1).
    pub fn plan_key(&self) -> Result<String> {
        self.plan_key_with(false)
    }
    /// The key of the sequence under `conductor.passages.v1` (semantics v2) or without it (v1).
    pub fn plan_key_with(&self, passages: bool) -> Result<String> {
        let semantics = if passages {
            "whisperbook.conductor.plan_window.v2"
        } else {
            "whisperbook.conductor.plan_window.v1"
        };
        key(&json!({"semantics":semantics,"inputs":self.inputs()}))
    }
    /// The version of the Script, and of the manifest that binds it: the
    /// version of the reading_book.
    pub fn script_version(&self) -> u32 {
        self.reading_book.schema_version
    }
    pub fn validate(&self) -> Result<()> {
        for (reference, name) in [
            (&self.reading_book, "reading_book"),
            (&self.segmentation, "segmentation"),
            (&self.attribution, "attribution"),
            (&self.voice_assignment, "voice_assignment"),
        ] {
            reference.validate()?;
            if reference.schema_id != format!("whisperbook.{name}")
                || reference.media_type != "application/json"
            {
                return Err(Error::domain(
                    "invalid_artifact_ref",
                    format!("expected {name} JSON"),
                ));
            }
        }
        if !(1..=MAX_UTTERANCES).contains(&self.max_utterances)
            || !(1..=MAX_SCRIPT_BYTES).contains(&self.max_script_bytes)
        {
            return Err(Error::domain(
                "invalid_window",
                "window limits exceed supported bounds",
            ));
        }
        match (&self.start_ordinal, &self.cursor) {
            (Some(ordinal), None) if *ordinal <= MAX_ORDINAL => Ok(()),
            (None, Some(cursor))
                if cursor.ordinal <= MAX_ORDINAL
                    && cursor.plan_key.len() == 64
                    && cursor
                        .plan_key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                Ok(())
            }
            _ => Err(Error::domain(
                "invalid_cursor",
                "exactly one valid start_ordinal or cursor is required",
            )),
        }
    }
}
#[derive(Debug)]
pub struct WindowOutput {
    pub script: Value,
    pub plan_key: String,
    pub chapter_id: String,
    pub start_ordinal: u64,
    pub end_ordinal: u64,
    pub total_utterances: u64,
    pub next_cursor: Option<WindowCursor>,
    inputs: Value,
    script_version: u32,
}
impl WindowOutput {
    /// Bind coverage to the reference of the exact returned ordinary Script.
    /// The manifest has the version of that Script.
    pub fn fragment(&self, script: &ArtifactRef) -> Value {
        json!({"schema_id":"whisperbook.script_fragment","schema_version":self.script_version,
            "inputs":self.inputs,"plan_key":self.plan_key,"chapter_id":self.chapter_id,
            "start_ordinal":self.start_ordinal,"end_ordinal":self.end_ordinal,
            "total_utterances":self.total_utterances,
            "status":if self.next_cursor.is_some() { "partial" } else { "final" },
            "next_cursor":self.next_cursor,"script":script})
    }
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
struct Span<'a> {
    position: usize,
    span_id: &'a str,
    block_id: &'a str,
    range: TextRange,
    kind: &'a str,
    candidate: Option<&'a str>,
    voice: &'a str,
    pause: u32,
    /// Script version 2 only: the one text language of this row.
    language: Option<String>,
}
#[derive(Serialize)]
struct Utterance<'a> {
    utterance_id: String,
    block_id: &'a str,
    range: TextRange,
    text: &'a str,
    speaker_kind: &'a str,
    voice_id: &'a str,
    pause_after_ms: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidate_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'a str>,
}
impl Span<'_> {
    fn row(&self) -> Row<'_> {
        Row {
            position: self.position,
            range: &self.range,
            kind: self.kind,
            candidate: self.candidate,
            voice: self.voice,
            language: self.language.as_deref(),
        }
    }
}
/// The utterance of one passage: `members`, one speaker's consecutive rows of one block
/// (src/passages.rs), said as one take over the union of their ranges.
fn passage<'a>(
    members: &'a [Span<'a>],
    chapter_id: &str,
    block_text: &'a str,
) -> Result<Utterance<'a>> {
    let (first, last) = (&members[0], &members[members.len() - 1]);
    let range = TextRange {
        start: first.range.start,
        end: last.range.end,
    };
    let mut spans: Vec<&str> = members.iter().map(|m| m.span_id).collect();
    spans.dedup();
    Ok(Utterance {
        utterance_id: passage_id(chapter_id, first.block_id, &spans, &range)?,
        block_id: first.block_id,
        text: range.slice(block_text)?,
        range,
        speaker_kind: first.kind,
        voice_id: first.voice,
        pause_after_ms: last.pause,
        candidate_id: first.candidate,
        language: first.language.as_deref(),
    })
}
/// Count without cloning text or buffering a potentially oversized JSON record.
/// String escaping and integer encoding have identical lengths in JSON and JCS;
/// object key order cannot affect length. This record contains no floating numbers.
fn bounded_record_bytes(utterance: &Utterance<'_>, limit: usize) -> Result<Option<usize>> {
    struct Counter {
        bytes: usize,
        limit: usize,
        exceeded: bool,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit - self.bytes {
                self.exceeded = true;
                return Err(std::io::Error::other("record exceeds byte limit"));
            }
            self.bytes += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter {
        bytes: 0,
        limit,
        exceeded: false,
    };
    let result = serde_json::to_writer(&mut counter, utterance);
    if counter.exceeded {
        return Ok(None);
    }
    result?;
    Ok(Some(counter.bytes))
}

/// The window of the one-utterance-per-span sequence.
pub fn plan_window(
    payload: &PlanWindowPayload,
    reading: &Value,
    segmentation: &Value,
    attribution: &Value,
    voices: &Value,
) -> Result<WindowOutput> {
    plan_window_with(payload, reading, segmentation, attribution, voices, false)
}
/// The window of the passage sequence when `passages` (`conductor.passages.v1`), else of the
/// one-utterance-per-span sequence. The plan key names which.
pub fn plan_window_with(
    payload: &PlanWindowPayload,
    reading: &Value,
    segmentation: &Value,
    attribution: &Value,
    voices: &Value,
    passages: bool,
) -> Result<WindowOutput> {
    payload.validate()?;
    let plan_key = payload.plan_key_with(passages)?;
    let start = if let Some(cursor) = &payload.cursor {
        if cursor.plan_key != plan_key {
            return Err(Error::domain(
                "stale_window",
                "cursor does not bind the requested semantic inputs",
            ));
        }
        cursor.ordinal
    } else {
        payload.start_ordinal.unwrap()
    };
    // Each document has the version its reference names: 1, or 2 for the
    // reading_book, the segmentation and the attribution.
    for (doc, name, reference, latest) in [
        (reading, "reading_book", &payload.reading_book, 2),
        (segmentation, "segmentation", &payload.segmentation, 2),
        (attribution, "attribution", &payload.attribution, 2),
        (voices, "voice_assignment", &payload.voice_assignment, 1),
    ] {
        if doc["schema_id"] != format!("whisperbook.{name}")
            || doc["schema_version"] != reference.schema_version
            || !(1..=latest).contains(&reference.schema_version)
        {
            return Err(Error::domain(
                "invalid_artifact",
                format!("expected {name} v{}", reference.schema_version),
            ));
        }
    }
    // The Script version follows the reading_book, as in conductor.plan under
    // reading.block_language.v1.
    let by_language = payload.script_version() == 2;
    // Version 1 names the reading_book. Version 2 names the chapter slice,
    // which must be the projection of this reading_book's chapter: it is
    // recomputed, never read.
    let mut bound_slice: Option<&Value> = None;
    for (doc, field, expected) in [
        (segmentation, "reading_book", &payload.reading_book),
        (attribution, "reading_book", &payload.reading_book),
        (attribution, "segmentation", &payload.segmentation),
    ] {
        if field == "reading_book" && doc["schema_version"] == 2 {
            let slice = &doc["chapter_slice"];
            if doc.get("reading_book").is_some()
                || (bound_slice != Some(slice)
                    && !slice_binds(reading, string(segmentation, "chapter_id")?, slice)?)
            {
                return Err(Error::domain(
                    "dependency_mismatch",
                    "chapter_slice is not the projection of this reading_book's chapter",
                ));
            }
            bound_slice = Some(slice);
            continue;
        }
        if doc[field] != serde_json::to_value(expected)? {
            return Err(Error::domain(
                "dependency_mismatch",
                format!("{field} does not bind requested artifact"),
            ));
        }
    }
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
    let order: BTreeMap<&str, usize> = array(chapter, "block_ids")?
        .iter()
        .enumerate()
        .map(|(i, b)| {
            b.as_str()
                .map(|s| (s, i))
                .ok_or_else(|| Error::domain("invalid_artifact", "block_id must be string"))
        })
        .collect::<Result<_>>()?;
    let mut blocks = BTreeMap::new();
    for block in array(reading, "blocks")? {
        if blocks
            .insert(string(block, "block_id")?, (string(block, "text")?, block))
            .is_some()
        {
            return Err(Error::domain("invalid_artifact", "duplicate block id"));
        }
    }
    let mut decisions = BTreeMap::new();
    for decision in array(attribution, "decisions")? {
        if decisions
            .insert(string(decision, "span_id")?, decision)
            .is_some()
        {
            return Err(Error::domain("invalid_artifact", "duplicate attribution"));
        }
    }
    let mut assignments = BTreeMap::new();
    for assignment in array(voices, "assignments")? {
        let kind = string(assignment, "speaker_kind")?;
        if kind == "candidate" {
            if assignments
                .insert(
                    string(assignment, "candidate_id")?,
                    string(assignment, "voice_id")?,
                )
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
    let mut ordered = Vec::with_capacity(array(segmentation, "spans")?.len());
    let mut span_ids = BTreeSet::new();
    let mut runs = BTreeMap::new();
    for span in array(segmentation, "spans")? {
        let block_id = string(span, "block_id")?;
        let span_id = string(span, "span_id")?;
        if !span_ids.insert(span_id) {
            return Err(Error::domain("invalid_artifact", "duplicate span id"));
        }
        let position = *order
            .get(block_id)
            .ok_or_else(|| Error::domain("invalid_artifact", "span is outside chapter"))?;
        let (block_text, block) = *blocks
            .get(block_id)
            .ok_or_else(|| Error::domain("invalid_artifact", "span block missing"))?;
        let range: TextRange = serde_json::from_value(span["range"].clone())?;
        let text = range.slice(block_text)?;
        if text.is_empty() {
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
        if !by_language {
            ordered.push(Span {
                position,
                span_id,
                block_id,
                range,
                kind,
                candidate,
                voice,
                pause: 250,
                language: None,
            });
            continue;
        }
        // One row per language run, as conductor.plan splits the span: each
        // id from that part's range, the span's pause on the last part only.
        if !runs.contains_key(block_id) {
            runs.insert(block_id, block_runs(string(reading, "language")?, block)?);
        }
        let parts = split_by_language(&range, &runs[block_id]);
        let last = parts.len().saturating_sub(1);
        for (index, part) in parts.into_iter().enumerate() {
            part.range.slice(block_text)?;
            ordered.push(Span {
                position,
                span_id,
                block_id,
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
    ordered.sort_by_key(|s| (s.position, s.range.start));
    for pair in ordered.windows(2) {
        if pair[0].position == pair[1].position && pair[0].range.end > pair[1].range.start {
            return Err(Error::domain("invalid_range", "overlapping utterances"));
        }
    }
    let rows: Vec<_> = ordered.iter().map(Span::row).collect();
    let groups = grouped(&rows, passages);
    let total = groups.len() as u64;
    if start > total {
        return Err(Error::domain(
            "invalid_cursor",
            "start ordinal exceeds canonical sequence",
        ));
    }
    let mut script = json!({"schema_id":"whisperbook.script","schema_version":payload.script_version(),
        "reading_book":payload.reading_book,"segmentation":payload.segmentation,
        "attribution":payload.attribution,"voice_assignment":payload.voice_assignment,
        "chapter_id":chapter_id,"utterances":[]});
    let mut bytes = canonical(&script)?.len();
    if bytes > payload.max_script_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            "Script envelope exceeds max_script_bytes",
        ));
    }
    let mut utterances = Vec::with_capacity(payload.max_utterances);
    for group in groups
        .iter()
        .skip(start as usize)
        .take(payload.max_utterances)
    {
        let members = &ordered[group.clone()];
        let utterance = passage(members, chapter_id, blocks[members[0].block_id].0)?;
        let comma = usize::from(!utterances.is_empty());
        let remaining = payload.max_script_bytes - bytes;
        let added = if remaining >= comma {
            bounded_record_bytes(&utterance, remaining - comma)?.map(|length| length + comma)
        } else {
            None
        };
        let Some(added) = added else {
            if utterances.is_empty() {
                return Err(Error::domain(
                    "resource_exhausted",
                    "next canonical utterance exceeds max_script_bytes",
                ));
            }
            break;
        };
        bytes += added;
        utterances.push(serde_json::to_value(utterance)?);
    }
    let end = start + utterances.len() as u64;
    script["utterances"] = Value::Array(utterances);
    debug_assert_eq!(canonical(&script)?.len(), bytes);
    Ok(WindowOutput {
        script,
        plan_key: plan_key.clone(),
        chapter_id: chapter_id.into(),
        start_ordinal: start,
        end_ordinal: end,
        total_utterances: total,
        next_cursor: if end < total {
            Some(WindowCursor {
                plan_key,
                ordinal: end,
            })
        } else {
            None
        },
        inputs: payload.inputs(),
        script_version: payload.script_version(),
    })
}
