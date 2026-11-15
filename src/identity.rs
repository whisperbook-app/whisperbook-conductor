//! Character identity: which accepted character, if any, each Cast candidate
//! is (docs/adr/0006, the 2026-11-14 cast identity review, reconciliation C3).
//!
//! Pure. In: the accepted characters with their anchored lines, the candidates
//! with their evidence resolved to source spans and reading positions, and the
//! listening horizon. Out: one identity decision per candidate, plus merge
//! proposals, each with the evidence behind it. No I/O, clock or database; the
//! authority resolves evidence and applies decisions. The output is canonical:
//! it does not depend on the order of the inputs.
//!
//! When knowledge counts. A candidate's grouping of lines ("these lines are one
//! person") is known only at its last line. The analysis a chapter's Script uses
//! decides that chapter's lines, which the listener meets in that chapter, so a
//! candidate is seen only through its lines up to the end of the chapter whose
//! lines it speaks, and it may take an identity resting on what is known by
//! then: an accepted character's anchors, or a candidate known no later than it.
//! It never changes the identity of a candidate known earlier: a later analysis
//! joins an earlier identity, never the reverse. So identities do not depend on
//! the listening position at all, and are the same whenever they are computed.
//! The horizon is the end of the furthest line the listener has heard (stored
//! evidence; it only grows; seeking moves nothing). It decides only which
//! proposals may be shown: a proposal is known at the last line of every
//! grouping it rests on, and is `WithheldBeyondPosition` until the horizon has
//! passed that point.
//!
//! The rules, in the order `decide` applies them:
//! - A candidate is an accepted character by an explicit listener act, or when
//!   its anchored lines overlap the character's (`overlap`, `Overlap::holds`).
//!   Labels never bind. A candidate that holds two characters equally is
//!   ambiguous: it is neither, and the two are proposed to the listener.
//! - Two accepted characters are never merged here: evidence that they are one
//!   person is a `MergeProposed` for the listener.
//! - Candidates nobody has accepted merge automatically only on strong evidence
//!   (`Overlap::strong`), and only a later-known one into an earlier identity.
//! - A speaker known only by a description is scoped to one chapter: never
//!   bound, merged or asked about across chapters.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A place in the accepted reading, in reading order: chapter index, block
/// index within the chapter, byte offset within the block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Position {
    pub chapter: usize,
    pub block: usize,
    pub offset: usize,
}

/// A half-open byte range in the book's original source text, the coordinate
/// of anchors and corrections (docs/adr/0005); it survives a new reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}
impl Span {
    /// Nonempty byte intersection. An empty span intersects nothing.
    pub fn intersects(&self, other: &Span) -> bool {
        self.start < other.end && other.start < self.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MentionKind {
    Name,
    Pronoun,
    Description,
}

/// One anchored line: a candidate's mention, or an accepted character's anchor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub span: Span,
    /// Where it starts in the accepted reading; None when it no longer places.
    pub at: Option<Position>,
    /// Where it ends in the accepted reading (the position of its range end);
    /// None when it no longer places. A line is reached, and what rests on it
    /// known, at its end.
    pub end: Option<Position>,
    /// The mention kind; None for a stored anchor, which does not record it.
    pub kind: Option<MentionKind>,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Character {
    pub id: String,
    pub labels: Vec<String>,
    pub anchors: Vec<Line>,
    pub heard: bool,
    /// Chapter index of a description-scoped character (R6).
    pub scope: Option<usize>,
    /// Characters the listener said are not this one.
    pub distinct_from: BTreeSet<String>,
}

/// A candidate of one cast_candidates artifact, as used by one chapter's lines
/// (`chapter`), or by several (None, a book-wide artifact).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CandidateRef {
    pub artifact: String,
    pub candidate_id: String,
    pub chapter: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub key: CandidateRef,
    pub labels: Vec<String>,
    pub evidence: Vec<Line>,
    /// An explicit listener binding to an accepted character, if any.
    pub explicit: Option<String>,
}

pub struct Situation<'a> {
    pub characters: &'a [Character],
    pub candidates: &'a [Candidate],
    /// The end of the furthest line the listener has heard; None before any.
    /// It decides only which proposals are shown.
    pub horizon: Option<Position>,
}

