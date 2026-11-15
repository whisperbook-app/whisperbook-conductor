//! The character-identity rules as a table of situations and expected
//! decisions (src/identity.rs). Source offsets are `chapter * 1000 + offset`,
//! so reading order and source order agree, as in a linear book.
use std::collections::BTreeSet;
use whisperbook_conductor::identity::{
    decide, overlap, Basis, Candidate, CandidateRef, Character, Decision, Line, MentionKind, Party,
    Position, ProposalBasis, Situation, Span,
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
/// A stored anchor: the same line without its mention kind.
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
    chapter: usize,
    labels: &[&str],
    evidence: &[Line],
) -> Candidate {
    Candidate {
        key: key(artifact, id, Some(chapter)),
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

/// A compact, comparable form of a decision.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum D {
    Bound(&'static str, String),
    Explicit(&'static str, String),
    New(&'static str),
    Split(&'static str, String),
    Merged(&'static str, &'static str),
    Scoped(&'static str, Option<usize>),
    Proposed(String, String, &'static str),
    Withheld(String),
}
fn leak(s: &str) -> &'static str {
    Box::leak(s.to_owned().into_boxed_str())
}
fn party(p: &Party) -> String {
    match p {
        Party::Character { id } => id.clone(),
        Party::Candidate { candidate } => format!("~{}", candidate.candidate_id),
    }
}
fn compact(d: &Decision) -> D {
    match d {
        Decision::Bound {
            candidate,
            character,
            basis,
        } => match basis {
            Basis::Explicit => D::Explicit(leak(&candidate.candidate_id), character.clone()),
            Basis::SharedLines { .. } => D::Bound(leak(&candidate.candidate_id), character.clone()),
        },
        Decision::NewUnheard { candidate } => D::New(leak(&candidate.candidate_id)),
        Decision::SplitFrom {
            candidate,
            character,
            ..
        } => D::Split(leak(&candidate.candidate_id), character.clone()),
        Decision::AutoMergedUnheard {
            candidate, into, ..
        } => D::Merged(leak(&candidate.candidate_id), leak(&into.candidate_id)),
        Decision::DescriptionScoped { candidate, chapter } => {
            D::Scoped(leak(&candidate.candidate_id), *chapter)
        }
        Decision::MergeProposed(p) => D::Proposed(
            party(&p.parties[0]),
            party(&p.parties[1]),
            match p.basis {
                ProposalBasis::SharedLines => "shared_lines",
                ProposalBasis::SameLabel { .. } => "same_label",
            },
        ),
        Decision::WithheldBeyondPosition { withheld, .. } => {
            D::Withheld(format!("{:?}", compact(withheld)))
        }
    }
}
fn table(decisions: &[Decision]) -> Vec<D> {
    let mut out = decisions.iter().map(compact).collect::<Vec<_>>();
    out.sort();
    out
}
fn b(c: &'static str, k: &str) -> D {
    D::Bound(c, k.into())
}
fn proposed(a: &str, b: &str, basis: &'static str) -> D {
    D::Proposed(a.into(), b.into(), basis)
}

#[test]
fn overlap_is_measured_over_shared_chapters_only() {
    let a = [
        name(1, 0, "Marie"),
        name(1, 40, "Marie"),
        name(2, 0, "Marie"),
    ];
    let b = [anchor(&a[0]), anchor(&a[1])];
    // Chapter 2 is not in the region: the character has no line there.
    let o = overlap(&a, &b);
    assert_eq!(
        (o.first, o.shared_first, o.second, o.shared_second),
        (2, 2, 2, 2)
    );
    assert!(o.holds() && o.strong());
    // Spans that touch do not intersect; partial intersection does.
    let touching = [line(1, 5, None, "x")];
    assert_eq!(overlap(&a[..1], &touching).shared_first, 0);
    let inside = [line(1, 2, None, "ri")];
    assert_eq!(overlap(&a[..1], &inside).shared_first, 1);
    // Nothing in common chapters, nothing shared: the same name elsewhere is not overlap.
    let elsewhere = [anchor(&name(7, 0, "Marie"))];
    assert_eq!(overlap(&a, &elsewhere), overlap(&[], &[]));
    assert!(!overlap(&a, &elsewhere).holds());
    // Half of each side holds; one line of three does not.
    let half = [anchor(&a[0]), anchor(&name(1, 90, "Marie"))];
    assert!(overlap(&a, &half).holds());
    assert!(
        !overlap(&a, &half).strong(),
        "one shared line is never strong"
    );
    let third = [
        anchor(&a[0]),
        anchor(&name(1, 90, "M")),
        anchor(&name(1, 95, "M")),
    ];
    assert!(!overlap(&a, &third).holds());
}

#[test]
fn identity_decisions_table() {
    let past = |chapter| Some(at(chapter, 999));
    let mother = [
        name(1, 10, "Catherine"),
        name(1, 50, "Catherine"),
        name(2, 5, "Cathy"),
    ];
    let daughter = [name(16, 10, "Catherine"), name(16, 70, "Catherine")];
    let jane = [name(1, 10, "Miss Bennet"), name(1, 30, "Jane")];
    let lizzy = [name(3, 10, "Miss Bennet"), name(3, 30, "Lizzy")];
    let edmond = [
        name(1, 10, "Edmond"),
        name(1, 40, "Edmond"),
        name(2, 10, "Dantès"),
    ];
    let count = [name(30, 10, "the Count"), name(30, 50, "Monte-Cristo")];
    let stranger = [description(1, 10, "the stranger"), name(1, 60, "Stranger")];
    let ashby = [
        name(5, 10, "Lord Ashby"),
        name(5, 40, "Ashby"),
        name(6, 10, "Ashby"),
    ];
    let waiter3 = [
        description(3, 10, "the waiter"),
        description(3, 40, "the waiter"),
    ];
    let waiter17 = [description(17, 10, "the waiter")];
    let girl = [
        description(1, 10, "the girl"),
        description(1, 30, "the girl"),
    ];
    let scoped = |mut c: Character, chapter| {
        c.scope = Some(chapter);
        c
    };
    type Case = (
        &'static str,
        Vec<Character>,
        Vec<Candidate>,
        Option<Position>,
        Vec<D>,
    );
    let cases: Vec<Case> = vec![
        (
            "two Catherines: the same name in another chapter is a question, never a binding",
            vec![character("catherine", &["Catherine"], &mother, true)],
            vec![candidate("p16", "cathy-16", 16, &["Catherine"], &daughter)],
            past(16),
            vec![
                D::New("cathy-16"),
                proposed("catherine", "~cathy-16", "same_label"),
            ],
        ),
        (
            "two Catherines before the daughter is reached: nothing is asked",
            vec![character("catherine", &["Catherine"], &mother, true)],
            vec![candidate("p16", "cathy-16", 16, &["Catherine"], &daughter)],
            past(2),
            vec![
                D::New("cathy-16"),
                D::Withheld(format!("{:?}", proposed("catherine", "~cathy-16", "same_label"))),
            ],
        ),
        (
            "two Miss Bennets: lines decide, the shared title does not",
            vec![
                character("jane", &["Miss Bennet", "Jane"], &jane, true),
                character("lizzy", &["Miss Bennet", "Lizzy"], &lizzy, true),
            ],
            vec![
                candidate("p3", "bennet-1", 3, &["Miss Bennet"], &jane),
                candidate("p3", "bennet-3", 3, &["Miss Bennet"], &lizzy),
            ],
            past(3),
            vec![
                b("bennet-1", "jane"),
                b("bennet-3", "lizzy"),
                proposed("jane", "lizzy", "same_label"),
            ],
        ),
        (
            "one character under two names: a candidate holding both accepted characters' lines",
            vec![
                character("edmond", &["Edmond"], &edmond, true),
                character("count", &["the Count"], &count, true),
            ],
            vec![candidate(
                "p31",
                "monte-cristo",
                31,
                &["Edmond", "the Count"],
                &[&edmond[..], &count[..], &[name(31, 10, "Edmond")]].concat(),
            )],
            past(31),
            vec![
                b("monte-cristo", "edmond"),
                proposed("count", "edmond", "shared_lines"),
            ],
        ),
        (
            "one character under two names, the link not reached yet: withheld",
            vec![
                character("edmond", &["Edmond"], &edmond, true),
                character("count", &["the Count"], &count, true),
            ],
            vec![candidate(
                "p31",
                "monte-cristo",
                31,
                &["Edmond", "the Count"],
                &[&edmond[..], &count[..], &[name(31, 10, "Edmond")]].concat(),
            )],
            past(30),
            vec![
                b("monte-cristo", "edmond"),
                D::Withheld(format!("{:?}", proposed("count", "edmond", "shared_lines"))),
            ],
        ),
        (
            "a label that changed while the lines did not still binds",
            vec![character("edmond", &["Edmond"], &edmond, true)],
            vec![candidate("p2", "dantes", 2, &["Edmond Dantès"], &edmond)],
            past(2),
            vec![b("dantes", "edmond")],
        ),
        (
            "a split: the stronger part keeps the entry, the other is split off",
            vec![character(
                "catherine",
                &["Catherine"],
                &[name(2, 10, "Catherine"), name(2, 30, "Cathy"), name(2, 60, "Catherine"), name(2, 80, "Cathy")],
                true,
            )],
            vec![
                candidate("p2", "mother", 2, &["Catherine"], &[name(2, 10, "Catherine"), name(2, 60, "Catherine")]),
                candidate("p2", "daughter", 2, &["Cathy"], &[name(2, 30, "Cathy"), name(2, 80, "Cathy")]),
            ],
            past(2),
            vec![b("mother", "catherine"), D::Split("daughter", "catherine".into())],
        ),
        (
            "per-chapter candidates of one analysis do not compete: each binds in its own chapters",
            vec![character("marie", &["Marie"], &[name(1, 10, "Marie"), name(2, 10, "Marie")], true)],
            vec![
                candidate("book", "marie-1", 1, &["Marie"], &[name(1, 10, "Marie")]),
                candidate("book", "marie-2", 2, &["Marie"], &[name(2, 10, "Marie")]),
            ],
            past(2),
            vec![b("marie-1", "marie"), b("marie-2", "marie")],
        ),
        (
            "a description-only speaker stays in its chapter",
            vec![scoped(character("waiter-3", &["the waiter"], &waiter3, true), 3)],
            vec![
                candidate("p3", "waiter-3b", 3, &["the waiter"], &waiter3),
                candidate("p17", "waiter-17", 17, &["the waiter"], &waiter17),
                // A whole-book group of both waiters, as used by chapter 17's lines.
                candidate("book", "waiters", 17, &["the waiter"], &[&waiter3[..], &waiter17[..]].concat()),
            ],
            past(17),
            vec![
                b("waiter-3b", "waiter-3"),
                D::Scoped("waiter-17", Some(17)),
                D::Scoped("waiters", Some(17)),
            ],
        ),
        (
            "a description-scoped speaker named later is a question, not a binding across chapters",
            vec![scoped(character("girl", &["the girl"], &girl, true), 1)],
            vec![candidate(
                "p5",
                "anna",
                5,
                &["Anna"],
                &[&girl[..], &[name(5, 10, "Anna")]].concat(),
            )],
            past(5),
            vec![D::New("anna"), proposed("girl", "~anna", "shared_lines")],
        ),
        (
            "a merge resting on text past the position is withheld",
            vec![
                character("stranger", &["the stranger"], &stranger, true),
                character("ashby", &["Lord Ashby"], &ashby, true),
            ],
            vec![candidate(
                "p20",
                "ashby-20",
                20,
                &["Lord Ashby"],
                &[&stranger[..], &ashby[..], &[name(20, 10, "Ashby")]].concat(),
            )],
            past(19),
            vec![
                b("ashby-20", "ashby"),
                D::Withheld(format!("{:?}", proposed("ashby", "stranger", "shared_lines"))),
            ],
        ),
        (
            "...and appears once the position passes it",
            vec![
                character("stranger", &["the stranger"], &stranger, true),
                character("ashby", &["Lord Ashby"], &ashby, true),
            ],
            vec![candidate(
                "p20",
                "ashby-20",
                20,
                &["Lord Ashby"],
                &[&stranger[..], &ashby[..], &[name(20, 10, "Ashby")]].concat(),
            )],
            past(20),
            vec![b("ashby-20", "ashby"), proposed("ashby", "stranger", "shared_lines")],
        ),
        (
            "a heard character and an unheard candidate that look identical: a proposal",
            vec![character("marie", &["Marie"], &[name(1, 10, "Marie"), name(1, 50, "Marie")], true)],
            vec![candidate("p2", "marie-2", 2, &["Marie"], &[name(2, 10, "Marie")])],
            past(2),
            vec![D::New("marie-2"), proposed("marie", "~marie-2", "same_label")],
        ),
        (
            "unaccepted candidates of two analyses with the same lines merge, before the horizon only",
            vec![],
            vec![
                candidate("p1", "pierre-a", 1, &["Pierre"], &[name(1, 10, "Pierre"), name(1, 30, "Pierre")]),
                candidate(
                    "p2",
                    "pierre-b",
                    2,
                    &["Pierre"],
                    &[name(1, 10, "Pierre"), name(1, 30, "Pierre"), name(2, 10, "Pierre")],
                ),
            ],
            past(1),
            vec![D::Merged("pierre-b", "pierre-a"), D::New("pierre-a")],
        ),
        (
            "...a later analysis joins the earlier identity before anything is heard, and a shared label alone merges nothing",
            vec![],
            vec![
                candidate("p1", "pierre-a", 1, &["Pierre"], &[name(1, 10, "Pierre"), name(1, 30, "Pierre")]),
                candidate(
                    "p2",
                    "pierre-b",
                    2,
                    &["Pierre"],
                    &[name(1, 10, "Pierre"), name(1, 30, "Pierre"), name(2, 10, "Pierre")],
                ),
                candidate("p3", "pierre-c", 3, &["Pierre"], &[name(3, 10, "Pierre")]),
            ],
            None,
            vec![
                D::New("pierre-a"),
                D::Merged("pierre-b", "pierre-a"),
                D::New("pierre-c"),
            ],
        ),
        (
            "an earlier candidate never joins a later analysis's grouping",
            vec![],
            vec![
                candidate("p2", "busoni-2", 2, &["Busoni"], &[name(2, 10, "Busoni"), name(2, 30, "Busoni")]),
                candidate(
                    "p20",
                    "count-20",
                    20,
                    &["Monte-Cristo"],
                    &[name(2, 10, "Busoni"), name(2, 30, "Busoni"), name(20, 10, "Monte-Cristo")],
                ),
            ],
            past(25),
            vec![D::New("busoni-2"), D::Merged("count-20", "busoni-2")],
        ),
        (
            "a later analysis whose chapter-2 lines outweigh nothing still binds by its chapter-1 lines",
            vec![character("pierre", &["Pierre"], &[name(1, 10, "Pierre"), name(1, 30, "Pierre")], true)],
            vec![candidate(
                "p2",
                "pierre-b",
                2,
                &["P."],
                &[name(1, 10, "Pierre"), name(1, 30, "Pierre"), name(2, 10, "P."), name(2, 20, "P.")],
            )],
            past(2),
            vec![b("pierre-b", "pierre")],
        ),
        (
            "strong evidence linking an unaccepted candidate to an accepted character's candidate is a proposal",
            vec![character(
                "pierre",
                &["Pierre"],
                &[name(1, 10, "Pierre"), name(1, 20, "Pierre"), name(1, 30, "Pierre")],
                true,
            )],
            vec![
                candidate(
                    "p1",
                    "pierre-a",
                    1,
                    &["Pierre"],
                    &(1..=6).map(|n| name(1, n * 10, "Pierre")).collect::<Vec<_>>(),
                ),
                // Shares one of the three anchors only, but four of pierre-a's six lines.
                candidate(
                    "p2",
                    "pierre-b",
                    2,
                    &["Pierre"],
                    &[&(3..=6).map(|n| name(1, n * 10, "Pierre")).collect::<Vec<_>>()[..], &[name(2, 10, "Pierre")]]
                        .concat(),
                ),
            ],
            past(2),
            // One proposal per basis; the reader shows one question per pair.
            vec![
                b("pierre-a", "pierre"),
                D::New("pierre-b"),
                proposed("pierre", "~pierre-b", "shared_lines"),
                proposed("pierre", "~pierre-b", "same_label"),
            ],
        ),
    ];
    for (name, characters, candidates, horizon, expected) in cases {
        let mut expected = expected;
        expected.sort();
        assert_eq!(
            table(&run(&characters, &candidates, horizon)),
            expected,
            "{name}"
        );
    }
}

#[test]
fn explicit_acts_bind_and_answered_questions_are_not_asked_again() {
    let mut a = character(
        "jane",
        &["Miss Bennet"],
        &[name(1, 10, "Miss Bennet")],
        true,
    );
    let b = character(
        "lizzy",
        &["Miss Bennet"],
        &[name(3, 10, "Miss Bennet")],
        true,
    );
    let horizon = Some(at(4, 0));
    assert_eq!(
        table(&run(&[a.clone(), b.clone()], &[], horizon)),
        [proposed("jane", "lizzy", "same_label")]
    );
    a.distinct_from.insert("lizzy".into());
    assert!(run(&[a.clone(), b.clone()], &[], horizon).is_empty());
    // An explicit listener binding wins over overlap, with no evidence at all.
    let mut explicit = candidate("p9", "no-evidence", 9, &["Someone"], &[]);
    explicit.explicit = Some("lizzy".into());
    assert_eq!(
        table(&run(&[a, b], &[explicit], horizon)),
        [D::Explicit("no-evidence", "lizzy".into())]
    );
    // A description-scoped character is not bound explicitly from another chapter.
    let mut waiter = character(
        "waiter",
        &["the waiter"],
        &[description(3, 10, "the waiter")],
        true,
    );
    waiter.scope = Some(3);
    let mut elsewhere = candidate(
        "p17",
        "waiter-17",
        17,
        &["the waiter"],
        &[description(17, 10, "the waiter")],
    );
    elsewhere.explicit = Some("waiter".into());
    assert_eq!(
        table(&run(&[waiter], &[elsewhere], horizon)),
        [D::Scoped("waiter-17", Some(17))]
    );
}

#[test]
fn a_later_chapter_changes_nothing_about_heard_characters() {
    let marie = character(
        "marie",
        &["Marie"],
        &[name(1, 10, "Marie"), name(1, 40, "Marie")],
        true,
    );
    let pierre = character("pierre", &["Pierre"], &[name(1, 20, "Pierre")], true);
    let chapter_one = vec![
        candidate(
            "p1",
            "marie-1",
            1,
            &["Marie"],
            &[name(1, 10, "Marie"), name(1, 40, "Marie")],
        ),
        candidate("p1", "pierre-1", 1, &["Pierre"], &[name(1, 20, "Pierre")]),
    ];
    let characters = [marie, pierre];
    let before = run(&characters, &chapter_one, Some(at(1, 999)));
    // Chapter 2 arrives, with its own analysis that also reconciles chapter 1.
    let mut with_later = chapter_one.clone();
    with_later.push(candidate(
        "p2",
        "marie-1-2",
        2,
        &["Marie", "Mme Arnoux"],
        &[
            name(1, 10, "Marie"),
            name(1, 40, "Marie"),
            name(2, 10, "Mme Arnoux"),
        ],
    ));
    with_later.push(candidate(
        "p2",
        "rosanette",
        2,
        &["Rosanette"],
        &[name(2, 30, "Rosanette")],
    ));
    // Chapter 3's analysis groups Marie's and Pierre's chapter-1 lines with a
    // chapter-3 line: "are they one person?" rests on chapter 3, not heard yet.
    with_later.push(candidate(
        "p3",
        "the-stranger",
        3,
        &["the stranger"],
        &[
            name(1, 10, "Marie"),
            name(1, 20, "Pierre"),
            name(3, 50, "Stranger"),
        ],
    ));
    let after = run(&characters, &with_later, Some(at(1, 999)));
    assert!(after.iter().any(|d| matches!(d,
        Decision::WithheldBeyondPosition { withheld, known_at }
            if known_at.chapter == 3 && matches!(withheld.as_ref(), Decision::MergeProposed(_)))));
    for decision in &before {
        assert!(after.contains(decision), "{decision:?} changed");
    }
    assert!(after.contains(&Decision::Bound {
        candidate: key("p2", "marie-1-2", Some(2)),
        character: "marie".into(),
        basis: Basis::SharedLines {
            overlap: overlap(
                &[
                    name(1, 10, "Marie"),
                    name(1, 40, "Marie"),
                    name(2, 10, "Mme Arnoux")
                ],
                &characters[0].anchors
            )
        },
    }));
    // Nothing about the new chapter is asked before the listener reaches it.
    assert!(!after
        .iter()
        .any(|d| matches!(d, Decision::MergeProposed(_))));
}

/// No decision depends on the order of the inputs: characters, candidates,
/// a candidate's evidence or a character's anchors.
#[test]
fn decisions_do_not_depend_on_input_order() {
    let mut waiter = character(
        "waiter",
        &["the waiter"],
        &[description(3, 10, "the waiter")],
        true,
    );
    waiter.scope = Some(3);
    let mut jane = character(
        "jane",
        &["Miss Bennet", "Jane"],
        &[name(1, 10, "Miss Bennet"), name(1, 30, "Jane")],
        true,
    );
    jane.distinct_from.insert("lizzy".into());
    let characters = vec![
        character("pierre", &["Pierre"], &[name(1, 50, "Pierre")], true),
        character("paul", &["Paul"], &[name(1, 70, "Paul")], true),
        character(
            "catherine",
            &["Catherine"],
            &[
                name(2, 10, "Catherine"),
                name(2, 30, "Cathy"),
                name(2, 60, "Catherine"),
                name(2, 80, "Cathy"),
            ],
            true,
        ),
        jane,
        character(
            "lizzy",
            &["Miss Bennet", "Lizzy"],
            &[name(3, 40, "Miss Bennet")],
            false,
        ),
        waiter,
    ];
    let mut explicit = candidate("p9", "chosen", 9, &["Someone"], &[]);
    explicit.explicit = Some("paul".into());
    let mut wide = candidate(
        "book",
        "anna",
        5,
        &["Anna"],
        &[description(3, 10, "the waiter"), name(5, 10, "Anna")],
    );
    wide.key.chapter = None;
    let candidates = vec![
        candidate(
            "p1",
            "both",
            1,
            &["Pierre"],
            &[name(1, 50, "Pierre"), name(1, 70, "Paul")],
        ),
        candidate(
            "p2",
            "mother",
            2,
            &["Catherine"],
            &[name(2, 10, "Catherine"), name(2, 60, "Catherine")],
        ),
        candidate(
            "p2",
            "daughter",
            2,
            &["Cathy"],
            &[name(2, 30, "Cathy"), name(2, 80, "Cathy")],
        ),
        candidate(
            "p3",
            "bennet",
            3,
            &["Miss Bennet"],
            &[name(3, 40, "Miss Bennet"), name(3, 90, "Miss Bennet")],
        ),
        candidate(
            "p4",
            "marie-a",
            4,
            &["Marie"],
            &[name(4, 10, "Marie"), name(4, 30, "Marie")],
        ),
        candidate(
            "p5",
            "marie-b",
            5,
            &["Marie"],
            &[
                name(4, 10, "Marie"),
                name(4, 30, "Marie"),
                name(5, 30, "Marie"),
            ],
        ),
        candidate(
            "p6",
            "marie-c",
            6,
            &["Marie"],
            &[
                name(4, 10, "Marie"),
                name(4, 30, "Marie"),
                name(6, 10, "Marie"),
            ],
        ),
        candidate(
            "p17",
            "waiter-17",
            17,
            &["the waiter"],
            &[description(17, 10, "the waiter")],
        ),
        candidate("p8", "jane-again", 8, &["Jane"], &[name(8, 10, "Jane")]),
        explicit,
        wide,
    ];
    let expected = format!("{:?}", run(&characters, &candidates, Some(at(6, 0))));
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut shuffle = |items: &mut Vec<_>, next: &mut dyn FnMut(usize) -> usize| {
        for i in (1..items.len()).rev() {
            items.swap(i, next(i + 1));
        }
    };
    for _ in 0..50 {
        let mut chars = characters.clone();
        let mut cands = candidates.clone();
        for c in &mut chars {
            shuffle(&mut c.anchors, &mut next);
        }
        for c in &mut cands {
            shuffle(&mut c.evidence, &mut next);
        }
        let _ = &mut shuffle;
        let (mut a, mut b) = (chars, cands);
        for i in (1..a.len()).rev() {
            a.swap(i, next(i + 1));
        }
        for i in (1..b.len()).rev() {
            b.swap(i, next(i + 1));
        }
        assert_eq!(format!("{:?}", run(&a, &b, Some(at(6, 0)))), expected);
    }
}

/// Item 8 (I8, terms): a grouping is known at the END of its last counted
/// line, and something is reached when that end is at or before the horizon.
/// A candidate tying two characters is a proposal resting on its last line:
/// withheld while the horizon is inside that line, shown once at its end.
#[test]
fn a_proposal_is_known_at_the_end_of_its_last_line() {
    let anna = [name(1, 0, "Anna"), name(1, 20, "Anna")];
    let anne = [name(1, 40, "Anne"), name(1, 60, "Anne")];
    let characters = [
        character("anna", &["Anna"], &anna, true),
        character("anne", &["Anne"], &anne, true),
    ];
    let both = candidate(
        "p1",
        "both",
        1,
        &["Someone"],
        &[&anna[..], &anne[..]].concat(),
    );
    // The last line is "Anne" at 60..64.
    let inside = run(&characters, std::slice::from_ref(&both), Some(at(1, 62)));
    assert!(
        inside.iter().any(|d| matches!(d,
            Decision::WithheldBeyondPosition { known_at, .. } if *known_at == at(1, 64))),
        "a line not heard to its end is not reached: {inside:?}"
    );
    let at_end = run(&characters, &[both], Some(at(1, 64)));
    assert!(
        at_end.iter().any(|d| matches!(d,
            Decision::MergeProposed(p) if p.known_at == at(1, 64))),
        "reached at its end: {at_end:?}"
    );
}

/// Item 9 (I8, Proposals): a same_label proposal is known at the latest, over
/// both parties, end of the party's first line naming the label. An accepted
/// Catherine first named in chapter 20 and a derived Catherine of chapter 3:
/// the question rests on chapter 20 and is not shown in chapter 5.
#[test]
fn a_same_label_proposal_rests_on_both_parties_lines() {
    let catherine = character(
        "catherine",
        &["Catherine"],
        &[name(20, 10, "Catherine")],
        true,
    );
    let early = candidate(
        "p3",
        "cathy-3",
        3,
        &["Catherine"],
        &[name(3, 10, "Catherine"), name(3, 40, "Catherine")],
    );
    let decisions = run(
        std::slice::from_ref(&catherine),
        std::slice::from_ref(&early),
        Some(at(5, 0)),
    );
    assert!(
        !decisions
            .iter()
            .any(|d| matches!(d, Decision::MergeProposed(_))),
        "shown before the accepted party's naming line is reached: {decisions:?}"
    );
    assert!(decisions.iter().any(|d| matches!(d,
        Decision::WithheldBeyondPosition { known_at, .. } if *known_at == at(20, 19))));
    // Two accepted characters: the later party's first naming line, at its end.
    let other = character("cat", &["Catherine"], &[name(3, 10, "Catherine")], true);
    let pair = run(&[catherine, other], &[], Some(at(20, 19)));
    assert!(pair.iter().any(|d| matches!(d,
        Decision::MergeProposed(p) if p.known_at == at(20, 19))));
}
