//! The contract's character-identity cases (whisperbook-contracts 3b203b9,
//! conformance/character-identity.json, copied under tests/fixtures) replayed
//! against `identity::decide` and `identity::overlap`. Candidates are seen as
//! the authority sees them (src/authority/register.rs): a candidate used by
//! one chapter is that chapter's; a named candidate used by several is one
//! book-wide candidate; a description-only one is one candidate per chapter.
//! Proposal parties are mapped to identities as the authority maps them.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use whisperbook_conductor::identity::{
    decide, overlap, Basis, Candidate, CandidateRef, Character, Decision, Line, MentionKind, Party,
    Position, ProposalBasis, Situation, Span,
};

fn vectors() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/character-identity.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}
fn position(chapter: usize, offset: usize) -> Position {
    Position {
        chapter,
        block: 0,
        offset,
    }
}
fn line(v: &Value) -> Line {
    let chapter = v["chapter"].as_u64().unwrap() as usize;
    let offset = v["offset"].as_u64().unwrap() as usize;
    let text = v["text"].as_str().unwrap();
    let start = 1000 * chapter + offset;
    Line {
        span: Span {
            start,
            end: start + text.len(),
        },
        at: Some(position(chapter, offset)),
        end: Some(position(chapter, offset + text.len())),
        kind: match v["kind"].as_str() {
            Some("name") => Some(MentionKind::Name),
            Some("pronoun") => Some(MentionKind::Pronoun),
            Some("description") => Some(MentionKind::Description),
            _ => None,
        },
        text: text.into(),
    }
}
fn lines(v: &Value) -> Vec<Line> {
    v.as_array().unwrap().iter().map(line).collect()
}
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}
fn horizon(v: &Value) -> Option<Position> {
    (!v.is_null()).then(|| {
        position(
            v["chapter"].as_u64().unwrap() as usize,
            v["offset"].as_u64().unwrap() as usize,
        )
    })
}
fn characters(case: &Value) -> Vec<Character> {
    case["characters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| Character {
            id: k["logical_character_id"].as_str().unwrap().into(),
            labels: strings(&k["labels"]),
            anchors: lines(&k["anchors"]),
            heard: k["heard"].as_bool().unwrap_or(false),
            scope: k["scope_chapter"].as_u64().map(|c| c as usize),
            distinct_from: strings(&k["distinct_from"]).into_iter().collect(),
        })
        .collect()
}
fn candidates(case: &Value) -> Vec<Candidate> {
    let mut out = vec![];
    for c in case["candidates"].as_array().unwrap() {
        let evidence = lines(&c["evidence"]);
        let used = c["used_by"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u.as_u64().unwrap() as usize)
            .collect::<Vec<_>>();
        let description =
            !evidence.is_empty() && evidence.iter().all(|l| l.kind != Some(MentionKind::Name));
        let chapters = if used.len() == 1 || description {
            used.iter().map(|c| Some(*c)).collect::<Vec<_>>()
        } else {
            vec![None]
        };
        for chapter in chapters {
            out.push(Candidate {
                key: CandidateRef {
                    artifact: c["analysis"].as_str().unwrap().into(),
                    candidate_id: c["candidate_id"].as_str().unwrap().into(),
                    chapter,
                },
                labels: strings(&c["labels"]),
                evidence: evidence.clone(),
                explicit: c["explicit"].as_str().map(str::to_owned),
            });
        }
    }
    out
}

