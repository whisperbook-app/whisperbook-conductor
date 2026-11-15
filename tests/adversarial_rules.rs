//! Adversarial tests against src/identity.rs (reviewer, not author).
//! Source offsets are chapter * 1000 + offset, as in tests/identity_rules.rs.
use std::collections::BTreeSet;
use whisperbook_conductor::identity::{
    decide, Candidate, CandidateRef, Character, Decision, Line, MentionKind, Party, Position,
    Situation, Span,
};

fn at(chapter: usize, offset: usize) -> Position {
    Position {
        chapter,
        block: 0,
        offset,
    }
}
fn line(chapter: usize, offset: usize, kind: Option<MentionKind>, text: &str) -> Line {
    let start = chapter * 1000 + offset;
    Line {
        span: Span {
            start,
            end: start + text.len(),
        },
        at: Some(at(chapter, offset)),
        end: Some(at(chapter, offset + text.len())),
        kind,
        text: text.into(),
    }
}
fn name(chapter: usize, offset: usize, text: &str) -> Line {
    line(chapter, offset, Some(MentionKind::Name), text)
}
fn description(chapter: usize, offset: usize, text: &str) -> Line {
    line(chapter, offset, Some(MentionKind::Description), text)
}
fn anchor(l: &Line) -> Line {
    Line {
        kind: None,
        ..l.clone()
    }
}
fn character(id: &str, labels: &[&str], anchors: &[Line], heard: bool) -> Character {
    Character {
        id: id.into(),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        anchors: anchors.iter().map(anchor).collect(),
        heard,
        scope: None,
        distinct_from: BTreeSet::new(),
    }
}
fn key(artifact: &str, id: &str, chapter: Option<usize>) -> CandidateRef {
    CandidateRef {
        artifact: artifact.into(),
        candidate_id: id.into(),
        chapter,
    }
}
fn candidate(
    artifact: &str,
    id: &str,
    chapter: Option<usize>,
    labels: &[&str],
    evidence: &[Line],
) -> Candidate {
    Candidate {
        key: key(artifact, id, chapter),
        labels: labels.iter().map(|l| l.to_string()).collect(),
        evidence: evidence.to_vec(),
        explicit: None,
    }
}
fn run(
    characters: &[Character],
    candidates: &[Candidate],
    horizon: Option<Position>,
) -> Vec<Decision> {
    decide(&Situation {
        characters,
        candidates,
        horizon,
    })
}
fn identity_of<'a>(decisions: &'a [Decision], id: &str) -> &'a Decision {
    decisions
        .iter()
        .find(|d| d.candidate().is_some_and(|c| c.candidate_id == id))
        .unwrap()
}

/// R5 / R4. Monte-Cristo, prefix analyses as the new plan produces them:
/// chapter 1's analysis knows Edmond, chapter 2's knows l'abbé Busoni, and
/// chapter 20's analysis (1..20, run ahead of listening) groups Busoni with
/// Edmond. The listener is in chapter 3. Every line used is before the
/// horizon, but the *grouping* is chapter-20 knowledge. Busoni must not be
/// merged into Edmond (same derived id, same voice) before chapter 20.
#[test]
fn a_later_analysis_grouping_merges_an_earlier_unheard_candidate_before_the_reveal() {
    let edmond = [name(1, 10, "Edmond"), name(1, 40, "Edmond")];
    let busoni = [name(2, 10, "Busoni"), name(2, 40, "Busoni")];
    let candidates = [
        candidate("p1", "edmond-1", Some(1), &["Edmond"], &edmond),
        candidate("p2", "busoni-2", Some(2), &["l'abbé Busoni"], &busoni),
        candidate(
            "p20",
            "count-20",
            Some(20),
            &["Edmond", "Busoni", "Monte-Cristo"],
            &[&edmond[..], &busoni[..], &[name(20, 10, "Monte-Cristo")]].concat(),
        ),
    ];
    let decisions = run(&[], &candidates, Some(at(3, 0)));
    assert!(
        matches!(
            identity_of(&decisions, "busoni-2"),
            Decision::NewUnheard { .. }
        ),
        "Busoni was merged on chapter-20 knowledge at chapter 3: {:?}",
        identity_of(&decisions, "busoni-2")
    );
}

/// R5. Same story, Edmond already heard and accepted. The proposal
/// "is Busoni Edmond?" rests on chapter 20's grouping, yet it is visible
/// at chapter 3 because known_at is taken from Busoni's own lines only.
#[test]
fn a_proposal_resting_on_a_later_analysis_is_shown_before_the_reveal() {
    let edmond = [name(1, 10, "Edmond"), name(1, 40, "Edmond")];
    let busoni = [name(2, 10, "Busoni"), name(2, 40, "Busoni")];
    let characters = [character("edmond", &["Edmond"], &edmond, true)];
    let candidates = [
        candidate("p2", "busoni-2", Some(2), &["l'abbé Busoni"], &busoni),
        candidate(
            "p20",
            "count-20",
            Some(20),
            &["Monte-Cristo"],
            &[&edmond[..], &busoni[..], &[name(20, 10, "Monte-Cristo")]].concat(),
        ),
    ];
    let decisions = run(&characters, &candidates, Some(at(3, 0)));
    let shown = decisions.iter().filter_map(|d| match d {
        Decision::MergeProposed(p) => Some(p),
        _ => None,
    });
    for p in shown {
        assert!(
            p.known_at.chapter >= 20,
            "shown at chapter 3, known_at {:?}, parties {:?}",
            p.known_at,
            p.parties
        );
    }
}

