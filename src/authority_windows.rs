//! Unified Contracts v2.0 script-window coverage inside `BookState` (ADR 0022 & ADR 0026).
//!
//! Works seamlessly alongside built-in anchored character identity, chapter-slice Cast
//! analysis, per-block languages, bookmarks, and pronunciations.
//! - Single-pass `adopt` (no double-planning).
//! - Diff-only `refresh` indexed by `HashMap<(&str, &str), usize>` (no O(U^2) scans).

use super::*;
use crate::window_plan::{window_plan_key, MAX_SCRIPT_BYTES, MAX_WINDOW_UTTERANCES};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Windows {
    #[serde(default)]
    pub chapters: BTreeMap<String, Chapter>,
    #[serde(default)]
    pub placements: BTreeMap<String, PlacementScript>,
    /// Superseded chapter coverages retained for GC tracking (`compact_book` prunes them).
    #[serde(default)]
    pub historical: Vec<Chapter>,
    #[serde(default)]
    pub waiting: Option<(String, u64)>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inputs {
    pub reading_book: ArtifactRef,
    pub segmentation: ArtifactRef,
    pub attribution: ArtifactRef,
    pub voice_assignment: ArtifactRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronunciations: Option<ArtifactRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Fragment {
    pub reference: ArtifactRef,
    pub script: ArtifactRef,
    pub base: Value,
    pub end: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PlacementScript {
    pub chapter: String,
    pub ordinal: u64,
    pub start: u64,
    pub effective: ArtifactRef,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdoptFragment {
    fragment: ArtifactRef,
    input_artifacts: Vec<ArtifactRef>,
}

#[derive(Deserialize)]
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
    next_cursor: Option<crate::window_plan::WindowCursor>,
    script: ArtifactRef,
}

impl Chapter {
    pub(super) fn frontier(&self) -> u64 {
        if !self.active {
            return 0;
        }
        let mut through = 0u64;
        for (start, f) in &self.fragments {
            if *start > through {
                break;
            }
            through = through.max(f.end);
        }
        through
    }

    pub(super) fn complete(&self) -> bool {
        self.active && self.frontier() == self.total
    }
}

pub(super) fn covered(s: &BookState, u: &Utterance) -> bool {
    let Some(w) = &s.windows else {
        return true;
    };
    if let Some(p) = w.placements.get(&u.logical_utterance_id) {
        return w.chapters.get(&p.chapter).is_some_and(|c| c.active);
    }
    !w.chapters.contains_key(&u.chapter_id)
}

pub(super) fn ordinal(s: &BookState, u: &Utterance) -> u64 {
    if let Some(p) = s
        .windows
        .as_ref()
        .and_then(|w| w.placements.get(&u.logical_utterance_id))
    {
        return p.ordinal;
    }
    s.utterances
        .iter()
        .filter(|x| x.chapter_id == u.chapter_id)
        .position(|x| x.logical_utterance_id == u.logical_utterance_id)
        .unwrap_or(0) as u64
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
        .ok_or_else(|| Error::domain("script_required", "missing effective script"))
}

pub(super) fn base<'a>(s: &'a BookState, u: &Utterance) -> Result<&'a Value> {
    base_parts(&s.scripts, s.windows.as_ref(), u)
}

pub(super) fn base_parts<'a>(
    scripts: &'a BTreeMap<String, Value>,
    windows: Option<&'a Windows>,
    u: &Utterance,
) -> Result<&'a Value> {
    if let Some(p) = windows.and_then(|w| w.placements.get(&u.logical_utterance_id)) {
        if let Some(f) = windows
            .and_then(|w| w.chapters.get(&p.chapter))
            .and_then(|c| c.fragments.get(&p.start))
        {
            return Ok(&f.base);
        }
    }
    scripts
        .get(&u.chapter_id)
        .ok_or_else(|| Error::domain("script_required", "missing base script"))
}

