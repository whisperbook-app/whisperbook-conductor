//! The authority's side of character identity (docs/adr/0006), for a book
//! switched to it by `enable_character_identity` (docs/adr/0018). A book that
//! is not switched binds its cast by candidate id (src/authority_windows.rs)
//! and records nothing here. For a switched book this module resolves
//! cast evidence and the listening horizon from durable state and the store,
//! runs the pure rules of `crate::identity`, and records what they decide:
//! which identity each candidate speaks as, which candidates stay derived, and
//! the merge proposals for the listener.
//!
//! Durable: why each accepted character exists, whether and in which voice it
//! was first heard, its chapter scope, the anchors it is recognised by, the
//! listener's "not the same" answers, confirmed merges, explicit bindings of
//! one candidate of one analysis, and the speaker each heard line was heard
//! as. Everything else is derived, and recomputed only when one of its inputs
//! changes (a reading or Script is accepted, or the cast changes): the derived
//! view is a function of durable state, never of when it was last computed.
//! The horizon is the end of the furthest line with heard evidence; it only
//! grows, and seeking does not move it.
use super::{
    anchor_inputs::{AnchorInputs, IndexedJson},
    arr, decode, field_str, Anchor, BookState, Utterance, VoiceInputs,
};
use crate::{
    artifact::{key, ArtifactRef, Store},
    identity::{
        self, Candidate, CandidateRef, Decision, Line, MentionKind, Party, Position, ProposalBasis,
        Situation, Span,
    },
    planner::TextRange,
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    rc::Rc,
    sync::Arc,
};

/// Speakers that are never characters.
pub(super) const NOT_CHARACTERS: [&str; 2] = ["narrator", "unknown"];
/// Version of the identity state: 0 is a database from before these rules;
/// 1 bound candidates by id alone; 2 binds one candidate of one analysis;
/// 3 keeps the narrator's heard voice.
pub(super) const IDENTITY_VERSION: u32 = 3;

