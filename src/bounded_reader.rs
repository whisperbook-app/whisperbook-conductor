//! Bounded reader (`head`, `page`, `command_bounded`) for Contracts v2.0 (ADR 0026).
//!
//! - Zero-fsync `head()`: reads cached `cast_snapshot_ref` without writing to disk.
//! - O(page) `page_of()`: skips `offset` items BEFORE materializing/serializing and
//!   accumulates exact JCS byte length incrementally instead of O(k^2) re-canonicalization.
//! - Supports all 15 v2 collections including `bookmarks`, `identity_proposals`,
//!   `analysis_requests`, `analysis_ready`, `reading_blocks`, `candidate_bindings`.

use super::*;
use crate::artifact::{canonical, ARTIFACT_SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MIN_MAX_BYTES: usize = 4096;
pub const MAX_MAX_BYTES: usize = 131_072;
pub const MAX_PAGE_ITEMS: usize = 64;

const COLLECTIONS: [&str; 15] = [
    "chapters",
    "utterances",
    "readiness",
    "characters",
    "corrections",
    "events",
    "work",
    "fragments",
    "accepted_artifacts",
    "identity_proposals",
    "reading_blocks",
    "analysis_requests",
    "analysis_ready",
    "candidate_bindings",
    "bookmarks",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PageCursor {
    pub book_id: String,
    pub revision: u64,
    pub collection: String,
    pub chapter_id: Option<String>,
    pub offset: u64,
}

fn default_max_items() -> usize {
    MAX_PAGE_ITEMS
}

fn default_max_bytes() -> usize {
    MAX_MAX_BYTES
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    pub book_id: String,
    pub revision: u64,
    pub collection: String,
    #[serde(default)]
    pub chapter_id: Option<String>,
    #[serde(default)]
    pub cursor: Option<PageCursor>,
    #[serde(default)]
    pub anchor_logical_utterance_id: Option<String>,
    #[serde(default = "default_max_items")]
    pub max_items: usize,
    #[serde(default = "default_max_bytes")]
    pub max_bytes: usize,
}

impl Conductor {
    /// Bounded head read (zero disk writes, zero fsyncs).
    pub fn head(
        &self,
        book_id: &str,
        snapshot_versions: &[u64],
        max_bytes: usize,
    ) -> Result<Value> {
        if book_id.is_empty() {
            return Err(Error::domain(
                "invalid_command",
                "book_id must not be empty",
            ));
        }
        if snapshot_versions.is_empty() || !snapshot_versions.contains(&2) {
            return Err(Error::domain(
                "unsupported_version",
                "snapshot_versions must include version 2",
            ));
        }
        check_max_bytes(max_bytes)?;
        let out = self.with_state_readonly(book_id, |state, conn| {
            let head = head_of(state, conn, self.store.as_ref())?;
            checked(state, Ok(head))
        })?;
        check_budget(&out, max_bytes)?;
        Ok(out)
    }

    /// Bounded O(page) collection pagination.
    pub fn page(&self, query: PageQuery) -> Result<Value> {
        validate_page_query(&query)?;
        let out = self.with_state_readonly(&query.book_id, |state, conn| {
            let page = page_of(state, conn, &query, self.store.as_ref())?;
            checked(state, Ok(page))
        })?;
        check_budget(&out, query.max_bytes)?;
        Ok(out)
    }

    /// Bounded command execution returning a small `conductor.receipt_ref` envelope.
    pub fn command_bounded(&mut self, command: BookCommand, max_bytes: usize) -> Result<Value> {
        check_max_bytes(max_bytes)?;
        let (_, ack) = self.command_internal(command, Some(max_bytes))?;
        ack.ok_or_else(|| Error::domain("storage_invariant", "missing bounded receipt ack"))
    }
}

pub(super) fn receipt_ack(
    receipt: &CommandReceipt,
    store: &Store,
    max_bytes: usize,
) -> Result<Value> {
    let artifact = json!({
        "schema_id": "whisperbook.command_receipt",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "receipt": receipt,
    });
    let receipt_ref = store.write_json(&artifact)?;
    let mut ack = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "view_type": "conductor.receipt_ref",
        "command_id": receipt.command_id,
        "book_id": receipt.book_id,
        "accepted": receipt.accepted,
        "revision": receipt.revision,
        "event_cursor": receipt.event_cursor,
        "receipt_ref": receipt_ref,
    });
    if let Some(err) = &receipt.error {
        let mut bounded_err = err.clone();
        if let Some(msg) = bounded_err.get("message").and_then(Value::as_str) {
            if msg.len() > 512 {
                let mut end = 512;
                while end > 0 && !msg.is_char_boundary(end) {
                    end -= 1;
                }
                bounded_err["message"] = json!(&msg[..end]);
            }
        }
        ack["error"] = bounded_err;
    }
    check_budget(&ack, max_bytes)?;
    Ok(ack)
}

