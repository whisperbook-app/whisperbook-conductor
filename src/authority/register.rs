//! The authority's side of character identity (docs/adr/0006). It resolves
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
use super::{arr, decode, field_str, Anchor, BookState, Utterance};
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
};

/// Speakers that are never characters.
pub(super) const NOT_CHARACTERS: [&str; 2] = ["narrator", "unknown"];
/// Version of the identity state: 0 is a database from before these rules;
/// 1 bound candidates by id alone; 2 binds one candidate of one analysis.
pub(super) const IDENTITY_VERSION: u32 = 2;

/// Identity register and derived cast view, private to the Conductor and
/// stripped from snapshots. Additive: an older database deserialises to the
/// default (version 0) and is migrated on its next command.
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
    /// The derived view must be recomputed: one of its inputs changed.
    #[serde(default)]
    pub stale: bool,
}
impl IdentityState {
    pub fn new() -> Self {
        Self {
            version: IDENTITY_VERSION,
            ..Self::default()
        }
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_anchors: Vec<Anchor>,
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
}

// ---------------------------------------------------------------- reading

/// One reading_book indexed for resolving mentions to source anchors.
struct ReadingIndex {
    reading: Rc<Value>,
    blocks: HashMap<String, usize>,
    /// Reading block -> (reading range, raw range, raw block index).
    maps: HashMap<String, Vec<(TextRange, TextRange, usize)>>,
    raw: Rc<Value>,
    source: Rc<str>,
}

/// (mentions sha256, mention id).
type MentionKey = (String, String);

/// Store reads for one pass, each artifact parsed and indexed once.
pub(super) struct Docs<'a> {
    store: &'a Store,
    json: RefCell<HashMap<String, Rc<Value>>>,
    readings: RefCell<HashMap<String, Rc<ReadingIndex>>>,
    mentions: RefCell<HashMap<String, Rc<HashMap<String, usize>>>>,
    candidates: RefCell<HashMap<String, Rc<HashMap<String, usize>>>>,
    binds: RefCell<HashMap<String, bool>>,
    resolved: RefCell<HashMap<MentionKey, Option<Rc<Resolved>>>>,
}
impl<'a> Docs<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            store,
            json: RefCell::default(),
            readings: RefCell::default(),
            mentions: RefCell::default(),
            candidates: RefCell::default(),
            binds: RefCell::default(),
            resolved: RefCell::default(),
        }
    }
    pub fn store(&self) -> &'a Store {
        self.store
    }
    pub fn json(&self, r: &ArtifactRef) -> Result<Rc<Value>> {
        let cached = self.json.borrow().get(&r.sha256).cloned();
        if let Some(v) = cached {
            return Ok(v);
        }
        let v = Rc::new(self.store.json(r, std::slice::from_ref(r))?);
        self.json.borrow_mut().insert(r.sha256.clone(), v.clone());
        Ok(v)
    }
    fn reading(&self, sha: &str, reading: Rc<Value>) -> Result<Rc<ReadingIndex>> {
        let cached = self.readings.borrow().get(sha).cloned();
        if let Some(v) = cached {
            return Ok(v);
        }
        let raw = self.json(&decode(&reading["raw_book"])?)?;
        let raw_blocks = arr(&raw, "blocks")?
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b["block_id"].as_str().map(|id| (id.to_owned(), i)))
            .collect::<HashMap<_, _>>();
        let mut maps: HashMap<String, Vec<(TextRange, TextRange, usize)>> = HashMap::new();
        for map in arr(&reading, "source_map")? {
            let raw_block = map["raw_block_id"]
                .as_str()
                .and_then(|id| raw_blocks.get(id))
                .copied()
                .ok_or_else(|| Error::domain("invalid_source_map", "unknown raw evidence block"))?;
            maps.entry(field_str(map, "block_id")?.to_owned())
                .or_default()
                .push((
                    decode(&map["reading_range"])?,
                    decode(&map["raw_range"])?,
                    raw_block,
                ));
        }
        let source_ref: ArtifactRef = decode(&raw["source_text"])?;
        let bytes = self
            .store
            .read(&source_ref, std::slice::from_ref(&source_ref))?;
        let source: Rc<str> = std::str::from_utf8(&bytes)
            .map_err(|_| Error::domain("invalid_cast", "source text is not UTF8"))?
            .into();
        let index = Rc::new(ReadingIndex {
            blocks: arr(&reading, "blocks")?
                .iter()
                .enumerate()
                .filter_map(|(i, b)| b["block_id"].as_str().map(|id| (id.to_owned(), i)))
                .collect(),
            maps,
            raw,
            source,
            reading,
        });
        self.readings
            .borrow_mut()
            .insert(sha.to_owned(), index.clone());
        Ok(index)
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
    let mention_id = evidence["mention_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let cache_key = (mentions_ref.sha256.clone(), mention_id.clone());
    if let Some(done) = docs.resolved.borrow().get(&cache_key) {
        return Ok(done.clone());
    }
    let resolved = resolve_uncached(s, docs, &mentions_ref, &mention_id)?.map(Rc::new);
    docs.resolved
        .borrow_mut()
        .insert(cache_key, resolved.clone());
    Ok(resolved)
}
fn resolve_uncached(
    s: &BookState,
    docs: &Docs,
    mentions_ref: &ArtifactRef,
    mention_id: &str,
) -> Result<Option<Resolved>> {
    crate::validation::reference(mentions_ref, "whisperbook.mentions", "application/json")?;
    let mentions = docs.json(mentions_ref)?;
    let cached = docs.mentions.borrow().get(&mentions_ref.sha256).cloned();
    let ids = match cached {
        Some(ids) => ids,
        None => {
            let ids = Rc::new(
                arr(&mentions, "mentions")?
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| m["mention_id"].as_str().map(|id| (id.to_owned(), i)))
                    .collect::<HashMap<_, _>>(),
            );
            docs.mentions
                .borrow_mut()
                .insert(mentions_ref.sha256.clone(), ids.clone());
            ids
        }
    };
    let mention = ids
        .get(mention_id)
        .map(|i| &mentions["mentions"][*i])
        .ok_or_else(|| {
            Error::domain("invalid_cast", "candidate evidence names an absent mention")
        })?;
    let index = if mentions_ref.schema_version == 2 {
        // Version-2 mentions name a chapter slice, never a reading_book.
        let (Some(current), Some(reading_ref)) = (s.reading.as_ref(), s.reading_book.as_ref())
        else {
            return Ok(None);
        };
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
        let reading = docs
            .json
            .borrow()
            .get(&reading_ref.sha256)
            .cloned()
            .unwrap_or_else(|| Rc::new(current.clone()));
        docs.reading(&reading_ref.sha256, reading)?
    } else {
        let reading_ref: ArtifactRef = decode(&mentions["reading_book"])?;
        let reading = docs.json(&reading_ref)?;
        docs.reading(&reading_ref.sha256, reading)?
    };
    let block_id = field_str(mention, "block_id")?;
    let block = index
        .blocks
        .get(block_id)
        .map(|i| &index.reading["blocks"][*i])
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
    for (prepared, raw_range, raw_block) in index.maps.get(block_id).into_iter().flatten() {
        let raw_block = &index.raw["blocks"][*raw_block];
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
    let source = &index.source;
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
            source_snapshot: decode(&index.raw["source_snapshot"])?,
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
            kind: r.kind,
            text: r.text.clone(),
        }
    }
    pub fn anchor(&self, a: &Anchor) -> Line {
        Line {
            span: span(&a.range),
            at: self.index.position(&self.order, a.range.start),
            kind: None,
            text: a.quote.clone(),
        }
    }
    /// Where a line ends, when it is placed within one block.
    fn end(&self, line: &Line) -> Option<Position> {
        line.at.map(|p| Position {
            offset: p.offset + (line.span.end - line.span.start),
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
    s.characters
        .get(id)
        .and_then(|c| c.voice_id.clone())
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

/// Bring an older database up to date.
/// - Version 0 (before these rules): every accepted character gets a register
///   entry (accepted explicitly, heard when one of its lines has heard
///   evidence, its heard voice frozen at the current voice of its first heard
///   line), and every heard line remembers its speaker.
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
    if s.identity.version == 0 {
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
    let docs = Docs::new(store);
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
    s.identity.version = IDENTITY_VERSION;
    s.identity.stale = true;
    Ok(())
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
    let Some(reading) = s.reading.clone() else {
        s.identity.speakers.clear();
        s.identity.derived.clear();
        s.identity.proposals.clear();
        return Ok(());
    };
    let docs = Docs::new(store);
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
        let mut anchors = c.anchors.clone();
        anchors.extend(
            entry
                .into_iter()
                .flat_map(|e| e.match_anchors.iter().cloned()),
        );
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

    let decisions = identity::decide(&Situation {
        characters: &characters,
        candidates: &candidates,
        horizon: horizon(s, &placer.order),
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
    s.identity.speakers = speakers;
    s.identity.derived = derived;
    s.identity.proposals = proposals;
    Ok(())
}

/// Make a derived identity an accepted character (R2): its first heard line,
/// or a listener act on it. It keeps its id. What is published (labels and
/// anchors in the cast snapshot) is only what lies entirely before the
/// horizon (R5); it is recognised by all the lines it was committed with, up
/// to the end of the chapters whose lines it speaks, kept unpublished.
pub(super) fn promote(s: &mut BookState, id: &str, reason: &str, store: &Store) -> Result<()> {
    let derived = s
        .identity
        .derived
        .get(id)
        .cloned()
        .ok_or_else(|| Error::domain("unknown_character", id))?;
    let reading = s
        .reading
        .clone()
        .ok_or_else(|| Error::domain("reading_required", "accept a reading first"))?;
    let docs = Docs::new(store);
    let placer = Placer::new(&reading, &docs)?;
    let reached = horizon(s, &placer.order);
    let scope = derived
        .scope_chapter
        .as_deref()
        .and_then(|c| placer.order.chapter(c));
    let mut published: Vec<(Anchor, String)> = vec![];
    let mut kept: Vec<Anchor> = vec![];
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
            if placer
                .end(&line)
                .is_some_and(|end| reached.is_some_and(|h| end <= h))
            {
                if !published.iter().any(|(a, _)| a.range == r.anchor.range) {
                    published.push((r.anchor.clone(), r.text.clone()));
                }
            } else if !kept.iter().any(|a| a.range == r.anchor.range) {
                kept.push(r.anchor.clone());
            }
        }
    }
    // Labels the listener has met: those named by a published line.
    let met = published
        .iter()
        .map(|(_, text)| identity::normalise_label(text))
        .collect::<BTreeSet<_>>();
    let mut labels = derived
        .labels
        .iter()
        .filter(|l| met.contains(&identity::normalise_label(l)))
        .cloned()
        .collect::<Vec<_>>();
    if labels.is_empty() {
        for (_, text) in &published {
            if !labels.contains(text) {
                labels.push(text.clone());
            }
        }
    }
    s.characters.insert(
        id.to_owned(),
        super::Character {
            logical_character_id: id.to_owned(),
            aliases: labels,
            voice_id: None,
            anchors: published.into_iter().map(|(a, _)| a).collect(),
        },
    );
    s.identity.register.insert(
        id.to_owned(),
        RegisterEntry {
            scope_chapter: derived.scope_chapter.clone(),
            match_anchors: kept,
            ..RegisterEntry::committed(reason)
        },
    );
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

/// The proposals the listener may see now: reached (R5), not answered,
/// ranked (shared lines first, then those involving heard characters, then
/// the earliest) and capped (review A5). Evidence is what the listener heard.
pub(super) fn visible_proposals(s: &BookState) -> Vec<Value> {
    let Some(reading) = &s.reading else {
        return vec![];
    };
    let order = ReadingOrder::new(reading);
    let reached = horizon(s, &order);
    let heard_character = |id: &str| s.identity.register.get(id).is_some_and(|e| e.heard);
    let mut visible = s
        .identity
        .proposals
        .iter()
        .filter(|p| identity::visible(p.known_at, reached))
        .collect::<Vec<_>>();
    visible.sort_by_key(|p| {
        (
            p.basis != "shared_lines",
            std::cmp::Reverse(p.parties.iter().filter(|id| heard_character(id)).count()),
            p.known_at,
        )
    });
    // One question per pair: its best reached basis.
    let mut pairs = BTreeSet::new();
    visible.retain(|p| {
        let mut pair = p.parties.clone();
        pair.sort();
        pairs.insert(pair)
    });
    visible
        .into_iter()
        .take(identity::MAX_SURFACED_PROPOSALS)
        .map(|p| {
            let party = |id: &String| {
                let labels = s
                    .characters
                    .get(id)
                    .map(|c| c.aliases.clone())
                    .or_else(|| s.identity.derived.get(id).map(|d| d.labels.clone()))
                    .unwrap_or_default();
                json!({"logical_character_id":id,"accepted":s.characters.contains_key(id),"heard":heard_character(id),"labels":labels})
            };
            let mut v = json!({"parties":[party(&p.parties[0]),party(&p.parties[1])],"basis":p.basis,"evidence":p.evidence.iter().filter(|l| l.at.is_some_and(|at| identity::visible(at, reached))).map(|l| &l.anchor).collect::<Vec<_>>()});
            if let Some(label) = &p.label {
                v["label"] = json!(label);
            }
            v
        })
        .collect()
}

/// A line was heard. A derived speaker becomes an accepted character (R2);
/// the line keeps the speaker it was heard as (R7); and a character's first
/// heard line freezes the voice it was heard in, unless the listener chose
/// one (R7). True when an identity changed and lines must be re-resolved.
pub(super) fn record_heard(
    s: &mut BookState,
    logical_utterance_id: &str,
    store: Option<&Store>,
) -> Result<bool> {
    let Some(id) = s
        .utterances
        .iter()
        .find(|u| u.logical_utterance_id == logical_utterance_id)
        .map(|u| u.logical_character_id.clone())
        .filter(|id| !NOT_CHARACTERS.contains(&id.as_str()))
    else {
        return Ok(false);
    };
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
            .and_then(|store| super::speaker_voice(s, &u.chapter_id, &id, store).ok())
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

/// A listener-confirmed merge (R3): `from` becomes a redirect to `into`,
/// which takes its labels, anchors, bindings and heard lines. The survivor
/// keeps its voice; it takes the merged character's heard voice only when it
/// has none of its own.
pub(super) fn merge(s: &mut BookState, from: &str, into: &str) {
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
    for v in s.identity.heard_speakers.values_mut() {
        if v == from {
            *v = into.to_owned();
        }
    }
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