/// What two sets of anchored lines share. Measured only over the chapters in
/// which both sets have at least one placed line (the region), so a candidate
/// is compared with what a character says in the chapters both cover, not with
/// the rest of the book. A line is shared when its span intersects a span of
/// the other set placed in the same chapter (one place in the book).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Overlap {
    /// Lines of the first set in the region, and how many of them are shared.
    pub first: usize,
    pub shared_first: usize,
    /// Lines of the second set in the region, and how many of them are shared.
    pub second: usize,
    pub shared_second: usize,
}

/// Binding (R1): at least this many shared lines...
pub const MIN_SHARED_LINES: usize = 1;
/// ...and at least this share (numerator, denominator) of each side's lines in the region.
pub const MIN_SHARE: (usize, usize) = (1, 2);
/// Strong evidence for merging two unaccepted candidates (R4): at least this many shared lines...
pub const STRONG_MIN_SHARED_LINES: usize = 2;
/// ...and at least this share of each side's lines in the region.
pub const STRONG_MIN_SHARE: (usize, usize) = (2, 3);
/// Proposals shown to the listener at once; the rest wait (review A5).
pub const MAX_SURFACED_PROPOSALS: usize = 5;

/// Lines sorted by span, with what a fast overlap measure needs.
struct Set {
    spans: Vec<Span>,
    chapters: Vec<Option<usize>>,
    /// Prefix maximum of span ends, to find intersecting spans by binary search.
    max_end: Vec<usize>,
    /// Distinct chapters of placed lines, ascending.
    chapter_set: Vec<usize>,
}
impl Set {
    fn new<'a>(lines: impl IntoIterator<Item = &'a Line>) -> Self {
        let mut items = lines
            .into_iter()
            .map(|l| (l.span, l.at.map(|p| p.chapter)))
            .collect::<Vec<_>>();
        items.sort();
        let mut max_end = Vec::with_capacity(items.len());
        let mut running = 0;
        for (span, _) in &items {
            running = running.max(span.end);
            max_end.push(running);
        }
        let mut chapter_set = items.iter().filter_map(|i| i.1).collect::<Vec<_>>();
        chapter_set.sort_unstable();
        chapter_set.dedup();
        Self {
            spans: items.iter().map(|i| i.0).collect(),
            chapters: items.iter().map(|i| i.1).collect(),
            max_end,
            chapter_set,
        }
    }
    /// Does some line of this set, placed in `chapter`, intersect `span`?
    fn hit(&self, span: Span, chapter: usize) -> bool {
        let mut k = self.spans.partition_point(|s| s.start < span.end);
        while k > 0 && self.max_end[k - 1] > span.start {
            k -= 1;
            if self.spans[k].intersects(&span) && self.chapters[k] == Some(chapter) {
                return true;
            }
        }
        false
    }
}
fn measure(a: &Set, b: &Set) -> Overlap {
    let region = a
        .chapter_set
        .iter()
        .filter(|c| b.chapter_set.binary_search(c).is_ok())
        .copied()
        .collect::<Vec<_>>();
    let count = |x: &Set, y: &Set| {
        let mut lines = 0;
        let mut shared = 0;
        for (span, chapter) in x.spans.iter().zip(&x.chapters) {
            if let Some(c) = chapter.filter(|c| region.binary_search(c).is_ok()) {
                lines += 1;
                shared += usize::from(y.hit(*span, c));
            }
        }
        (lines, shared)
    };
    let (first, shared_first) = count(a, b);
    let (second, shared_second) = count(b, a);
    Overlap {
        first,
        shared_first,
        second,
        shared_second,
    }
}

/// The one definition of overlap between two sets of anchored lines.
pub fn overlap(first: &[Line], second: &[Line]) -> Overlap {
    measure(&Set::new(first), &Set::new(second))
}
impl Overlap {
    fn share(&self, min_shared: usize, (num, den): (usize, usize)) -> bool {
        self.shared_first.min(self.shared_second) >= min_shared
            && self.shared_first * den >= self.first * num
            && self.shared_second * den >= self.second * num
    }
    /// The same person's lines: within the shared chapters, at least half of
    /// each side's lines are the other's.
    pub fn holds(&self) -> bool {
        self.share(MIN_SHARED_LINES, MIN_SHARE)
    }
    /// Strong enough to merge two unaccepted candidates without asking: enough
    /// shared lines, or exactly the same lines in the chapters both cover.
    pub fn strong(&self) -> bool {
        self.share(STRONG_MIN_SHARED_LINES, STRONG_MIN_SHARE)
            || self.first > 0
                && self.shared_first == self.first
                && self.shared_second == self.second
    }
    fn strength(&self) -> (usize, usize) {
        (self.shared_second, self.shared_first)
    }
}

