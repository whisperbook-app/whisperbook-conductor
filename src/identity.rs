//! Character identity: which accepted character, if any, each Cast candidate
//! is (docs/adr/0006, the 2026-11-14 cast identity review, reconciliation C3).
//!
//! Pure. In: the accepted characters with their anchored lines, the candidates
//! with their evidence resolved to source spans and reading positions, the
//! listening horizon and what has been heard. Out: one identity decision per
//! candidate, plus merge proposals, each with the evidence behind it. No I/O,
//! clock or database; the authority resolves evidence and applies decisions.
//!
//! The rules, in the order `decide` applies them:
//! - A candidate is an accepted character by an explicit listener act, or when
//!   its anchored lines overlap the character's (`overlap`, `Overlap::holds`).
//!   Labels never bind.
//! - Two accepted characters are never merged here: evidence that they are one
//!   person is a `MergeProposed` for the listener.
//! - Candidates nobody has accepted merge automatically only on strong evidence
//!   (`Overlap::strong`), counted before the listening horizon.
//! - Nothing past the horizon is shown, asked or used to merge: a proposal whose
//!   evidence is not yet reached is `WithheldBeyondPosition`.
//! - A speaker known only by a description is scoped to one chapter.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub span: Span,
    /// Where it sits in the accepted reading; None when it no longer places.
    pub at: Option<Position>,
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
    /// The furthest point the listener has reached (current position or the
    /// end of the last heard line); None before anything is reached.
    pub horizon: Option<Position>,
}

/// What two sets of anchored lines share. Measured only over the chapters in
/// which both sets have at least one placed line (the region), so a candidate
/// of one chapter is compared with what a character says in that chapter, not
/// with the rest of the book. A line is shared when its span intersects a span
/// of the other set.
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

/// The one definition of overlap between two sets of anchored lines.
pub fn overlap(first: &[Line], second: &[Line]) -> Overlap {
    let chapters = |lines: &[Line]| -> BTreeSet<usize> {
        lines
            .iter()
            .filter_map(|l| l.at)
            .map(|p| p.chapter)
            .collect()
    };
    let region = &chapters(first) & &chapters(second);
    let within = |lines: &'_ [Line]| -> Vec<Span> {
        lines
            .iter()
            .filter(|l| l.at.is_some_and(|p| region.contains(&p.chapter)))
            .map(|l| l.span)
            .collect()
    };
    let (a, b) = (within(first), within(second));
    let shared = |x: &[Span], y: &[Span]| {
        x.iter()
            .filter(|s| y.iter().any(|t| s.intersects(t)))
            .count()
    };
    Overlap {
        first: a.len(),
        shared_first: shared(&a, &b),
        second: b.len(),
        shared_second: shared(&b, &a),
    }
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
    /// Strong enough to merge two unaccepted candidates without asking.
    pub fn strong(&self) -> bool {
        self.share(STRONG_MIN_SHARED_LINES, STRONG_MIN_SHARE)
    }
    fn strength(&self) -> (usize, usize) {
        (self.shared_second, self.shared_first)
    }
}