fn check_max_bytes(max_bytes: usize) -> Result<()> {
    if !(MIN_MAX_BYTES..=MAX_MAX_BYTES).contains(&max_bytes) {
        return Err(Error::domain(
            "invalid_command",
            format!("max_bytes must be within {MIN_MAX_BYTES}..={MAX_MAX_BYTES}"),
        ));
    }
    Ok(())
}

fn check_budget(value: &Value, max_bytes: usize) -> Result<()> {
    let len = canonical(value)?.len();
    if len > max_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            format!("response ({len} bytes) exceeds max_bytes ({max_bytes})"),
        ));
    }
    Ok(())
}

fn validate_page_query(q: &PageQuery) -> Result<()> {
    if q.book_id.is_empty() {
        return Err(Error::domain(
            "invalid_command",
            "book_id must not be empty",
        ));
    }
    if !COLLECTIONS.contains(&q.collection.as_str()) {
        return Err(Error::domain(
            "invalid_command",
            format!("unknown collection {}", q.collection),
        ));
    }
    if q.max_items == 0 || q.max_items > MAX_PAGE_ITEMS {
        return Err(Error::domain(
            "invalid_command",
            format!("max_items must be within 1..={MAX_PAGE_ITEMS}"),
        ));
    }
    check_max_bytes(q.max_bytes)?;
    if q.cursor.is_some() && q.anchor_logical_utterance_id.is_some() {
        return Err(Error::domain(
            "invalid_command",
            "cursor and anchor_logical_utterance_id are mutually exclusive",
        ));
    }
    if q.anchor_logical_utterance_id.is_some() && q.collection != "utterances" {
        return Err(Error::domain(
            "invalid_command",
            "anchor_logical_utterance_id is only valid for utterances",
        ));
    }
    if let Some(cursor) = &q.cursor {
        if cursor.book_id != q.book_id
            || cursor.collection != q.collection
            || cursor.chapter_id != q.chapter_id
        {
            return Err(Error::domain(
                "invalid_command",
                "cursor does not match page query parameters",
            ));
        }
    }
    Ok(())
}