/// The identities and proposals in the vectors' terms.
fn replay(
    characters: &[Character],
    candidates: &[Candidate],
    h: Option<Position>,
) -> (Vec<String>, Vec<String>) {
    let decisions = decide(&Situation {
        characters,
        candidates,
        horizon: h,
    });
    let scope = characters
        .iter()
        .map(|c| (c.id.clone(), c.scope))
        .collect::<BTreeMap<_, _>>();
    let derived = |k: &CandidateRef| format!("~{}/{}", k.artifact, k.candidate_id);
    let mut identity_of: BTreeMap<CandidateRef, String> = BTreeMap::new();
    let mut identities = BTreeSet::new();
    for d in &decisions {
        let Some(k) = d.candidate() else { continue };
        let chapter = k.chapter.map_or("null".into(), |c| c.to_string());
        let (decision, extra, identity) = match d {
            Decision::Bound {
                character, basis, ..
            } => {
                let kind = if matches!(basis, Basis::Explicit) {
                    "explicit"
                } else {
                    "bound"
                };
                // The authority: a book-wide candidate bound to a scoped character
                // is its own derived identity outside that chapter.
                let id = if k.chapter.is_none() && scope.get(character).copied().flatten().is_some()
                {
                    derived(k)
                } else {
                    character.clone()
                };
                (kind, format!(" character={character}"), id)
            }
            Decision::NewUnheard { .. } => ("derived", String::new(), derived(k)),
            Decision::SplitFrom { character, .. } => {
                ("split", format!(" character={character}"), derived(k))
            }
            Decision::AutoMergedUnheard { into, .. } => {
                ("merged", format!(" into={}", derived(into)), derived(into))
            }
            Decision::DescriptionScoped { .. } => ("description_scoped", String::new(), derived(k)),
            _ => unreachable!(),
        };
        identity_of.insert(k.clone(), identity);
        identities.insert(format!(
            "{}/{} chapter={chapter} {decision}{extra}",
            k.artifact, k.candidate_id
        ));
    }
    let mut best: BTreeMap<(String, String, &str), (Position, bool)> = BTreeMap::new();
    for d in &decisions {
        let (p, reached) = match d {
            Decision::MergeProposed(p) => (p, true),
            Decision::WithheldBeyondPosition { withheld, .. } => match withheld.as_ref() {
                Decision::MergeProposed(p) => (p, false),
                _ => continue,
            },
            _ => continue,
        };
        let party = |p: &Party| match p {
            Party::Character { id } => id.clone(),
            Party::Candidate { candidate } => identity_of[candidate].clone(),
        };
        let (mut a, mut b) = (party(&p.parties[0]), party(&p.parties[1]));
        if a == b {
            continue;
        }
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        let basis = match p.basis {
            ProposalBasis::SharedLines => "shared_lines",
            ProposalBasis::SameLabel { .. } => "same_label",
        };
        let entry = best.entry((a, b, basis)).or_insert((p.known_at, reached));
        if p.known_at < entry.0 {
            *entry = (p.known_at, reached);
        }
    }
    let proposals = best
        .into_iter()
        .map(|((a, b, basis), (_, reached))| format!("{a} + {b} {basis} reached={reached}"))
        .collect();
    (identities.into_iter().collect(), proposals)
}
fn expected(case: &Value) -> (Vec<String>, Vec<String>) {
    let identities = case["expected"]["identities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            let chapter = i["chapter"]
                .as_u64()
                .map_or("null".into(), |c| c.to_string());
            let extra = match (i["character"].as_str(), i["into"].as_str()) {
                (Some(c), _) => format!(" character={c}"),
                (_, Some(into)) => format!(" into={into}"),
                _ => String::new(),
            };
            format!(
                "{}/{} chapter={chapter} {}{extra}",
                i["analysis"].as_str().unwrap(),
                i["candidate_id"].as_str().unwrap(),
                i["decision"].as_str().unwrap()
            )
        })
        .collect::<BTreeSet<_>>();
    let proposals = case["expected"]["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let mut parties = strings(&p["parties"]);
            parties.sort();
            format!(
                "{} + {} {} reached={}",
                parties[0],
                parties[1],
                p["basis"].as_str().unwrap(),
                p["reached"]
            )
        })
        .collect::<BTreeSet<_>>();
    (
        identities.into_iter().collect(),
        proposals.into_iter().collect(),
    )
}

#[test]
fn contract_overlap_cases() {
    let v = vectors();
    let cases = v["overlap_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 6);
    for case in cases {
        let o = overlap(&lines(&case["first"]), &lines(&case["second"]));
        let e = &case["expected"];
        assert_eq!(
            (
                o.first,
                o.shared_first,
                o.second,
                o.shared_second,
                o.holds(),
                o.strong()
            ),
            (
                e["first"].as_u64().unwrap() as usize,
                e["shared_first"].as_u64().unwrap() as usize,
                e["second"].as_u64().unwrap() as usize,
                e["shared_second"].as_u64().unwrap() as usize,
                e["holds"].as_bool().unwrap(),
                e["strong"].as_bool().unwrap()
            ),
            "{}",
            case["id"]
        );
    }
}

/// Every identity case, in the given input order and reversed (I11).
#[test]
fn contract_identity_cases() {
    let v = vectors();
    let cases = v["identity_cases"].as_array().unwrap();
    assert_eq!(cases.len(), 38);
    let mut failures = vec![];
    for case in cases {
        let id = case["id"].as_str().unwrap();
        let (chars, cands) = (characters(case), candidates(case));
        let h = horizon(&case["horizon"]);
        let want = expected(case);
        let got = replay(&chars, &cands, h);
        if got != want {
            failures.push(format!("{id}:\n  want {want:?}\n  got  {got:?}"));
        }
        let mut chars_rev = chars.clone();
        let mut cands_rev = cands.clone();
        chars_rev.reverse();
        cands_rev.reverse();
        for c in &mut chars_rev {
            c.anchors.reverse();
        }
        for c in &mut cands_rev {
            c.evidence.reverse();
        }
        if replay(&chars_rev, &cands_rev, h) != got {
            failures.push(format!("{id}: depends on input order"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