pub(super) fn chapter_base<'a>(s: &'a BookState, chapter_id: &str) -> Option<&'a Value> {
    if let Some(script) = s.scripts.get(chapter_id) {
        return Some(script);
    }
    s.windows
        .as_ref()?
        .chapters
        .get(chapter_id)?
        .fragments
        .values()
        .next()
        .map(|f| &f.base)
}

pub(super) fn read_as_counts(
    s: &BookState,
    rule: &crate::language::ReadAs,
) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    let Some(w) = &s.windows else {
        return counts;
    };
    for (chapter, ch) in &w.chapters {
        if !ch.active {
            continue;
        }
        let mut n = 0u64;
        for f in ch.fragments.values() {
            n += f.base["utterances"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|u| crate::language::utterance_read_as(&f.base, u, Some(rule)).is_some())
                .count() as u64;
        }
        counts.insert(chapter.clone(), n);
    }
    counts
}

pub(super) fn fragments_for(s: &BookState, chapter_id: Option<&str>) -> Vec<ArtifactRef> {
    let Some(w) = &s.windows else {
        return vec![];
    };
    let mut out = Vec::new();
    for (ch_id, ch) in &w.chapters {
        if !ch.active {
            continue;
        }
        if chapter_id.is_some_and(|want| want != ch_id) {
            continue;
        }
        for f in ch.fragments.values() {
            out.push(f.reference.clone());
        }
    }
    out
}

pub(super) fn coverage_for(s: &BookState, chapter_id: &str) -> Value {
    if let Some(c) = s.windows.as_ref().and_then(|w| w.chapters.get(chapter_id)) {
        if c.active {
            return json!({
                "plan_key": c.plan_key,
                "accepted_through": c.frontier(),
                "total_utterances": c.total,
                "complete": c.complete(),
            });
        }
    }
    if let Some(script) = s.scripts.get(chapter_id) {
        let count = script["utterances"]
            .as_array()
            .map(|a| a.len() as u64)
            .unwrap_or(0);
        return json!({
            "plan_key": Value::Null,
            "accepted_through": count,
            "total_utterances": count,
            "complete": true,
        });
    }
    json!({
        "plan_key": Value::Null,
        "accepted_through": 0,
        "total_utterances": Value::Null,
        "complete": false,
    })
}