/// Zero-fsync bounded head view of a v2 book.
fn head_of(s: &BookState, conn: &rusqlite::Connection, store: Option<&Store>) -> Result<Value> {
    // Use cached cast_snapshot_ref directly (zero disk writes, zero fsyncs!).
    let cast_ref = match &s.cast_snapshot_ref {
        Some(r) => r.clone(),
        None => crate::artifact::reference(&cast_snapshot(s))?,
    };
    let facts = s.reading_facts();
    let chapter_count = facts
        .as_ref()
        .and_then(|f| f.outline()["chapters"].as_array())
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let block_count = facts
        .as_ref()
        .and_then(|f| f.outline()["chapters"].as_array())
        .map(|chapters| {
            chapters
                .iter()
                .filter_map(|c| c["block_ids"].as_array().map(|a| a.len() as u64))
                .sum::<u64>()
        })
        .unwrap_or(0);
    let language = facts
        .as_ref()
        .and_then(|f| f.outline()["language"].as_str())
        .filter(|l| !l.is_empty())
        .unwrap_or("und")
        .to_owned();

    let covered_utterances = s
        .utterances
        .iter()
        .filter(|u| windows::covered(s, u))
        .count() as u64;
    let event_count: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM book_events WHERE book_id=?1",
            [&s.book_id],
            |r| r.get::<_, i64>(0),
        )?
        .max(0) as u64;
    let work_count = voice_work_order(s)?.len() as u64;
    let fragment_count = windows::fragments_for(s, None).len() as u64;
    let proposal_count = register::visible_proposals(s).len() as u64;
    let (analysis_req_count, analysis_ready_count) = match analysis_plan(s, store)? {
        Some((plan, _)) => (
            plan.pending(&s.analyses).count() as u64,
            plan.ready.len() as u64,
        ),
        None => (0, 0),
    };
    let char_count = s
        .characters
        .keys()
        .filter(|id| !register::NOT_CHARACTERS.contains(&id.as_str()))
        .count() as u64;
    let binding_count = cast_bindings(s).len() as u64;

    let mut playback_val = serde_json::to_value(&s.playback)?;
    let (can_play, finish_current) = playback_flags(s);
    playback_val["can_play"] = json!(can_play);
    playback_val["finish_current_utterance"] = json!(finish_current);

    let playback_locator = s.playback.logical_utterance_id.as_deref().and_then(|id| {
        for (offset, u) in s
            .utterances
            .iter()
            .filter(|u| windows::covered(s, u))
            .enumerate()
        {
            if u.logical_utterance_id == id {
                return Some(json!({
                    "chapter_id": u.chapter_id,
                    "ordinal": windows::ordinal(s, u),
                    "utterance_offset": offset as u64,
                }));
            }
        }
        None
    });

    let planning_locator = match onward(s) {
        Onward::Gap(chapter_id, ordinal) => Some(json!({
            "chapter_id": chapter_id,
            "ordinal": ordinal,
        })),
        Onward::Script(chapter_id) => Some(json!({
            "chapter_id": chapter_id,
            "ordinal": 0,
        })),
        _ => None,
    };

    let mut head = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "view_type": "conductor.book_head",
        "book_id": s.book_id,
        "revision": s.revision,
        "event_cursor": s.event_cursor,
        "compacted_through": s.compacted_through,
        "script_mode": "windowed",
        "source_snapshot": s.source_snapshot,
        "reading_book": s.reading_book,
        "cast_snapshot_ref": cast_ref,
        "profile": s.profile,
        "playback": playback_val,
        "conditions": s.conditions,
        "chapter_selection_mode": if s.chapter_selection.is_some() { "explicit" } else { "all" },
        "counts": {
            "chapters": chapter_count,
            "utterances": covered_utterances,
            "readiness": covered_utterances,
            "characters": char_count,
            "corrections": s.corrections.len() as u64,
            "events": event_count,
            "work": work_count,
            "fragments": fragment_count,
            "accepted_artifacts": s.accepted_artifacts.len() as u64,
            "identity_proposals": proposal_count,
            "reading_blocks": block_count,
            "analysis_requests": analysis_req_count,
            "analysis_ready": analysis_ready_count,
            "candidate_bindings": binding_count,
            "bookmarks": s.bookmarks.len() as u64,
        },
        "contiguous_ready_utterances": contiguous_ready_count(s),
        "language": language,
        "cast_revision": s.cast_revision,
        "playback_locator": playback_locator,
        "planning_locator": planning_locator,
    });
    if let Some(policy) = voice_policy(s)? {
        head["voice_language_policy"] = json!(policy);
    }
    if playback_ended(s) {
        head["playback_ended"] = json!(true);
    }
    if let Some(pron) = &s.pronunciations {
        head["pronunciations"] = json!(pron);
    }
    Ok(head)
}

fn page_reset(q: &PageQuery, revision: u64, reason: &str, runnable: Option<bool>) -> Value {
    let mut out = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "view_type": "conductor.book_page",
        "book_id": q.book_id,
        "revision": revision,
        "collection": q.collection,
        "chapter_id": q.chapter_id,
        "items": [],
        "next_cursor": Value::Null,
        "has_more": false,
        "reset_required": true,
        "reset_reason": reason,
    });
    if let Some(r) = runnable {
        out["runnable"] = json!(r);
    }
    out
}

