//! Opt-in Script coverage. Base fragments and historical evidence never replace
//! a chapter's accepted utterances as the legacy whole-Script path does.
use super::*;
use crate::window_plan::{plan_window_with, PlanWindowPayload, WindowCursor};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Inputs {
    reading_book: ArtifactRef,
    segmentation: ArtifactRef,
    attribution: ArtifactRef,
    voice_assignment: ArtifactRef,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_id: String,
    schema_version: u32,
    inputs: Inputs,
    plan_key: String,
    chapter_id: String,
    start_ordinal: u64,
    end_ordinal: u64,
    total_utterances: u64,
    status: String,
    next_cursor: Option<WindowCursor>,
    script: ArtifactRef,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Fragment {
    pub reference: ArtifactRef,
    pub script: ArtifactRef,
    pub base: Value,
    pub end: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Chapter {
    pub inputs: Inputs,
    pub selected: Inputs,
    pub selected_cast: ArtifactRef,
    pub plan_key: String,
    pub total: u64,
    pub active: bool,
    pub fragments: BTreeMap<u64, Fragment>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PlacementScript {
    pub chapter: String,
    pub ordinal: u64,
    pub start: u64,
    pub effective: ArtifactRef,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Windows {
    pub chapters: BTreeMap<String, Chapter>,
    pub historical: Vec<Chapter>,
    pub placements: BTreeMap<String, PlacementScript>,
    pub waiting: Option<(String, u64)>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdoptFragment {
    fragment: ArtifactRef,
    input_artifacts: Vec<ArtifactRef>,
}

// ---------------------------------------------------------------------------
// What a window book has of the features after 1.1.0, and what it has not.
//
// It has the inputs of window planning: a version-2 reading_book and
// version-2 segmentation and attribution, accepted through accept_artifacts
// from a host that runs Cast itself, and fragments of either version. A
// chapter without windows may hold a whole Script of either version, by the
// legacy rules. It has the voice language policy: set_voice_capabilities,
// `read_as` in the effective Script of each fragment and of each whole
// Script, the policy in `head`.
//
// It has not Cast analysis planned by the Conductor, nor the switch to
// character identity: a command that asks for one is refused, and what they
// derive is absent. Nothing below defines how they would combine with
// windows.
//
// The cast rules of 1.1.0 (`accepted_speaker`, `accept_cast`, `set_voice`) are
// those of every book that is not switched to character identity, with or
// without windows; a window book is never switched.

/// The book features a window book can require in `request_work`: those of
/// 1.1.0, and the ones window planning and the voice language policy use.
pub(super) const BOOK_FEATURES: [&str; 6] = [
    "conductor.chapter_selection.v1",
    "conductor.undo_correction.v1",
    "conductor.snapshot.v2",
    crate::analysis::CHAPTER_SLICE_FEATURE,
    crate::language::BLOCK_LANGUAGE_FEATURE,
    "conductor.voice_languages.v1",
];
pub(super) fn not_available(feature: &str) -> Error {
    Error::domain(
        "unsupported_window_feature",
        format!("{feature} is not available in a window book"),
    )
}
/// The feature a command belongs to, when a window book does not have it.
pub(super) fn whole_script_only(command_type: &str) -> Option<&'static str> {
    match command_type {
        "set_cast_processor" | "adopt_analysis" => Some("cast analysis"),
        "enable_character_identity" | "merge_characters" | "separate_characters" => {
            Some("character identity")
        }
        _ => None,
    }
}
/// Whether a window book takes this artifact through accept_artifacts: every
/// version-1 artifact, and version 2 of what window planning reads and
/// emits: its three inputs, a Script (a bare one follows the legacy rules, a
/// fragment's inner one is refused there) and a manifest, and of the cast
/// proposal a host accepts characters from (genders, `cast.candidate_gender.v1`).
/// Any other version-2 artifact, a mention set for one, belongs to Cast
/// analysis, which a window book does not have.
pub(super) fn accepts(artifact: &ArtifactRef) -> bool {
    artifact.schema_version == 1
        || (artifact.schema_version == 2
            && matches!(
                artifact.schema_id.as_str(),
                "whisperbook.reading_book"
                    | "whisperbook.segmentation"
                    | "whisperbook.attribution"
                    | "whisperbook.script"
                    | "whisperbook.script_fragment"
                    | "whisperbook.cast_candidates"
            ))
}
/// What a book without windows already holds of the features a window book
/// has not, if anything: such a book cannot adopt a fragment. Accepted
/// characters, whole Scripts of either version, recorded voice capabilities
/// and what was heard carry over as they are. (A book switched to character
/// identity is refused before this is asked.)
pub(super) fn whole_script_state(s: &BookState) -> Option<&'static str> {
    if s.cast_processor.is_some() || !s.analyses.is_empty() {
        Some("cast analysis")
    } else if !s.identity.derived.is_empty() || !s.identity.redirects.is_empty() {
        Some("character identity (speakers nobody accepted, or merged characters)")
    } else {
        None
    }
}
/// A book that is not switched: the speaker of one base Script line and the
/// voice the listener set for it. A candidate speaks as the character its id
/// was accepted as.
pub(super) fn accepted_speaker(
    s: &BookState,
    item: &Value,
    unbound: &str,
) -> Result<(String, Option<String>)> {
    let speaker = match field_str(item, "speaker_kind")? {
        "candidate" => s
            .candidate_bindings
            .get(field_str(item, "candidate_id")?)
            .cloned()
            .ok_or_else(|| Error::domain("unaccepted_character", unbound))?,
        "narrator" => "narrator".into(),
        "unknown" => "unknown".into(),
        _ => return Err(Error::domain("invalid_script", "invalid speaker kind")),
    };
    let voice = s.characters.get(&speaker).and_then(|c| c.voice_id.clone());
    Ok((speaker, voice))
}
/// accept_cast of a book that is not switched: each candidate is bound by its
/// id, with its verified evidence as anchors. No identity is derived, merged
/// or checked by anchored lines, and `confirmed_merge` is refused, whatever
/// its value. Lines already adopted are re-derived from the new bindings at
/// once, so a re-bound candidate's lines take their new character and voice.
pub(super) fn accept_cast(
    state: &mut BookState,
    p: Cast,
    doc: &Value,
    candidates: &BTreeSet<&str>,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<Value> {
    // One command-local cache of verified inputs, borrowing the loaded reading
    // instead of reading it again.
    let seed = state.loaded_reading_tree();
    let mut anchor_inputs =
        AnchorInputs::seeded(store, state.reading_book.as_ref().zip(seed.as_deref()));
    let docs = register::Docs::new(&mut anchor_inputs);
    let docs = &docs;
    let mut seen = BTreeSet::new();
    for binding in p.characters {
        if binding.confirmed_merge.is_some() {
            return Err(if state.windows.is_some() {
                not_available("character identity (confirmed_merge)")
            } else {
                register::not_switched("accept_cast confirmed_merge")
            });
        }
        if !candidates.contains(binding.candidate_id.as_str())
            || !seen.insert(binding.candidate_id.clone())
            || binding.logical_character_id.is_empty()
            || ["narrator", "unknown"].contains(&binding.logical_character_id.as_str())
        {
            return Err(Error::domain(
                "invalid_cast",
                "invalid or duplicate candidate/accepted ID",
            ));
        }
        let candidate = arr(doc, "candidates")?
            .iter()
            .find(|c| c["candidate_id"] == binding.candidate_id)
            .unwrap();
        let anchors = candidate_anchors(state, candidate, docs)?;
        let character = state
            .characters
            .entry(binding.logical_character_id.clone())
            .or_insert(Character {
                logical_character_id: binding.logical_character_id.clone(),
                aliases: vec![],
                voice_id: None,
                anchors: vec![],
            });
        for alias in binding.aliases {
            if !character.aliases.contains(&alias) {
                character.aliases.push(alias);
            }
        }
        for anchor in anchors.iter().map(|resolved| &resolved.anchor) {
            if !character.anchors.iter().any(|a| {
                a.source_snapshot == anchor.source_snapshot
                    && a.range == anchor.range
                    && a.quote == anchor.quote
            }) {
                character.anchors.push(anchor.clone());
            }
        }
        state
            .candidate_proposals
            .insert(binding.candidate_id.clone(), p.proposal.clone());
        state
            .candidate_bindings
            .insert(binding.candidate_id, binding.logical_character_id);
    }
    state.cast_proposal = Some(p.proposal);
    state.cast_revision += 1;
    if !state.utterances.is_empty() {
        rebuild_overlays(state, store, voices)?;
        refresh_script(state, Some(store))?;
    }
    store.write_json(&cast_snapshot(state))?;
    Ok(json!({"cast_snapshot":cast_snapshot(state)}))
}
/// set_voice of a book that is not switched: the voice of the lines of exactly
/// this speaker (in a window book, of those with current coverage). A line of
/// a version-2 Script, whole or of a fragment, keeps its own render language.
pub(super) fn set_voice(
    state: &mut BookState,
    p: Voice,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> Result<Value> {
    if !["narrator", "unknown"].contains(&p.logical_character_id.as_str())
        && !state.characters.contains_key(&p.logical_character_id)
    {
        return Err(Error::domain("unknown_character", p.logical_character_id));
    }
    state
        .characters
        .entry(p.logical_character_id.clone())
        .or_insert(Character {
            logical_character_id: p.logical_character_id.clone(),
            aliases: vec![],
            voice_id: None,
            anchors: vec![],
        })
        .voice_id = Some(p.voice_id.clone());
    if !["narrator", "unknown"].contains(&p.logical_character_id.as_str()) {
        state.cast_revision += 1;
        if let Some(store) = store {
            store.write_json(&cast_snapshot(state))?;
        }
    }
    let mut affected = vec![];
    let mut bindings = BTreeMap::new();
    for u in &state.utterances {
        if u.logical_character_id == p.logical_character_id && covered(state, u) {
            let script = base(state, u)?;
            bindings.insert(
                u.chapter_id.clone(),
                voice_binding(script, &p.voice_id, store_required(store)?, voices)?,
            );
        }
    }
    let rule = read_as_rule(state)?;
    for u in &mut state.utterances {
        if u.logical_character_id == p.logical_character_id {
            let Some(binding) = bindings.get(&u.chapter_id) else {
                continue;
            };
            u.voice_id = p.voice_id.clone();
            // The Script this line is planned in: its window fragment, else
            // the whole Script of its chapter.
            u.voice_binding = match base_parts(&state.scripts, state.windows.as_ref(), u) {
                Ok(script) => crate::language::utterance_binding(
                    binding.clone(),
                    script,
                    &u.script_utterance_id,
                    rule.as_ref(),
                )?,
                Err(_) => binding.clone(),
            };
            refresh_wanted(u, &state.profile)?;
            affected.push(u.logical_utterance_id.clone());
        }
    }
    rebuild_overlays(state, store_required(store)?, voices)?;
    refresh_script(state, store)?;
    Ok(
        json!({"affected_utterance_ids":affected,"finish_current_utterance":state.playback.active_take.is_some()}),
    )
}

pub(super) fn covered(s: &BookState, u: &Utterance) -> bool {
    let Some(w) = &s.windows else { return true };
    let Some(c) = w.chapters.get(&u.chapter_id) else {
        return true;
    };
    c.active
        && Some(&c.inputs.reading_book) == s.reading_book.as_ref()
        && w.placements.contains_key(&u.logical_utterance_id)
}
pub(super) fn base<'a>(s: &'a BookState, u: &Utterance) -> Result<&'a Value> {
    base_parts(&s.scripts, s.windows.as_ref(), u)
}
pub(super) fn base_parts<'a>(
    scripts: &'a BTreeMap<String, Value>,
    windows: Option<&'a Windows>,
    u: &Utterance,
) -> Result<&'a Value> {
    if let Some(w) = windows {
        if let Some(p) = w.placements.get(&u.logical_utterance_id) {
            return w
                .chapters
                .get(&p.chapter)
                .and_then(|c| c.fragments.get(&p.start))
                .map(|f| &f.base)
                .ok_or_else(|| Error::domain("script_required", "missing window base"));
        }
    }
    scripts
        .get(&u.chapter_id)
        .ok_or_else(|| Error::domain("script_required", "missing chapter"))
}
pub(super) fn chapter_base<'a>(s: &'a BookState, chapter: &str) -> Option<&'a Value> {
    s.scripts.get(chapter).or_else(|| {
        s.windows
            .as_ref()?
            .chapters
            .get(chapter)?
            .fragments
            .values()
            .next()
            .map(|f| &f.base)
    })
}
pub(super) fn effective<'a>(s: &'a BookState, u: &Utterance) -> Result<&'a ArtifactRef> {
    if let Some(p) = s
        .windows
        .as_ref()
        .and_then(|w| w.placements.get(&u.logical_utterance_id))
    {
        return Ok(&p.effective);
    }
    s.script_refs
        .get(&u.chapter_id)
        .ok_or_else(|| Error::domain("script_required", "missing accepted chapter script"))
}
pub(super) fn ordinal(s: &BookState, u: &Utterance) -> u64 {
    s.windows
        .as_ref()
        .and_then(|w| w.placements.get(&u.logical_utterance_id))
        .map(|p| p.ordinal)
        .unwrap_or_else(|| {
            s.utterances
                .iter()
                .filter(|v| v.chapter_id == u.chapter_id)
                .position(|v| v.logical_utterance_id == u.logical_utterance_id)
                .unwrap_or(0) as u64
        })
}
pub(super) fn planning_gap(s: &BookState) -> Option<(&str, u64)> {
    let w = s.windows.as_ref()?;
    let (chapter, ordinal) = w.waiting.as_ref()?;
    let basis = w.chapters.get(chapter)?;
    (basis.active
        && Some(&basis.inputs.reading_book) == s.reading_book.as_ref()
        && *ordinal < basis.total
        && !basis.range_covered(*ordinal, ordinal + 1))
    .then_some((chapter.as_str(), *ordinal))
}
impl Chapter {
    pub fn frontier(&self) -> u64 {
        if !self.active {
            return 0;
        }
        let mut end = 0;
        for (start, f) in &self.fragments {
            if *start > end {
                break;
            }
            end = end.max(f.end);
        }
        end
    }
    pub fn complete(&self) -> bool {
        self.active && self.frontier() == self.total
    }
    fn range_covered(&self, start: u64, end: u64) -> bool {
        if !self.active || start > end || end > self.total {
            return false;
        }
        let mut through = start;
        for (from, f) in &self.fragments {
            if f.end <= through {
                continue;
            }
            if *from > through {
                break;
            }
            through = f.end;
            if through >= end {
                return true;
            }
        }
        start == end || through >= end
    }
}
/// Per chapter with current fragments, how many covered utterances the rule
/// reads in the book language. A chapter that is not completely covered has
/// the count of what is planned so far.
pub(super) fn read_as_counts(
    s: &BookState,
    rule: &crate::language::ReadAs,
) -> BTreeMap<String, u64> {
    let Some(w) = &s.windows else {
        return BTreeMap::new();
    };
    w.chapters
        .iter()
        .filter(|(_, c)| c.active && Some(&c.inputs.reading_book) == s.reading_book.as_ref())
        .map(|(chapter, c)| {
            let count = c
                .fragments
                .values()
                .flat_map(|f| {
                    f.base["utterances"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(move |u| (&f.base, u))
                })
                .filter(|(script, u)| {
                    crate::language::utterance_read_as(script, u, Some(rule)).is_some()
                })
                .count();
            (chapter.clone(), count as u64)
        })
        .collect()
}
pub(super) fn coverage(s: &BookState, chapter: &str) -> Value {
    if let Some(c) = s.windows.as_ref().and_then(|w| w.chapters.get(chapter)) {
        return json!({"plan_key":if c.active {Some(&c.plan_key)}else{None},"accepted_through":c.frontier(),"total_utterances":if c.active {Some(c.total)}else{None},"complete":c.complete()});
    }
    let total = s.scripts.get(chapter).map(|_| {
        s.utterances
            .iter()
            .filter(|u| u.chapter_id == chapter && placement_current(s, u))
            .count()
    });
    json!({"plan_key":null,"accepted_through":total.unwrap_or(0),"total_utterances":total,"complete":total.is_some()})
}
pub(super) fn ready(s: &BookState, chapter: &str) -> bool {
    coverage(s, chapter)["complete"] == true
        && s.utterances
            .iter()
            .filter(|u| u.chapter_id == chapter && covered(s, u) && u.included)
            .all(|u| {
                placement_current(s, u)
                    && u.adopted_take
                        .as_ref()
                        .is_some_and(|t| t.wanted_key == u.wanted_key)
            })
}
pub(super) fn gap_between(s: &BookState, a: &Utterance, b: Option<&Utterance>) -> bool {
    let Some(c) = s
        .windows
        .as_ref()
        .and_then(|w| w.chapters.get(&a.chapter_id))
    else {
        return false;
    };
    if let Some(b) = b.filter(|b| b.chapter_id == a.chapter_id) {
        !c.range_covered(ordinal(s, a) + 1, ordinal(s, b) + 1)
    } else {
        !c.complete()
    }
}

// Verify each nested full reference exactly once. Keep only the bounded Script
// and the three planner inputs we need; the accepted ReadingBook is already in
// native state. Verification still reads and checks all granted dependency bytes.
// The chapter slice a version-2 analysis names is bound by recomputation from
// the accepted reading, as in planning: it need not be granted, and one that
// is not granted is not opened.
pub(super) fn verified_inputs(
    store: &Store,
    manifest: &Value,
    grants: &[ArtifactRef],
    keep: &BTreeSet<ArtifactRef>,
    seed: Option<(&ArtifactRef, &Value)>,
    pinned: &[ArtifactRef],
) -> Result<BTreeMap<ArtifactRef, std::sync::Arc<Value>>> {
    /// What every step of the walk shares besides the references met.
    struct Walk<'a> {
        seed: Option<(&'a ArtifactRef, &'a Value)>,
        pinned: &'a [ArtifactRef],
    }
    fn walk(
        store: &Store,
        v: &Value,
        grants: &[ArtifactRef],
        keep: &BTreeSet<ArtifactRef>,
        seen: &mut BTreeSet<ArtifactRef>,
        out: &mut BTreeMap<ArtifactRef, std::sync::Arc<Value>>,
        with: &Walk,
    ) -> Result<()> {
        match v {
            Value::Object(m) if m.contains_key("sha256") && m.contains_key("schema_id") => {
                let r: ArtifactRef = decode(v)?;
                if r.schema_id == "whisperbook.chapter_slice" && !grants.contains(&r) {
                    return Ok(());
                }
                if seen.insert(r.clone()) {
                    if r.media_type == "application/json" {
                        let doc = store.json_seeded(&r, grants, with.seed)?;
                        walk(store, &doc, grants, keep, seen, out, with)?;
                        if keep.contains(&r) {
                            let value = match doc {
                                crate::artifact::VerifiedJson::Shared(value) => value,
                                crate::artifact::VerifiedJson::Borrowed(value) => {
                                    std::sync::Arc::new(value.clone())
                                }
                            };
                            out.insert(r, value);
                        }
                    } else if !store.unheld_pinned_model(&r, grants, with.pinned) {
                        store.verify_bytes(&r, grants)?;
                    }
                }
            }
            Value::Object(m) => {
                for v in m.values() {
                    walk(store, v, grants, keep, seen, out, with)?;
                }
            }
            Value::Array(a) => {
                for v in a {
                    walk(store, v, grants, keep, seen, out, with)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(
        store,
        manifest,
        grants,
        keep,
        &mut BTreeSet::new(),
        &mut out,
        &Walk { seed, pinned },
    )?;
    Ok(out)
}

pub(super) fn adopt(
    s: &mut BookState,
    payload: &Value,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<Value> {
    let p: AdoptFragment = decode(payload)?;
    crate::validation::reference(
        &p.fragment,
        "whisperbook.script_fragment",
        "application/json",
    )?;
    let doc = store.json(&p.fragment, &p.input_artifacts)?;
    let m: Manifest = decode(&doc)?;
    if m.schema_id != "whisperbook.script_fragment" || !(1..=2).contains(&m.schema_version) {
        return Err(Error::domain(
            "unsupported_fragment",
            "expected script_fragment v1 or v2",
        ));
    }
    for (r, schema, latest) in [
        (&m.inputs.reading_book, "whisperbook.reading_book", 2),
        (&m.inputs.segmentation, "whisperbook.segmentation", 2),
        (&m.inputs.attribution, "whisperbook.attribution", 2),
        (
            &m.inputs.voice_assignment,
            "whisperbook.voice_assignment",
            1,
        ),
    ] {
        if !(1..=latest).contains(&r.schema_version) {
            return Err(Error::domain(
                "unsupported_window_input",
                format!(
                    "{schema} version {} is not a window input",
                    r.schema_version
                ),
            ));
        }
        crate::validation::reference(r, schema, "application/json")?;
    }
    // A version-2 manifest, and one over version-2 analysis, are accepted
    // because conductor.plan_window advertises their features. The same
    // tokens among the conductor.plan features are about whole Scripts.
    if let Some(feature) = crate::protocol::fragment_feature_missing(
        m.schema_version,
        m.inputs.segmentation.schema_version,
        m.inputs.attribution.schema_version,
        &crate::protocol::WINDOW_REQUIRED_FEATURES,
    ) {
        return Err(Error::domain(
            "unsupported_fragment",
            format!("conductor.plan_window does not advertise {feature}"),
        ));
    }
    // The manifest has the version of the Script it binds, which is the
    // version of its reading_book. Anything else is malformed.
    if m.script.schema_version != m.schema_version
        || m.inputs.reading_book.schema_version != m.schema_version
    {
        return Err(Error::domain(
            "invalid_window",
            "manifest, Script and reading_book versions must be equal",
        ));
    }
    if Some(&m.inputs.reading_book) != s.reading_book.as_ref() {
        return Err(Error::domain(
            "stale_window",
            "fragment reading is no longer accepted",
        ));
    }
    for r in [
        &m.inputs.reading_book,
        &m.inputs.segmentation,
        &m.inputs.attribution,
        &m.inputs.voice_assignment,
    ] {
        if !s.accepted_artifacts.contains(r) {
            return Err(Error::domain(
                "unaccepted_input",
                "accept each planning input before adopting its fragment",
            ));
        }
    }
    if s.scripts.contains_key(&m.chapter_id) {
        return Err(Error::domain(
            "window_conflict",
            "chapter already has a legacy whole Script",
        ));
    }
    if let Some(c) = s
        .windows
        .as_ref()
        .and_then(|w| w.chapters.get(&m.chapter_id))
    {
        if c.selected != m.inputs {
            return Err(Error::domain(
                "stale_window",
                "fragment differs from explicitly selected planning inputs",
            ));
        }
        if c.active && c.plan_key != m.plan_key {
            return Err(Error::domain(
                "window_conflict",
                "a different plan cannot replace current coverage",
            ));
        }
        if c.active
            && !c.fragments.values().any(|f| f.reference == p.fragment)
            && c.fragments.iter().any(|(a, f)| {
                *a < m.end_ordinal && m.start_ordinal < f.end
                    || (*a == m.start_ordinal && f.end == m.end_ordinal)
            })
        {
            return Err(Error::domain(
                "window_conflict",
                "fragment overlaps current coverage",
            ));
        }
    }
    let count = m
        .end_ordinal
        .checked_sub(m.start_ordinal)
        .ok_or_else(|| Error::domain("invalid_window", "reversed interval"))?;
    if count > 64 || (count == 0 && m.end_ordinal != m.total_utterances) {
        return Err(Error::domain("invalid_window", "invalid fragment interval"));
    }
    let payload = PlanWindowPayload {
        reading_book: m.inputs.reading_book.clone(),
        segmentation: m.inputs.segmentation.clone(),
        attribution: m.inputs.attribution.clone(),
        voice_assignment: m.inputs.voice_assignment.clone(),
        start_ordinal: Some(m.start_ordinal),
        cursor: None,
        max_utterances: (count as usize).max(1),
        max_script_bytes: 131072,
    };
    payload.validate()?;
    // Planning reads the accepted reading (the manifest's, checked above):
    // verification keeps the tree it checks, or borrows one already loaded.
    let keep = BTreeSet::from([
        m.script.clone(),
        m.inputs.reading_book.clone(),
        m.inputs.segmentation.clone(),
        m.inputs.attribution.clone(),
        m.inputs.voice_assignment.clone(),
    ]);
    let seed = s.loaded_reading_tree();
    let mut docs = verified_inputs(
        store,
        &doc,
        &p.input_artifacts,
        &keep,
        s.reading_book.as_ref().zip(seed.as_deref()),
        &crate::authority::pinned_model_assets(&s.profile),
    )?;
    let reading = docs
        .remove(&m.inputs.reading_book)
        .ok_or_else(|| Error::domain("reading_required", "reading required"))?;
    s.reading.give(reading.clone());
    let script = docs
        .remove(&m.script)
        .ok_or_else(|| Error::domain("invalid_window", "missing Script"))?;
    let script = std::sync::Arc::try_unwrap(script).unwrap_or_else(|script| (*script).clone());
    crate::validation::reference(&m.script, "whisperbook.script", "application/json")?;
    crate::validation::script(&script)?;
    if m.script.byte_length > 131072 {
        return Err(Error::domain(
            "invalid_window",
            "Script exceeds fixed byte ceiling",
        ));
    }
    let get = |r: &ArtifactRef| {
        docs.get(r)
            .ok_or_else(|| Error::domain("invalid_window", "missing typed planning input"))
    };
    // The manifest's plan key names its sequence: semantics v2 is the passage plan.
    let passages = m.plan_key == payload.plan_key_with(true)?;
    let output = plan_window_with(
        &payload,
        &reading,
        get(&m.inputs.segmentation)?,
        get(&m.inputs.attribution)?,
        get(&m.inputs.voice_assignment)?,
        passages,
    )?;
    if output.fragment(&m.script) != doc || output.script != script {
        return Err(Error::domain(
            "invalid_window",
            "manifest and Script are not the exact canonical interval",
        ));
    }
    let selected_cast: ArtifactRef = decode(&get(&m.inputs.attribution)?["cast_candidates"])?;
    if let Some(c) = s
        .windows
        .as_ref()
        .and_then(|w| w.chapters.get(&m.chapter_id))
        .filter(|c| c.active && c.fragments.values().any(|f| f.reference == p.fragment))
    {
        return Ok(result(&p.fragment, &m, c, 0));
    }
    let previous = s.utterances.clone();
    // The render language of a version-2 line: read_as under a supported
    // voice language policy, else the language of its text. Without recorded
    // voice capabilities there is no rule, and none is looked for.
    let rule = if s.voice_capabilities.is_some() {
        read_as_rule(s)?
    } else {
        None
    };
    let mut fresh = Vec::new();
    for item in arr(&script, "utterances")? {
        let block = field_str(item, "block_id")?.to_owned();
        let range: TextRange = decode(&item["range"])?;
        let text = field_str(item, "text")?.to_owned();
        let character = match field_str(item, "speaker_kind")? {
            "candidate" => s
                .candidate_bindings
                .get(field_str(item, "candidate_id")?)
                .cloned()
                .ok_or_else(|| {
                    Error::domain(
                        "unaccepted_character",
                        "accept candidate mapping before fragment",
                    )
                })?,
            kind => kind.to_owned(),
        };
        let voice = s
            .characters
            .get(&character)
            .and_then(|c| c.voice_id.clone())
            .unwrap_or(field_str(item, "voice_id")?.to_owned());
        let binding = crate::language::utterance_binding(
            voice_binding(&script, &voice, store, voices)?,
            &script,
            field_str(item, "utterance_id")?,
            rule.as_ref(),
        )?;
        let id = format!(
            "lu-{}",
            &key(&json!({"book":s.book_id,"block":block,"range":range}))?[..24]
        );
        let mut u = if let Some(old) = s.utterances.iter().find(|u| u.logical_utterance_id == id) {
            old.clone()
        } else {
            Utterance {
                logical_utterance_id: id,
                script_utterance_id: String::new(),
                chapter_id: m.chapter_id.clone(),
                block_id: block.clone(),
                range: range.clone(),
                original_text: text.clone(),
                text: text.clone(),
                logical_character_id: character.clone(),
                voice_id: voice.clone(),
                voice_binding: binding.clone(),
                included: true,
                variant_id: s.profile["settings"]["variant_id"]
                    .as_str()
                    .unwrap_or("initial")
                    .into(),
                wanted_key: String::new(),
                semantic_key: String::new(),
                render_request: None,
                placement_epoch: 1,
                adopted_take: None,
                prior_takes: vec![],
                alternatives: vec![],
                heard_ranges: BTreeMap::new(),
                heard_complete: false,
            }
        };
        let script_id = field_str(item, "utterance_id")?.to_owned();
        if !u.script_utterance_id.is_empty()
            && (u.script_utterance_id != script_id || u.block_id != block || u.range != range)
        {
            u.placement_epoch += 1;
        }
        u.script_utterance_id = script_id;
        u.chapter_id = m.chapter_id.clone();
        u.block_id = block;
        u.range = range;
        u.original_text = text.clone();
        u.text = text;
        u.logical_character_id = character;
        u.voice_id = voice;
        u.voice_binding = binding;
        u.included = true;
        refresh_wanted(&mut u, &s.profile)?;
        fresh.push(u);
    }
    let w = s.windows.get_or_insert_with(Windows::default);
    if w.chapters.get(&m.chapter_id).is_some_and(|c| !c.active) {
        if let Some(old) = w.chapters.remove(&m.chapter_id) {
            w.historical.push(old);
        }
        w.placements.retain(|_, p| p.chapter != m.chapter_id);
    }
    let c = w
        .chapters
        .entry(m.chapter_id.clone())
        .or_insert_with(|| Chapter {
            inputs: m.inputs.clone(),
            selected: m.inputs.clone(),
            selected_cast: selected_cast.clone(),
            plan_key: m.plan_key.clone(),
            total: m.total_utterances,
            active: true,
            fragments: BTreeMap::new(),
        });
    c.fragments.insert(
        m.start_ordinal,
        Fragment {
            reference: p.fragment.clone(),
            script: m.script.clone(),
            base: script,
            end: m.end_ordinal,
        },
    );
    for (offset, u) in fresh.iter().enumerate() {
        w.placements.insert(
            u.logical_utterance_id.clone(),
            PlacementScript {
                chapter: m.chapter_id.clone(),
                ordinal: m.start_ordinal + offset as u64,
                start: m.start_ordinal,
                effective: m.script.clone(),
            },
        );
    }
    for u in fresh {
        if let Some(old) = s
            .utterances
            .iter_mut()
            .find(|old| old.logical_utterance_id == u.logical_utterance_id)
        {
            *old = u;
        } else {
            s.utterances.push(u);
        }
    }
    sort(s)?;
    rebuild_overlays(s, store, voices)?;
    refresh_script(s, Some(store))?;
    for u in &mut s.utterances {
        if let Some(old) = previous.iter().find(|old| {
            old.logical_utterance_id == u.logical_utterance_id && old.semantic_key == u.semantic_key
        }) {
            u.wanted_key = old.wanted_key.clone();
            u.render_request = old.render_request.clone();
            u.adopted_take = old.adopted_take.clone();
            u.prior_takes = old.prior_takes.clone();
            u.heard_complete = old.heard_complete;
        }
    }
    for r in [p.fragment.clone(), m.script.clone()] {
        if !s.accepted_artifacts.contains(&r) {
            s.accepted_artifacts.push(r);
        }
    }
    resume_progressive_playback(s);
    Ok(result(
        &p.fragment,
        &m,
        &s.windows.as_ref().unwrap().chapters[&m.chapter_id],
        count,
    ))
}
fn result(reference: &ArtifactRef, m: &Manifest, c: &Chapter, added: u64) -> Value {
    json!({"fragment":reference,"chapter_id":m.chapter_id,"plan_key":m.plan_key,"accepted_through":c.frontier(),"total_utterances":c.total,"coverage_complete":c.complete(),"added_utterance_count":added})
}
fn sort(s: &mut BookState) -> Result<()> {
    let mut order = BTreeMap::new();
    if let Some(reading) = s.reading_facts() {
        for (ci, c) in arr(reading.outline(), "chapters")?.iter().enumerate() {
            for (bi, b) in arr(c, "block_ids")?.iter().enumerate() {
                if let Some(b) = b.as_str() {
                    order.insert(
                        (field_str(c, "chapter_id")?.to_owned(), b.to_owned()),
                        (ci, bi),
                    );
                }
            }
        }
    }
    s.utterances.sort_by_key(|u| {
        (
            order
                .get(&(u.chapter_id.clone(), u.block_id.clone()))
                .copied()
                .unwrap_or((usize::MAX, usize::MAX)),
            u.range.start,
        )
    });
    Ok(())
}

pub(super) fn invalidate(s: &mut BookState, documents: &[(&ArtifactRef, Value)]) {
    let Some(w) = &mut s.windows else { return };
    for (chapter, c) in &mut w.chapters {
        for schema in [
            "whisperbook.reading_book",
            "whisperbook.segmentation",
            "whisperbook.attribution",
            "whisperbook.voice_assignment",
        ] {
            for (r, doc) in documents.iter().filter(|(r, _)| r.schema_id == schema) {
                let changed = match r.schema_id.as_str() {
                    "whisperbook.reading_book" if *r != &c.selected.reading_book => {
                        c.selected.reading_book = (*r).clone();
                        true
                    }
                    "whisperbook.segmentation"
                        if doc["chapter_id"] == *chapter && *r != &c.selected.segmentation =>
                    {
                        c.selected.segmentation = (*r).clone();
                        true
                    }
                    "whisperbook.attribution"
                        if doc["segmentation"] == json!(c.selected.segmentation)
                            && *r != &c.selected.attribution =>
                    {
                        c.selected.attribution = (*r).clone();
                        if let Ok(cast) = decode::<ArtifactRef>(&doc["cast_candidates"]) {
                            c.selected_cast = cast;
                        }
                        true
                    }
                    "whisperbook.voice_assignment"
                        if doc["cast_candidates"] == json!(c.selected_cast)
                            && *r != &c.selected.voice_assignment =>
                    {
                        c.selected.voice_assignment = (*r).clone();
                        true
                    }
                    _ => false,
                };
                if changed {
                    c.active = false;
                }
            }
        }
    }
}

/// Rewrite the effective Script of every current fragment: the Script its
/// placements retain for prepare. Only here does a fragment's line get
/// `read_as`; the manifest and the Script the planner emitted keep their bytes.
pub(super) fn refresh(
    s: &mut BookState,
    projected: &Option<ArtifactRef>,
    edits: &BTreeMap<String, Vec<(TextRange, String, String)>>,
    rule: Option<&crate::language::ReadAs>,
    store: Option<&Store>,
) -> Result<()> {
    let fragments = s
        .windows
        .as_ref()
        .map(|w| {
            w.chapters
                .iter()
                .filter(|(_, c)| c.active)
                .flat_map(|(chapter, c)| {
                    c.fragments
                        .iter()
                        .map(move |(start, f)| (chapter.clone(), *start, f.base.clone()))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for (chapter, start, mut script) in fragments {
        let mut items = vec![];
        for original in arr(&script, "utterances")? {
            let id = field_str(original, "utterance_id")?;
            let Some(u) = s
                .utterances
                .iter()
                .find(|u| u.chapter_id == chapter && u.script_utterance_id == id && covered(s, u))
            else {
                continue;
            };
            if !u.included {
                continue;
            }
            let mut item = original.clone();
            item["text"] = json!(u.text);
            item["voice_id"] = json!(u.voice_id);
            if let Some(read_as) = crate::language::utterance_read_as(&script, &item, rule) {
                item["read_as"] = json!(read_as);
            }
            let delta = edits
                .get(&u.block_id)
                .map(|list| {
                    list.iter()
                        .filter(|(r, _, _)| r.end <= u.range.start)
                        .map(|(r, value, _)| value.len() as i128 - (r.end - r.start) as i128)
                        .sum::<i128>()
                })
                .unwrap_or(0);
            let from = usize::try_from(u.range.start as i128 + delta)
                .map_err(|_| Error::domain("invalid_range", "projected range overflow"))?;
            item["range"] = json!({"start":from,"end":from+u.text.len()});
            if ["narrator", "unknown"].contains(&u.logical_character_id.as_str()) {
                item["speaker_kind"] = json!(u.logical_character_id);
                item.as_object_mut().unwrap().remove("candidate_id");
            } else if let Some((candidate, _)) = s
                .candidate_bindings
                .iter()
                .find(|(_, id)| *id == &u.logical_character_id)
            {
                item["speaker_kind"] = json!("candidate");
                item["candidate_id"] = json!(candidate);
            }
            items.push(item);
        }
        script["utterances"] = json!(items);
        script["reading_book"] = json!(projected);
        let r = if let Some(store) = store {
            store.write_json(&script)?
        } else {
            crate::artifact::reference(&script)?
        };
        if let Some(w) = &mut s.windows {
            for p in w
                .placements
                .values_mut()
                .filter(|p| p.chapter == chapter && p.start == start)
            {
                p.effective = r.clone();
            }
        }
    }
    Ok(())
}

pub(super) enum Next {
    Utterance(String),
    Gap(u64),
    Complete,
}
pub(super) fn next(s: &BookState, chapter: &str, from: u64) -> Option<Next> {
    let c = s.windows.as_ref()?.chapters.get(chapter)?;
    if !c.active {
        return Some(Next::Gap(0));
    }
    let mut through = from;
    for (start, f) in &c.fragments {
        if f.end <= through {
            continue;
        }
        if *start > through {
            return Some(Next::Gap(through));
        }
        if let Some(u) = s.utterances.iter().find(|u| {
            u.chapter_id == chapter
                && covered(s, u)
                && u.included
                && !u.heard_complete
                && ordinal(s, u) >= through
                && ordinal(s, u) < f.end
                && placement_current(s, u)
        }) {
            return Some(Next::Utterance(u.logical_utterance_id.clone()));
        }
        through = f.end;
    }
    if through < c.total {
        Some(Next::Gap(through))
    } else if !c.complete() {
        Some(Next::Gap(c.frontier()))
    } else {
        Some(Next::Complete)
    }
}
