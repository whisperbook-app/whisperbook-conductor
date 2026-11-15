//! Bounded wire projections. Native durable state is still loaded as one book;
//! output collections are assembled one row at a time rather than sliced from
//! a complete snapshot, work response, or event history.
use super::*;
use crate::artifact::canonical;
use std::io::Write;
const MAX_BYTES: usize = 131072;
fn default_bytes() -> usize {
    MAX_BYTES
}
fn default_items() -> usize {
    64
}
const COLLECTIONS: [&str; 14] = [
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
];
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageCursor {
    pub book_id: String,
    pub revision: u64,
    pub collection: String,
    pub chapter_id: Option<String>,
    pub offset: u64,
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
    #[serde(
        default,
        deserialize_with = "present_anchor",
        skip_serializing_if = "Option::is_none"
    )]
    pub anchor_logical_utterance_id: Option<String>,
    #[serde(default = "default_items")]
    pub max_items: usize,
    #[serde(default = "default_bytes")]
    pub max_bytes: usize,
}
fn present_anchor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}
pub(super) fn budget(max: usize) -> Result<()> {
    if !(4096..=MAX_BYTES).contains(&max) {
        Err(Error::domain(
            "invalid_budget",
            "max_bytes must be 4096..131072",
        ))
    } else {
        Ok(())
    }
}
pub(super) fn fits(value: &Value, max: usize) -> Result<bool> {
    Ok(canonical(&json!({"ok":true,"result":value}))?.len() <= max)
}
fn enforce(value: Value, max: usize) -> Result<Value> {
    if fits(&value, max)? {
        Ok(value)
    } else {
        Err(Error::domain(
            "resource_exhausted",
            "bounded success response exceeds byte budget",
        ))
    }
}
fn runnable(s: &BookState) -> bool {
    s.conditions["thermal_state"] != "critical" && s.conditions["background_allowed"] == true
}
fn readiness(s: &BookState, u: &Utterance) -> Value {
    let take = u
        .adopted_take
        .as_ref()
        .filter(|t| t.wanted_key == u.wanted_key && placement_current(s, u));
    json!({"logical_utterance_id":u.logical_utterance_id,"status":if !u.included{"skipped"}else if take.is_some(){"ready"}else{"missing_audio"},"timing_ready":take.is_some_and(|t|t.timing.is_some()),"heard_complete":u.heard_complete,"wanted_key":u.wanted_key,"placement_epoch":u.placement_epoch})
}
fn work_indices(s: &BookState, chapter: Option<&str>) -> Result<Vec<(u64, usize)>> {
    let scope: Scope = decode(&s.requested_scope)?;
    let current = s.playback.logical_utterance_id.as_ref();
    let current_index = current
        .and_then(|id| {
            s.utterances
                .iter()
                .position(|u| &u.logical_utterance_id == id)
        })
        .unwrap_or(0);
    let mut out = vec![];
    for (i, u) in s.utterances.iter().enumerate() {
        if chapter.is_some_and(|id| id != u.chapter_id)
            || !u.included
            || !placement_current(s, u)
            || u.adopted_take
                .as_ref()
                .is_some_and(|t| t.wanted_key == u.wanted_key)
            || (!scope.utterance_ids.is_empty()
                && !scope.utterance_ids.contains(&u.logical_utterance_id))
            || (!scope.chapter_ids.is_empty() && !scope.chapter_ids.contains(&u.chapter_id))
            || (current == Some(&u.logical_utterance_id) && s.playback.active_take.is_some())
        {
            continue;
        }
        let priority = if u.heard_complete {
            2 * s.utterances.len() as u64 + i as u64
        } else if i == current_index {
            0
        } else if i > current_index {
            1 + (i - current_index) as u64
        } else {
            s.utterances.len() as u64 + i as u64
        };
        out.push((priority, i));
    }
    out.sort_by(|(pa, ia), (pb, ib)| {
        pa.cmp(pb).then_with(|| {
            s.utterances[*ia]
                .logical_utterance_id
                .cmp(&s.utterances[*ib].logical_utterance_id)
        })
    });
    Ok(out)
}
fn work_item(s: &BookState, priority: u64, index: usize) -> Result<Value> {
    let u = &s.utterances[index];
    let profile = work_profile(&s.profile, &u.variant_id);
    let (operation, payload) = if let Some(render) = &u.render_request {
        ("voice.synthesize", json!({"render_request":render}))
    } else {
        (
            "voice.prepare",
            json!({"script":windows::effective(s,u)?,"utterance_id":u.script_utterance_id}),
        )
    };
    Ok(
        json!({"logical_utterance_id":u.logical_utterance_id,"script_utterance_id":u.script_utterance_id,"wanted_key":u.wanted_key,"semantic_key":u.semantic_key,"key_phase":if u.render_request.is_some(){"realized"}else{"semantic"},"placement_epoch":u.placement_epoch,"priority":priority,"operation_id":operation,"operation_version":1,"payload":payload,"execution_profile":profile,"dependency_scope":{"text":u.text,"logical_character_id":u.logical_character_id,"voice_id":u.voice_id,"variant_id":u.variant_id}}),
    )
}
fn collection_count(s: &BookState, collection: &str, chapter: Option<&str>) -> Result<u64> {
    Ok(match collection {
        "chapters" => s
            .reading
            .as_ref()
            .and_then(|r| r["chapters"].as_array())
            .into_iter()
            .flatten()
            .filter(|c| chapter.is_none_or(|id| c["chapter_id"] == id))
            .count() as u64,
        "reading_blocks" => s
            .reading
            .as_ref()
            .and_then(|r| r["chapters"].as_array())
            .into_iter()
            .flatten()
            .filter(|c| chapter.is_none_or(|id| c["chapter_id"] == id))
            .map(|c| c["block_ids"].as_array().map(Vec::len).unwrap_or(0))
            .sum::<usize>() as u64,
        "utterances" | "readiness" => s
            .utterances
            .iter()
            .filter(|u| windows::covered(s, u) && chapter.is_none_or(|id| id == u.chapter_id))
            .count() as u64,
        "characters" => s.characters.len() as u64,
        "candidate_bindings" => s.candidate_bindings.len() as u64,
        "corrections" => s.corrections.len() as u64,
        "accepted_artifacts" => s.accepted_artifacts.len() as u64,
        "fragments" => s
            .windows
            .as_ref()
            .map(|w| {
                w.chapters
                    .iter()
                    .filter(|(id, c)| c.active && chapter.is_none_or(|v| v == *id))
                    .map(|(_, c)| c.fragments.len())
                    .sum::<usize>()
            })
            .unwrap_or(0) as u64,
        "work" => work_indices(s, chapter)?.len() as u64,
        "events" => s.event_cursor - s.compacted_through,
        _ => 0,
    })
}
fn contiguous(s: &BookState) -> u64 {
    let Some(start) = s.playback.logical_utterance_id.as_ref().and_then(|id| {
        s.utterances
            .iter()
            .position(|u| &u.logical_utterance_id == id)
    }) else {
        return 0;
    };
    if !windows::covered(s, &s.utterances[start]) {
        return 0;
    }
    let chapters = reading_chapter_ids(s);
    let mut previous: Option<&Utterance> = None;
    let mut count = 0;
    for u in s
        .utterances
        .iter()
        .skip(start)
        .filter(|u| windows::covered(s, u))
    {
        if let Some(p) = previous {
            if windows::gap_between(s, p, Some(u)) {
                break;
            }
            if p.chapter_id != u.chapter_id {
                if let Some((a, b)) = chapters
                    .iter()
                    .position(|id| id == &p.chapter_id)
                    .zip(chapters.iter().position(|id| id == &u.chapter_id))
                {
                    if b > a
                        && chapters[a + 1..b]
                            .iter()
                            .any(|id| chapter_waits_for_script(s, id))
                    {
                        break;
                    }
                }
            }
        }
        previous = Some(u);
        if !u.included {
            continue;
        }
        if !placement_current(s, u)
            || !u
                .adopted_take
                .as_ref()
                .is_some_and(|t| t.wanted_key == u.wanted_key)
        {
            break;
        }
        count += 1;
    }
    count
}
fn planning_locator(s: &BookState) -> Option<Value> {
    let valid = |chapter: &str| {
        chapter_selected(s, chapter)
            && s.reading
                .as_ref()
                .and_then(|reading| reading["chapters"].as_array())
                .is_some_and(|chapters| chapters.iter().any(|c| c["chapter_id"] == chapter))
    };
    windows::planning_gap(s)
        .filter(|(chapter, _)| valid(chapter))
        .or_else(|| {
            s.pending_chapter_id
                .as_deref()
                .filter(|chapter| valid(chapter))
                .map(|chapter| (chapter, 0))
        })
        .map(|(chapter, ordinal)| json!({"chapter_id":chapter,"ordinal":ordinal}))
}
// Root object keys are already in RFC8785 order. Each individual row uses the
// ordinary JCS encoder. The growing character/binding arrays are streamed.
fn publish_cast(s: &BookState, store: &Store) -> Result<ArtifactRef> {
    fn part(writer: &mut dyn Write, value: &Value) -> Result<()> {
        writer.write_all(&canonical(value)?)?;
        Ok(())
    }
    store.write_json_stream("whisperbook.cast_snapshot",|writer|{
        writer.write_all(b"{\"bindings\":[")?;
        for (i,(candidate,id)) in s.candidate_bindings.iter().enumerate(){if i>0{writer.write_all(b",")?;}part(writer,&json!({"candidate_id":candidate,"logical_character_id":id,"cast_candidates":s.candidate_proposals.get(candidate)}))?;}
        writer.write_all(b"],\"characters\":[")?;
        for (i,c) in s.characters.values().filter(|c|!["narrator","unknown"].contains(&c.logical_character_id.as_str())).enumerate(){if i>0{writer.write_all(b",")?;}let mut v=json!({"logical_character_id":c.logical_character_id,"labels":c.aliases,"anchors":c.anchors});if let Some(voice)=&c.voice_id{v["voice_id"]=json!(voice);}part(writer,&v)?;}
        writer.write_all(b"],\"redirects\":[],\"revision_id\":")?;part(writer,&json!(format!("{}:cast:{}",s.book_id,s.cast_revision)))?;
        writer.write_all(b",\"schema_id\":\"whisperbook.cast_snapshot\",\"schema_version\":1}")?;Ok(())
    })
}
impl Conductor {
    pub fn head(
        &self,
        book_id: &str,
        snapshot_versions: &[u32],
        max_bytes: usize,
    ) -> Result<Value> {
        budget(max_bytes)?;
        if !snapshot_versions.contains(&3) {
            return Err(Error::domain(
                "unsupported_snapshot_version",
                "head requires support for snapshot version 3",
            ));
        }
        let s = self.load(book_id)?;
        let cast = publish_cast(&s, store_required(self.store.as_ref())?)?;
        let current = s
            .playback
            .logical_utterance_id
            .as_ref()
            .and_then(|id| s.utterances.iter().find(|u| &u.logical_utterance_id == id));
        let locator=current.filter(|u|windows::covered(&s,u)).map(|u|json!({"chapter_id":u.chapter_id,"ordinal":windows::ordinal(&s,u),"utterance_offset":s.utterances.iter().filter(|v|windows::covered(&s,v)).position(|v|v.logical_utterance_id==u.logical_utterance_id).unwrap_or(0)}));
        let available = current.is_some() && s.playback.active_take.is_some()
            || current.is_some_and(|u| {
                u.included
                    && placement_current(&s, u)
                    && u.adopted_take
                        .as_ref()
                        .is_some_and(|t| t.wanted_key == u.wanted_key)
            });
        let mut playback = serde_json::to_value(&s.playback)?;
        playback["can_play"] = json!(s.playback.intent == "playing" && available);
        playback["finish_current_utterance"] =
            json!(s.playback.active_take.as_ref().is_some_and(
                |t| current.is_some_and(|u| !u.included || t.wanted_key != u.wanted_key)
            ));
        let count = s
            .utterances
            .iter()
            .filter(|u| windows::covered(&s, u))
            .count();
        let fragments = s
            .windows
            .as_ref()
            .map(|w| {
                w.chapters
                    .values()
                    .filter(|c| c.active)
                    .map(|c| c.fragments.len())
                    .sum::<usize>()
            })
            .unwrap_or(0);
        let chapters = s.reading.as_ref().and_then(|r| r["chapters"].as_array());
        let blocks = chapters
            .into_iter()
            .flatten()
            .map(|c| c["block_ids"].as_array().map(Vec::len).unwrap_or(0))
            .sum::<usize>();
        enforce(
            json!({"schema_version":3,"view_type":"conductor.book_head","book_id":s.book_id,"revision":s.revision,"event_cursor":s.event_cursor,"compacted_through":s.compacted_through,"script_mode":if s.windows.is_some(){"windowed"}else{"whole"},"source_snapshot":s.source_snapshot,"reading_book":s.reading_book,"cast_snapshot_ref":cast,"cast_revision":s.cast_revision,"playback_locator":locator,"planning_locator":planning_locator(&s),"profile":s.profile,"playback":playback,"conditions":s.conditions,"chapter_selection_mode":if s.chapter_selection.is_some(){"explicit"}else{"all"},"counts":{"chapters":chapters.map(Vec::len).unwrap_or(0),"utterances":count,"readiness":count,"characters":s.characters.len(),"candidate_bindings":s.candidate_bindings.len(),"corrections":s.corrections.len(),"events":s.event_cursor-s.compacted_through,"work":work_indices(&s,None)?.len(),"fragments":fragments,"accepted_artifacts":s.accepted_artifacts.len(),"identity_proposals":0,"reading_blocks":blocks,"analysis_requests":0,"analysis_ready":0},"contiguous_ready_utterances":contiguous(&s),"language":s.reading.as_ref().and_then(|r|r["language"].as_str()).unwrap_or("und")}),
            max_bytes,
        )
    }
    pub fn page(&self, q: PageQuery) -> Result<Value> {
        budget(q.max_bytes)?;
        if q.book_id.is_empty()
            || !COLLECTIONS.contains(&q.collection.as_str())
            || !(1..=64).contains(&q.max_items)
        {
            return Err(Error::domain(
                "invalid_page",
                "unknown collection or invalid item budget",
            ));
        }
        if q.chapter_id.is_some()
            && ![
                "chapters",
                "reading_blocks",
                "utterances",
                "readiness",
                "work",
                "fragments",
                "analysis_requests",
                "analysis_ready",
            ]
            .contains(&q.collection.as_str())
        {
            return Err(Error::domain(
                "invalid_page",
                "chapter filter is unavailable for this collection",
            ));
        }
        if let Some(c) = &q.cursor {
            if c.book_id != q.book_id
                || c.revision != q.revision
                || c.collection != q.collection
                || c.chapter_id != q.chapter_id
            {
                return Err(Error::domain(
                    "invalid_cursor",
                    "cursor scope differs from request",
                ));
            }
        }
        if let Some(anchor) = &q.anchor_logical_utterance_id {
            if anchor.is_empty() || q.collection != "utterances" || q.cursor.is_some() {
                return Err(Error::domain(
                    "invalid_page",
                    "utterance anchor requires collection utterances and excludes cursor",
                ));
            }
        }
        self.conn.execute_batch("BEGIN DEFERRED")?;
        let result = (|| {
            let s = self.load(&q.book_id)?;
            let initial = if q.collection == "events" {
                s.compacted_through
            } else {
                0
            };
            let resolved = if s.revision == q.revision {
                q.anchor_logical_utterance_id.as_ref().and_then(|anchor| {
                    s.utterances
                        .iter()
                        .filter(|u| {
                            windows::covered(&s, u)
                                && q.chapter_id.as_deref().is_none_or(|id| id == u.chapter_id)
                        })
                        .position(|u| &u.logical_utterance_id == anchor)
                        .map(|offset| offset as u64)
                })
            } else {
                None
            };
            let offset = resolved
                .or_else(|| q.cursor.as_ref().map(|c| c.offset))
                .unwrap_or(initial);
            let envelope = |items: Vec<Value>, next: Option<u64>, reset: Option<&str>| {
                let cursor=next.map(|offset|json!({"book_id":q.book_id,"revision":s.revision,"collection":q.collection,"chapter_id":q.chapter_id,"offset":offset}));
                let mut v = json!({"schema_version":1,"view_type":"conductor.book_page","book_id":q.book_id,"revision":s.revision,"collection":q.collection,"chapter_id":q.chapter_id,"items":items,"next_cursor":cursor,"has_more":next.is_some(),"reset_required":reset.is_some(),"reset_reason":reset});
                if q.collection == "work" {
                    v["runnable"] = json!(runnable(&s));
                }
                if reset.is_none() {
                    if let Some(offset) = resolved {
                        v["resolved_cursor"] = json!({"book_id":q.book_id,"revision":s.revision,"collection":q.collection,"chapter_id":q.chapter_id,"offset":offset});
                    }
                }
                v
            };
            if s.revision != q.revision {
                return enforce(
                    envelope(vec![], None, Some("revision_changed")),
                    q.max_bytes,
                );
            }
            if q.anchor_logical_utterance_id.is_some() && resolved.is_none() {
                return enforce(envelope(vec![], None, Some("anchor_missing")), q.max_bytes);
            }
            if q.collection == "events" && offset < s.compacted_through {
                return enforce(
                    envelope(vec![], None, Some("events_compacted")),
                    q.max_bytes,
                );
            }
            if q.collection == "events" && offset > s.event_cursor {
                return enforce(envelope(vec![], None, Some("cursor_ahead")), q.max_bytes);
            }
            let total = collection_count(&s, &q.collection, q.chapter_id.as_deref())?;
            if q.collection != "events" && offset > total {
                return enforce(envelope(vec![], None, Some("cursor_ahead")), q.max_bytes);
            }
            let mut items = vec![];
            let mut seen = if resolved.is_some() { offset } else { 0 };
            let mut last = offset;
            let mut has_more = false;
            // A candidate is fully preserved. Its exact metadata/cursor envelope
            // is measured before acceptance; an oversized first row is an error.
            let mut push = |row: Value, event_cursor: Option<u64>| -> Result<bool> {
                let row_offset = event_cursor.unwrap_or(seen + 1);
                if event_cursor.is_none() {
                    seen += 1;
                    if seen <= offset {
                        return Ok(true);
                    }
                }
                if items.len() == q.max_items {
                    has_more = true;
                    return Ok(false);
                }
                items.push(row);
                let remaining = if event_cursor.is_some() {
                    row_offset < s.event_cursor
                } else {
                    seen < total
                };
                let test = envelope(items.clone(), remaining.then_some(row_offset), None);
                if !fits(&test, q.max_bytes)? {
                    items.pop();
                    has_more = true;
                    if items.is_empty() {
                        return Err(Error::domain(
                            "resource_exhausted",
                            "indivisible page row exceeds byte budget",
                        ));
                    }
                    return Ok(false);
                }
                last = row_offset;
                Ok(true)
            };
            let chapter = q.chapter_id.as_deref();
            match q.collection.as_str() {
                "chapters" => {
                    if let Some(reading) = &s.reading {
                        for c in arr(reading, "chapters")? {
                            let id = field_str(c, "chapter_id")?;
                            if chapter.is_some_and(|v| v != id) {
                                continue;
                            }
                            if !push(
                                json!({"chapter_id":id,"title":c["title"].as_str().unwrap_or(""),"block_count":arr(c,"block_ids")?.len(),"selected":chapter_selected(&s,id),"coverage":windows::coverage(&s,id),"ready":windows::ready(&s,id)}),
                                None,
                            )? {
                                break;
                            }
                        }
                    }
                }
                "reading_blocks" => {
                    if let Some(reading) = &s.reading {
                        'chapters: for c in arr(reading, "chapters")? {
                            let id = field_str(c, "chapter_id")?;
                            if chapter.is_some_and(|v| v != id) {
                                continue;
                            }
                            for b in arr(c, "block_ids")? {
                                let block = arr(reading, "blocks")?
                                    .iter()
                                    .find(|v| v["block_id"] == *b)
                                    .ok_or_else(|| {
                                        Error::domain("invalid_reading", "chapter block absent")
                                    })?;
                                let maps = arr(reading, "source_map")?
                                    .iter()
                                    .filter(|m| m["block_id"] == *b)
                                    .collect::<Vec<_>>();
                                if !push(
                                    json!({"chapter_id":id,"block":block,"source_map":maps}),
                                    None,
                                )? {
                                    break 'chapters;
                                }
                            }
                        }
                    }
                }
                "utterances" | "readiness" => {
                    for u in s
                        .utterances
                        .iter()
                        .filter(|u| {
                            windows::covered(&s, u) && chapter.is_none_or(|id| id == u.chapter_id)
                        })
                        .skip(if resolved.is_some() {
                            offset as usize
                        } else {
                            0
                        })
                    {
                        let v = if q.collection == "utterances" {
                            json!({"utterance":u,"script":windows::effective(&s,u)?,"ordinal":windows::ordinal(&s,u)})
                        } else {
                            readiness(&s, u)
                        };
                        if !push(v, None)? {
                            break;
                        }
                    }
                }
                "characters" => {
                    for (id, c) in &s.characters {
                        if !push(json!({"logical_character_id":id,"character":c}), None)? {
                            break;
                        }
                    }
                }
                "candidate_bindings" => {
                    for (candidate, id) in &s.candidate_bindings {
                        if !push(
                            json!({"candidate_id":candidate,"logical_character_id":id,"cast_candidates":s.candidate_proposals.get(candidate)}),
                            None,
                        )? {
                            break;
                        }
                    }
                }
                "corrections" => {
                    for c in &s.corrections {
                        if !push(serde_json::to_value(c)?, None)? {
                            break;
                        }
                    }
                }
                "accepted_artifacts" => {
                    for r in &s.accepted_artifacts {
                        if !push(json!(r), None)? {
                            break;
                        }
                    }
                }
                "fragments" => {
                    if let Some(w) = &s.windows {
                        'fragments: for (id, c) in &w.chapters {
                            if !c.active || chapter.is_some_and(|v| v != id) {
                                continue;
                            }
                            for f in c.fragments.values() {
                                if !push(json!(f.reference), None)? {
                                    break 'fragments;
                                }
                            }
                        }
                    }
                }
                "work" => {
                    for (priority, index) in work_indices(&s, chapter)? {
                        if !push(work_item(&s, priority, index)?, None)? {
                            break;
                        }
                    }
                }
                "events" => {
                    let mut stmt=self.conn.prepare("SELECT event FROM book_events WHERE book_id=?1 AND cursor>?2 ORDER BY cursor")?;
                    let mut rows =
                        stmt.query(params![q.book_id, offset.min(i64::MAX as u64) as i64])?;
                    while let Some(row) = rows.next()? {
                        let raw: String = row.get(0)?;
                        let event: Value = serde_json::from_str(&raw)?;
                        let cursor = field_u64(&event, "cursor")?;
                        if !push(event, Some(cursor))? {
                            break;
                        }
                    }
                }
                _ => {}
            }
            if q.collection != "events" && seen < offset {
                return enforce(envelope(vec![], None, Some("cursor_ahead")), q.max_bytes);
            }
            enforce(envelope(items, has_more.then_some(last), None), q.max_bytes)
        })();
        self.conn.execute_batch("ROLLBACK")?;
        result
    }
    pub fn command_bounded(&mut self, command: BookCommand, max_bytes: usize) -> Result<Value> {
        budget(max_bytes)?;
        self.command_internal(command, Some(max_bytes))
            .and_then(|(_, ack)| {
                ack.ok_or_else(|| Error::domain("storage_error", "bounded receipt missing"))
            })
    }
}
pub(super) fn receipt_ack(receipt: &CommandReceipt, store: &Store, max: usize) -> Result<Value> {
    let reference = store.write_json(
        &json!({"schema_id":"whisperbook.command_receipt","schema_version":1,"receipt":receipt}),
    )?;
    let mut ack = json!({"schema_version":1,"view_type":"conductor.receipt_ref","command_id":receipt.command_id,"book_id":receipt.book_id,"accepted":receipt.accepted,"revision":receipt.revision,"event_cursor":receipt.event_cursor,"receipt_ref":reference});
    if let Some(error) = &receipt.error {
        let mut error = error.clone();
        if let Some(message) = error["message"].as_str() {
            error["message"] = json!(message.chars().take(512).collect::<String>());
        }
        ack["error"] = error;
    }
    enforce(ack, max)
}