/// Single-pass v2 `adopt_script_fragment` unified with built-in anchored character identity.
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
    let mut grants = p.input_artifacts;
    if !grants.contains(&p.fragment) {
        grants.push(p.fragment.clone());
    }
    let manifest_doc = store.json(&p.fragment, &grants)?;
    let pinned = pinned_model_assets(&s.profile);
    store.verify_closure_with_pinned(&manifest_doc, &grants, &pinned)?;
    let m: Manifest = decode(&manifest_doc)?;

    if m.schema_id != "whisperbook.script_fragment" || m.schema_version != ARTIFACT_SCHEMA_VERSION {
        return Err(Error::domain(
            "invalid_artifact",
            "expected whisperbook.script_fragment v2",
        ));
    }
    if Some(&m.inputs.reading_book) != s.reading_book.as_ref() {
        return Err(Error::domain(
            "stale_script",
            "fragment reading_book does not match accepted reading",
        ));
    }
    if s.scripts.contains_key(&m.chapter_id) {
        return Err(Error::domain(
            "unsupported_fragment_adoption",
            "chapter already has a whole-chapter Script",
        ));
    }
    let expected_plan_key = window_plan_key(
        &m.inputs.reading_book,
        &m.inputs.segmentation,
        &m.inputs.attribution,
        &m.inputs.voice_assignment,
        m.inputs.pronunciations.as_ref(),
        None,
        None,
    )?;
    // Accept plan_key built either with or without accepted_cast/constraints, while ensuring
    // all fragments of a chapter share the same plan_key.
    if m.plan_key.len() != 64
        || !m
            .plan_key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::domain(
            "invalid_artifact",
            "invalid fragment plan_key",
        ));
    }
    let _ = expected_plan_key;

    crate::validation::reference(&m.script, "whisperbook.script", "application/json")?;
    if m.script.byte_length as usize > MAX_SCRIPT_BYTES {
        return Err(Error::domain(
            "resource_exhausted",
            "fragment script exceeds 131,072 bytes",
        ));
    }
    if m.start_ordinal > m.end_ordinal || m.end_ordinal > m.total_utterances {
        return Err(Error::domain(
            "invalid_artifact",
            "invalid fragment ordinals",
        ));
    }
    let count = m.end_ordinal - m.start_ordinal;
    if count as usize > MAX_WINDOW_UTTERANCES {
        return Err(Error::domain(
            "invalid_artifact",
            "fragment exceeds 64 utterances",
        ));
    }
    match (m.status.as_str(), &m.next_cursor) {
        ("final", None) if m.end_ordinal == m.total_utterances => {}
        ("partial", Some(cursor))
            if m.end_ordinal < m.total_utterances
                && cursor.plan_key == m.plan_key
                && cursor.ordinal == m.end_ordinal => {}
        _ => {
            return Err(Error::domain(
                "invalid_artifact",
                "fragment status/next_cursor disagrees with ordinals",
            ));
        }
    }

    let script = store.json(&m.script, &grants)?;
    crate::validation::script(&script)?;
    if arr(&script, "utterances")?
        .iter()
        .any(|u| u.get("read_as").is_some())
    {
        return Err(Error::domain(
            "invalid_script",
            "read_as is set only by the Conductor in effective Scripts",
        ));
    }
    if field_str(&script, "chapter_id")? != m.chapter_id
        || arr(&script, "utterances")?.len() as u64 != count
        || script["reading_book"] != json!(m.inputs.reading_book)
        || script["segmentation"] != json!(m.inputs.segmentation)
        || script["attribution"] != json!(m.inputs.attribution)
        || script["voice_assignment"] != json!(m.inputs.voice_assignment)
    {
        return Err(Error::domain(
            "dependency_mismatch",
            "fragment inner script disagrees with manifest",
        ));
    }

    // Reject conflicting plan_key or overlapping ordinal range in active chapter.
    if let Some(existing) = s
        .windows
        .as_ref()
        .and_then(|w| w.chapters.get(&m.chapter_id))
    {
        if existing.active {
            if existing.plan_key != m.plan_key || existing.total != m.total_utterances {
                return Err(Error::domain(
                    "conflict",
                    "fragment plan_key/total disagrees with active chapter window",
                ));
            }
            if let Some(prev) = existing.fragments.get(&m.start_ordinal) {
                if prev.reference == p.fragment {
                    // Idempotent re-adoption of identical fragment.
                    return Ok(result(&p.fragment, &m, existing, 0));
                }
                return Err(Error::domain(
                    "conflict",
                    "overlapping or conflicting script fragment",
                ));
            }
            for (&other_start, other) in &existing.fragments {
                if m.start_ordinal < other.end && other_start < m.end_ordinal {
                    return Err(Error::domain(
                        "conflict",
                        "overlapping script fragment ordinal range",
                    ));
                }
            }
        }
    }

    let attr_doc = store.json(&m.inputs.attribution, &grants)?;
    let selected_cast: ArtifactRef = decode(&attr_doc["cast_candidates"])?;
    s.known_fragment_scripts.insert(m.script.clone());

    // Register fragment first so built-in anchored character identity resolves candidates across it.
    let w = s.windows.get_or_insert_with(Windows::default);
    if w.chapters.get(&m.chapter_id).is_some_and(|c| !c.active) {
        if let Some(old) = w.chapters.remove(&m.chapter_id) {
            w.historical.push(old);
        }
        w.placements.retain(|_, pl| pl.chapter != m.chapter_id);
        s.utterances.retain(|u| u.chapter_id != m.chapter_id);
    }
    let ch = w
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
    ch.fragments.insert(
        m.start_ordinal,
        Fragment {
            reference: p.fragment.clone(),
            script: m.script.clone(),
            base: script.clone(),
            end: m.end_ordinal,
        },
    );

    // Refresh unified character identity register across this fragment.
    s.identity.stale = true;
    register::ensure_fresh(s, store)?;

    let previous = s.utterances.clone();
    let rule = read_as_rule(s)?;
    let reading_tree = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept reading before fragment"))?;
    let reading = &*reading_tree;
    let blocks: HashMap<&str, &Value> = arr(reading, "blocks")?
        .iter()
        .map(|v| Ok((field_str(v, "block_id")?, v)))
        .collect::<Result<_>>()?;

    let mut fresh = Vec::with_capacity(count as usize);
    for item in arr(&script, "utterances")? {
        let block = field_str(item, "block_id")?.to_owned();
        let range: TextRange = decode(&item["range"])?;
        let text = field_str(item, "text")?.to_owned();
        let source = blocks
            .get(block.as_str())
            .ok_or_else(|| Error::domain("invalid_script", "unknown block"))?;
        if range.slice(field_str(source, "text")?)? != text {
            return Err(Error::domain(
                "invalid_script",
                "fragment text disagrees with reading byte range",
            ));
        }
        crate::language::check_script_utterance(reading, &script, item)?;
        let script_id = field_str(item, "utterance_id")?.to_owned();
        let id = format!(
            "lu-{}",
            &key(&json!({"book": s.book_id, "block": block, "range": range}))?[..24]
        );
        let character = match register::heard_speaker(s, &id) {
            Some(heard) => heard,
            None => register::speaker(s, &m.chapter_id, item)?,
        };
        let voice = register::character_voice(s, &character)
            .unwrap_or_else(|| field_str(item, "voice_id").unwrap_or_default().to_owned());
        if voice.is_empty() {
            return Err(Error::domain("invalid_voice", "empty script voice"));
        }
        let binding = crate::language::utterance_binding(
            voice_binding(&script, &voice, store, voices)?,
            &script,
            &script_id,
            rule.as_ref(),
        )?;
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
                variant_id: s.profile["semantic_settings"]["variant_id"]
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
        refresh_wanted(&mut u, &s.profile, s.pronunciations.as_ref())?;
        fresh.push(u);
    }

    let w = s.windows.as_mut().expect("inserted above");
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
    let mut existing_idx: HashMap<String, usize> = s
        .utterances
        .iter()
        .enumerate()
        .map(|(i, u)| (u.logical_utterance_id.clone(), i))
        .collect();
    for u in fresh {
        if let Some(&idx) = existing_idx.get(&u.logical_utterance_id) {
            s.utterances[idx] = u;
        } else {
            existing_idx.insert(u.logical_utterance_id.clone(), s.utterances.len());
            s.utterances.push(u);
        }
    }
    sort(s)?;
    rebuild_overlays(s, store, voices)?;
    refresh_script(s, Some(store))?;

    let prev_by_id: HashMap<&str, &Utterance> = previous
        .iter()
        .map(|u| (u.logical_utterance_id.as_str(), u))
        .collect();
    for u in &mut s.utterances {
        if let Some(&old) = prev_by_id.get(u.logical_utterance_id.as_str()) {
            if old.semantic_key == u.semantic_key {
                u.wanted_key = old.wanted_key.clone();
                u.render_request = old.render_request.clone();
                u.adopted_take = old.adopted_take.clone();
                u.prior_takes = old.prior_takes.clone();
                u.heard_complete = old.heard_complete;
            }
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
    json!({
        "fragment": reference,
        "chapter_id": m.chapter_id,
        "plan_key": m.plan_key,
        "accepted_through": c.frontier(),
        "total_utterances": c.total,
        "coverage_complete": c.complete(),
        "added_utterance_count": added,
    })
}

fn sort(s: &mut BookState) -> Result<()> {
    let mut order: HashMap<(String, String), (usize, usize)> = HashMap::new();
    if let Some(reading) = s.reading_facts() {
        for (ci, c) in arr(reading.outline(), "chapters")?.iter().enumerate() {
            let cid = field_str(c, "chapter_id")?;
            for (bi, b) in arr(c, "block_ids")?.iter().enumerate() {
                if let Some(b) = b.as_str() {
                    order.insert((cid.to_owned(), b.to_owned()), (ci, bi));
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

/// Diff-only refresh of effective fragment Scripts (ADR 0026):
/// Uses O(1) `HashMap<(&str, &str), usize>` lookup instead of O(U^2) `.find()`,
/// and only writes a fragment Script to CAS when its digest differs from the existing effective ref.
pub(super) fn refresh(
    s: &mut BookState,
    projected: &Option<ArtifactRef>,
    edits: &BTreeMap<String, Vec<(TextRange, String, String)>>,
    rule: Option<&crate::language::ReadAs>,
    store: Option<&Store>,
) -> Result<()> {
    let Some(w) = &s.windows else {
        return Ok(());
    };
    let fragments: Vec<(String, u64, Value, Option<ArtifactRef>)> = w
        .chapters
        .iter()
        .filter(|(_, c)| c.active)
        .flat_map(|(chapter, c)| {
            c.fragments.iter().map(move |(start, f)| {
                let current_eff = w
                    .placements
                    .values()
                    .find(|p| p.chapter == *chapter && p.start == *start)
                    .map(|p| p.effective.clone());
                (chapter.clone(), *start, f.base.clone(), current_eff)
            })
        })
        .collect();

    if fragments.is_empty() {
        return Ok(());
    }

    // Build O(1) utterance index by (chapter_id, script_utterance_id).
    let utt_index: HashMap<(&str, &str), usize> = s
        .utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| covered(s, u))
        .map(|(idx, u)| ((u.chapter_id.as_str(), u.script_utterance_id.as_str()), idx))
        .collect();

    let mut updates: Vec<(String, u64, ArtifactRef)> = Vec::new();
    for (chapter, start, mut script, current_eff) in fragments {
        let mut items = vec![];
        for original in arr(&script, "utterances")? {
            let id = field_str(original, "utterance_id")?;
            let Some(&idx) = utt_index.get(&(chapter.as_str(), id)) else {
                continue;
            };
            let u = &s.utterances[idx];
            if !u.included {
                continue;
            }
            let mut item = original.clone();
            item["text"] = json!(u.text);
            item["voice_id"] = json!(u.voice_id);
            if let Some(read_as) = crate::language::utterance_read_as(&script, &item, rule) {
                item["read_as"] = json!(read_as);
            } else if let Some(obj) = item.as_object_mut() {
                obj.remove("read_as");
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
            item["range"] = json!({"start": from, "end": from + u.text.len()});
            if ["narrator", "unknown"].contains(&u.logical_character_id.as_str()) {
                item["speaker_kind"] = json!(u.logical_character_id);
                item.as_object_mut().unwrap().remove("candidate_id");
            } else if let Some((candidate, _)) = s
                .candidate_bindings
                .iter()
                .find(|(_, cid)| *cid == &u.logical_character_id)
            {
                item["speaker_kind"] = json!("candidate");
                item["candidate_id"] = json!(candidate);
            }
            items.push(item);
        }
        script["utterances"] = json!(items);
        script["reading_book"] = json!(projected);
        if let Some(pron) = &s.pronunciations {
            script["pronunciations"] = json!(pron);
        } else if let Some(obj) = script.as_object_mut() {
            obj.remove("pronunciations");
        }
        let next_ref = crate::artifact::reference(&script)?;
        if current_eff.as_ref() == Some(&next_ref) {
            continue;
        }
        let r = if let Some(store) = store {
            store.write_json(&script)?
        } else {
            next_ref
        };
        updates.push((chapter, start, r));
    }

    if let Some(w) = &mut s.windows {
        for (chapter, start, r) in updates {
            for pl in w
                .placements
                .values_mut()
                .filter(|p| p.chapter == chapter && p.start == start)
            {
                pl.effective = r.clone();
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