/// Order independence. Two heard characters each hold exactly half of a
/// candidate's lines (one anchor each). Which one the candidate becomes
/// depends only on the order of the characters slice.
///
/// CHANGED (author, after review): the reviewer's version required a
/// `Bound` decision equal in both orders (`d => panic!` on anything else).
/// The agreed fix makes a tie ambiguous: the candidate is neither character,
/// but a new derived identity, and the two characters are proposed to the
/// listener. The scenario is kept; the expectation is now that decision, the
/// same in both orders, with the proposal.
#[test]
fn a_tie_between_two_characters_is_decided_by_input_order() {
    let pierre = character("pierre", &["Pierre"], &[name(1, 10, "Pierre")], true);
    let paul = character("paul", &["Paul"], &[name(1, 30, "Paul")], true);
    let c = [candidate(
        "p1",
        "both",
        Some(1),
        &["Pierre"],
        &[name(1, 10, "Pierre"), name(1, 30, "Paul")],
    )];
    let decided = |chars: &[Character]| run(chars, &c, Some(at(2, 0)));
    let (one, other) = (
        decided(&[pierre.clone(), paul.clone()]),
        decided(&[paul, pierre]),
    );
    assert_eq!(
        one, other,
        "decisions depend on the order characters are listed"
    );
    assert!(
        matches!(identity_of(&one, "both"), Decision::NewUnheard { .. }),
        "a tie binds to neither: {:?}",
        identity_of(&one, "both")
    );
    assert!(one.iter().any(|d| matches!(d, Decision::MergeProposed(p)
        if p.parties == [Party::Character { id: "paul".into() }, Party::Character { id: "pierre".into() }])));
}

/// R7 / R6. A heard description-scoped speaker ("the girl", chapter 1). A
/// book-wide analysis (one candidate used by chapters 1 and 5's lines, as a
/// legacy whole-book reconcile produces) groups her with Anna of chapter 5.
/// Her own chapter-1 lines, heard character included, leave her: the
/// candidate is a new derived identity with its own voice.
#[test]
fn a_book_wide_candidate_takes_a_heard_scoped_speakers_own_lines_away() {
    let girl = [
        description(1, 10, "the girl"),
        description(1, 30, "the girl"),
    ];
    let mut g = character("girl", &["the girl"], &girl, true);
    g.scope = Some(1);
    let c = [candidate(
        "book",
        "anna",
        None,
        &["Anna"],
        &[&girl[..], &[name(5, 10, "Anna")]].concat(),
    )];
    let decisions = run(&[g], &c, Some(at(1, 999)));
    assert!(
        matches!(identity_of(&decisions, "anna"), Decision::Bound { character, .. } if character == "girl"),
        "the girl's chapter-1 lines changed identity: {:?}",
        identity_of(&decisions, "anna")
    );
}

/// R5 (count): a proposal withheld for a later chapter still suppresses the
/// same-label question the listener could already be asked, so whether a
/// question appears at chapter 3 depends on chapter-20 analysis.
#[test]
fn a_withheld_shared_lines_link_hides_a_question_already_reached() {
    let marie1 = [name(1, 10, "Marie"), name(1, 40, "Marie")];
    let marie2 = [name(2, 10, "Marie"), name(2, 40, "Marie")];
    let characters = [character("marie", &["Marie"], &marie1, true)];
    let c2 = candidate("p2", "marie-2", Some(2), &["Marie"], &marie2);
    let alone = run(&characters, std::slice::from_ref(&c2), Some(at(3, 0)));
    let asked = |d: &[Decision]| {
        d.iter()
            .filter(|d| matches!(d, Decision::MergeProposed(_)))
            .count()
    };
    assert_eq!(asked(&alone), 1);
    let c20 = candidate(
        "p20",
        "marie-20",
        Some(20),
        &["Marie"],
        &[&marie1[..], &marie2[..], &[name(20, 10, "Marie")]].concat(),
    );
    let with_later = run(&characters, &[c2, c20], Some(at(3, 0)));
    assert_eq!(
        asked(&with_later),
        1,
        "what is asked at chapter 3 changed because chapter 20 was analysed"
    );
    let _ = Party::Character { id: String::new() };
}

/// Cost: decide() on a modest book. Prints timings.
///
/// CHANGED (author, as asked): no longer ignored, and bounded. The bound is
/// generous so that it fails on the old quadratic behaviour (0.68 s and 54 s
/// in release) and not on a slow machine: 2 s in release, 30 s in a debug
/// build, for the largest size.
#[test]
fn cost_of_decide() {
    for (chapters, per_chapter) in [(10usize, 30usize), (20, 30), (40, 30), (60, 150)] {
        // Prefix analyses: chapter N's candidates hold their lines in 1..=N.
        let mut candidates = vec![];
        for n in 1..=chapters {
            for k in 0..per_chapter {
                let ev = (1..=n).map(|c| name(c, k * 20, "X")).collect::<Vec<_>>();
                candidates.push(candidate(
                    &format!("p{n}"),
                    &format!("k{k}"),
                    Some(n),
                    &[&format!("K{k}")],
                    &ev,
                ));
            }
        }
        let t = std::time::Instant::now();
        let d = run(&[], &candidates, Some(at(chapters + 1, 0)));
        let took = t.elapsed();
        eprintln!(
            "chapters {chapters} candidates {} decisions {} took {:?}",
            candidates.len(),
            d.len(),
            took
        );
        let bound = if cfg!(debug_assertions) { 30.0 } else { 2.0 };
        assert!(
            took.as_secs_f64() < bound,
            "{chapters} x {per_chapter} took {took:?}"
        );
    }
}