/// True when a proposal known at `known_at` may be shown: the listener has passed it.
pub fn visible(known_at: Position, horizon: Option<Position>) -> bool {
    horizon.is_some_and(|h| known_at < h)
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProposalBasis {
    /// Some analysis groups lines of both parties as one person.
    SharedLines,
    /// Both parties carry this (normalised) label, and their lines do not overlap.
    SameLabel { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub parties: [Party; 2],
    pub basis: ProposalBasis,
    /// The lines that justify it.
    pub evidence: Vec<Line>,
    /// The latest point in the reading the proposal relies on.
    pub known_at: Position,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    /// The candidate is this accepted character.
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
    /// Merged with another unaccepted candidate on strong evidence before the horizon.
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
    /// A proposal or automatic merge that relies on text past the horizon.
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
fn last_position(lines: &[Line]) -> Option<Position> {
    lines.iter().filter_map(|l| l.at).max()
}

/// A candidate seen through the rules: its scope chapter and the lines that count.
struct View<'a> {
    candidate: &'a Candidate,
    description: bool,
    scope: Option<usize>,
    lines: Vec<Line>,
}
impl<'a> View<'a> {
    fn new(candidate: &'a Candidate) -> Self {
        let description = description_only(candidate);
        let scope = if description {
            candidate
                .key
                .chapter
                .or(first_position(&candidate.evidence).map(|p| p.chapter))
        } else {
            candidate.key.chapter
        };
        // A description-scoped speaker is what it is in its own chapter only.
        let lines = if description {
            candidate
                .evidence
                .iter()
                .filter(|l| l.at.is_some_and(|p| Some(p.chapter) == scope))
                .cloned()
                .collect()
        } else {
            candidate.evidence.clone()
        };
        Self {
            candidate,
            description,
            scope,
            lines,
        }
    }
    /// A description-scoped character binds only a candidate whose lines are in its chapter.
    fn admissible(&self, character: &Character) -> bool {
        character.scope.is_none() || (self.scope.is_some() && self.scope == character.scope)
    }
    fn chapters_within(&self, character: &Character) -> BTreeSet<usize> {
        let theirs = character
            .anchors
            .iter()
            .filter_map(|l| l.at.map(|p| p.chapter))
            .collect::<BTreeSet<_>>();
        self.lines
            .iter()
            .filter_map(|l| l.at.map(|p| p.chapter))
            .filter(|c| theirs.contains(c))
            .collect()
    }
}

fn intersecting(lines: &[Line], other: &[Line]) -> Vec<Line> {
    lines
        .iter()
        .filter(|l| other.iter().any(|o| l.span.intersects(&o.span)))
        .cloned()
        .collect()
}
fn before(lines: &[Line], horizon: Option<Position>) -> Vec<Line> {
    lines
        .iter()
        .filter(|l| l.at.is_some_and(|p| visible(p, horizon)))
        .cloned()
        .collect()
}

/// The identity of every candidate and the merge proposals, under the rules above.
pub fn decide(situation: &Situation<'_>) -> Vec<Decision> {
    let characters = situation.characters;
    let by_id = characters
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect::<BTreeMap<_, _>>();
    let views = situation
        .candidates
        .iter()
        .map(View::new)
        .collect::<Vec<_>>();
    let mut identity: Vec<Option<Decision>> = vec![None; views.len()];
    let mut proposals: Vec<Proposal> = vec![];

    // 1. Explicit listener acts bind, within a description scope.
    for (i, view) in views.iter().enumerate() {
        if let Some(character) = view
            .candidate
            .explicit
            .as_deref()
            .and_then(|id| by_id.get(id))
            .filter(|c| view.admissible(c))
        {
            identity[i] = Some(Decision::Bound {
                candidate: view.candidate.key.clone(),
                character: character.id.clone(),
                basis: Basis::Explicit,
            });
        }
    }

    // 2. Binding by overlap of anchored lines (R1). Per character and analysis,
    // the strongest candidate holds the character in its chapters; another
    // candidate of the same analysis over the same chapters is split off.
    let mut claims: BTreeMap<usize, Vec<(usize, Overlap)>> = BTreeMap::new();
    let mut splits: BTreeMap<usize, Vec<(usize, Overlap)>> = BTreeMap::new();
    for (k, character) in characters.iter().enumerate() {
        let mut matches = vec![];
        for (i, view) in views.iter().enumerate() {
            if identity[i].is_some() {
                continue;
            }
            let o = overlap(&view.lines, &character.anchors);
            if !o.holds() {
                continue;
            }
            if view.admissible(character) {
                matches.push((i, o));
            } else if !view.description {
                // A named candidate whose lines are a description-scoped
                // character's in another chapter: "the girl" may be Anna. Never
                // automatic across chapters (R6); the listener decides.
                proposals.push(Proposal {
                    parties: [
                        Party::Character {
                            id: character.id.clone(),
                        },
                        Party::Candidate {
                            candidate: view.candidate.key.clone(),
                        },
                    ],
                    basis: ProposalBasis::SharedLines,
                    evidence: intersecting(&view.lines, &character.anchors),
                    known_at: last_position(&view.lines).expect("overlap needs placed lines"),
                });
            }
        }
        matches.sort_by(|(a, oa), (b, ob)| {
            ob.strength()
                .cmp(&oa.strength())
                .then(first_position(&views[*a].lines).cmp(&first_position(&views[*b].lines)))
                .then(views[*a].candidate.key.cmp(&views[*b].candidate.key))
        });
        // An explicitly bound candidate already holds the character in its chapters.
        let mut held: BTreeMap<&str, BTreeSet<usize>> = BTreeMap::new();
        for (i, view) in views.iter().enumerate() {
            if matches!(&identity[i], Some(Decision::Bound { character: id, .. }) if *id == character.id)
            {
                held.entry(view.candidate.key.artifact.as_str())
                    .or_default()
                    .extend(view.chapters_within(character));
            }
        }
        for (i, o) in matches {
            let chapters = views[i].chapters_within(character);
            let taken = held
                .entry(views[i].candidate.key.artifact.as_str())
                .or_default();
            if taken.is_disjoint(&chapters) {
                taken.extend(chapters);
                claims.entry(i).or_default().push((k, o));
            } else {
                splits.entry(i).or_default().push((k, o));
            }
        }
    }
    for (i, mut held) in claims {
        held.sort_by(|(a, oa), (b, ob)| ob.strength().cmp(&oa.strength()).then(a.cmp(b)));
        let (best, o) = held[0];
        identity[i] = Some(Decision::Bound {
            candidate: views[i].candidate.key.clone(),
            character: characters[best].id.clone(),
            basis: Basis::SharedLines { overlap: o },
        });
        // One candidate holding two accepted characters' lines: the analysis
        // says they are one person. Never merged here (R3).
        for (other, _) in &held[1..] {
            proposals.push(Proposal {
                parties: [
                    Party::Character {
                        id: characters[best].id.clone(),
                    },
                    Party::Character {
                        id: characters[*other].id.clone(),
                    },
                ],
                basis: ProposalBasis::SharedLines,
                evidence: intersecting(&views[i].lines, &characters[*other].anchors),
                // The grouping may rest on any of the candidate's lines.
                known_at: last_position(&views[i].lines).expect("overlap needs placed lines"),
            });
        }
    }
    for (i, mut split) in splits {
        if identity[i].is_some() {
            continue;
        }
        split.sort_by(|(a, oa), (b, ob)| ob.strength().cmp(&oa.strength()).then(a.cmp(b)));
        let (k, o) = split[0];
        identity[i] = Some(Decision::SplitFrom {
            candidate: views[i].candidate.key.clone(),
            character: characters[k].id.clone(),
            overlap: o,
        });
    }

    // 3. Unaccepted named candidates merge on strong evidence counted before
    // the horizon (R4, R5). A strong link to a candidate that is an accepted
    // character is a proposal: an accepted character is never merged silently.
    let open = (0..views.len())
        .filter(|i| identity[*i].is_none() && !views[*i].description)
        .collect::<Vec<_>>();
    let mut parent = (0..views.len()).collect::<Vec<_>>();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut merged_with: BTreeMap<usize, Overlap> = BTreeMap::new();
    let mut withheld: Vec<Decision> = vec![];
    for (n, &i) in open.iter().enumerate() {
        for &j in &open[n + 1..] {
            let (a, b) = (&views[i], &views[j]);
            if a.candidate.key.artifact == b.candidate.key.artifact
                || !overlap(&a.lines, &b.lines).strong()
            {
                continue; // one analysis already says they differ
            }
            let usable = overlap(
                &before(&a.lines, situation.horizon),
                &before(&b.lines, situation.horizon),
            );
            if usable.strong() {
                let (ra, rb) = (root(&mut parent, i), root(&mut parent, j));
                if ra != rb {
                    parent[ra.max(rb)] = ra.min(rb);
                }
                merged_with.entry(i).or_insert(usable);
                merged_with.entry(j).or_insert(usable);
            } else {
                let shared = [
                    intersecting(&a.lines, &b.lines),
                    intersecting(&b.lines, &a.lines),
                ]
                .concat();
                withheld.push(Decision::WithheldBeyondPosition {
                    withheld: Box::new(Decision::AutoMergedUnheard {
                        candidate: b.candidate.key.clone(),
                        into: a.candidate.key.clone(),
                        overlap: overlap(&a.lines, &b.lines),
                    }),
                    known_at: last_position(&shared).expect("strong overlap needs placed lines"),
                });
            }
        }
        for (j, view) in views.iter().enumerate() {
            let Some(Decision::Bound { character, .. }) = &identity[j] else {
                continue;
            };
            let a = &views[i];
            if a.candidate.key.artifact == view.candidate.key.artifact
                || !overlap(&a.lines, &view.lines).strong()
            {
                continue;
            }
            proposals.push(Proposal {
                parties: [
                    Party::Character {
                        id: character.clone(),
                    },
                    Party::Candidate {
                        candidate: a.candidate.key.clone(),
                    },
                ],
                basis: ProposalBasis::SharedLines,
                evidence: intersecting(&a.lines, &view.lines),
                known_at: last_position(&a.lines).expect("strong overlap needs placed lines"),
            });
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &i in &open {
        let r = root(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mut representatives = vec![];
    // The group is named after its earliest placed candidate.
    let order = |i: usize| {
        let first = first_position(&views[i].lines);
        (first.is_none(), first, views[i].candidate.key.clone())
    };
    for members in groups.values() {
        let representative = *members
            .iter()
            .min_by_key(|m| order(**m))
            .expect("nonempty group");
        representatives.push((representative, members.clone()));
        for &m in members {
            identity[m] = Some(if m == representative {
                Decision::NewUnheard {
                    candidate: views[m].candidate.key.clone(),
                }
            } else {
                Decision::AutoMergedUnheard {
                    candidate: views[m].candidate.key.clone(),
                    into: views[representative].candidate.key.clone(),
                    overlap: merged_with[&m],
                }
            });
        }
    }

    // 4. Same label, no shared lines (R3, R5): a question, never a merge. Two
    // Catherines are two characters until the listener says otherwise.
    let labels_of = |labels: &[String]| -> BTreeSet<String> {
        labels
            .iter()
            .map(|l| normalise_label(l))
            .filter(|l| !l.is_empty())
            .collect()
    };
    for (representative, members) in &representatives {
        let lines = members
            .iter()
            .flat_map(|m| views[*m].lines.clone())
            .collect::<Vec<_>>();
        let labels = members
            .iter()
            .flat_map(|m| labels_of(&views[*m].candidate.labels))
            .collect::<BTreeSet<_>>();
        for character in characters.iter().filter(|c| c.scope.is_none()) {
            let Some(label) = labels_of(&character.labels)
                .intersection(&labels)
                .next()
                .cloned()
            else {
                continue;
            };
            let named = lines
                .iter()
                .filter(|l| normalise_label(&l.text) == label)
                .cloned()
                .collect::<Vec<_>>();
            // The listener can ask once the candidate's name has been reached.
            let Some(known_at) = first_position(if named.is_empty() { &lines } else { &named })
            else {
                continue;
            };
            proposals.push(Proposal {
                parties: [
                    Party::Character {
                        id: character.id.clone(),
                    },
                    Party::Candidate {
                        candidate: views[*representative].candidate.key.clone(),
                    },
                ],
                basis: ProposalBasis::SameLabel { label },
                evidence: named,
                known_at,
            });
        }
    }
    for (n, a) in characters.iter().enumerate() {
        for b in &characters[n + 1..] {
            if a.scope.is_some() || b.scope.is_some() {
                continue;
            }
            let Some(label) = labels_of(&a.labels)
                .intersection(&labels_of(&b.labels))
                .next()
                .cloned()
            else {
                continue;
            };
            let first = |c: &Character| {
                let named = c
                    .anchors
                    .iter()
                    .filter(|l| normalise_label(&l.text) == label)
                    .cloned()
                    .collect::<Vec<_>>();
                first_position(if named.is_empty() { &c.anchors } else { &named })
            };
            let (Some(x), Some(y)) = (first(a), first(b)) else {
                continue;
            };
            proposals.push(Proposal {
                parties: [
                    Party::Character { id: a.id.clone() },
                    Party::Character { id: b.id.clone() },
                ],
                basis: ProposalBasis::SameLabel {
                    label: label.clone(),
                },
                evidence: [a.anchors.clone(), b.anchors.clone()]
                    .concat()
                    .into_iter()
                    .filter(|l| normalise_label(&l.text) == label)
                    .collect(),
                known_at: x.max(y),
            });
        }
    }

    // 5. Whatever is left: description-scoped (R6) or a derived identity.
    for (i, view) in views.iter().enumerate() {
        if identity[i].is_none() {
            identity[i] = Some(if view.description {
                Decision::DescriptionScoped {
                    candidate: view.candidate.key.clone(),
                    chapter: view.scope,
                }
            } else {
                Decision::NewUnheard {
                    candidate: view.candidate.key.clone(),
                }
            });
        }
    }

    // Proposals: drop what the listener already answered, keep one per pair
    // (shared lines before a shared label, then the earliest), and withhold
    // what relies on text past the horizon.
    let distinct = |p: &Proposal| {
        let id = |party: &Party| match party {
            Party::Character { id } => Some(id.clone()),
            Party::Candidate { .. } => None,
        };
        match (id(&p.parties[0]), id(&p.parties[1])) {
            (Some(a), Some(b)) => {
                a == b
                    || by_id
                        .get(a.as_str())
                        .is_some_and(|c| c.distinct_from.contains(&b))
                    || by_id
                        .get(b.as_str())
                        .is_some_and(|c| c.distinct_from.contains(&a))
            }
            _ => false,
        }
    };
    let mut best: BTreeMap<(Party, Party), Proposal> = BTreeMap::new();
    for mut p in proposals.into_iter().filter(|p| !distinct(p)) {
        p.parties.sort();
        let rank = |p: &Proposal| {
            (
                matches!(p.basis, ProposalBasis::SameLabel { .. }),
                p.known_at,
            )
        };
        let key = (p.parties[0].clone(), p.parties[1].clone());
        if best.get(&key).is_none_or(|q| rank(&p) < rank(q)) {
            best.insert(key, p);
        }
    }
    let mut out = identity
        .into_iter()
        .map(|d| d.expect("every candidate decided"))
        .collect::<Vec<_>>();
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
    out.extend(withheld);
    out
}