/// Identity register and derived cast view of a book switched to character
/// identity, private to the Conductor and stripped from snapshots. A book that
/// is not switched keeps the default (version 0, nothing recorded), which is
/// not stored, so its stored state has the bytes of 1.1.0.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct IdentityState {
    #[serde(default)]
    pub version: u32,
    /// Durable: one entry per accepted character (see `RegisterEntry`).
    #[serde(default)]
    pub register: BTreeMap<String, RegisterEntry>,
    /// Durable: logical utterance id -> the accepted character it was heard
    /// as, unless a speaker correction decided it. A heard line keeps that
    /// speaker through any recomputation (R7).
    #[serde(default)]
    pub heard_speakers: BTreeMap<String, String>,
    /// Durable: listener-confirmed merges, published as cast_snapshot redirects.
    #[serde(default)]
    pub redirects: Vec<Redirect>,
    /// Durable: the voice the narrator's first heard line had, when the
    /// listener had chosen none. Every narrator line speaks in it until the
    /// listener sets the narrator's voice, as a character keeps its heard voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_narrator_voice_id: Option<String>,
    /// Durable: explicit bindings of one candidate of one analysis
    /// (`sha256 \u{1f} candidate_id`), published as cast_snapshot bindings. A
    /// candidate id alone is only a name and never binds.
    #[serde(default)]
    pub bindings: BTreeMap<String, Binding>,
    /// Durable, never published: what a database from before these rules
    /// resolved by candidate id alone, pinned at upgrade to the analyses its
    /// Scripts used then (`sha256 \u{1f} candidate_id` -> character), so no
    /// line changes speaker on upgrade.
    #[serde(default)]
    pub inherited: BTreeMap<String, String>,
    /// Derived: `chapter \u{1f} candidate_id` -> the identity that candidate
    /// speaks as in that chapter's accepted Script (accepted or derived id).
    #[serde(default)]
    pub speakers: BTreeMap<String, String>,
    /// Derived: identities no listener has heard or acted on, by derived id.
    #[serde(default)]
    pub derived: BTreeMap<String, DerivedIdentity>,
    /// Derived: merge proposals, including those not yet reached.
    #[serde(default)]
    pub proposals: Vec<StoredProposal>,
    /// Derived: per accepted character, its lines not yet published (its
    /// retained anchors and the lines of candidates bound to it) and when
    /// `published` would next add one. A heard line publishes without a
    /// recomputation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unpublished: BTreeMap<String, Pending>,
    /// The derived view must be recomputed: one of its inputs changed.
    #[serde(default)]
    pub stale: bool,
}
impl IdentityState {
    /// Nothing recorded: the state of a book that is not switched.
    pub fn is_blank(&self) -> bool {
        self.version == 0
            && self.register.is_empty()
            && self.heard_speakers.is_empty()
            && self.redirects.is_empty()
            && self.heard_narrator_voice_id.is_none()
            && self.bindings.is_empty()
            && self.inherited.is_empty()
            && self.speakers.is_empty()
            && self.derived.is_empty()
            && self.proposals.is_empty()
            && self.unpublished.is_empty()
            && !self.stale
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct RegisterEntry {
    /// What made it an accepted character: `accepted` (accept_cast or a
    /// database from before these rules), `heard`, `corrected`, `voice`,
    /// `merged` or `separated`.
    pub committed_by: String,
    /// One of its lines has been heard.
    #[serde(default)]
    pub heard: bool,
    /// The voice it was first heard in, when the listener had chosen none.
    /// Only an explicit listener command changes it (R7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_voice_id: Option<String>,
    /// The chapter a description-only speaker is scoped to (R6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_chapter: Option<String>,
    /// Characters the listener said are someone else.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub distinct_from: BTreeSet<String>,
    /// Anchors it is recognised by but that are not published: the lines it
    /// was committed with that the listener had not reached yet (R5, shown).
    /// Each is published, and leaves this list, once the listener reaches it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_anchors: Vec<Anchor>,
    /// The labels of the candidates bound to it, as far as seen: each is
    /// published once a published anchor names it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Source ranges of published anchors that are only shown, never used to
    /// recognise it: lines of candidates bound to it, published as the
    /// listener reached them. Recognition stays what it was committed with,
    /// so no identity depends on when the horizon passed a line (I6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown_only: Vec<(usize, usize)>,
    /// Its published labels that the Conductor derived: those named by its
    /// published anchors. Recomputed from them; any other label (the host's,
    /// in accept_cast) is never touched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub named_labels: Vec<String>,
    /// Its published labels that only stand in for a name: the texts of its
    /// published anchors while none names a label. Replaced by the first name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placeholders: Vec<String>,
    /// The line published only as a placeholder: withdrawn when a name is
    /// published, unless the listener has left its chapter by then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder_line: Option<Unpublished>,
}
impl RegisterEntry {
    pub fn committed(by: &str) -> Self {
        Self {
            committed_by: by.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Redirect {
    pub from_logical_character_id: String,
    pub to_logical_character_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Binding {
    pub cast_candidates: ArtifactRef,
    pub candidate_id: String,
    pub logical_character_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct DerivedIdentity {
    pub instances: Vec<Instance>,
    pub labels: Vec<String>,
    /// Label -> the end of the earliest-ending counted line naming it: a
    /// proposal shows the label only once that is reached (I8).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub named: BTreeMap<String, Position>,
    #[serde(default)]
    pub description_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_chapter: Option<String>,
    /// The voice suggested for its first line in reading order: one derived
    /// person, one voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Instance {
    pub cast_candidates: ArtifactRef,
    pub candidate_id: String,
    pub chapters: Vec<String>,
}

/// An accepted character's lines not yet published.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Pending {
    /// By end, then source range.
    pub lines: Vec<Unpublished>,
    /// The earliest horizon, within the horizon's chapter, at which
    /// `published` adds a line (a first naming line or a placeholder); a
    /// line of an earlier chapter is added whenever the horizon leaves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Position>,
}

/// One line of an accepted character not yet published.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Unpublished {
    /// Where it ends in the reading.
    pub end: Position,
    /// Its source range.
    pub range: (usize, usize),
    /// Its text, normalised as a label: the label it names, if any.
    pub text: String,
    /// The anchor of a line of a bound candidate; None for a retained anchor
    /// (`RegisterEntry::match_anchors`, which holds it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct StoredProposal {
    pub parties: [String; 2],
    pub basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub evidence: Vec<ProposalLine>,
    /// Shown only once the listener has heard past it (R5).
    pub known_at: Position,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ProposalLine {
    pub anchor: Anchor,
    pub at: Option<Position>,
    /// Where it ends: it is shown only once that is reached (I8). Absent in
    /// a view stored before this field: such a line is not shown until the
    /// view is recomputed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<Position>,
}

// ---------------------------------------------------------------- reading

/// Evidence already resolved from one mentions artifact, by mention id.
struct ResolvedMentions {
    /// The full reference the evidence was verified under: the same digest
    /// under another schema, media type or length is never served from here.
    mentions: ArtifactRef,
    by_id: HashMap<String, Option<Rc<Resolved>>>,
}

/// One pass over the store. Every artifact is read, verified, parsed and
/// indexed once, by the command-local `AnchorInputs` this view borrows; what
/// the pass derives from those inputs is kept here for the pass alone.
pub(super) struct Docs<'i, 'a> {
    inputs: RefCell<&'i mut AnchorInputs<'a>>,
    /// The accepted reading held in state, indexed once: (digest, index).
    accepted: RefCell<Option<(String, Arc<IndexedJson<'static>>)>>,
    candidates: RefCell<HashMap<String, Rc<HashMap<String, usize>>>>,
    binds: RefCell<HashMap<String, bool>>,
    resolved: RefCell<HashMap<String, ResolvedMentions>>,
}
impl<'i, 'a> Docs<'i, 'a> {
    pub fn new(inputs: &'i mut AnchorInputs<'a>) -> Self {
        Self {
            inputs: RefCell::new(inputs),
            accepted: RefCell::default(),
            candidates: RefCell::default(),
            binds: RefCell::default(),
            resolved: RefCell::default(),
        }
    }
    pub fn json(&self, r: &ArtifactRef) -> Result<Arc<IndexedJson<'_>>> {
        self.inputs.borrow_mut().json(r)
    }
    /// A verified UTF-8 artifact; `code` and `message` name the failure when
    /// its bytes are not UTF-8.
    pub fn text(&self, r: &ArtifactRef, code: &str, message: &str) -> Result<Arc<String>> {
        self.inputs.borrow_mut().text(r, code, message)
    }
    /// The accepted reading the authority holds in state. Version-2 evidence
    /// names a chapter slice of it and no reading_book artifact, so it is
    /// copied and indexed once per pass, not once per mention, and never
    /// stands in for an artifact that evidence names in the store.
    fn accepted_reading(
        &self,
        reference: &ArtifactRef,
        current: &Value,
    ) -> Arc<IndexedJson<'static>> {
        let mut accepted = self.accepted.borrow_mut();
        match &*accepted {
            Some((sha, reading)) if *sha == reference.sha256 => reading.clone(),
            _ => {
                let reading = Arc::new(IndexedJson::new(crate::artifact::VerifiedJson::Shared(
                    Arc::new(current.clone()),
                )));
                *accepted = Some((reference.sha256.clone(), reading.clone()));
                reading
            }
        }
    }
    /// A candidate of a cast_candidates artifact, by id.
    fn candidate(&self, artifact: &ArtifactRef, id: &str) -> Option<Value> {
        let doc = self.json(artifact).ok()?;
        let cached = self.candidates.borrow().get(&artifact.sha256).cloned();
        let index = match cached {
            Some(index) => index,
            None => {
                let index = Rc::new(
                    doc["candidates"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .filter_map(|(i, c)| {
                            c["candidate_id"].as_str().map(|id| (id.to_owned(), i))
                        })
                        .collect::<HashMap<_, _>>(),
                );
                self.candidates
                    .borrow_mut()
                    .insert(artifact.sha256.clone(), index.clone());
                index
            }
        };
        index.get(id).map(|i| doc["candidates"][*i].clone())
    }
}

/// Reading order of the accepted reading's blocks.
pub(super) struct ReadingOrder {
    blocks: HashMap<String, (usize, usize)>,
    pub chapters: Vec<String>,
}
impl ReadingOrder {
    pub fn new(reading: &Value) -> Self {
        let mut blocks = HashMap::new();
        let mut chapters = vec![];
        for (ci, c) in reading["chapters"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            chapters.push(c["chapter_id"].as_str().unwrap_or_default().to_owned());
            for (bi, b) in c["block_ids"].as_array().into_iter().flatten().enumerate() {
                if let Some(b) = b.as_str() {
                    blocks.entry(b.to_owned()).or_insert((ci, bi));
                }
            }
        }
        Self { blocks, chapters }
    }
    pub fn at(&self, block: &str, offset: usize) -> Option<Position> {
        self.blocks.get(block).map(|&(chapter, block)| Position {
            chapter,
            block,
            offset,
        })
    }
    pub fn chapter(&self, id: &str) -> Option<usize> {
        self.chapters.iter().position(|c| c == id)
    }
}

fn heard(u: &Utterance) -> bool {
    u.heard_complete || u.heard_ranges.values().any(|r| !r.is_empty())
}
/// The furthest point the listener has heard: the end of the last line, in
/// reading order, with heard evidence. Durable evidence only, so it never
/// moves back and a seek does not move it forward.
pub(super) fn horizon(s: &BookState, order: &ReadingOrder) -> Option<Position> {
    s.utterances
        .iter()
        .filter(|u| heard(u))
        .filter_map(|u| order.at(&u.block_id, u.range.end))
        .max()
}

/// Original source offsets mapped back into the accepted reading.
pub(super) struct SourceIndex {
    /// (source start, source end, reading block, reading start), by source start.
    segments: Vec<(usize, usize, String, usize)>,
}
impl SourceIndex {
    pub fn new(reading: &Value, docs: &Docs) -> Result<Self> {
        let raw = docs.json(&decode(&reading["raw_book"])?)?;
        let raw_blocks = arr(&raw, "blocks")?
            .iter()
            .filter_map(|b| b["block_id"].as_str().map(|id| (id, b)))
            .collect::<HashMap<_, _>>();
        let mut segments = vec![];
        for map in arr(reading, "source_map")? {
            let Some(raw_block) = map["raw_block_id"]
                .as_str()
                .and_then(|id| raw_blocks.get(id))
            else {
                continue;
            };
            let raw_range: TextRange = decode(&map["raw_range"])?;
            let reading_range: TextRange = decode(&map["reading_range"])?;
            let source: TextRange = decode(&raw_block["source_range"])?;
            let start = source.start + raw_range.start;
            segments.push((
                start,
                start + raw_range.end.saturating_sub(raw_range.start),
                field_str(map, "block_id")?.to_owned(),
                reading_range.start,
            ));
        }
        segments.sort();
        Ok(Self { segments })
    }
    pub fn position(&self, order: &ReadingOrder, offset: usize) -> Option<Position> {
        let end = self.segments.partition_point(|s| s.0 <= offset);
        self.segments[..end]
            .iter()
            .rev()
            .take(8)
            .find(|s| offset < s.1)
            .and_then(|s| order.at(&s.2, s.3 + offset - s.0))
    }
}

// ---------------------------------------------------------------- evidence

/// One evidence item resolved to an immutable source anchor.
pub(super) struct Resolved {
    pub anchor: Anchor,
    pub kind: Option<MentionKind>,
    pub text: String,
}

/// Resolve one `{mentions,mention_id}` evidence item. Ok(None) when
/// version-2 evidence names a chapter slice the accepted reading no longer
/// projects: stale evidence yields no anchor and is never re-placed.
/// Resolved once per mention and pass, however many candidates cite it.
pub(super) fn resolve_mention(
    s: &BookState,
    docs: &Docs,
    evidence: &Value,
) -> Result<Option<Rc<Resolved>>> {
    let mentions_ref: ArtifactRef = decode(&evidence["mentions"])?;
    // An id that is not a string keeps the first-match comparison of values
    // and is resolved each time it is cited.
    let Some(mention_id) = evidence["mention_id"].as_str() else {
        return Ok(resolve_uncached(s, docs, &mentions_ref, &evidence["mention_id"])?.map(Rc::new));
    };
    if let Some(done) = docs
        .resolved
        .borrow()
        .get(&mentions_ref.sha256)
        .filter(|set| set.mentions == mentions_ref)
        .and_then(|set| set.by_id.get(mention_id))
    {
        return Ok(done.clone());
    }
    let resolved = resolve_uncached(s, docs, &mentions_ref, &evidence["mention_id"])?.map(Rc::new);
    let mut sets = docs.resolved.borrow_mut();
    let set = sets
        .entry(mentions_ref.sha256.clone())
        .or_insert_with(|| ResolvedMentions {
            mentions: mentions_ref.clone(),
            by_id: HashMap::new(),
        });
    if set.mentions == mentions_ref {
        set.by_id.insert(mention_id.to_owned(), resolved.clone());
    }
    Ok(resolved)
}
/// The checks of one evidence item, in their original order: the first
/// mention with that id, its block, the source-map rows of that block alone,
/// unambiguous source endpoints, then the original source text.
fn resolve_uncached(
    s: &BookState,
    docs: &Docs,
    mentions_ref: &ArtifactRef,
    mention_id: &Value,
) -> Result<Option<Resolved>> {
    crate::validation::reference(mentions_ref, "whisperbook.mentions", "application/json")?;
    let mentions = docs.json(mentions_ref)?;
    let mention = mentions.mention(mention_id)?.ok_or_else(|| {
        Error::domain("invalid_cast", "candidate evidence names an absent mention")
    })?;
    let reading = if mentions_ref.schema_version == 2 {
        // Version-2 mentions name a chapter slice, never a reading_book.
        let (Some(current), Some(reading_ref)) = (s.reading_tree(), s.reading_book.as_ref()) else {
            return Ok(None);
        };
        let current = &*current;
        let binds = *docs
            .binds
            .borrow_mut()
            .entry(mentions_ref.sha256.clone())
            .or_insert_with(|| {
                crate::analysis::slice_binds(
                    current,
                    mentions["chapter_id"].as_str().unwrap_or_default(),
                    &mentions["chapter_slice"],
                )
                .unwrap_or(false)
            });
        if !binds {
            return Ok(None);
        }
        docs.accepted_reading(reading_ref, current)
    } else {
        let reading_ref: ArtifactRef = decode(&mentions["reading_book"])?;
        docs.json(&reading_ref)?
    };
    let raw_ref: ArtifactRef = decode(&reading["raw_book"])?;
    let raw = docs.json(&raw_ref)?;
    let block_id = field_str(mention, "block_id")?;
    let block = reading
        .block(&mention["block_id"])?
        .ok_or_else(|| Error::domain("invalid_cast", "mention block absent from reading"))?;
    let range: TextRange = decode(&mention["range"])?;
    let text = field_str(block, "text")?;
    if range.slice(text)? != field_str(mention, "text")? {
        return Err(Error::domain(
            "invalid_cast",
            "mention text differs from evidence range",
        ));
    }
    let mut starts = BTreeSet::new();
    let mut ends = BTreeSet::new();
    for map in reading.maps(block_id)? {
        let prepared: TextRange = decode(&map["reading_range"])?;
        let raw_range: TextRange = decode(&map["raw_range"])?;
        let raw_block = raw
            .block(&map["raw_block_id"])?
            .ok_or_else(|| Error::domain("invalid_source_map", "unknown raw evidence block"))?;
        if prepared.slice(text)? != raw_range.slice(field_str(raw_block, "text")?)? {
            return Err(Error::domain(
                "invalid_source_map",
                "cast source-map bytes differ",
            ));
        }
        let source: TextRange = decode(&raw_block["source_range"])?;
        if prepared.start <= range.start && range.start < prepared.end {
            starts.insert(source.start + raw_range.start + range.start - prepared.start);
        }
        if prepared.start < range.end && range.end <= prepared.end {
            ends.insert(source.start + raw_range.start + range.end - prepared.start);
        }
    }
    if starts.len() != 1 || ends.len() != 1 {
        return Err(Error::domain(
            "invalid_cast",
            "cast evidence lacks unambiguous original source endpoints",
        ));
    }
    let source_range = TextRange {
        start: *starts.first().unwrap(),
        end: *ends.first().unwrap(),
    };
    let source_ref: ArtifactRef = decode(&raw["source_text"])?;
    let source = docs.text(&source_ref, "invalid_cast", "source text is not UTF8")?;
    let source = source.as_str();
    let quote = source_range.slice(source)?.to_owned();
    let prefix = source[..source_range.start]
        .chars()
        .rev()
        .take(32)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let suffix = source[source_range.end..].chars().take(32).collect();
    let kind = match mention["kind"].as_str() {
        Some("name") => Some(MentionKind::Name),
        Some("pronoun") => Some(MentionKind::Pronoun),
        Some("description") => Some(MentionKind::Description),
        _ => None,
    };
    Ok(Some(Resolved {
        anchor: Anchor {
            source_snapshot: decode(&raw["source_snapshot"])?,
            range: source_range,
            quote,
            prefix,
            suffix,
        },
        kind,
        text: field_str(mention, "text")?.to_owned(),
    }))
}

/// A candidate's evidence, leniently: an item that does not resolve is skipped.
pub(super) fn candidate_evidence(
    s: &BookState,
    docs: &Docs,
    candidate: &Value,
) -> Vec<Rc<Resolved>> {
    candidate["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| resolve_mention(s, docs, e).ok().flatten())
        .collect()
}

fn span(range: &TextRange) -> Span {
    Span {
        start: range.start,
        end: range.end,
    }
}
/// Evidence or anchors as lines of the pure rules, placed in the accepted reading.
pub(super) struct Placer {
    pub order: ReadingOrder,
    index: SourceIndex,
}
impl Placer {
    pub fn new(reading: &Value, docs: &Docs) -> Result<Self> {
        Ok(Self {
            order: ReadingOrder::new(reading),
            index: SourceIndex::new(reading, docs)?,
        })
    }
    pub fn evidence(&self, r: &Resolved) -> Line {
        Line {
            span: span(&r.anchor.range),
            at: self.index.position(&self.order, r.anchor.range.start),
            end: self.end(&r.anchor.range),
            kind: r.kind,
            text: r.text.clone(),
        }
    }
    pub fn anchor(&self, a: &Anchor) -> Line {
        Line {
            span: span(&a.range),
            at: self.index.position(&self.order, a.range.start),
            end: self.end(&a.range),
            kind: None,
            text: a.quote.clone(),
        }
    }
    /// The reading position of a source range's end: just after its last byte.
    fn end(&self, range: &TextRange) -> Option<Position> {
        if range.end <= range.start {
            return self.index.position(&self.order, range.start);
        }
        self.index
            .position(&self.order, range.end - 1)
            .map(|p| Position {
                offset: p.offset + 1,
                ..p
            })
    }
}

// ---------------------------------------------------------------- identities

/// Follow listener-confirmed merges to the surviving character.
pub(super) fn resolve(s: &BookState, id: &str) -> String {
    let mut id = id.to_owned();
    for _ in 0..=s.identity.redirects.len() {
        match s
            .identity
            .redirects
            .iter()
            .find(|r| r.from_logical_character_id == id)
        {
            Some(r) => id = r.to_logical_character_id.clone(),
            None => break,
        }
    }
    id
}
fn speaker_key(chapter: &str, candidate: &str) -> String {
    format!("{chapter}\u{1f}{candidate}")
}
fn binding_key(artifact: &ArtifactRef, candidate: &str) -> String {
    format!("{}\u{1f}{candidate}", artifact.sha256)
}
/// The cast_candidates a Script's candidate ids belong to.
pub(super) fn script_candidates(script: &Value, docs: &Docs) -> Option<ArtifactRef> {
    let assignment_ref: ArtifactRef = decode(&script["voice_assignment"]).ok()?;
    let assignment = docs.json(&assignment_ref).ok()?;
    decode(&assignment["cast_candidates"]).ok()
}
/// A derived identity's id: stable for the same candidate of the same
/// analysis, and kept when a listener act makes it an accepted character.
fn derived_id(book: &str, artifact: &str, candidate: &str, scope: Option<&str>) -> Result<String> {
    Ok(format!(
        "lc-{}",
        &key(
            &json!({"book":book,"cast_candidates":artifact,"candidate_id":candidate,"chapter":scope})
        )?[..24]
    ))
}
/// Record the listener's binding of one candidate of one analysis. The public
/// `candidate_bindings` map keeps its last-write-wins projection by id.
pub(super) fn bind(s: &mut BookState, artifact: &ArtifactRef, candidate: &str, character: &str) {
    s.identity.bindings.insert(
        binding_key(artifact, candidate),
        Binding {
            cast_candidates: artifact.clone(),
            candidate_id: candidate.to_owned(),
            logical_character_id: character.to_owned(),
        },
    );
    s.candidate_bindings
        .insert(candidate.to_owned(), character.to_owned());
    s.candidate_proposals
        .insert(candidate.to_owned(), artifact.clone());
    s.identity.stale = true;
}
/// The listener's explicit binding of this candidate of this analysis, if any.
pub(super) fn explicit_binding(
    s: &BookState,
    artifact: &ArtifactRef,
    candidate: &str,
) -> Option<String> {
    let k = binding_key(artifact, candidate);
    s.identity
        .bindings
        .get(&k)
        .map(|b| &b.logical_character_id)
        .or_else(|| s.identity.inherited.get(&k))
        .map(|id| resolve(s, id))
        .filter(|id| s.characters.contains_key(id))
}
/// cast_snapshot bindings: one per bound candidate of one analysis, by
/// candidate id then analysis (the order of the former by-id map).
pub(super) fn published_bindings(s: &BookState) -> Vec<Value> {
    if s.identity.bindings.is_empty() {
        return s.candidate_bindings.iter().map(|(candidate, id)| json!({"candidate_id":candidate,"logical_character_id":id,"cast_candidates":s.candidate_proposals.get(candidate)})).collect();
    }
    let mut list = s.identity.bindings.values().collect::<Vec<_>>();
    list.sort_by(|a, b| {
        (&a.candidate_id, &a.cast_candidates.sha256)
            .cmp(&(&b.candidate_id, &b.cast_candidates.sha256))
    });
    list.into_iter()
        .map(|b| json!({"candidate_id":b.candidate_id,"logical_character_id":b.logical_character_id,"cast_candidates":b.cast_candidates}))
        .collect()
}
/// Anchors for a character accepted before anchors were stored, derived from
/// the evidence of the analyses it was explicitly bound from, when the store
/// still holds them and their slices still match. Used for matching only;
/// the public `anchors` stay as they were (the contract migrates them empty).
fn legacy_anchors(s: &BookState, docs: &Docs, id: &str) -> Vec<Anchor> {
    let mut anchors: Vec<Anchor> = vec![];
    for b in s.identity.bindings.values() {
        if resolve(s, &b.logical_character_id) != id {
            continue;
        }
        let Some(found) = docs.candidate(&b.cast_candidates, &b.candidate_id) else {
            continue;
        };
        for r in candidate_evidence(s, docs, &found) {
            if !anchors.iter().any(|a| a.range == r.anchor.range) {
                anchors.push(r.anchor.clone());
            }
        }
    }
    anchors
}

/// The identity a Script item speaks as in `chapter`.
pub(super) fn speaker(s: &BookState, chapter: &str, item: &Value) -> Result<String> {
    Ok(match field_str(item, "speaker_kind")? {
        "candidate" => {
            let candidate = field_str(item, "candidate_id")?;
            s.identity
                .speakers
                .get(&speaker_key(chapter, candidate))
                .cloned()
                .ok_or_else(|| Error::domain("unaccepted_character", "candidate has no identity"))?
        }
        "narrator" => "narrator".into(),
        "unknown" => "unknown".into(),
        _ => return Err(Error::domain("invalid_script", "invalid speaker kind")),
    })
}
/// The speaker a candidate of `chapter`'s Script resolves to, if it is used there.
pub(super) fn chapter_speaker<'a>(
    s: &'a BookState,
    chapter: &str,
    candidate: &str,
) -> Option<&'a String> {
    s.identity.speakers.get(&speaker_key(chapter, candidate))
}
/// The accepted character a heard line was heard as (R7), if it still exists.
pub(super) fn heard_speaker(s: &BookState, logical_utterance_id: &str) -> Option<String> {
    s.identity
        .heard_speakers
        .get(logical_utterance_id)
        .map(|id| resolve(s, id))
        .filter(|id| s.characters.contains_key(id))
}
/// A character's own voice: the listener's choice, else the voice it was
/// first heard in (R7), else, for a derived identity, the suggestion for its
/// first line. None: each line keeps its Script suggestion.
pub(super) fn character_voice(s: &BookState, id: &str) -> Option<String> {
    // Unattributed lines are read in the effective narrator voice unless the
    // listener gave `unknown` a voice of its own.
    if id == "unknown" && !voice_chosen(s, "unknown") {
        return character_voice(s, "narrator");
    }
    s.characters
        .get(id)
        .and_then(|c| c.voice_id.clone())
        .or_else(|| {
            (id == "narrator")
                .then(|| s.identity.heard_narrator_voice_id.clone())
                .flatten()
        })
        .or_else(|| {
            s.identity
                .register
                .get(id)
                .and_then(|e| e.heard_voice_id.clone())
        })
        .or_else(|| s.identity.derived.get(id).and_then(|d| d.voice_id.clone()))
}
/// An active attached correction of `kind` decides (part of) this line.
pub(super) fn covered(s: &BookState, u: &Utterance, kind: &str) -> bool {
    s.corrections.iter().any(|r| {
        r.active
            && r.correction.kind == kind
            && r.placement.status == "attached"
            && r.placement.block_id.as_ref() == Some(&u.block_id)
            && r.placement
                .range
                .as_ref()
                .is_some_and(|range| u.range.start <= range.start && u.range.end >= range.end)
    })
}

/// A command of the identity rules sent to a book that is not switched.
pub(super) fn not_switched(what: &str) -> Error {
    Error::domain(
        "unsupported_character_identity",
        format!(
            "{what} needs a book switched by enable_character_identity; this book is not switched"
        ),
    )
}

/// Switch a book to the identity rules, converting the cast it has accepted
/// by candidate id (docs/conductor-api.md#character-identity, Conversion):
/// - every accepted character gets a register entry under its own id. Its
///   aliases stay the host's labels and its anchors stay published; they are
///   what recognises it. It is heard when one of its lines has heard
///   evidence, and then keeps the voice of its first heard line unless the
///   listener chose one; every heard line remembers its speaker;
/// - every binding of the by-id map becomes the explicit binding of that
///   candidate of the analysis it was accepted from. A candidate of another
///   analysis with the same id is no longer that character by its id;
/// - the narrator keeps the voice of its first heard line.
///
/// Nothing else is stored: the caller recomputes the derived view. I4 refuses
/// a new id for a candidate whose lines hold an accepted character, so a cast
/// in which the anchors of one accepted character hold those of another is
/// refused as a whole, before anything is written.
pub(super) fn convert(s: &mut BookState, store: Option<&Store>) -> Result<()> {
    let accepted = s
        .characters
        .values()
        .filter(|c| !NOT_CHARACTERS.contains(&c.logical_character_id.as_str()))
        .filter(|c| !c.anchors.is_empty())
        .collect::<Vec<_>>();
    if let Some(reading) = (accepted.len() > 1).then(|| s.reading_tree()).flatten() {
        let mut inputs = AnchorInputs::seeded(super::store_required(store)?, None);
        let docs = Docs::new(&mut inputs);
        let placer = Placer::new(&reading, &docs)?;
        let lines = accepted
            .iter()
            .map(|c| c.anchors.iter().map(|a| placer.anchor(a)).collect())
            .collect::<Vec<Vec<Line>>>();
        for (i, first) in lines.iter().enumerate() {
            for (j, second) in lines.iter().enumerate().skip(i + 1) {
                if identity::overlap(first, second).holds() {
                    return Err(Error::domain(
                        "cast_not_convertible",
                        format!(
                            "the anchors of {} hold those of {}",
                            accepted[i].logical_character_id, accepted[j].logical_character_id
                        ),
                    ));
                }
            }
        }
    }
    commit_accepted(s);
    pair_bindings(s);
    keep_narrator_voice(s);
    s.identity.version = IDENTITY_VERSION;
    s.identity.stale = true;
    s.character_identity = true;
    Ok(())
}

/// Bring the identity state of a switched book up to date. Conversion writes
/// the current version, so this only acts on a state written before it:
/// - Version 0: every accepted character gets a register entry (accepted
///   explicitly, heard when one of its lines has heard evidence, its heard
///   voice frozen at the current voice of its first heard line), and every
///   heard line remembers its speaker.
/// - Versions 0 and 1 bound candidates by id alone: each binding becomes a
///   binding of that candidate of the analysis it was accepted from, and each
///   Script line that resolved through an id-only binding to another analysis
///   keeps that speaker through an unpublished inherited binding. This needs
///   the store; without one the migration waits for a command that has it.
pub(super) fn migrate(s: &mut BookState, store: Option<&Store>) -> Result<()> {
    if s.identity.version >= IDENTITY_VERSION {
        return Ok(());
    }
    let Some(store) = store else {
        return Ok(());
    };
    if s.identity.version < 2 {
        if s.identity.version == 0 {
            commit_accepted(s);
        }
        pair_bindings(s);
        inherit_bindings(s, store);
    }
    // Version 3: the narrator keeps the voice of the first heard line read in it.
    keep_narrator_voice(s);
    s.identity.version = IDENTITY_VERSION;
    s.identity.stale = true;
    Ok(())
}
/// The narrator keeps the voice of the first heard line read in it, unless
/// the listener chose one.
fn keep_narrator_voice(s: &mut BookState) {
    if s.identity.heard_narrator_voice_id.is_none() && !voice_chosen(s, "narrator") {
        s.identity.heard_narrator_voice_id = s
            .utterances
            .iter()
            .find(|u| {
                in_narrator_voice(s, &u.logical_character_id) && heard(u) && !covered(s, u, "voice")
            })
            .map(|u| u.voice_id.clone());
    }
}
/// The listener set this speaker's voice.
pub(super) fn voice_chosen(s: &BookState, id: &str) -> bool {
    s.characters.get(id).is_some_and(|c| c.voice_id.is_some())
}
/// Lines of this speaker are read in the narrator's voice: the narrator's,
/// and unattributed ones while `unknown` has no voice of its own.
pub(super) fn in_narrator_voice(s: &BookState, speaker: &str) -> bool {
    speaker == "narrator" || (speaker == "unknown" && !voice_chosen(s, "unknown"))
}
/// A register entry for every accepted character that has none, and the
/// speaker of every heard line.
fn commit_accepted(s: &mut BookState) {
    for (id, c) in &s.characters {
        if NOT_CHARACTERS.contains(&id.as_str()) || s.identity.register.contains_key(id) {
            continue;
        }
        let first = s
            .utterances
            .iter()
            .find(|u| &u.logical_character_id == id && heard(u));
        s.identity.register.insert(
            id.clone(),
            RegisterEntry {
                committed_by: "accepted".into(),
                heard: first.is_some(),
                heard_voice_id: first
                    .filter(|_| c.voice_id.is_none())
                    .map(|u| u.voice_id.clone()),
                ..RegisterEntry::default()
            },
        );
    }
    for u in &s.utterances {
        if heard(u)
            && !NOT_CHARACTERS.contains(&u.logical_character_id.as_str())
            && s.characters.contains_key(&u.logical_character_id)
            && !covered(s, u, "speaker")
        {
            s.identity
                .heard_speakers
                .entry(u.logical_utterance_id.clone())
                .or_insert_with(|| u.logical_character_id.clone());
        }
    }
}
/// Each binding of the by-id map as the binding of that candidate of the
/// analysis it was accepted from.
fn pair_bindings(s: &mut BookState) {
    for (candidate, id) in &s.candidate_bindings {
        if let Some(artifact) = s.candidate_proposals.get(candidate) {
            s.identity
                .bindings
                .entry(binding_key(artifact, candidate))
                .or_insert_with(|| Binding {
                    cast_candidates: artifact.clone(),
                    candidate_id: candidate.clone(),
                    logical_character_id: id.clone(),
                });
        }
    }
}
/// Script lines that resolved through an id-only binding to another analysis
/// than the one it was accepted from keep that speaker, unpublished.
fn inherit_bindings(s: &mut BookState, store: &Store) {
    let mut inputs = AnchorInputs::seeded(store, None);
    let docs = Docs::new(&mut inputs);
    for script in s.scripts.values() {
        let Some(artifact) = script_candidates(script, &docs) else {
            continue;
        };
        for item in script["utterances"].as_array().into_iter().flatten() {
            let Some(candidate) = item["candidate_id"].as_str() else {
                continue;
            };
            let k = binding_key(&artifact, candidate);
            if let Some(id) = s.candidate_bindings.get(candidate) {
                if !s.identity.bindings.contains_key(&k) {
                    s.identity.inherited.insert(k, id.clone());
                }
            }
        }
    }
}

/// Recompute the derived view if one of its inputs changed.
pub(super) fn ensure_fresh(s: &mut BookState, store: &Store) -> Result<()> {
    if s.identity.stale {
        refresh(s, store)?;
    }
    Ok(())
}

/// Recompute the derived cast view: the identity of every candidate the
/// accepted Scripts use, the derived identities and the merge proposals.
pub(super) fn refresh(s: &mut BookState, store: &Store) -> Result<()> {
    s.identity.stale = false;
    let Some(reading) = s.reading_tree() else {
        s.identity.speakers.clear();
        s.identity.derived.clear();
        s.identity.proposals.clear();
        return Ok(());
    };
    let mut inputs = AnchorInputs::seeded(store, None);
    let docs = Docs::new(&mut inputs);
    let placer = Placer::new(&reading, &docs)?;
    let mut anchors_by_span: HashMap<Span, Anchor> = HashMap::new();

    // Candidates as the accepted Scripts use them: each chapter's Script names
    // candidates of one cast_candidates artifact, its latest analysis.
    let mut uses: BTreeMap<(String, String), (ArtifactRef, BTreeSet<String>)> = BTreeMap::new();
    for (chapter, script) in &s.scripts {
        let Some(artifact) = script_candidates(script, &docs) else {
            continue;
        };
        for item in script["utterances"].as_array().into_iter().flatten() {
            if let (Some("candidate"), Some(candidate)) =
                (item["speaker_kind"].as_str(), item["candidate_id"].as_str())
            {
                uses.entry((artifact.sha256.clone(), candidate.to_owned()))
                    .or_insert_with(|| (artifact.clone(), BTreeSet::new()))
                    .1
                    .insert(chapter.clone());
            }
        }
    }
    struct Meta {
        artifact: ArtifactRef,
        candidate_id: String,
        chapters: Vec<String>,
        description: bool,
        labels: Vec<String>,
    }
    let mut candidates = vec![];
    let mut metas = vec![];
    for ((_, candidate_id), (artifact, chapters)) in uses {
        let found = docs.candidate(&artifact, &candidate_id);
        let labels = found
            .as_ref()
            .and_then(|c| c["labels"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let resolved = found
            .as_ref()
            .map(|c| candidate_evidence(s, &docs, c))
            .unwrap_or_default();
        for r in &resolved {
            anchors_by_span
                .entry(span(&r.anchor.range))
                .or_insert_with(|| r.anchor.clone());
        }
        let lines = resolved
            .iter()
            .map(|r| placer.evidence(r))
            .collect::<Vec<_>>();
        let description =
            !lines.is_empty() && lines.iter().all(|l| l.kind != Some(MentionKind::Name));
        let explicit = explicit_binding(s, &artifact, &candidate_id);
        // A description-only speaker is one identity per chapter (R6); a named
        // candidate of a book-wide analysis is one identity for its chapters.
        let groups = if chapters.len() == 1 || description {
            chapters.iter().map(|c| vec![c.clone()]).collect()
        } else {
            vec![chapters.iter().cloned().collect::<Vec<_>>()]
        };
        for group in groups {
            let chapter = (group.len() == 1)
                .then(|| placer.order.chapter(&group[0]))
                .flatten();
            candidates.push(Candidate {
                key: CandidateRef {
                    artifact: artifact.sha256.clone(),
                    candidate_id: candidate_id.clone(),
                    chapter,
                },
                labels: labels.clone(),
                evidence: lines.clone(),
                explicit: explicit.clone(),
            });
            metas.push(Meta {
                artifact: artifact.clone(),
                candidate_id: candidate_id.clone(),
                chapters: group,
                description,
                labels: labels.clone(),
            });
        }
    }

    let mut characters = vec![];
    for c in s
        .characters
        .values()
        .filter(|c| !NOT_CHARACTERS.contains(&c.logical_character_id.as_str()))
    {
        let entry = s.identity.register.get(&c.logical_character_id);
        let mut anchors = recognition_anchors(s, &c.logical_character_id)
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        if anchors.is_empty() {
            anchors = legacy_anchors(s, &docs, &c.logical_character_id);
        }
        for a in &anchors {
            anchors_by_span
                .entry(span(&a.range))
                .or_insert_with(|| a.clone());
        }
        characters.push(identity::Character {
            id: c.logical_character_id.clone(),
            labels: c.aliases.clone(),
            anchors: anchors.iter().map(|a| placer.anchor(a)).collect(),
            heard: entry.is_some_and(|e| e.heard),
            scope: entry
                .and_then(|e| e.scope_chapter.as_deref())
                .and_then(|chapter| placer.order.chapter(chapter)),
            distinct_from: entry.map(|e| e.distinct_from.clone()).unwrap_or_default(),
        });
    }
    let scope_of = characters
        .iter()
        .filter_map(|c| c.scope.map(|s| (c.id.clone(), s)))
        .collect::<BTreeMap<_, _>>();

    let reached = horizon(s, &placer.order);
    let decisions = identity::decide(&Situation {
        characters: &characters,
        candidates: &candidates,
        horizon: reached,
    });

    // Apply: the identity each candidate speaks as, per chapter.
    let index_of = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| (c.key.clone(), i))
        .collect::<BTreeMap<_, _>>();
    let derived_of = |i: usize| {
        let m: &Meta = &metas[i];
        derived_id(
            &s.book_id,
            &m.artifact.sha256,
            &m.candidate_id,
            m.chapters
                .first()
                .filter(|_| m.description)
                .map(String::as_str),
        )
    };
    // The identity outside a description scope it is bound to in-scope only.
    let mut target = vec![String::new(); candidates.len()];
    let mut outside = vec![None; candidates.len()];
    for d in &decisions {
        let Some(key) = d.candidate() else {
            continue;
        };
        let i = index_of[key];
        target[i] = match d {
            Decision::Bound { character, .. } => {
                if key.chapter.is_none() && scope_of.contains_key(character) {
                    outside[i] = Some(derived_of(i)?);
                }
                character.clone()
            }
            Decision::AutoMergedUnheard { into, .. } => derived_of(index_of[into])?,
            _ => derived_of(i)?,
        };
    }
    let mut speakers = BTreeMap::new();
    let mut derived: BTreeMap<String, DerivedIdentity> = BTreeMap::new();
    for (i, meta) in metas.iter().enumerate() {
        let scope = scope_of
            .get(&target[i])
            .map(|index| placer.order.chapters[*index].clone());
        // Where each of its labels is first named by one of its counted lines.
        let counted = identity::counted_lines(&candidates[i]);
        let named = meta
            .labels
            .iter()
            .filter_map(|label| {
                let wanted = identity::normalise_label(label);
                counted
                    .iter()
                    .filter(|l| identity::normalise_label(&l.text) == wanted)
                    .filter_map(Line::end_position)
                    .min()
                    .map(|end| (label.clone(), end))
            })
            .collect::<Vec<_>>();
        for chapter in &meta.chapters {
            let id = match (&outside[i], &scope) {
                (Some(other), Some(scope)) if scope != chapter => other.clone(),
                _ => target[i].clone(),
            };
            speakers.insert(speaker_key(chapter, &meta.candidate_id), id.clone());
            if s.characters.contains_key(&id) {
                continue;
            }
            let entry = derived.entry(id).or_default();
            if !entry
                .instances
                .iter()
                .any(|x| x.cast_candidates == meta.artifact && x.candidate_id == meta.candidate_id)
            {
                entry.instances.push(Instance {
                    cast_candidates: meta.artifact.clone(),
                    candidate_id: meta.candidate_id.clone(),
                    chapters: meta.chapters.clone(),
                });
            }
            for label in &meta.labels {
                if !entry.labels.contains(label) {
                    entry.labels.push(label.clone());
                }
            }
            for (label, end) in &named {
                let first = entry.named.entry(label.clone()).or_insert(*end);
                *first = (*first).min(*end);
            }
            entry.description_only = meta.description;
            if meta.description {
                entry.scope_chapter = meta.chapters.first().cloned();
            }
        }
    }
    for chapter in &placer.order.chapters {
        let Some(script) = s.scripts.get(chapter) else {
            continue;
        };
        for item in script["utterances"].as_array().into_iter().flatten() {
            let Some(id) = item["candidate_id"]
                .as_str()
                .and_then(|c| speakers.get(&speaker_key(chapter, c)))
            else {
                continue;
            };
            if let Some(d) = derived.get_mut(id).filter(|d| d.voice_id.is_none()) {
                d.voice_id = item["voice_id"].as_str().map(str::to_owned);
            }
        }
    }

    // Proposals between identities as the listener knows them.
    let party = |p: &Party| match p {
        Party::Character { id } => Some(id.clone()),
        Party::Candidate { candidate } => index_of
            .get(candidate)
            .map(|i| outside[*i].clone().unwrap_or_else(|| target[*i].clone())),
    };
    let mut proposals: Vec<StoredProposal> = vec![];
    for d in &decisions {
        let p = match d {
            Decision::MergeProposed(p) => p,
            Decision::WithheldBeyondPosition { withheld, .. } => match withheld.as_ref() {
                Decision::MergeProposed(p) => p,
                _ => continue,
            },
            _ => continue,
        };
        let (Some(a), Some(b)) = (party(&p.parties[0]), party(&p.parties[1])) else {
            continue;
        };
        if a == b {
            continue;
        }
        let (basis, label) = match &p.basis {
            ProposalBasis::SharedLines => ("shared_lines", None),
            ProposalBasis::SameLabel { label } => ("same_label", Some(label.clone())),
        };
        let stored = StoredProposal {
            parties: [a, b],
            basis: basis.into(),
            label,
            evidence: p
                .evidence
                .iter()
                .filter_map(|l| {
                    anchors_by_span.get(&l.span).map(|anchor| ProposalLine {
                        anchor: anchor.clone(),
                        at: l.at,
                        end: l.end_position(),
                    })
                })
                .collect(),
            known_at: p.known_at,
        };
        // Candidates of one derived identity meet one pair and basis once: the earliest.
        match proposals.iter_mut().find(|q| {
            q.basis == stored.basis
                && ((q.parties[0] == stored.parties[0] && q.parties[1] == stored.parties[1])
                    || (q.parties[0] == stored.parties[1] && q.parties[1] == stored.parties[0]))
        }) {
            Some(q) if stored.known_at < q.known_at => *q = stored,
            Some(_) => {}
            None => proposals.push(stored),
        }
    }
    // What each accepted character may publish as the listener reaches it:
    // its retained anchors, and the counted lines of the candidates bound to
    // it (a book-wide candidate bound to a scoped character: in that chapter).
    let mut pool: BTreeMap<String, BTreeMap<(usize, usize), Unpublished>> = BTreeMap::new();
    let mut bound_labels: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, entry) in &s.identity.register {
        if !s.characters.contains_key(id) {
            continue;
        }
        for a in &entry.match_anchors {
            if let Some(end) = placer.anchor(a).end_position() {
                pool.entry(id.clone()).or_default().insert(
                    (a.range.start, a.range.end),
                    Unpublished {
                        end,
                        range: (a.range.start, a.range.end),
                        text: identity::normalise_label(&a.quote),
                        anchor: None,
                    },
                );
            }
        }
    }
    for d in &decisions {
        let Decision::Bound {
            candidate,
            character,
            ..
        } = d
        else {
            continue;
        };
        if !s.characters.contains_key(character) {
            continue;
        }
        let i = index_of[candidate];
        let labels = bound_labels.entry(character.clone()).or_default();
        for label in &metas[i].labels {
            if !labels.contains(label) {
                labels.push(label.clone());
            }
        }
        let scope = scope_of
            .get(character)
            .filter(|_| candidate.chapter.is_none());
        let lines = pool.entry(character.clone()).or_default();
        for l in identity::counted_lines(&candidates[i]) {
            if scope.is_some_and(|chapter| l.at.is_some_and(|p| p.chapter != *chapter)) {
                continue;
            }
            let (Some(end), Some(anchor)) = (l.end_position(), anchors_by_span.get(&l.span)) else {
                continue;
            };
            let range = (anchor.range.start, anchor.range.end);
            lines.entry(range).or_insert_with(|| Unpublished {
                end,
                range,
                text: identity::normalise_label(&anchor.quote),
                anchor: Some(anchor.clone()),
            });
        }
    }
    s.identity.speakers = speakers;
    s.identity.derived = derived;
    s.identity.proposals = proposals;
    s.identity.unpublished.clear();
    for (id, lines) in pool {
        let published = s.characters[&id]
            .anchors
            .iter()
            .map(|a| (a.range.start, a.range.end))
            .collect::<BTreeSet<_>>();
        let mut lines = lines
            .into_values()
            .filter(|u| !published.contains(&u.range) || u.anchor.is_none())
            .collect::<Vec<_>>();
        lines.sort_by_key(|u| (u.end, u.range));
        if !lines.is_empty() {
            s.identity
                .unpublished
                .insert(id, Pending { lines, next: None });
        }
    }
    let mut changed = false;
    for (id, labels) in bound_labels {
        let entry = s
            .identity
            .register
            .entry(id)
            .or_insert_with(|| RegisterEntry::committed("accepted"));
        for label in labels {
            if !entry.labels.contains(&label) {
                entry.labels.push(label);
                changed = true;
            }
        }
    }
    let mut published = false;
    let ids = s.identity.unpublished.keys().cloned().collect::<Vec<_>>();
    for id in ids {
        published |= publish_to(s, &id, reached);
    }
    if changed {
        let ids = s.characters.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            published |= publish_labels(s, &id);
        }
    }
    if published {
        s.cast_revision += 1;
        store.write_json(&super::cast_snapshot(s))?;
    }
    Ok(())
}

/// The anchors an accepted character is recognised by: its published
/// anchors that are not only shown, and its retained ones.
pub(super) fn recognition_anchors<'a>(s: &'a BookState, id: &str) -> Vec<&'a Anchor> {
    let entry = s.identity.register.get(id);
    let shown_only = entry
        .map(|e| e.shown_only.iter().copied().collect::<BTreeSet<_>>())
        .unwrap_or_default();
    s.characters
        .get(id)
        .into_iter()
        .flat_map(|c| c.anchors.iter())
        .filter(|a| !shown_only.contains(&(a.range.start, a.range.end)))
        .chain(entry.into_iter().flat_map(|e| e.match_anchors.iter()))
        .collect()
}

/// A line's source range, (start, end).
type SourceRange = (usize, usize);

/// The labels a character is known by, normalised: the host's, then those
/// of its bound candidates. And whether the host gave any.
fn known_labels(s: &BookState, id: &str) -> (Vec<String>, bool) {
    let (Some(character), Some(entry)) = (s.characters.get(id), s.identity.register.get(id)) else {
        return (vec![], false);
    };
    let host = character
        .aliases
        .iter()
        .filter(|a| !entry.named_labels.contains(a) && !entry.placeholders.contains(a))
        .collect::<Vec<_>>();
    let mut labels: Vec<String> = vec![];
    for l in host.iter().copied().chain(&entry.labels) {
        let l = identity::normalise_label(l);
        if !l.is_empty() && !labels.contains(&l) {
            labels.push(l);
        }
    }
    (labels, !host.is_empty())
}

/// What a character publishes at horizon `h` beyond what it has published
/// (I8, I11): P = its lines that end at or before `h` in a chapter before
/// `h`'s; for each of its labels, the earliest line naming it that ends at
/// or before `h`; and, while no label is named and the host gave none, its
/// earliest reached line as a placeholder. A function of its lines, labels
/// and the horizon only; the source ranges of the lines to add.
fn published(s: &BookState, id: &str, h: Position) -> (BTreeSet<SourceRange>, Option<SourceRange>) {
    let mut chosen = BTreeSet::new();
    let (Some(pending), Some(character)) = (s.identity.unpublished.get(id), s.characters.get(id))
    else {
        return (chosen, None);
    };
    let (labels, host) = known_labels(s, id);
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    for a in &character.anchors {
        first
            .entry(identity::normalise_label(&a.quote))
            .or_insert(a.range.start);
    }
    let reached = || pending.lines.iter().filter(|u| u.end <= h);
    chosen.extend(
        reached()
            .filter(|u| u.end.chapter < h.chapter)
            .map(|u| u.range),
    );
    let mut named = false;
    for label in &labels {
        let line = reached()
            .filter(|u| u.text == *label)
            .min_by_key(|u| u.range);
        if let Some(line) = line.filter(|u| first.get(label).is_none_or(|start| u.range.0 < *start))
        {
            chosen.insert(line.range);
        }
        named |= first.contains_key(label) || line.is_some();
    }
    let mut placeholder = None;
    if !named && !host {
        if let Some(line) = reached().min_by_key(|u| u.range).filter(|u| {
            character
                .anchors
                .first()
                .is_none_or(|a| u.range.0 < a.range.start)
        }) {
            chosen.insert(line.range);
            placeholder = Some(line.range);
        }
    }
    (chosen, placeholder)
}

/// The earliest horizon within a chapter at which `published` adds a line
/// of `id`: the end of a first naming line, or of a placeholder line.
fn next_named(s: &BookState, id: &str) -> Option<Position> {
    let (pending, character) = (s.identity.unpublished.get(id)?, s.characters.get(id)?);
    let (labels, host) = known_labels(s, id);
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    for a in &character.anchors {
        first
            .entry(identity::normalise_label(&a.quote))
            .or_insert(a.range.start);
    }
    let named = labels.iter().any(|l| first.contains_key(l));
    pending
        .lines
        .iter()
        .filter(|u| {
            labels
                .iter()
                .any(|l| u.text == *l && first.get(l).is_none_or(|start| u.range.0 < *start))
                || (!named
                    && !host
                    && character
                        .anchors
                        .first()
                        .is_none_or(|a| u.range.0 < a.range.start))
        })
        .map(|u| u.end)
        .min()
}

/// Publish what `published` adds for `id` at the horizon (nothing before
/// any heard line), then its labels; recompute when it next adds a line.
/// Lines of bound candidates are only shown; retained lines stay
/// recognition lines. Publication only grows. True when anything changed.
fn publish_to(s: &mut BookState, id: &str, horizon: Option<Position>) -> bool {
    let (chosen, placeholder) = horizon.map(|h| published(s, id, h)).unwrap_or_default();
    let mut changed = false;
    if !chosen.is_empty() {
        let pending = s.identity.unpublished.get_mut(id).expect("pending");
        let (out, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut pending.lines)
            .into_iter()
            .partition(|u| chosen.contains(&u.range));
        pending.lines = keep;
        let entry = s
            .identity
            .register
            .entry(id.to_owned())
            .or_insert_with(|| RegisterEntry::committed("accepted"));
        let character = s.characters.get_mut(id).expect("accepted character");
        for u in out {
            if placeholder == Some(u.range) {
                entry.placeholder_line = Some(u.clone());
            }
            let anchor = match u.anchor {
                Some(anchor) => {
                    if !entry.shown_only.contains(&u.range) {
                        entry.shown_only.push(u.range);
                    }
                    anchor
                }
                None => {
                    let Some(k) = entry
                        .match_anchors
                        .iter()
                        .position(|a| (a.range.start, a.range.end) == u.range)
                    else {
                        continue;
                    };
                    entry.match_anchors.remove(k)
                }
            };
            if !character.anchors.iter().any(|a| a.range == anchor.range) {
                character.anchors.push(anchor);
                changed = true;
            }
        }
        character
            .anchors
            .sort_by_key(|a| (a.range.start, a.range.end));
        entry.shown_only.sort_unstable();
    }
    if let Some(h) = horizon {
        changed |= settle_placeholder(s, id, h);
    }
    changed |= publish_labels(s, id);
    let next = next_named(s, id);
    match s.identity.unpublished.get_mut(id) {
        Some(p) if p.lines.is_empty() => {
            s.identity.unpublished.remove(id);
        }
        Some(p) => p.next = next,
        None => {}
    }
    changed
}

/// Once a label is named (or the host gave one), a line published only as a
/// placeholder is no longer in `published`: withdrawn back to the pending
/// lines, unless the horizon has left its chapter or it is the first line
/// naming a label, which keep it. True when one was withdrawn.
fn settle_placeholder(s: &mut BookState, id: &str, h: Position) -> bool {
    let Some(line) = s
        .identity
        .register
        .get(id)
        .and_then(|e| e.placeholder_line.clone())
    else {
        return false;
    };
    let (labels, host) = known_labels(s, id);
    let character = &s.characters[id];
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    for a in &character.anchors {
        first
            .entry(identity::normalise_label(&a.quote))
            .or_insert(a.range.start);
    }
    if !host && !labels.iter().any(|l| first.contains_key(l)) {
        return false; // still the placeholder
    }
    let entry = s.identity.register.get_mut(id).expect("accepted");
    entry.placeholder_line = None;
    let first_naming = labels.contains(&line.text) && first.get(&line.text) == Some(&line.range.0);
    if line.end.chapter < h.chapter || first_naming {
        return false; // published in its own right
    }
    let character = s.characters.get_mut(id).expect("accepted");
    let Some(k) = character
        .anchors
        .iter()
        .position(|a| (a.range.start, a.range.end) == line.range)
    else {
        return false;
    };
    let anchor = character.anchors.remove(k);
    if line.anchor.is_none() {
        entry.match_anchors.push(anchor);
    }
    entry.shown_only.retain(|r| *r != line.range);
    let pending = s.identity.unpublished.entry(id.to_owned()).or_default();
    pending.lines.push(line);
    pending.lines.sort_by_key(|u| (u.end, u.range));
    true
}

/// A heard line at `h`: only characters for which `published` adds a line
/// are touched, found with one comparison each (the horizon left the
/// chapter of their earliest pending line, or reached their next naming or
/// placeholder line). True when something was published.
fn publish_batched(s: &mut BookState, h: Position) -> bool {
    let due = s
        .identity
        .unpublished
        .iter()
        .filter(|(_, p)| {
            p.lines.first().is_some_and(|u| u.end.chapter < h.chapter)
                || p.next.is_some_and(|n| n <= h)
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut changed = false;
    for id in due {
        changed |= publish_to(s, &id, Some(h));
    }
    changed
}

/// A character's published labels (I8), a function of its published anchors
/// and the labels of its bound candidates: the host's labels as given, then
/// the labels its published anchors name, in the order first named; only
/// when there are none, the texts of its published anchors as placeholders.
/// Nothing but a placeholder is ever withdrawn (anchors and known labels only
/// grow). True when the labels changed.
pub(super) fn publish_labels(s: &mut BookState, id: &str) -> bool {
    let (Some(character), Some(entry)) =
        (s.characters.get_mut(id), s.identity.register.get_mut(id))
    else {
        return false;
    };
    let fixed = character
        .aliases
        .iter()
        .filter(|a| !entry.named_labels.contains(a) && !entry.placeholders.contains(a))
        .cloned()
        .collect::<Vec<_>>();
    let mut first: BTreeMap<String, usize> = BTreeMap::new();
    for a in &character.anchors {
        first
            .entry(identity::normalise_label(&a.quote))
            .or_insert(a.range.start);
    }
    let mut named = entry
        .labels
        .iter()
        .filter(|l| !fixed.contains(l))
        .filter_map(|l| {
            first
                .get(&identity::normalise_label(l))
                .map(|start| (*start, l.clone()))
        })
        .collect::<Vec<_>>();
    named.sort();
    named.dedup_by(|a, b| a.1 == b.1);
    let named = named.into_iter().map(|(_, l)| l).collect::<Vec<_>>();
    let (aliases, placeholders) = if fixed.is_empty() && named.is_empty() {
        let mut texts: Vec<String> = vec![];
        for a in &character.anchors {
            if !texts.contains(&a.quote) {
                texts.push(a.quote.clone());
            }
        }
        (texts.clone(), texts)
    } else {
        ([fixed, named.clone()].concat(), vec![])
    };
    let changed = aliases != character.aliases;
    character.aliases = aliases;
    entry.named_labels = named;
    entry.placeholders = placeholders;
    changed
}

/// Where a heard line ends in the reading: found through its own chapter,
/// so the cost is that chapter's blocks, not the book's.
fn utterance_end(s: &BookState, u: &Utterance) -> Option<Position> {
    let reading = s.reading_facts()?;
    let chapters = reading.outline()["chapters"].as_array()?;
    let chapter = chapters
        .iter()
        .position(|c| c["chapter_id"].as_str() == Some(u.chapter_id.as_str()))?;
    let block = chapters[chapter]["block_ids"]
        .as_array()?
        .iter()
        .position(|b| b.as_str() == Some(u.block_id.as_str()))?;
    Some(Position {
        chapter,
        block,
        offset: u.range.end,
    })
}

/// Make a derived identity an accepted character (R2): its first heard line,
/// or a listener act on it. It keeps its id. What is published (labels and
/// anchors in the cast snapshot) is only what lies entirely before the
/// horizon (R5); it is recognised by all the lines it was committed with, up
/// to the end of the chapters whose lines it speaks, kept unpublished until
/// the listener reaches them (`publish`), as are the lines of candidates
/// bound to it later.
pub(super) fn promote(s: &mut BookState, id: &str, reason: &str, store: &Store) -> Result<()> {
    let derived = s
        .identity
        .derived
        .get(id)
        .cloned()
        .ok_or_else(|| Error::domain("unknown_character", id))?;
    let reading = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept a reading first"))?;
    let mut inputs = AnchorInputs::seeded(store, None);
    let docs = Docs::new(&mut inputs);
    let placer = Placer::new(&reading, &docs)?;
    let reached = horizon(s, &placer.order);
    let scope = derived
        .scope_chapter
        .as_deref()
        .and_then(|c| placer.order.chapter(c));
    // Every counted line is retained for recognition; what is published of
    // them is `published` at the horizon, as for every accepted character.
    let mut kept: Vec<Anchor> = vec![];
    let mut lines: Vec<Unpublished> = vec![];
    for instance in &derived.instances {
        let Some(found) = docs.candidate(&instance.cast_candidates, &instance.candidate_id) else {
            continue;
        };
        let limit = instance
            .chapters
            .iter()
            .filter_map(|c| placer.order.chapter(c))
            .max()
            .or(reached.map(|h| h.chapter));
        for r in candidate_evidence(s, &docs, &found) {
            let line = placer.evidence(&r);
            let Some(at) = line.at else {
                continue;
            };
            if Some(at.chapter) > limit || derived.description_only && Some(at.chapter) != scope {
                continue;
            }
            if kept.iter().any(|a| a.range == r.anchor.range) {
                continue;
            }
            if let Some(end) = line.end_position() {
                lines.push(Unpublished {
                    end,
                    range: (r.anchor.range.start, r.anchor.range.end),
                    text: identity::normalise_label(&r.anchor.quote),
                    anchor: None,
                });
            }
            kept.push(r.anchor.clone());
        }
    }
    lines.sort_by_key(|u| (u.end, u.range));
    s.characters.insert(
        id.to_owned(),
        super::Character {
            logical_character_id: id.to_owned(),
            aliases: vec![],
            voice_id: None,
            anchors: vec![],
        },
    );
    s.identity.register.insert(
        id.to_owned(),
        RegisterEntry {
            scope_chapter: derived.scope_chapter.clone(),
            match_anchors: kept,
            labels: derived.labels.clone(),
            ..RegisterEntry::committed(reason)
        },
    );
    s.identity
        .unpublished
        .insert(id.to_owned(), Pending { lines, next: None });
    publish_to(s, id, reached);
    // An explicit binding of exactly these candidates of these analyses, so
    // the identity holds even for a candidate without resolvable evidence.
    for instance in &derived.instances {
        bind(s, &instance.cast_candidates, &instance.candidate_id, id);
    }
    s.identity.derived.remove(id);
    s.cast_revision += 1;
    s.identity.stale = true;
    store.write_json(&super::cast_snapshot(s))?;
    Ok(())
}

/// The accepted character a listener command names: an accepted id (after
/// confirmed merges), or a derived id the command makes accepted (R2).
pub(super) fn accept_for_listener(
    s: &mut BookState,
    id: &str,
    reason: &str,
    store: &Store,
) -> Result<String> {
    let id = resolve(s, id);
    if NOT_CHARACTERS.contains(&id.as_str()) {
        return Err(Error::domain(
            "invalid_cast",
            "narrator and unknown are not characters",
        ));
    }
    if !s.characters.contains_key(&id) {
        promote(s, &id, reason, store)?;
    }
    Ok(id)
}

/// The proposals the listener may see now: reached (I8), not answered,
/// ranked and capped (`surface`). Parties are ordered by id; an accepted
/// party shows its published labels, a derived one only the labels its
/// reached lines name; evidence is only reached lines.
pub(super) fn visible_proposals(s: &BookState) -> Vec<Value> {
    let Some(reading) = s.reading_facts() else {
        return vec![];
    };
    let order = ReadingOrder::new(reading.outline());
    let reached = horizon(s, &order);
    let heard_character = |id: &str| s.identity.register.get(id).is_some_and(|e| e.heard);
    surface(&s.identity.proposals, reached, heard_character)
        .into_iter()
        .map(|p| {
            let party = |id: &String| {
                let labels = s
                    .characters
                    .get(id)
                    .map(|c| c.aliases.clone())
                    .or_else(|| {
                        s.identity.derived.get(id).map(|d| {
                            d.labels
                                .iter()
                                .filter(|l| {
                                    d.named
                                        .get(*l)
                                        .is_some_and(|end| identity::visible(*end, reached))
                                })
                                .cloned()
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                json!({"logical_character_id":id,"accepted":s.characters.contains_key(id),"heard":heard_character(id),"labels":labels})
            };
            let mut parties = [&p.parties[0], &p.parties[1]];
            parties.sort();
            let mut v = json!({"parties":[party(parties[0]),party(parties[1])],"basis":p.basis,"evidence":shown_evidence(&p.evidence, reached)});
            if let Some(label) = &p.label {
                v["label"] = json!(label);
            }
            v
        })
        .collect()
}

/// The proposals to show at the horizon `reached` (I8): reached ones only,
/// ranked by basis (shared lines first), then heard parties (more first),
/// then known-at; one per pair, its best; at most five.
pub(super) fn surface(
    proposals: &[StoredProposal],
    reached: Option<Position>,
    heard: impl Fn(&str) -> bool,
) -> Vec<&StoredProposal> {
    let mut visible = proposals
        .iter()
        .filter(|p| identity::visible(p.known_at, reached))
        .collect::<Vec<_>>();
    let pair = |p: &StoredProposal| {
        let mut pair = p.parties.clone();
        pair.sort();
        pair
    };
    visible.sort_by_cached_key(|p| {
        (
            p.basis != "shared_lines",
            std::cmp::Reverse(p.parties.iter().filter(|id| heard(id)).count()),
            p.known_at,
            pair(p),
        )
    });
    // One question per pair: its best reached basis.
    let mut pairs = BTreeSet::new();
    visible.retain(|p| pairs.insert(pair(p)));
    visible.truncate(identity::MAX_SURFACED_PROPOSALS);
    visible
}

/// A proposal's evidence the listener may see: the lines it rests on that are reached.
fn shown_evidence(lines: &[ProposalLine], reached: Option<Position>) -> Vec<&Anchor> {
    lines
        .iter()
        .filter(|l| l.end.is_some_and(|end| identity::visible(end, reached)))
        .map(|l| &l.anchor)
        .collect()
}

/// A line was heard. A derived speaker becomes an accepted character (R2);
/// the line keeps the speaker it was heard as (R7); and a character's first
/// heard line freezes the voice it was heard in, unless the listener chose
/// one (R7). True when an identity changed and lines must be re-resolved.
/// Whoever speaks it, what the line reaches is published.
pub(super) fn record_heard(
    s: &mut BookState,
    logical_utterance_id: &str,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> Result<bool> {
    let changed = commit_heard_speaker(s, logical_utterance_id, store, voices)?;
    publish_heard(s, logical_utterance_id, store)?;
    Ok(changed)
}
fn commit_heard_speaker(
    s: &mut BookState,
    logical_utterance_id: &str,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> Result<bool> {
    let Some(id) = s
        .utterances
        .iter()
        .find(|u| u.logical_utterance_id == logical_utterance_id)
        .map(|u| u.logical_character_id.clone())
    else {
        return Ok(false);
    };
    if in_narrator_voice(s, &id) {
        return Ok(commit_heard_narrator(
            s,
            logical_utterance_id,
            store,
            voices,
        ));
    }
    if NOT_CHARACTERS.contains(&id.as_str()) {
        return Ok(false);
    }
    let mut changed = false;
    if !s.characters.contains_key(&id) {
        if !s.identity.derived.contains_key(&id) {
            return Ok(false);
        }
        promote(s, &id, "heard", super::store_required(store)?)?;
        changed = true;
    }
    let u = s
        .utterances
        .iter()
        .find(|u| u.logical_utterance_id == logical_utterance_id)
        .expect("found above");
    let corrected_speaker = covered(s, u, "speaker");
    // A passage voice correction is not the character's voice.
    let voice = if covered(s, u, "voice") {
        store
            .and_then(|store| super::speaker_voice(s, &u.chapter_id, &id, store, voices).ok())
            .unwrap_or_else(|| u.voice_id.clone())
    } else {
        u.voice_id.clone()
    };
    if !corrected_speaker {
        s.identity
            .heard_speakers
            .entry(logical_utterance_id.to_owned())
            .or_insert_with(|| id.clone());
    }
    let chosen = s.characters.get(&id).is_some_and(|c| c.voice_id.is_some());
    let entry = s
        .identity
        .register
        .entry(id)
        .or_insert_with(|| RegisterEntry::committed("accepted"));
    if !entry.heard {
        entry.heard = true;
        if !chosen {
            entry.heard_voice_id = Some(voice);
        }
        changed = true;
    }
    Ok(changed)
}

/// The first heard line read in the narrator's voice (a narrator line, or an
/// unattributed one while `unknown` has no voice) fixes the narrator's voice,
/// unless the listener chose one. True when another such line must change.
fn commit_heard_narrator(
    s: &mut BookState,
    logical_utterance_id: &str,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> bool {
    if s.identity.heard_narrator_voice_id.is_some() || voice_chosen(s, "narrator") {
        return false;
    }
    let u = s
        .utterances
        .iter()
        .find(|u| u.logical_utterance_id == logical_utterance_id)
        .expect("found by the caller");
    // A passage voice correction is not the narrator's voice.
    let voice = if covered(s, u, "voice") {
        store
            .and_then(|store| {
                super::speaker_voice(s, &u.chapter_id, "narrator", store, voices).ok()
            })
            .unwrap_or_else(|| u.voice_id.clone())
    } else {
        u.voice_id.clone()
    };
    let changes = s.utterances.iter().any(|other| {
        in_narrator_voice(s, &other.logical_character_id)
            && other.voice_id != voice
            && !covered(s, other, "voice")
    });
    s.identity.heard_narrator_voice_id = Some(voice);
    changes
}

/// A heard line moves the horizon to its end at most: publish what of every
/// accepted character's lines it reaches (I8). Without a recomputation: the
/// cost is a lookup in the line's chapter and one comparison per character
/// with unpublished lines, plus the lines it publishes. A stale view is left
/// to the recomputation that follows, which publishes from fresh bindings.
fn publish_heard(
    s: &mut BookState,
    logical_utterance_id: &str,
    store: Option<&Store>,
) -> Result<()> {
    if s.identity.stale || s.identity.unpublished.is_empty() {
        return Ok(());
    }
    let Some(end) = s
        .utterances
        .iter()
        .find(|u| u.logical_utterance_id == logical_utterance_id)
        .filter(|u| heard(u))
        .and_then(|u| utterance_end(s, u))
    else {
        return Ok(());
    };
    if publish_batched(s, end) {
        s.cast_revision += 1;
        if let Some(store) = store {
            store.write_json(&super::cast_snapshot(s))?;
        }
    }
    Ok(())
}

/// A listener-confirmed merge (R3): `from` becomes a redirect to `into`,
/// which takes its labels, anchors, bindings and heard lines. The survivor
/// keeps its voice; it takes the merged character's heard voice only when it
/// has none of its own.
pub(super) fn merge(s: &mut BookState, from: &str, into: &str) {
    // A line either recognises one of them stays a recognition line.
    let recognised = [from, into]
        .iter()
        .flat_map(|id| recognition_anchors(s, id))
        .map(|a| (a.range.start, a.range.end))
        .collect::<BTreeSet<_>>();
    s.identity.unpublished.remove(from);
    let gone = s.characters.remove(from).expect("accepted character");
    let target = s.characters.get_mut(into).expect("accepted character");
    for alias in gone.aliases {
        if !target.aliases.contains(&alias) {
            target.aliases.push(alias);
        }
    }
    for anchor in gone.anchors {
        if !target
            .anchors
            .iter()
            .any(|a| a.range == anchor.range && a.quote == anchor.quote)
        {
            target.anchors.push(anchor);
        }
    }
    target.anchors.sort_by_key(|a| (a.range.start, a.range.end));
    let target_voice = target.voice_id.is_some();
    for id in s.candidate_bindings.values_mut() {
        if id == from {
            *id = into.to_owned();
        }
    }
    for b in s.identity.bindings.values_mut() {
        if b.logical_character_id == from {
            b.logical_character_id = into.to_owned();
        }
    }
    for id in s.identity.inherited.values_mut() {
        if id == from {
            *id = into.to_owned();
        }
    }
    for r in &mut s.identity.redirects {
        if r.to_logical_character_id == from {
            r.to_logical_character_id = into.to_owned();
        }
    }
    s.identity.redirects.push(Redirect {
        from_logical_character_id: from.to_owned(),
        to_logical_character_id: into.to_owned(),
    });
    let old = s.identity.register.remove(from).unwrap_or_default();
    for (id, e) in &mut s.identity.register {
        if e.distinct_from.remove(from) && id != into {
            e.distinct_from.insert(into.to_owned());
        }
    }
    let entry = s
        .identity
        .register
        .entry(into.to_owned())
        .or_insert_with(|| RegisterEntry::committed("merged"));
    entry.heard |= old.heard;
    if entry.heard_voice_id.is_none() && !target_voice {
        entry.heard_voice_id = old.heard_voice_id;
    }
    entry
        .distinct_from
        .extend(old.distinct_from.into_iter().filter(|id| id != into));
    for anchor in old.match_anchors {
        if !entry.match_anchors.iter().any(|a| a.range == anchor.range) {
            entry.match_anchors.push(anchor);
        }
    }
    for label in old.labels {
        if !entry.labels.contains(&label) {
            entry.labels.push(label);
        }
    }
    // Its derived labels and placeholders stay derived in the survivor.
    for (mine, theirs) in [
        (&mut entry.named_labels, old.named_labels),
        (&mut entry.placeholders, old.placeholders),
    ] {
        for label in theirs {
            if !mine.contains(&label) {
                mine.push(label);
            }
        }
    }
    let mut shown_only = entry
        .shown_only
        .iter()
        .chain(&old.shown_only)
        .copied()
        .filter(|r| !recognised.contains(r))
        .collect::<Vec<_>>();
    shown_only.sort_unstable();
    shown_only.dedup();
    entry.shown_only = shown_only;
    for v in s.identity.heard_speakers.values_mut() {
        if v == from {
            *v = into.to_owned();
        }
    }
    publish_labels(s, into);
    s.identity.stale = true;
}

/// The listener says `a` and `b` are two people: never proposed again.
pub(super) fn separate(s: &mut BookState, a: &str, b: &str) {
    for (one, other) in [(a, b), (b, a)] {
        s.identity
            .register
            .entry(one.to_owned())
            .or_insert_with(|| RegisterEntry::committed("separated"))
            .distinct_from
            .insert(other.to_owned());
    }
    s.identity.stale = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(chapter: usize, offset: usize) -> Position {
        Position {
            chapter,
            block: 0,
            offset,
        }
    }
    fn proposal(a: &str, b: &str, basis: &str, known_at: Position) -> StoredProposal {
        StoredProposal {
            parties: [a.into(), b.into()],
            basis: basis.into(),
            label: None,
            evidence: vec![],
            known_at,
        }
    }
    fn pairs(shown: &[&StoredProposal]) -> Vec<[String; 2]> {
        shown
            .iter()
            .map(|p| {
                let mut pair = p.parties.clone();
                pair.sort();
                pair
            })
            .collect()
    }

    /// The contract's surfacing case (conformance/character-identity.json,
    /// copied under tests/fixtures).
    #[test]
    fn contract_surfacing_cases() {
        let vectors: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/character-identity.json"))
                .unwrap();
        let position = |v: &Value| {
            at(
                v["chapter"].as_u64().unwrap() as usize,
                v["offset"].as_u64().unwrap() as usize,
            )
        };
        let cases = vectors["surfacing_cases"].as_array().unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let heard = case["heard"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| h.as_str().unwrap().to_owned())
                .collect::<BTreeSet<_>>();
            let proposals = case["proposals"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    proposal(
                        p["parties"][0].as_str().unwrap(),
                        p["parties"][1].as_str().unwrap(),
                        p["basis"].as_str().unwrap(),
                        position(&p["known_at"]),
                    )
                })
                .collect::<Vec<_>>();
            let shown = surface(&proposals, Some(position(&case["horizon"])), |id| {
                heard.contains(id)
            });
            let expected: Vec<[String; 2]> =
                serde_json::from_value(case["expected"].clone()).unwrap();
            assert_eq!(pairs(&shown), expected, "{}", case["id"]);
        }
    }

    /// Item 5: equal in basis, heard parties and known-at, proposals are
    /// ranked by their pair of ids, whatever order they were stored in.
    #[test]
    fn equal_proposals_are_ranked_by_their_pair_of_ids() {
        let known = at(2, 0);
        let proposals = [
            proposal("y", "c", "same_label", known),
            proposal("y", "a", "same_label", known),
        ];
        let shown = surface(&proposals, Some(at(3, 0)), |_| false);
        assert_eq!(
            pairs(&shown),
            [["a".to_owned(), "y".into()], ["c".into(), "y".into()]]
        );
    }

    /// Item 7: a line is shown once its END is reached, not its start.
    #[test]
    fn proposal_evidence_is_shown_once_its_end_is_reached() {
        let anchor = |start: usize, quote: &str| Anchor {
            source_snapshot: ArtifactRef {
                schema_id: "whisperbook.source_snapshot".into(),
                schema_version: 1,
                sha256: "0".repeat(64),
                media_type: "application/json".into(),
                byte_length: 1,
            },
            range: TextRange {
                start,
                end: start + quote.len(),
            },
            quote: quote.into(),
            prefix: String::new(),
            suffix: String::new(),
        };
        let lines = [
            ProposalLine {
                anchor: anchor(1000, "Marie"),
                at: Some(at(1, 0)),
                end: Some(at(1, 5)),
            },
            ProposalLine {
                anchor: anchor(1010, "Mme Arnoux"),
                at: Some(at(1, 10)),
                end: Some(at(1, 20)),
            },
        ];
        let shown = shown_evidence(&lines, Some(at(1, 15)));
        assert_eq!(
            shown.iter().map(|a| a.quote.as_str()).collect::<Vec<_>>(),
            ["Marie"],
            "a line the listener is still inside is shown"
        );
        assert_eq!(shown_evidence(&lines, Some(at(1, 20))).len(), 2);
    }
}