/// True when something known at `known_at` may be shown: it is reached, at or
/// before the horizon. Nothing is reached before any heard line.
pub fn visible(known_at: Position, horizon: Option<Position>) -> bool {
    horizon.is_some_and(|h| known_at <= h)
}

impl Line {
    /// Where the line ends in the reading. A line whose end does not place
    /// (a gap in the source map) is taken to end its byte length after its start.
    pub fn end_position(&self) -> Option<Position> {
        self.end.or_else(|| {
            self.at.map(|p| Position {
                offset: p.offset + (self.span.end - self.span.start),
                ..p
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "basis", rename_all = "snake_case")]
pub enum Basis {
    /// A listener act: explicit acceptance, a confirmed merge, or a heard line.
    Explicit,
    SharedLines {
        overlap: Overlap,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "party", rename_all = "snake_case")]
pub enum Party {
    Character { id: String },
    Candidate { candidate: CandidateRef },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalBasis {
    /// Some analysis groups lines of both parties as one person.
    SharedLines,
    /// Both parties carry this (normalised) label, and their lines do not overlap.
    SameLabel { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// Sorted.
    pub parties: [Party; 2],
    pub basis: ProposalBasis,
    /// The lines that justify it, by span.
    pub evidence: Vec<Line>,
    /// The last line of every grouping it rests on.
    pub known_at: Position,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The candidate is this accepted character. A candidate used by several
    /// chapters and bound to a description-scoped character is that character
    /// in its scope chapter only.
    Bound {
        candidate: CandidateRef,
        character: String,
        basis: Basis,
    },
    /// Nobody accepted it and nothing binds it: a derived identity, recomputed freely.
    NewUnheard { candidate: CandidateRef },
    /// Its lines overlap `character`, but in the same chapters another candidate
    /// of the same analysis holds that character: the entry follows its anchors.
    SplitFrom {
        candidate: CandidateRef,
        character: String,
        overlap: Overlap,
    },
    /// A later-known unaccepted candidate joined an earlier one on strong evidence.
    AutoMergedUnheard {
        candidate: CandidateRef,
        into: CandidateRef,
        overlap: Overlap,
    },
    /// The evidence says these may be one person; only the listener merges them.
    MergeProposed(Proposal),
    /// Known only by a description: scoped to `chapter`, never bound, merged or
    /// proposed across chapters.
    DescriptionScoped {
        candidate: CandidateRef,
        chapter: Option<usize>,
    },
    /// A proposal that rests on text the listener has not heard yet.
    WithheldBeyondPosition {
        withheld: Box<Decision>,
        known_at: Position,
    },
}
impl Decision {
    /// The candidate whose identity this decision settles, if it is one.
    pub fn candidate(&self) -> Option<&CandidateRef> {
        match self {
            Self::Bound { candidate, .. }
            | Self::NewUnheard { candidate }
            | Self::SplitFrom { candidate, .. }
            | Self::AutoMergedUnheard { candidate, .. }
            | Self::DescriptionScoped { candidate, .. } => Some(candidate),
            Self::MergeProposed(_) | Self::WithheldBeyondPosition { .. } => None,
        }
    }
}

/// A label compared case-insensitively, whitespace collapsed, outer punctuation removed.
pub fn normalise_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// Known only by a description: it has evidence and none of it is a name (R6).
pub fn description_only(candidate: &Candidate) -> bool {
    !candidate.evidence.is_empty()
        && candidate
            .evidence
            .iter()
            .all(|l| l.kind != Some(MentionKind::Name))
}

fn first_position(lines: &[Line]) -> Option<Position> {
    lines.iter().filter_map(|l| l.at).min()
}
/// When a set of lines is known: the end of its last line.
fn last_end(lines: &[Line]) -> Option<Position> {
    lines.iter().filter_map(Line::end_position).max()
}
fn sorted(mut lines: Vec<Line>) -> Vec<Line> {
    lines.sort_by_key(|a| (a.span, a.at));
    lines.dedup_by(|a, b| a.span == b.span);
    lines
}

/// A candidate seen through the rules.
struct View<'a> {
    candidate: &'a Candidate,
    description: bool,
    /// The chapter its lines are in, for a description-only or single-chapter use.
    scope: Option<usize>,
    /// The lines that count: up to the end of the chapter it speaks in, or,
    /// for a description, that chapter only. Sorted by span.
    lines: Vec<Line>,
    set: Set,
    /// When its grouping is known: the end of its last line.
    known_at: Option<Position>,
    labels: BTreeSet<String>,
}
/// The chapter a candidate's lines are scoped to: its chapter, or for a
/// description-only one used by several chapters, that of its first line.
fn scope_of(candidate: &Candidate, description: bool) -> Option<usize> {
    if description {
        candidate
            .key
            .chapter
            .or(first_position(&candidate.evidence).map(|p| p.chapter))
    } else {
        candidate.key.chapter
    }
}
/// A candidate's counted lines: if it is used by one chapter N, its lines in
/// chapters 1..N; by several (a book-wide analysis), all of them; a
/// description-only one, those of its chapter. Sorted by span, one per span.
pub fn counted_lines(candidate: &Candidate) -> Vec<Line> {
    let description = description_only(candidate);
    let scope = scope_of(candidate, description);
    sorted(
        candidate
            .evidence
            .iter()
            .filter(|l| match (description, candidate.key.chapter) {
                (true, _) => l.at.is_some_and(|p| Some(p.chapter) == scope),
                (false, Some(c)) => l.at.is_some_and(|p| p.chapter <= c),
                (false, None) => true,
            })
            .cloned()
            .collect(),
    )
}
impl<'a> View<'a> {
    fn new(candidate: &'a Candidate) -> Self {
        let description = description_only(candidate);
        let scope = scope_of(candidate, description);
        let lines = counted_lines(candidate);
        Self {
            candidate,
            description,
            scope,
            set: Set::new(&lines),
            known_at: last_end(&lines),
            labels: labels_of(&candidate.labels),
            lines,
        }
    }
    fn key(&self) -> &CandidateRef {
        &self.candidate.key
    }
    /// Its lines within one chapter.
    fn in_chapter(&self, chapter: usize) -> Vec<Line> {
        self.lines
            .iter()
            .filter(|l| l.at.is_some_and(|p| p.chapter == chapter))
            .cloned()
            .collect()
    }
    fn chapters_within(&self, character: &CharView) -> BTreeSet<usize> {
        self.set
            .chapter_set
            .iter()
            .filter(|c| character.set.chapter_set.binary_search(c).is_ok())
            .copied()
            .collect()
    }
    /// Its order of knowledge: when its grouping is known, then its key.
    fn order(&self) -> (bool, Option<Position>, &CandidateRef) {
        (self.known_at.is_none(), self.known_at, self.key())
    }
}

struct CharView<'a> {
    character: &'a Character,
    lines: Vec<Line>,
    set: Set,
}

fn labels_of(labels: &[String]) -> BTreeSet<String> {
    labels
        .iter()
        .map(|l| normalise_label(l))
        .filter(|l| !l.is_empty())
        .collect()
}
fn intersecting(lines: &[Line], other: &Set) -> Vec<Line> {
    lines
        .iter()
        .filter(|l| l.at.is_some_and(|p| other.hit(l.span, p.chapter)))
        .cloned()
        .collect()
}

/// Who holds which line: distinct spans, their owners, and spans that intersect.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Character(usize),
    Candidate(usize),
}
/// A placed line: chapter, then span.
type Place = (usize, Span);
struct SpanIndex {
    owners: Vec<Vec<Owner>>,
    links: Vec<Vec<usize>>,
    position: std::collections::HashMap<Place, usize>,
}
impl SpanIndex {
    fn new(views: &[View], characters: &[CharView]) -> Self {
        let mut by_place: BTreeMap<Place, Vec<Owner>> = BTreeMap::new();
        let place = |l: &Line| l.at.map(|p| (p.chapter, l.span));
        for (k, c) in characters.iter().enumerate() {
            for p in c.lines.iter().filter_map(place) {
                by_place.entry(p).or_default().push(Owner::Character(k));
            }
        }
        for (i, v) in views.iter().enumerate() {
            for p in v.lines.iter().filter_map(place) {
                by_place.entry(p).or_default().push(Owner::Candidate(i));
            }
        }
        let places = by_place.keys().copied().collect::<Vec<_>>();
        let mut links = vec![vec![]; places.len()];
        for i in 0..places.len() {
            let mut j = i + 1;
            while j < places.len()
                && places[j].0 == places[i].0
                && places[j].1.start < places[i].1.end
            {
                if places[i].1.intersects(&places[j].1) {
                    links[i].push(j);
                    links[j].push(i);
                }
                j += 1;
            }
        }
        Self {
            position: places.iter().enumerate().map(|(i, p)| (*p, i)).collect(),
            owners: by_place.into_values().collect(),
            links,
        }
    }
    /// Everyone holding a line that intersects one of `lines`, once each.
    fn partners(&self, lines: &[Line], found: &mut Found) {
        found.mark += 1;
        found.owners.clear();
        for l in lines {
            let Some(&i) = l.at.and_then(|p| self.position.get(&(p.chapter, l.span))) else {
                continue;
            };
            for &j in std::iter::once(&i).chain(&self.links[i]) {
                for &owner in &self.owners[j] {
                    let stamp = match owner {
                        Owner::Character(k) => &mut found.characters[k],
                        Owner::Candidate(c) => &mut found.candidates[c],
                    };
                    if *stamp != found.mark {
                        *stamp = found.mark;
                        found.owners.push(owner);
                    }
                }
            }
        }
    }
}
/// The partners of one candidate, deduplicated by stamps rather than a set.
struct Found {
    mark: u32,
    characters: Vec<u32>,
    candidates: Vec<u32>,
    owners: Vec<Owner>,
}

/// The identity of every candidate and the merge proposals, under the rules above.
pub fn decide(situation: &Situation<'_>) -> Vec<Decision> {
    let characters = situation
        .characters
        .iter()
        .map(|character| {
            let lines = sorted(character.anchors.clone());
            CharView {
                character,
                set: Set::new(&lines),
                lines,
            }
        })
        .collect::<Vec<_>>();
    let by_id = characters
        .iter()
        .map(|c| (c.character.id.as_str(), c.character))
        .collect::<BTreeMap<_, _>>();
    let views = situation
        .candidates
        .iter()
        .map(View::new)
        .collect::<Vec<_>>();
    let index = SpanIndex::new(&views, &characters);
    let mut identity: Vec<Option<Decision>> = vec![None; views.len()];
    let mut proposals: Vec<Proposal> = vec![];
    let character_party = |k: usize| Party::Character {
        id: characters[k].character.id.clone(),
    };
    let candidate_party = |i: usize| Party::Candidate {
        candidate: views[i].key().clone(),
    };

    // 1. Explicit listener acts bind, within a description scope.
    for (i, view) in views.iter().enumerate() {
        if let Some(character) = view
            .candidate
            .explicit
            .as_deref()
            .and_then(|id| by_id.get(id))
        {
            let admissible = character.scope.is_none_or(|s| match view.scope {
                Some(c) => c == s,
                None => !view.description,
            });
            if admissible {
                identity[i] = Some(Decision::Bound {
                    candidate: view.key().clone(),
                    character: character.id.clone(),
                    basis: Basis::Explicit,
                });
            }
        }
    }

    // 2. Binding by overlap of anchored lines (R1). Per character and analysis,
    // the strongest candidate holds the character in its chapters; another
    // candidate of the same analysis over the same chapters is split off.
    let mut matches: Vec<Vec<(usize, Overlap)>> = vec![vec![]; characters.len()];
    let mut seen = Found {
        mark: 0,
        characters: vec![0; characters.len()],
        candidates: vec![0; views.len()],
        owners: vec![],
    };
    for (i, view) in views.iter().enumerate() {
        if identity[i].is_some() {
            continue;
        }
        index.partners(&view.lines, &mut seen);
        for owner in &seen.owners {
            let Owner::Character(k) = *owner else {
                continue;
            };
            let character = &characters[k];
            match (character.character.scope, view.scope) {
                // A book-wide candidate is a description-scoped character in
                // that character's chapter only, by its lines there.
                (Some(s), None) if !view.description => {
                    let o = measure(&Set::new(&view.in_chapter(s)), &character.set);
                    if o.holds() {
                        matches[k].push((i, o));
                        if view.lines.iter().any(|l| {
                            l.kind == Some(MentionKind::Name)
                                && l.at.is_some_and(|p| p.chapter != s)
                        }) {
                            proposals.push(Proposal {
                                parties: [character_party(k), candidate_party(i)],
                                basis: ProposalBasis::SharedLines,
                                evidence: intersecting(&view.lines, &character.set),
                                known_at: view.known_at.expect("overlap needs placed lines"),
                            });
                        }
                    }
                }
                (Some(s), _) if view.scope != Some(s) => {
                    // Lines of a description-scoped character's chapter, in a
                    // named candidate of another chapter: "the girl" may be
                    // Anna. Never automatic across chapters (R6).
                    if !view.description && measure(&view.set, &character.set).holds() {
                        proposals.push(Proposal {
                            parties: [character_party(k), candidate_party(i)],
                            basis: ProposalBasis::SharedLines,
                            evidence: intersecting(&view.lines, &character.set),
                            known_at: view.known_at.expect("overlap needs placed lines"),
                        });
                    }
                }
                _ => {
                    let o = measure(&view.set, &character.set);
                    if o.holds() {
                        matches[k].push((i, o));
                    }
                }
            }
        }
    }
    let mut claims: BTreeMap<usize, Vec<(usize, Overlap)>> = BTreeMap::new();
    let mut splits: BTreeMap<usize, Vec<(usize, Overlap)>> = BTreeMap::new();
    for (k, mut found) in matches.into_iter().enumerate() {
        let character = &characters[k];
        found.sort_by(|(a, oa), (b, ob)| {
            ob.strength()
                .cmp(&oa.strength())
                .then(first_position(&views[*a].lines).cmp(&first_position(&views[*b].lines)))
                .then(views[*a].key().cmp(views[*b].key()))
        });
        // An explicitly bound candidate already holds the character in its chapters.
        let mut held: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
        for (i, view) in views.iter().enumerate() {
            if matches!(&identity[i], Some(Decision::Bound { character: id, .. }) if *id == character.character.id)
            {
                held.entry(view.key().artifact.as_str())
                    .or_default()
                    .extend(view.chapters_within(character));
            }
        }
        for (i, o) in found {
            let chapters = views[i].chapters_within(character);
            let taken = held.entry(views[i].key().artifact.as_str()).or_default();
            if taken.is_disjoint(&chapters) {
                taken.extend(chapters);
                claims.entry(i).or_default().push((k, o));
            } else {
                splits.entry(i).or_default().push((k, o));
            }
        }
    }
    let mut ambiguous = BTreeSet::new();
    for (i, mut held) in claims {
        let id = |k: usize| characters[k].character.id.as_str();
        held.sort_by(|(a, oa), (b, ob)| ob.strength().cmp(&oa.strength()).then(id(*a).cmp(id(*b))));
        let known_at = views[i].known_at.expect("overlap needs placed lines");
        let top = held[0].1.strength();
        let tied = held.iter().take_while(|(_, o)| o.strength() == top).count();
        if tied > 1 {
            // Equally the lines of several characters: it is none of them,
            // and whether they are one person is the listener's question.
            identity[i] = Some(Decision::NewUnheard {
                candidate: views[i].key().clone(),
            });
            ambiguous.insert(i);
            for (n, (a, _)) in held[..tied].iter().enumerate() {
                for (b, _) in &held[n + 1..tied] {
                    proposals.push(Proposal {
                        parties: [character_party(*a), character_party(*b)],
                        basis: ProposalBasis::SharedLines,
                        evidence: intersecting(&views[i].lines, &characters[*b].set),
                        known_at,
                    });
                }
            }
            continue;
        }
        let (best, o) = held[0];
        identity[i] = Some(Decision::Bound {
            candidate: views[i].key().clone(),
            character: id(best).to_owned(),
            basis: Basis::SharedLines { overlap: o },
        });
        // One candidate holding two accepted characters' lines: the analysis
        // says they are one person. Never merged here (R3).
        for (other, _) in &held[1..] {
            proposals.push(Proposal {
                parties: [character_party(best), character_party(*other)],
                basis: ProposalBasis::SharedLines,
                evidence: intersecting(&views[i].lines, &characters[*other].set),
                known_at,
            });
        }
    }
    for (i, mut split) in splits {
        if identity[i].is_some() {
            continue;
        }
        let id = |k: usize| characters[k].character.id.as_str();
        split
            .sort_by(|(a, oa), (b, ob)| ob.strength().cmp(&oa.strength()).then(id(*a).cmp(id(*b))));
        let (k, o) = split[0];
        identity[i] = Some(Decision::SplitFrom {
            candidate: views[i].key().clone(),
            character: id(k).to_owned(),
            overlap: o,
        });
    }

    // 3. Unaccepted named candidates, in their order of knowledge: each joins
    // the one earlier identity it strongly overlaps (R4). An earlier candidate
    // never moves because of a later analysis (R5); a candidate that strongly
    // overlaps two earlier identities joins neither. A strong link to a bound
    // candidate is a proposal: an accepted character is never merged silently.
    let mut open = (0..views.len())
        .filter(|i| identity[*i].is_none() && !views[*i].description)
        .collect::<Vec<_>>();
    open.sort_by(|a, b| views[*a].order().cmp(&views[*b].order()));
    let mut root_of: BTreeMap<usize, usize> = BTreeMap::new();
    let mut merged_with: BTreeMap<usize, Overlap> = BTreeMap::new();
    for &x in &open {
        let view = &views[x];
        index.partners(&view.lines, &mut seen);
        let mut targets: BTreeMap<usize, Overlap> = BTreeMap::new();
        for owner in &seen.owners {
            let Owner::Candidate(y) = *owner else {
                continue;
            };
            if y == x || views[y].key().artifact == view.key().artifact {
                continue; // one analysis already says they differ
            }
            let bound = matches!(identity[y], Some(Decision::Bound { .. }));
            // Only an identity known earlier; one strong member per identity suffices.
            let root = root_of.get(&y).copied();
            if !bound && root.is_none_or(|r| targets.contains_key(&r)) {
                continue;
            }
            let o = measure(&view.set, &views[y].set);
            if !o.strong() {
                continue;
            }
            if let Some(Decision::Bound { character, .. }) = &identity[y] {
                proposals.push(Proposal {
                    parties: [
                        Party::Character {
                            id: character.clone(),
                        },
                        candidate_party(x),
                    ],
                    basis: ProposalBasis::SharedLines,
                    evidence: intersecting(&view.lines, &views[y].set),
                    // It rests on both groupings.
                    known_at: view.known_at.max(views[y].known_at).expect("placed lines"),
                });
            } else if let Some(root) = root {
                targets.entry(root).or_insert(o);
            }
        }
        let root = if targets.len() == 1 {
            let (&root, &o) = targets.iter().next().expect("one target");
            merged_with.insert(x, o);
            root
        } else {
            x
        };
        root_of.insert(x, root);
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (&x, &root) in &root_of {
        groups.entry(root).or_default().push(x);
    }
    for (&root, members) in &groups {
        for &m in members {
            identity[m] = Some(if m == root {
                Decision::NewUnheard {
                    candidate: views[m].key().clone(),
                }
            } else {
                Decision::AutoMergedUnheard {
                    candidate: views[m].key().clone(),
                    into: views[root].key().clone(),
                    overlap: merged_with[&m],
                }
            });
        }
    }

    // 4. What is left: description-scoped (R6) or a derived identity.
    for (i, view) in views.iter().enumerate() {
        if identity[i].is_none() {
            identity[i] = Some(if view.description {
                Decision::DescriptionScoped {
                    candidate: view.key().clone(),
                    chapter: view.scope,
                }
            } else {
                Decision::NewUnheard {
                    candidate: view.key().clone(),
                }
            });
        }
    }

    // 5. Same label, no shared lines (R3): a question, never a merge. Two
    // Catherines are two characters until the listener says otherwise. It can
    // be asked once the listener has met both names.
    let mut by_label: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let character_labels = characters
        .iter()
        .map(|c| labels_of(&c.character.labels))
        .collect::<Vec<_>>();
    for (k, labels) in character_labels.iter().enumerate() {
        for label in labels {
            by_label.entry(label.as_str()).or_default().push(k);
        }
    }
    let named = |lines: &[Line], label: &str| -> Vec<Line> {
        lines
            .iter()
            .filter(|l| normalise_label(&l.text) == label)
            .cloned()
            .collect()
    };
    // A party's part in a same_label question: the end of its first line
    // naming the label, else of its first line; None for a party without lines.
    let first_named = |lines: &[Line], label: &str| {
        let found = named(lines, label);
        if found.is_empty() { lines } else { &found }
            .iter()
            .filter(|l| l.at.is_some())
            .min_by_key(|l| (l.at, l.span))
            .and_then(Line::end_position)
    };
    let mut derived: BTreeMap<usize, Vec<usize>> = groups.clone();
    for i in ambiguous.iter().copied().chain(
        (0..views.len())
            .filter(|i| matches!(identity[*i], Some(Decision::DescriptionScoped { .. }))),
    ) {
        derived.insert(i, vec![i]);
    }
    for (&root, members) in &derived {
        let lines = sorted(
            members
                .iter()
                .flat_map(|m| views[*m].lines.clone())
                .collect(),
        );
        let labels = members
            .iter()
            .flat_map(|m| views[*m].labels.iter().cloned())
            .collect::<BTreeSet<_>>();
        let mut asked = BTreeSet::new();
        for label in &labels {
            for &k in by_label.get(label.as_str()).into_iter().flatten() {
                // Known at the latest of both parties' first naming lines; a
                // character without lines contributes nothing.
                let Some(known_at) = first_named(&lines, label)
                    .map(|mine| mine.max(first_named(&characters[k].lines, label).unwrap_or(mine)))
                else {
                    continue;
                };
                if asked.insert(k) {
                    proposals.push(Proposal {
                        parties: [character_party(k), candidate_party(root)],
                        basis: ProposalBasis::SameLabel {
                            label: label.clone(),
                        },
                        evidence: named(&lines, label),
                        known_at,
                    });
                }
            }
        }
    }
    let mut asked = BTreeSet::new();
    for (label, holders) in &by_label {
        for (n, &a) in holders.iter().enumerate() {
            for &b in &holders[n + 1..] {
                let (x, y) = (&characters[a], &characters[b]);
                let (Some(p), Some(q)) =
                    (first_named(&x.lines, label), first_named(&y.lines, label))
                else {
                    continue;
                };
                if asked.insert((a.min(b), a.max(b))) {
                    proposals.push(Proposal {
                        parties: [character_party(a), character_party(b)],
                        basis: ProposalBasis::SameLabel {
                            label: (*label).to_owned(),
                        },
                        evidence: [named(&x.lines, label), named(&y.lines, label)].concat(),
                        known_at: p.max(q),
                    });
                }
            }
        }
    }

    // Proposals: never between parties the listener separated; never a shared
    // label with a description-scoped speaker, whose description names no one
    // across chapters (R6); one per pair and basis, the one that can be shown
    // first; and withheld until the horizon has passed what it rests on (R5).
    // Which of a pair's proposals to show is the reader's choice at display
    // time, so that nothing here depends on when it is computed.
    let descriptions = views
        .iter()
        .filter(|v| v.description)
        .map(|v| v.key())
        .collect::<BTreeSet<_>>();
    let description_party = |p: &Party| match p {
        Party::Character { id } => by_id.get(id.as_str()).is_some_and(|c| c.scope.is_some()),
        Party::Candidate { candidate } => descriptions.contains(candidate),
    };
    let separated = |p: &Proposal| match (&p.parties[0], &p.parties[1]) {
        (Party::Character { id: a }, Party::Character { id: b }) => {
            a == b
                || by_id
                    .get(a.as_str())
                    .is_some_and(|c| c.distinct_from.contains(b))
                || by_id
                    .get(b.as_str())
                    .is_some_and(|c| c.distinct_from.contains(a))
        }
        _ => false,
    };
    let mut best: BTreeMap<([Party; 2], bool), Proposal> = BTreeMap::new();
    for mut p in proposals {
        p.parties.sort();
        if separated(&p)
            || matches!(p.basis, ProposalBasis::SameLabel { .. })
                && p.parties.iter().any(description_party)
        {
            continue;
        }
        p.evidence = sorted(p.evidence);
        let key = (
            p.parties.clone(),
            matches!(p.basis, ProposalBasis::SameLabel { .. }),
        );
        if best.get(&key).is_none_or(|q| p.known_at < q.known_at) {
            best.insert(key, p);
        }
    }
    let mut out = identity
        .into_iter()
        .map(|d| d.expect("every candidate decided"))
        .collect::<Vec<_>>();
    out.sort_by(|a, b| a.candidate().cmp(&b.candidate()));
    for p in best.into_values() {
        let known_at = p.known_at;
        out.push(if visible(known_at, situation.horizon) {
            Decision::MergeProposed(p)
        } else {
            Decision::WithheldBeyondPosition {
                withheld: Box::new(Decision::MergeProposed(p)),
                known_at,
            }
        });
    }
    out
}