/// O(page) pagination: skips `offset` BEFORE constructing JSON items and tracks exact JCS
/// byte budget incrementally without quadratic cloning/re-canonicalizing.
fn page_of(
    s: &BookState,
    conn: &rusqlite::Connection,
    q: &PageQuery,
    store: Option<&Store>,
) -> Result<Value> {
    let runnable = (q.collection == "work").then(|| {
        s.conditions["thermal_state"] != "critical" && s.conditions["background_allowed"] == true
    });

    let requested_rev = q.cursor.as_ref().map(|c| c.revision).unwrap_or(q.revision);
    if requested_rev != s.revision {
        return Ok(page_reset(q, s.revision, "revision_changed", runnable));
    }

    // Resolve start offset (cursor or anchor).
    let (offset, resolved_cursor) = if let Some(anchor_id) = &q.anchor_logical_utterance_id {
        let pos = s
            .utterances
            .iter()
            .filter(|u| {
                windows::covered(s, u)
                    && q.chapter_id
                        .as_deref()
                        .is_none_or(|cid| u.chapter_id == cid)
            })
            .position(|u| u.logical_utterance_id == *anchor_id);
        let Some(pos) = pos else {
            return Ok(page_reset(q, s.revision, "anchor_missing", runnable));
        };
        let off = pos as u64;
        (
            off,
            Some(PageCursor {
                book_id: s.book_id.clone(),
                revision: s.revision,
                collection: q.collection.clone(),
                chapter_id: q.chapter_id.clone(),
                offset: off,
            }),
        )
    } else {
        (q.cursor.as_ref().map(|c| c.offset).unwrap_or(0), None)
    };

    // Events use cursor-based semantics in SQLite.
    if q.collection == "events" {
        if offset > 0 && offset < s.compacted_through {
            return Ok(page_reset(q, s.revision, "events_compacted", runnable));
        }
        let total: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM book_events WHERE book_id=?1",
                [&s.book_id],
                |r| r.get::<_, i64>(0),
            )?
            .max(0) as u64;
        if offset > total {
            return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
        }
        let mut stmt = conn.prepare(
            "SELECT event FROM book_events WHERE book_id=?1 ORDER BY cursor LIMIT ?2 OFFSET ?3",
        )?;
        let limit = (q.max_items + 1) as i64;
        let rows = stmt
            .query_map(params![s.book_id, limit, offset as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut candidates = Vec::with_capacity(rows.len());
        for raw in rows {
            let mut ev: BookEvent = serde_json::from_str(&raw)?;
            expand_stored(&mut ev.payload, s)?;
            candidates.push(serde_json::to_value(ev)?);
        }
        return finish_page(s, q, offset, total, candidates, runnable, resolved_cursor);
    }

    let skip = offset as usize;
    let take_limit = q.max_items + 1;
    let (total, candidates): (u64, Vec<Value>) = match q.collection.as_str() {
        "chapters" => {
            let raw_chapters: Vec<Value> = s
                .reading_facts()
                .and_then(|f| f.outline()["chapters"].as_array().cloned())
                .unwrap_or_default();
            let filtered: Vec<&Value> = raw_chapters
                .iter()
                .filter(|c| {
                    q.chapter_id
                        .as_deref()
                        .is_none_or(|cid| c["chapter_id"] == cid)
                })
                .collect();
            let total = filtered.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let mut items = Vec::new();
            for c in filtered.into_iter().skip(skip).take(take_limit) {
                let cid = field_str(c, "chapter_id")?;
                let title = c["title"].as_str().unwrap_or_default();
                let block_count = c["block_ids"]
                    .as_array()
                    .map(|a| a.len() as u64)
                    .unwrap_or(0);
                let selected = chapter_selected(s, cid);
                let cov = windows::coverage_for(s, cid);
                let ready = cov["complete"] == true
                    && s.utterances
                        .iter()
                        .filter(|u| u.chapter_id == cid && windows::covered(s, u) && u.included)
                        .all(|u| {
                            placement_current(s, u)
                                && u.adopted_take
                                    .as_ref()
                                    .is_some_and(|t| t.wanted_key == u.wanted_key)
                        });
                items.push(json!({
                    "chapter_id": cid,
                    "title": title,
                    "block_count": block_count,
                    "selected": selected,
                    "coverage": cov,
                    "ready": ready,
                }));
            }
            (total, items)
        }
        "utterances" => {
            let matching: Vec<&Utterance> = s
                .utterances
                .iter()
                .filter(|u| {
                    windows::covered(s, u)
                        && q.chapter_id
                            .as_deref()
                            .is_none_or(|cid| u.chapter_id == cid)
                })
                .collect();
            let total = matching.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let mut items = Vec::new();
            for u in matching.into_iter().skip(skip).take(take_limit) {
                let script = windows::effective(s, u)?;
                let ord = windows::ordinal(s, u);
                items.push(json!({
                    "utterance": u,
                    "script": script,
                    "ordinal": ord,
                }));
            }
            (total, items)
        }
        "readiness" => {
            let matching: Vec<&Utterance> = s
                .utterances
                .iter()
                .filter(|u| {
                    windows::covered(s, u)
                        && q.chapter_id
                            .as_deref()
                            .is_none_or(|cid| u.chapter_id == cid)
                })
                .collect();
            let total = matching.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = matching
                .into_iter()
                .skip(skip)
                .take(take_limit)
                .map(|u| utterance_readiness(s, u))
                .collect();
            (total, items)
        }
        "characters" => {
            let chars: Vec<(&String, &Character)> = s
                .characters
                .iter()
                .filter(|(id, _)| !register::NOT_CHARACTERS.contains(&id.as_str()))
                .collect();
            let total = chars.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = chars
                .into_iter()
                .skip(skip)
                .take(take_limit)
                .map(|(id, c)| json!({"logical_character_id": id, "character": c}))
                .collect();
            (total, items)
        }
        "corrections" => {
            let total = s.corrections.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = s
                .corrections
                .iter()
                .skip(skip)
                .take(take_limit)
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            (total, items)
        }
        "work" => {
            let policy = voice_policy(s)?;
            let ordered = if policy.as_ref().is_some_and(|p| p.blocks_voice_work()) {
                vec![]
            } else {
                voice_work_order(s)?
                    .into_iter()
                    .filter(|w| {
                        q.chapter_id
                            .as_deref()
                            .is_none_or(|cid| s.utterances[w.index].chapter_id == cid)
                    })
                    .collect::<Vec<_>>()
            };
            let total = ordered.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let use_render = s
                .voice_capabilities
                .as_ref()
                .is_some_and(|caps| crate::language::supports_voice_render(caps, &s.profile));
            let mut items = Vec::new();
            for w in ordered.into_iter().skip(skip).take(take_limit) {
                items.push(voice_work_item(s, w.priority, w.index, use_render)?);
            }
            (total, items)
        }
        "fragments" => {
            let frags = windows::fragments_for(s, q.chapter_id.as_deref());
            let total = frags.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = frags
                .into_iter()
                .skip(skip)
                .take(take_limit)
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            (total, items)
        }
        "accepted_artifacts" => {
            let total = s.accepted_artifacts.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = s
                .accepted_artifacts
                .iter()
                .skip(skip)
                .take(take_limit)
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            (total, items)
        }
        "identity_proposals" => {
            let proposals = register::visible_proposals(s);
            let total = proposals.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = proposals.into_iter().skip(skip).take(take_limit).collect();
            (total, items)
        }
        "reading_blocks" => {
            let Some(reading) = s.reading_tree() else {
                if offset > 0 {
                    return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
                }
                return finish_page(s, q, 0, 0, vec![], runnable, resolved_cursor);
            };
            let mut pairs: Vec<(&str, &str)> = Vec::new();
            for c in arr(&reading, "chapters")? {
                let cid = field_str(c, "chapter_id")?;
                if q.chapter_id.as_deref().is_some_and(|want| want != cid) {
                    continue;
                }
                for b in arr(c, "block_ids")? {
                    if let Some(bid) = b.as_str() {
                        pairs.push((cid, bid));
                    }
                }
            }
            let total = pairs.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let selected_pairs: Vec<(&str, &str)> =
                pairs.into_iter().skip(skip).take(take_limit).collect();
            let wanted_blocks: std::collections::HashSet<&str> =
                selected_pairs.iter().map(|(_, bid)| *bid).collect();
            let mut block_map: HashMap<&str, &Value> = HashMap::with_capacity(wanted_blocks.len());
            for b in arr(&reading, "blocks")? {
                if let Some(id) = b["block_id"].as_str() {
                    if wanted_blocks.contains(id) {
                        block_map.insert(id, b);
                    }
                }
            }
            let mut smap: HashMap<&str, Vec<&Value>> = HashMap::new();
            for m in arr(&reading, "source_map")? {
                if let Some(id) = m["block_id"].as_str() {
                    if wanted_blocks.contains(id) {
                        smap.entry(id).or_default().push(m);
                    }
                }
            }
            let mut items = Vec::with_capacity(selected_pairs.len());
            for (cid, bid) in selected_pairs {
                let block = block_map
                    .get(bid)
                    .ok_or_else(|| Error::domain("invalid_artifact", "missing reading block"))?;
                let maps = smap.get(bid).cloned().unwrap_or_default();
                items.push(json!({
                    "chapter_id": cid,
                    "block": block,
                    "source_map": maps,
                }));
            }
            (total, items)
        }
        "analysis_requests" => {
            let Some(view) = AnalysisView::of(s, store)? else {
                if offset > 0 {
                    return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
                }
                return finish_page(s, q, 0, 0, vec![], runnable, resolved_cursor);
            };
            let pending: Vec<_> = view
                .plan
                .pending(&s.analyses)
                .filter(|r| {
                    q.chapter_id
                        .as_deref()
                        .is_none_or(|cid| r.chapter_id.as_deref() == Some(cid))
                })
                .collect();
            let total = pending.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let mut items = Vec::new();
            for item in pending.into_iter().skip(skip).take(take_limit) {
                items.push(serde_json::to_value(view.request(item, store)?)?);
            }
            (total, items)
        }
        "analysis_ready" => {
            let Some(view) = AnalysisView::of(s, store)? else {
                if offset > 0 {
                    return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
                }
                return finish_page(s, q, 0, 0, vec![], runnable, resolved_cursor);
            };
            let ready: Vec<_> = view
                .plan
                .ready
                .iter()
                .filter(|r| {
                    q.chapter_id
                        .as_deref()
                        .is_none_or(|cid| r.chapter_id == cid)
                })
                .collect();
            let total = ready.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = ready
                .into_iter()
                .skip(skip)
                .take(take_limit)
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            (total, items)
        }
        "candidate_bindings" => {
            let bindings = cast_bindings(s);
            let total = bindings.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = bindings.into_iter().skip(skip).take(take_limit).collect();
            (total, items)
        }
        "bookmarks" => {
            let total = s.bookmarks.len() as u64;
            if offset > total {
                return Ok(page_reset(q, s.revision, "cursor_ahead", runnable));
            }
            let items = s
                .bookmarks
                .iter()
                .skip(skip)
                .take(take_limit)
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            (total, items)
        }
        _ => unreachable!("validated above"),
    };

    finish_page(s, q, offset, total, candidates, runnable, resolved_cursor)
}

/// Assemble the bounded page response in O(page) time using incremental JCS byte accounting.
fn finish_page(
    s: &BookState,
    q: &PageQuery,
    offset: u64,
    total: u64,
    candidates: Vec<Value>,
    runnable: Option<bool>,
    resolved_cursor: Option<PageCursor>,
) -> Result<Value> {
    // Compute exact envelope overhead with worst-case non-null next_cursor once.
    let probe_next = PageCursor {
        book_id: s.book_id.clone(),
        revision: s.revision,
        collection: q.collection.clone(),
        chapter_id: q.chapter_id.clone(),
        offset: total,
    };
    let mut probe = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "view_type": "conductor.book_page",
        "book_id": s.book_id,
        "revision": s.revision,
        "collection": q.collection,
        "chapter_id": q.chapter_id,
        "items": [],
        "next_cursor": probe_next,
        "has_more": true,
        "reset_required": false,
        "reset_reason": Value::Null,
    });
    if let Some(r) = runnable {
        probe["runnable"] = json!(r);
    }
    if let Some(rc) = &resolved_cursor {
        probe["resolved_cursor"] = json!(rc);
    }
    let base_bytes = canonical(&probe)?.len();
    if base_bytes > q.max_bytes {
        return Err(Error::domain(
            "resource_exhausted",
            "page envelope exceeds max_bytes",
        ));
    }

    let mut chosen = Vec::new();
    let mut running = base_bytes;
    let take_max = q.max_items.min(candidates.len());
    for item in candidates.into_iter().take(take_max) {
        let item_len = canonical(&item)?.len();
        let added = if chosen.is_empty() {
            item_len
        } else {
            item_len + 1
        };
        if running + added > q.max_bytes {
            if chosen.is_empty() {
                return Err(Error::domain(
                    "resource_exhausted",
                    "single page item exceeds max_bytes",
                ));
            }
            break;
        }
        running += added;
        chosen.push(item);
    }

    let next_offset = offset + chosen.len() as u64;
    let has_more = next_offset < total;
    let next_cursor = has_more.then(|| PageCursor {
        book_id: s.book_id.clone(),
        revision: s.revision,
        collection: q.collection.clone(),
        chapter_id: q.chapter_id.clone(),
        offset: next_offset,
    });

    let mut out = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "view_type": "conductor.book_page",
        "book_id": s.book_id,
        "revision": s.revision,
        "collection": q.collection,
        "chapter_id": q.chapter_id,
        "items": chosen,
        "next_cursor": next_cursor,
        "has_more": has_more,
        "reset_required": false,
        "reset_reason": Value::Null,
    });
    if let Some(r) = runnable {
        out["runnable"] = json!(r);
    }
    if let Some(rc) = resolved_cursor {
        out["resolved_cursor"] = json!(rc);
    }
    Ok(out)
}
