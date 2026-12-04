//! Durable Contracts v2.0 book authority backed by normalized hot SQLite tables,
//! a process-local connection pool, and shared `Arc<BookState>` read caching (ADR 0022, 0025, 0026).

mod forget;
pub mod plan;
mod pool;
mod reading;
mod register;

use crate::{
    artifact::{key, validate_ref, ArtifactRef, Store, ARTIFACT_SCHEMA_VERSION, OPERATION_VERSION},
    planner::TextRange,
    Error, Result,
};
use reading::ReadingFacts;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use whisperbook_wire::{
    ExecutionProfile, SynthesisContext, SynthesisIdentity, SynthesisVoiceBinding,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BookCommand {
    pub command_id: String,
    pub book_id: String,
    pub expected_revision: u64,
    #[serde(rename = "type")]
    pub command_type: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandReceipt {
    pub schema_version: u32,
    pub command_id: String,
    pub book_id: String,
    pub accepted: bool,
    pub revision: u64,
    pub event_cursor: u64,
    pub result: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookEvent {
    pub cursor: u64,
    pub revision: u64,
    pub event_kind: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub schema_version: u32,
    pub snapshot: Value,
    pub events: Vec<BookEvent>,
    pub cursor: u64,
    pub reset_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub source_snapshot: ArtifactRef,
    pub range: TextRange,
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bookmark {
    pub bookmark_id: String,
    pub anchor: Anchor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Correction {
    pub correction_id: String,
    pub logical_target_id: String,
    pub kind: String,
    pub value: String,
    pub anchor: Anchor,
    pub made_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Placement {
    pub status: String,
    pub block_id: Option<String>,
    pub range: Option<TextRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorrectionRecord {
    pub correction: Correction,
    pub placement: Placement,
    pub placement_history: Vec<Placement>,
    #[serde(default = "default_active")]
    pub active: bool,
}

fn default_active() -> bool {
    true
}

fn default_speed() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Character {
    pub logical_character_id: String,
    pub aliases: Vec<String>,
    pub voice_id: Option<String>,
    #[serde(default)]
    pub anchors: Vec<Anchor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdoptedTake {
    pub take: ArtifactRef,
    pub audio: ArtifactRef,
    pub timing: Option<ArtifactRef>,
    pub wanted_key: String,
    pub sample_frames: u64,
    pub sample_rate: u64,
    pub channels: u64,
    pub semantic_text_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Utterance {
    pub logical_utterance_id: String,
    pub script_utterance_id: String,
    pub chapter_id: String,
    pub block_id: String,
    pub range: TextRange,
    pub original_text: String,
    pub text: String,
    pub logical_character_id: String,
    pub voice_id: String,
    pub voice_binding: Value,
    pub included: bool,
    pub variant_id: String,
    pub wanted_key: String,
    pub semantic_key: String,
    pub render_request: Option<ArtifactRef>,
    pub placement_epoch: u64,
    pub adopted_take: Option<AdoptedTake>,
    pub prior_takes: Vec<AdoptedTake>,
    pub alternatives: Vec<Value>,
    /// Hydrated from normalized `book_heard_ranges` table (kept out of `books.state_json`!).
    #[serde(default)]
    pub heard_ranges: BTreeMap<String, Vec<[u64; 2]>>,
    #[serde(default)]
    pub heard_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub intent: String,
    pub logical_utterance_id: Option<String>,
    pub sample_frame: u64,
    pub active_take: Option<AdoptedTake>,
    #[serde(default = "default_speed")]
    pub playback_speed: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CastProcessor {
    pub profile: Value,
    pub capabilities: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookState {
    pub book_id: String,
    pub revision: u64,
    pub event_cursor: u64,
    pub compacted_through: u64,
    pub source_snapshot: Option<ArtifactRef>,
    pub source_text: Option<ArtifactRef>,
    pub profile: Value,
    pub accepted_artifacts: Vec<ArtifactRef>,
    pub reading_book: Option<ArtifactRef>,
    #[serde(skip)]
    reading: reading::ReadingSlot,
    pub cast_proposal: Option<ArtifactRef>,
    pub cast_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_snapshot_ref: Option<ArtifactRef>,
    pub candidate_proposals: BTreeMap<String, ArtifactRef>,
    pub characters: BTreeMap<String, Character>,
    pub candidate_bindings: BTreeMap<String, String>,
    pub corrections: Vec<CorrectionRecord>,
    pub script: Option<Value>,
    pub script_ref: Option<ArtifactRef>,
    pub scripts: BTreeMap<String, Value>,
    pub script_refs: BTreeMap<String, ArtifactRef>,
    pub utterances: Vec<Utterance>,
    pub playback: Playback,
    pub conditions: Value,
    pub requested_scope: Value,
    #[serde(default)]
    pub chapter_selection: Option<Vec<String>>,
    #[serde(default)]
    pending_chapter_id: Option<String>,
    #[serde(default)]
    completed_through_chapter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_processor: Option<CastProcessor>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub analyses: BTreeMap<String, crate::analysis::AdoptedAnalysis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_capabilities: Option<Value>,
    #[serde(default, skip_serializing_if = "register::IdentityState::is_blank")]
    identity: register::IdentityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows: Option<windows::Windows>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    known_fragment_scripts: HashSet<ArtifactRef>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    inline_timed_takes: BTreeSet<String>,
    /// Hydrated from normalized `book_bookmarks` table (never written to `books.state_json`).
    #[serde(skip)]
    pub bookmarks: Vec<Bookmark>,
    #[serde(default)]
    pub pronunciations: Option<ArtifactRef>,
    #[serde(skip)]
    playback_revision: u64,
}

impl BookState {
    fn new(id: &str) -> Self {
        Self {
            book_id: id.into(),
            revision: 0,
            event_cursor: 0,
            compacted_through: 0,
            source_snapshot: None,
            source_text: None,
            profile: Value::Null,
            accepted_artifacts: vec![],
            reading_book: None,
            reading: reading::ReadingSlot::default(),
            cast_proposal: None,
            cast_revision: 0,
            cast_snapshot_ref: None,
            candidate_proposals: BTreeMap::new(),
            characters: BTreeMap::new(),
            candidate_bindings: BTreeMap::new(),
            corrections: vec![],
            script: None,
            script_ref: None,
            scripts: BTreeMap::new(),
            script_refs: BTreeMap::new(),
            utterances: vec![],
            playback: Playback {
                intent: "paused".into(),
                logical_utterance_id: None,
                sample_frame: 0,
                active_take: None,
                playback_speed: 1.0,
            },
            conditions: json!({
                "background_allowed": true,
                "thermal_state": "normal",
                "power_connected": false,
            }),
            requested_scope: json!({"chapter_ids": [], "utterance_ids": []}),
            chapter_selection: None,
            pending_chapter_id: None,
            completed_through_chapter_id: None,
            cast_processor: None,
            analyses: BTreeMap::new(),
            voice_capabilities: None,
            identity: register::IdentityState {
                version: register::IDENTITY_VERSION,
                ..register::IdentityState::default()
            },
            windows: None,
            known_fragment_scripts: HashSet::new(),
            inline_timed_takes: BTreeSet::new(),
            bookmarks: vec![],
            pronunciations: None,
            playback_revision: 0,
        }
    }

    pub(crate) fn has_reading(&self) -> bool {
        self.reading.present(self.reading_book.as_ref())
    }

    pub(crate) fn reading_tree(&self) -> Option<Arc<Value>> {
        self.reading.tree(self.reading_book.as_ref())
    }

    pub(crate) fn reading_facts(&self) -> Option<Arc<ReadingFacts>> {
        self.reading.facts(self.reading_book.as_ref())
    }

    pub(crate) fn reading_failure(&self) -> Option<Error> {
        self.reading.take_failure()
    }
}

fn checked<T>(state: &BookState, result: Result<T>) -> Result<T> {
    match state.reading_failure() {
        Some(failure) => Err(failure),
        None => result,
    }
}

pub struct Conductor {
    conn: Arc<Mutex<Connection>>,
    pub(crate) db_key: Option<PathBuf>,
    store: Option<Store>,
}

/// Classification of how a command persists to the normalized SQLite tables (ADR 0026).
enum PersistMode {
    /// Structural mutation: updates `books.state_json` + syncs normalized tables + bumps revision.
    Structural,
    /// Hot playback mutation: updates ONLY `book_playback` (+ single utterance `book_heard_ranges`),
    /// never serializing or rewriting `books.state_json`.
    HotPlayback {
        bump_revision: bool,
        heard_update: Option<(String, String, Vec<[u64; 2]>, bool)>,
    },
    /// Hot bookmark mutation: inserts/deletes ONLY one row in `book_bookmarks`, bumps revision,
    /// never serializing or rewriting `books.state_json`.
    HotBookmark {
        added: Option<Bookmark>,
        removed: Option<String>,
    },
}

struct ApplyOutcome {
    result: Value,
    event_kind: &'static str,
    persist: PersistMode,
}

impl Conductor {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_internal(path.as_ref(), None)
    }

    pub fn open_with_store(path: impl AsRef<Path>, store: Store) -> Result<Self> {
        Self::open_internal(path.as_ref(), Some(store))
    }

    fn open_internal(path: &Path, store: Option<Store>) -> Result<Self> {
        let (conn, db_key) = pool::acquire(path)?;
        Ok(Self {
            conn,
            db_key,
            store,
        })
    }

    pub(crate) fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cache_key(&self, book_id: &str) -> Option<pool::CacheKey> {
        Some(pool::CacheKey {
            db_path: self.db_key.clone()?,
            store_root: self.store.as_ref().map(|s| s.root().to_path_buf()),
            book_id: book_id.to_owned(),
        })
    }

    pub fn command(&mut self, command: BookCommand) -> Result<CommandReceipt> {
        self.command_internal(command, None)
            .map(|(receipt, _)| receipt)
    }

    fn command_internal(
        &mut self,
        command: BookCommand,
        bounded_bytes: Option<usize>,
    ) -> Result<(CommandReceipt, Option<Value>)> {
        if command.command_id.is_empty() || command.book_id.is_empty() {
            return Err(Error::domain("invalid_command", "IDs must not be empty"));
        }
        let hash = key(&serde_json::to_value(&command)?)?;
        let store = self.store.clone();
        let cache_key = self.cache_key(&command.book_id);
        let db_path_str = self
            .db_key
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Idempotent receipt replay.
        if let Some((old_hash, old_receipt)) = tx
            .query_row(
                "SELECT command_hash, receipt_json FROM receipts WHERE command_id=?1",
                [&command.command_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if old_hash != hash {
                return Err(Error::domain(
                    "command_id_conflict",
                    "command ID reused with changed payload or expected revision",
                ));
            }
            let mut receipt: CommandReceipt = serde_json::from_str(&old_receipt)?;
            if is_compact(&receipt.result) {
                let state = load_state_tx(
                    &tx,
                    &command.book_id,
                    store.as_ref(),
                    db_path_str.as_deref(),
                    cache_key.as_ref(),
                )?;
                expand_stored(&mut receipt.result, &state)?;
            }
            let ack = bounded_bytes
                .map(|max| bounded::receipt_ack(&receipt, store_required(store.as_ref())?, max))
                .transpose()?;
            return Ok((receipt, ack));
        }

        let loaded = load_state_tx_opt(
            &tx,
            &command.book_id,
            store.as_ref(),
            db_path_str.as_deref(),
            cache_key.as_ref(),
        )?;
        let existed = loaded.is_some();
        let mut state: BookState = match loaded {
            Some(arc) => Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone()),
            None => BookState::new(&command.book_id),
        };
        state
            .reading
            .attach(store.as_ref(), db_path_str.as_deref(), &command.book_id);

        let original_revision = state.revision;
        let original_cursor = state.event_cursor;
        let original_accepted = state.accepted_artifacts.clone();

        // Concurrency guard: `adopt_take`, `adopt_analysis`, and `record_playback` are
        // safe against concurrent structural ticks (ADR 0026 eliminates 1Hz revision races!).
        let outcome = if !existed && command.command_type != "open_book" {
            Err(Error::domain("book_not_found", "open_book is required"))
        } else if !matches!(
            command.command_type.as_str(),
            "adopt_take" | "adopt_analysis" | "record_playback"
        ) && command.expected_revision != state.revision
        {
            Err(Error::domain(
                "revision_conflict",
                format!("current revision {}", state.revision),
            ))
        } else {
            apply(&mut state, &command, store.as_ref()).and_then(|out| {
                if state.accepted_artifacts.starts_with(&original_accepted) {
                    Ok(out)
                } else {
                    Err(Error::domain(
                        "storage_invariant",
                        "accepted_artifacts may only grow",
                    ))
                }
            })
        };

        if let Some(failure) = state.reading_failure() {
            return Err(failure);
        }

        let now = pool::unix_now_secs();
        let mut stored_result = Value::Null;
        let mut updated_bytes = 0usize;

        let (accepted, result, error) = match outcome {
            Ok(mut out) => {
                let bump_rev = match &out.persist {
                    PersistMode::HotPlayback { bump_revision, .. } => *bump_revision,
                    PersistMode::Structural | PersistMode::HotBookmark { .. } => true,
                };
                if bump_rev {
                    state.revision += 1;
                }
                state.event_cursor += 1;
                if command.command_type == "request_work" {
                    out.result["revision"] = json!(state.revision);
                }

                let event = BookEvent {
                    cursor: state.event_cursor,
                    revision: state.revision,
                    event_kind: out.event_kind.into(),
                    event_type: command.command_type.clone(),
                    payload: compact_stored(&command.command_type, &out.result),
                };
                stored_result = event.payload.clone();
                tx.execute(
                    "INSERT INTO book_events(book_id, cursor, kind, event) VALUES(?1, ?2, ?3, ?4)",
                    params![
                        state.book_id,
                        state.event_cursor as i64,
                        out.event_kind,
                        serde_json::to_string(&event)?,
                    ],
                )?;
                if state.compacted_through > 0 {
                    tx.execute(
                        "DELETE FROM book_events WHERE book_id=?1 AND cursor<=?2",
                        params![state.book_id, state.compacted_through as i64],
                    )?;
                }

                match out.persist {
                    PersistMode::HotPlayback {
                        heard_update,
                        bump_revision,
                    } => {
                        state.playback_revision += 1;
                        upsert_playback_tx(&tx, &state, now)?;
                        if let Some((utt_id, take_sha, ranges, complete)) = heard_update {
                            replace_heard_ranges_tx(
                                &tx,
                                &state.book_id,
                                &utt_id,
                                &take_sha,
                                &ranges,
                                complete,
                            )?;
                        }
                        if bump_revision {
                            tx.execute(
                                "UPDATE books SET revision=?1, event_cursor=?2, updated_at=?3 WHERE book_id=?4",
                                params![
                                    state.revision as i64,
                                    state.event_cursor as i64,
                                    now,
                                    state.book_id,
                                ],
                            )?;
                        } else {
                            tx.execute(
                                "UPDATE books SET event_cursor=?1, updated_at=?2 WHERE book_id=?3",
                                params![state.event_cursor as i64, now, state.book_id],
                            )?;
                        }
                        updated_bytes = 64 * 1024;
                    }
                    PersistMode::HotBookmark { added, removed } => {
                        if let Some(bm) = added {
                            tx.execute(
                                "INSERT INTO book_bookmarks(bookmark_id, book_id, anchor_json, note, created_at) VALUES(?1, ?2, ?3, ?4, ?5)",
                                params![
                                    bm.bookmark_id,
                                    state.book_id,
                                    serde_json::to_string(&bm.anchor)?,
                                    bm.note,
                                    bm.created_at,
                                ],
                            )?;
                        }
                        if let Some(bm_id) = removed {
                            tx.execute(
                                "DELETE FROM book_bookmarks WHERE book_id=?1 AND bookmark_id=?2",
                                params![state.book_id, bm_id],
                            )?;
                        }
                        tx.execute(
                            "UPDATE books SET revision=?1, event_cursor=?2, updated_at=?3 WHERE book_id=?4",
                            params![
                                state.revision as i64,
                                state.event_cursor as i64,
                                now,
                                state.book_id,
                            ],
                        )?;
                        updated_bytes = 64 * 1024;
                    }
                    PersistMode::Structural => {
                        // Persist reading bytes once in `book_readings` if changed.
                        if let Some(reference) = state.reading_book.clone() {
                            let kept: Option<String> = tx
                                .query_row(
                                    "SELECT sha256 FROM book_readings WHERE book_id=?1",
                                    [&state.book_id],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            if kept.as_deref() != Some(reference.sha256.as_str()) {
                                let bytes =
                                    state.reading.stored_bytes(&reference).ok_or_else(|| {
                                        Error::domain(
                                            "artifact_integrity",
                                            "the accepted reading's bytes are unavailable",
                                        )
                                    })?;
                                tx.execute(
                                    "INSERT INTO book_readings(book_id, sha256, reading) VALUES(?1, ?2, ?3)
                                     ON CONFLICT(book_id) DO UPDATE SET sha256=excluded.sha256, reading=excluded.reading",
                                    params![state.book_id, reference.sha256, bytes],
                                )?;
                            }
                        }

                        // Persist structural state (excluding normalized heard_ranges/bookmarks).
                        let cast_ref_json = state
                            .cast_snapshot_ref
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()?;
                        let state_json = serialize_structural_state(&state)?;
                        updated_bytes = state_json.len();
                        tx.execute(
                            "INSERT INTO books(book_id, revision, event_cursor, cast_revision, cast_snapshot_ref, state_json, updated_at)
                             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                             ON CONFLICT(book_id) DO UPDATE SET
                               revision=excluded.revision,
                               event_cursor=excluded.event_cursor,
                               cast_revision=excluded.cast_revision,
                               cast_snapshot_ref=excluded.cast_snapshot_ref,
                               state_json=excluded.state_json,
                               updated_at=excluded.updated_at",
                            params![
                                state.book_id,
                                state.revision as i64,
                                state.event_cursor as i64,
                                state.cast_revision as i64,
                                cast_ref_json,
                                state_json,
                                now,
                            ],
                        )?;
                        state.playback_revision += 1;
                        upsert_playback_tx(&tx, &state, now)?;
                        if matches!(
                            command.command_type.as_str(),
                            "record_playback" | "correct" | "undo_correction" | "evict_heard_audio"
                        ) {
                            sync_all_heard_ranges_tx(&tx, &state)?;
                        }
                    }
                }
                (true, out.result, None)
            }
            Err(e) => (false, Value::Null, Some(e.json())),
        };

        let receipt = CommandReceipt {
            schema_version: ARTIFACT_SCHEMA_VERSION,
            command_id: command.command_id,
            book_id: command.book_id,
            accepted,
            revision: if accepted {
                state.revision
            } else {
                original_revision
            },
            event_cursor: if accepted {
                state.event_cursor
            } else {
                original_cursor
            },
            result,
            error,
        };

        let ack = bounded_bytes
            .map(|max| bounded::receipt_ack(&receipt, store_required(store.as_ref())?, max))
            .transpose()?;

        tx.execute(
            "INSERT INTO receipts(command_id, book_id, created_at, command_hash, receipt_json)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![
                receipt.command_id,
                receipt.book_id,
                now,
                hash,
                serde_json::to_string(&CommandReceipt {
                    result: stored_result,
                    ..receipt.clone()
                })?,
            ],
        )?;
        tx.commit()?;

        if accepted {
            if let Some(ck) = cache_key {
                let stamp = pool::StateStamp {
                    revision: state.revision,
                    playback_revision: state.playback_revision,
                    event_cursor: state.event_cursor,
                };
                pool::put_cached(ck, stamp, Arc::new(state), updated_bytes.max(4096));
            }
        }
        Ok((receipt, ack))
    }

    pub fn observe(&self, book_id: &str, cursor: u64) -> Result<Observation> {
        let conn = self.lock_conn();
        conn.execute_batch("BEGIN DEFERRED")?;
        let res = (|| {
            let db_path_str = self
                .db_key
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            let ck = self.cache_key(book_id);
            let arc = load_state_conn(
                &conn,
                book_id,
                self.store.as_ref(),
                db_path_str.as_deref(),
                ck.as_ref(),
            )?;
            let mut state = (*arc).clone();
            state
                .reading
                .attach(self.store.as_ref(), db_path_str.as_deref(), book_id);

            let reset = cursor < state.compacted_through || cursor > state.event_cursor;
            let mut stmt = conn.prepare(
                "SELECT event FROM book_events WHERE book_id=?1 AND cursor>?2 ORDER BY cursor",
            )?;
            let events = if reset {
                vec![]
            } else {
                stmt.query_map(params![book_id, cursor.min(i64::MAX as u64) as i64], |r| {
                    r.get::<_, String>(0)
                })?
                .map(|v| Ok(serde_json::from_str::<BookEvent>(&v?)?))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .map(|mut event| {
                    expand_stored(&mut event.payload, &state)?;
                    Ok(event)
                })
                .collect::<Result<Vec<_>>>()?
            };
            let event_cursor = state.event_cursor;
            let snap = snapshot(&mut state);
            let snap = checked(&state, snap)?;
            Ok(Observation {
                schema_version: ARTIFACT_SCHEMA_VERSION,
                snapshot: snap,
                events,
                cursor: event_cursor,
                reset_required: reset,
            })
        })();
        let _ = conn.execute_batch("ROLLBACK");
        res
    }

    pub fn work(&self, book_id: &str) -> Result<Value> {
        self.with_state_readonly(book_id, |state, _| {
            let view = work_view(state, self.store.as_ref());
            checked(state, view)
        })
    }

    pub(super) fn with_state_readonly<T>(
        &self,
        book_id: &str,
        read: impl FnOnce(&BookState, &Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = self.lock_conn();
        conn.execute_batch("BEGIN DEFERRED")?;
        let res = (|| {
            let db_path_str = self
                .db_key
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            let ck = self.cache_key(book_id);
            let state = load_state_conn(
                &conn,
                book_id,
                self.store.as_ref(),
                db_path_str.as_deref(),
                ck.as_ref(),
            )?;
            read(&state, &conn)
        })();
        let _ = conn.execute_batch("ROLLBACK");
        res
    }
}

fn serialize_structural_state(state: &BookState) -> Result<String> {
    // Strip normalized per-utterance `heard_ranges` out of `state_json` so hot playback
    // evidence lives strictly in `book_heard_ranges`, keeping structural JSON compact.
    let mut copy = state.clone();
    for u in &mut copy.utterances {
        u.heard_ranges.clear();
    }
    Ok(serde_json::to_string(&copy)?)
}

fn upsert_playback_tx(tx: &rusqlite::Transaction<'_>, s: &BookState, now: i64) -> Result<()> {
    let active_json = s
        .playback
        .active_take
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let (waiting_ch, waiting_ord) = match s.windows.as_ref().and_then(|w| w.waiting.as_ref()) {
        Some((ch, ord)) => (Some(ch.as_str()), Some(*ord as i64)),
        None => (None, None),
    };
    tx.execute(
        "INSERT INTO book_playback(
            book_id, playback_revision, intent, logical_utterance_id, sample_frame,
            active_take_json, playback_speed, pending_chapter_id, completed_through_chapter_id,
            waiting_chapter_id, waiting_ordinal, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(book_id) DO UPDATE SET
            playback_revision=excluded.playback_revision,
            intent=excluded.intent,
            logical_utterance_id=excluded.logical_utterance_id,
            sample_frame=excluded.sample_frame,
            active_take_json=excluded.active_take_json,
            playback_speed=excluded.playback_speed,
            pending_chapter_id=excluded.pending_chapter_id,
            completed_through_chapter_id=excluded.completed_through_chapter_id,
            waiting_chapter_id=excluded.waiting_chapter_id,
            waiting_ordinal=excluded.waiting_ordinal,
            updated_at=excluded.updated_at",
        params![
            s.book_id,
            s.playback_revision as i64,
            s.playback.intent,
            s.playback.logical_utterance_id,
            s.playback.sample_frame as i64,
            active_json,
            s.playback.playback_speed,
            s.pending_chapter_id,
            s.completed_through_chapter_id,
            waiting_ch,
            waiting_ord,
            now,
        ],
    )?;
    Ok(())
}

fn replace_heard_ranges_tx(
    tx: &rusqlite::Transaction<'_>,
    book_id: &str,
    utterance_id: &str,
    take_sha: &str,
    ranges: &[[u64; 2]],
    heard_complete: bool,
) -> Result<()> {
    tx.execute(
        "DELETE FROM book_heard_ranges WHERE book_id=?1 AND logical_utterance_id=?2 AND take_sha=?3",
        params![book_id, utterance_id, take_sha],
    )?;
    for &[start, end] in ranges {
        tx.execute(
            "INSERT INTO book_heard_ranges(book_id, logical_utterance_id, take_sha, start_frame, end_frame, heard_complete)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                book_id,
                utterance_id,
                take_sha,
                start as i64,
                end as i64,
                i64::from(heard_complete),
            ],
        )?;
    }
    Ok(())
}

fn sync_all_heard_ranges_tx(tx: &rusqlite::Transaction<'_>, s: &BookState) -> Result<()> {
    tx.execute(
        "DELETE FROM book_heard_ranges WHERE book_id=?1",
        [&s.book_id],
    )?;
    for u in &s.utterances {
        for (take_sha, ranges) in &u.heard_ranges {
            for &[start, end] in ranges {
                tx.execute(
                    "INSERT INTO book_heard_ranges(book_id, logical_utterance_id, take_sha, start_frame, end_frame, heard_complete)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        s.book_id,
                        u.logical_utterance_id,
                        take_sha,
                        start as i64,
                        end as i64,
                        i64::from(u.heard_complete),
                    ],
                )?;
            }
        }
    }
    Ok(())
}

fn load_state_tx(
    tx: &rusqlite::Transaction<'_>,
    book_id: &str,
    store: Option<&Store>,
    db_path: Option<&str>,
    cache_key: Option<&pool::CacheKey>,
) -> Result<Arc<BookState>> {
    load_state_tx_opt(tx, book_id, store, db_path, cache_key)?
        .ok_or_else(|| Error::domain("book_not_found", book_id))
}

fn load_state_tx_opt(
    tx: &rusqlite::Transaction<'_>,
    book_id: &str,
    store: Option<&Store>,
    db_path: Option<&str>,
    cache_key: Option<&pool::CacheKey>,
) -> Result<Option<Arc<BookState>>> {
    load_state_conn_opt(tx, book_id, store, db_path, cache_key)
}

fn load_state_conn(
    conn: &Connection,
    book_id: &str,
    store: Option<&Store>,
    db_path: Option<&str>,
    cache_key: Option<&pool::CacheKey>,
) -> Result<Arc<BookState>> {
    load_state_conn_opt(conn, book_id, store, db_path, cache_key)?
        .ok_or_else(|| Error::domain("book_not_found", book_id))
}

fn load_state_conn_opt(
    conn: &Connection,
    book_id: &str,
    store: Option<&Store>,
    db_path: Option<&str>,
    cache_key: Option<&pool::CacheKey>,
) -> Result<Option<Arc<BookState>>> {
    let Some((rev, cursor, cast_rev, cast_ref_json)) = conn
        .query_row(
            "SELECT revision, event_cursor, cast_revision, cast_snapshot_ref FROM books WHERE book_id=?1",
            [book_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };

    let pb_rev: u64 = conn
        .query_row(
            "SELECT playback_revision FROM book_playback WHERE book_id=?1",
            [book_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0) as u64;

    let stamp = pool::StateStamp {
        revision: rev,
        playback_revision: pb_rev,
        event_cursor: cursor,
    };
    if let Some(ck) = cache_key {
        if let Some(cached) = pool::get_cached(ck, stamp) {
            return Ok(Some(cached));
        }
    }

    let state_json: String = conn.query_row(
        "SELECT state_json FROM books WHERE book_id=?1",
        [book_id],
        |r| r.get(0),
    )?;
    let approx_bytes = state_json.len();
    let mut state: BookState = serde_json::from_str(&state_json)?;
    state.revision = rev;
    state.event_cursor = cursor;
    state.cast_revision = cast_rev;
    state.cast_snapshot_ref = cast_ref_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    state.playback_revision = pb_rev;
    state.reading.attach(store, db_path, book_id);

    // Hydrate normalized `book_playback`.
    if let Some(row) = conn
        .query_row(
            "SELECT intent, logical_utterance_id, sample_frame, active_take_json, playback_speed,
                    pending_chapter_id, completed_through_chapter_id, waiting_chapter_id, waiting_ordinal
             FROM book_playback WHERE book_id=?1",
            [book_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                ))
            },
        )
        .optional()?
    {
        state.playback.intent = row.0;
        state.playback.logical_utterance_id = row.1;
        state.playback.sample_frame = row.2;
        state.playback.active_take = row
            .3
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        state.playback.playback_speed = row.4;
        state.pending_chapter_id = row.5;
        state.completed_through_chapter_id = row.6;
        if let Some(w) = &mut state.windows {
            w.waiting = row.7.zip(row.8.map(|o| o as u64));
        }
    }

    // Hydrate normalized `book_heard_ranges`.
    type HeardEntry = (BTreeMap<String, Vec<[u64; 2]>>, bool);
    let mut heard_map: HashMap<String, HeardEntry> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT logical_utterance_id, take_sha, start_frame, end_frame, heard_complete
             FROM book_heard_ranges WHERE book_id=?1 ORDER BY logical_utterance_id, take_sha, start_frame",
        )?;
        let rows = stmt.query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)? as u64,
                r.get::<_, i64>(4)? != 0,
            ))
        })?;
        for row in rows {
            let (uid, sha, start, end, complete) = row?;
            let entry = heard_map.entry(uid).or_default();
            entry.0.entry(sha).or_default().push([start, end]);
            entry.1 |= complete;
        }
    }
    for u in &mut state.utterances {
        if let Some((ranges, complete)) = heard_map.remove(&u.logical_utterance_id) {
            u.heard_ranges = ranges;
            u.heard_complete |= complete;
        }
    }

    // Hydrate normalized `book_bookmarks`.
    {
        let mut stmt = conn.prepare(
            "SELECT bookmark_id, anchor_json, note, created_at
             FROM book_bookmarks WHERE book_id=?1 ORDER BY created_at, bookmark_id",
        )?;
        let rows = stmt.query_map([book_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        state.bookmarks.clear();
        for row in rows {
            let (bookmark_id, anchor_json, note, created_at) = row?;
            state.bookmarks.push(Bookmark {
                bookmark_id,
                anchor: serde_json::from_str(&anchor_json)?,
                note,
                created_at,
            });
        }
    }

    let arc = Arc::new(state);
    if let Some(ck) = cache_key {
        pool::put_cached(ck.clone(), stamp, arc.clone(), approx_bytes.max(4096));
    }
    Ok(Some(arc))
}

fn compact_stored(command_type: &str, result: &Value) -> Value {
    match (command_type, result["accepted_artifacts"].as_array()) {
        ("accept_artifacts", Some(list)) => {
            let mut stored = result.clone();
            stored["accepted_artifacts"] = json!({ "$prefix": list.len() });
            stored
        }
        _ => result.clone(),
    }
}

fn is_compact(payload: &Value) -> bool {
    payload["accepted_artifacts"]["$prefix"].is_u64()
}

fn expand_stored(payload: &mut Value, state: &BookState) -> Result<()> {
    if let Some(n) = payload["accepted_artifacts"]["$prefix"].as_u64() {
        let list = usize::try_from(n)
            .ok()
            .and_then(|n| state.accepted_artifacts.get(..n))
            .ok_or_else(|| Error::domain("storage_invariant", "stored history is inconsistent"))?;
        payload["accepted_artifacts"] = serde_json::to_value(list)?;
    }
    Ok(())
}

fn decode<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    Ok(serde_json::from_value(value.clone())?)
}

fn store_required(store: Option<&Store>) -> Result<&Store> {
    store.ok_or_else(|| {
        Error::domain(
            "artifact_store_required",
            "configure host-local artifact store",
        )
    })
}

fn field_str<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing {name}")))
}

fn field_u64(value: &Value, name: &str) -> Result<u64> {
    value[name]
        .as_u64()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing {name}")))
}

fn arr<'a>(value: &'a Value, name: &str) -> Result<&'a Vec<Value>> {
    value[name]
        .as_array()
        .ok_or_else(|| Error::domain("invalid_artifact", format!("missing {name} array")))
}

// ---------------------------------------------------------------------------
// Command payloads (Contracts v2.0 `conductor-command.schema.json`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    source_snapshot: ArtifactRef,
    profile: Value,
    #[serde(default)]
    input_artifacts: Vec<ArtifactRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    input_artifacts: Vec<ArtifactRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cast {
    proposal: ArtifactRef,
    base_revision: u64,
    characters: Vec<CastBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CastBinding {
    candidate_id: String,
    logical_character_id: String,
    aliases: Vec<String>,
    #[serde(default)]
    confirmed_merge: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeCharacters {
    logical_character_id: String,
    into_logical_character_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeparateCharacters {
    logical_character_ids: [String; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Voice {
    logical_character_id: String,
    voice_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Correct {
    correction: Correction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UndoCorrection {
    correction_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChapterSelection {
    chapter_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    logical_utterance_id: String,
    sample_frame: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaybackIntent {
    intent: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaybackRange {
    logical_utterance_id: String,
    take: ArtifactRef,
    start_frame: u64,
    end_frame: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaybackSpeed {
    playback_speed: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conditions {
    background_allowed: bool,
    thermal_state: String,
    power_connected: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Adopt {
    logical_utterance_id: String,
    take: ArtifactRef,
    derivation_key: String,
    quality: Quality,
    input_artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    timing: Option<ArtifactRef>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Quality {
    accepted: bool,
    diagnostic: bool,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reanchor {
    reading_book: ArtifactRef,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Compact {
    through_cursor: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileCmd {
    profile: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkRequest {
    scope: Scope,
    required_features: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    chapter_ids: Vec<String>,
    utterance_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceCapabilities {
    capabilities: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdoptAnalysis {
    operation_id: String,
    derivation_key: String,
    output: ArtifactRef,
    input_artifacts: Vec<ArtifactRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alternatives {
    logical_utterance_id: String,
    alternatives: Vec<Alternative>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Alternative {
    take: ArtifactRef,
    derivation_key: String,
    quality: Quality,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AddBookmark {
    bookmark: Bookmark,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveBookmark {
    bookmark_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetPronunciations {
    pronunciations: ArtifactRef,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvictHeardAudio {
    chapter_ids: Vec<String>,
}

fn structural(result: Value) -> Result<ApplyOutcome> {
    Ok(ApplyOutcome {
        result,
        event_kind: "structure",
        persist: PersistMode::Structural,
    })
}

fn apply(state: &mut BookState, cmd: &BookCommand, store: Option<&Store>) -> Result<ApplyOutcome> {
    let mut voices = VoiceInputs::new();
    match cmd.command_type.as_str() {
        "open_book" => {
            let p: Open = decode(&cmd.payload)?;
            if state.source_snapshot.is_some() {
                return Err(Error::domain("book_exists", "book is already open"));
            }
            validate_profile(&p.profile)?;
            crate::validation::reference(
                &p.source_snapshot,
                "whisperbook.source_snapshot",
                "application/json",
            )?;
            let mut grants = p.input_artifacts;
            grants.push(p.source_snapshot.clone());
            let s = store_required(store)?;
            let source = s.json(&p.source_snapshot, &grants)?;
            s.verify_closure(&source, &grants)?;
            state.source_snapshot = Some(p.source_snapshot);
            state.profile = p.profile;
            // Pre-publish initial empty cast_snapshot so read-only head() NEVER writes or fsyncs!
            state.cast_snapshot_ref = Some(s.write_json(&cast_snapshot(state))?);
            structural(json!({"opened": true, "profile_pinned": true}))
        }
        "accept_artifacts" => {
            let p: Accept = decode(&cmd.payload)?;
            if p.artifacts.is_empty() {
                return Err(Error::domain(
                    "invalid_command",
                    "artifacts must not be empty",
                ));
            }
            let mut grants = p.input_artifacts;
            grants.extend(p.artifacts.clone());
            let s = store_required(store)?;
            let pinned = pinned_model_assets(&state.profile);
            let mut documents = vec![];
            for r in &p.artifacts {
                validate_ref(r)?;
                let doc = if r.media_type == "application/json" {
                    let v = s.json(r, &grants)?;
                    s.verify_closure_with_pinned(&v, &grants, &pinned)?;
                    v
                } else {
                    if !s.unheld_pinned_model(r, &grants, &pinned) {
                        s.verify_bytes(r, &grants)?;
                    }
                    Value::Null
                };
                documents.push((r, doc));
            }
            for r in grants
                .iter()
                .filter(|r| r.schema_id == "whisperbook.script_fragment")
            {
                let manifest =
                    if let Some((_, doc)) = documents.iter().find(|(known, _)| *known == r) {
                        doc.clone()
                    } else {
                        s.json(r, &grants)?
                    };
                if let Ok(inner) = decode::<ArtifactRef>(&manifest["script"]) {
                    state.known_fragment_scripts.insert(inner);
                }
            }
            for (r, _) in &documents {
                if r.schema_id == "whisperbook.script" && state.known_fragment_scripts.contains(*r)
                {
                    return Err(Error::domain(
                        "unsupported_fragment_adoption",
                        "adopt the Script fragment manifest instead of its inner Script",
                    ));
                }
            }
            for (r, doc) in &documents {
                if r.schema_id == "whisperbook.reading_book" {
                    accept_reading(state, (*r).clone(), doc.clone(), s, &grants)?;
                }
            }
            windows::invalidate(state, &documents);
            for (r, doc) in &documents {
                if r.schema_id == "whisperbook.script" {
                    accept_script(state, (*r).clone(), doc.clone(), s, &mut voices)?;
                }
            }
            let only_renders = documents
                .iter()
                .all(|(r, _)| r.schema_id == "whisperbook.render_request");
            if !only_renders {
                rebuild_overlays(state, s, &mut voices)?;
                refresh_script(state, store)?;
            }
            resume_progressive_playback(state);
            for (r, doc) in &documents {
                if r.schema_id == "whisperbook.render_request" {
                    bind_render(state, (*r).clone(), doc, s, &grants)?;
                }
            }
            for r in p.artifacts {
                if !state.accepted_artifacts.contains(&r) {
                    state.accepted_artifacts.push(r);
                }
            }
            structural(json!({
                "accepted_artifacts": state.accepted_artifacts,
                "utterance_count": state.utterances.len(),
            }))
        }
        "adopt_script_fragment" => {
            let s = store_required(store)?;
            let res = windows::adopt(state, &cmd.payload, s, &mut voices)?;
            structural(res)
        }
        "accept_cast" => {
            let p: Cast = decode(&cmd.payload)?;
            if p.base_revision != state.revision {
                return Err(Error::domain(
                    "stale_proposal",
                    "cast proposal must be explicitly reconciled against current snapshot",
                ));
            }
            crate::validation::reference(
                &p.proposal,
                "whisperbook.cast_candidates",
                "application/json",
            )?;
            if !state.accepted_artifacts.contains(&p.proposal) {
                return Err(Error::domain(
                    "unaccepted_proposal",
                    "accept proposal artifact first",
                ));
            }
            let st = store_required(store)?;
            let doc = st.json_shared(&p.proposal, &state.accepted_artifacts)?;
            let expected_base = if state.cast_revision == 0 {
                Value::Null
            } else {
                let cref = match &state.cast_snapshot_ref {
                    Some(r) => r.clone(),
                    None => crate::artifact::reference(&cast_snapshot(state))?,
                };
                json!(cref)
            };
            if doc.get("base_cast") != Some(&expected_base) {
                return Err(Error::domain(
                    "stale_proposal",
                    "proposal base_cast must match current accepted cast",
                ));
            }
            let candidates = arr(&doc, "candidates")?
                .iter()
                .map(|v| field_str(v, "candidate_id"))
                .collect::<Result<BTreeSet<_>>>()?;
            let mut anchor_inputs = AnchorInputs::new(st);
            let docs = register::Docs::new(&mut anchor_inputs);
            let placer = state
                .reading_tree()
                .map(|reading| register::Placer::new(&reading, &docs))
                .transpose()?;
            let mut seen = BTreeSet::new();
            for binding in p.characters {
                if !candidates.contains(binding.candidate_id.as_str())
                    || !seen.insert(binding.candidate_id.clone())
                    || binding.logical_character_id.is_empty()
                    || register::NOT_CHARACTERS.contains(&binding.logical_character_id.as_str())
                {
                    return Err(Error::domain(
                        "invalid_cast",
                        "invalid or duplicate candidate/accepted ID",
                    ));
                }
                if state
                    .identity
                    .derived
                    .contains_key(&binding.logical_character_id)
                {
                    return Err(Error::domain(
                        "invalid_cast",
                        format!(
                            "{} is a derived speaker id; accept_cast cannot name it",
                            binding.logical_character_id
                        ),
                    ));
                }
                let candidate = arr(&doc, "candidates")?
                    .iter()
                    .find(|c| c["candidate_id"] == binding.candidate_id)
                    .unwrap();
                let resolved = candidate_anchors(state, candidate, &docs)?;
                let lines = resolved
                    .iter()
                    .map(|r| placer.as_ref().map(|pl| pl.evidence(r)))
                    .collect::<Vec<_>>();
                let description = !resolved.is_empty()
                    && resolved
                        .iter()
                        .all(|r| r.kind != Some(crate::identity::MentionKind::Name));
                let scope = lines
                    .iter()
                    .flatten()
                    .filter_map(|l| l.at)
                    .min()
                    .map(|pos| pos.chapter)
                    .filter(|_| description);
                let (anchors, kept): (Vec<_>, Vec<_>) = resolved
                    .into_iter()
                    .zip(lines)
                    .filter(|(_, l)| {
                        !description
                            || l.as_ref().and_then(|l| l.at).map(|pos| pos.chapter) == scope
                    })
                    .map(|(r, l)| (r.anchor.clone(), l))
                    .unzip();
                let kept = kept.into_iter().flatten().collect::<Vec<_>>();
                let overlapping = state
                    .characters
                    .values()
                    .filter(|c| {
                        !register::NOT_CHARACTERS.contains(&c.logical_character_id.as_str())
                    })
                    .filter(|c| {
                        placer.as_ref().is_some_and(|pl| {
                            let theirs =
                                register::recognition_anchors(state, &c.logical_character_id)
                                    .into_iter()
                                    .map(|a| pl.anchor(a))
                                    .collect::<Vec<_>>();
                            crate::identity::overlap(&kept, &theirs).holds()
                        })
                    })
                    .map(|c| c.logical_character_id.clone())
                    .collect::<Vec<_>>();
                let target = register::resolve(state, &binding.logical_character_id);
                if state.characters.contains_key(&target) {
                    let rebinding =
                        register::explicit_binding(state, &p.proposal, &binding.candidate_id)
                            .as_ref()
                            == Some(&target);
                    let other = overlapping.iter().find(|id| **id != target);
                    if !binding.confirmed_merge.unwrap_or(false) && !rebinding {
                        if let Some(other) = other {
                            return Err(Error::domain(
                                "unconfirmed_merge",
                                format!(
                                    "candidate {} overlaps {other} and {target}; confirmed_merge required",
                                    binding.candidate_id
                                ),
                            ));
                        }
                        if !overlapping.contains(&target) {
                            return Err(Error::domain(
                                "unconfirmed_merge",
                                format!(
                                    "candidate {} shares no anchors with {target}; confirmed_merge required",
                                    binding.candidate_id
                                ),
                            ));
                        }
                    }
                } else {
                    if let Some(other) = overlapping.first() {
                        return Err(Error::domain(
                            "invalid_cast",
                            format!(
                                "candidate {} anchors belong to accepted character {other}",
                                binding.candidate_id
                            ),
                        ));
                    }
                    state.characters.insert(
                        target.clone(),
                        Character {
                            logical_character_id: target.clone(),
                            aliases: vec![],
                            voice_id: None,
                            anchors: vec![],
                        },
                    );
                    let scope_chapter = scope
                        .zip(placer.as_ref())
                        .map(|(idx, pl)| pl.order.chapters[idx].clone());
                    state
                        .identity
                        .register
                        .entry(target.clone())
                        .or_insert_with(|| register::RegisterEntry::committed("accepted"))
                        .scope_chapter = scope_chapter;
                }
                let character = state.characters.get_mut(&target).expect("accepted");
                for alias in &binding.aliases {
                    if !character.aliases.contains(alias) {
                        character.aliases.push(alias.clone());
                    }
                }
                if let Some(entry) = state.identity.register.get_mut(&target) {
                    entry.named_labels.retain(|l| !binding.aliases.contains(l));
                    entry.placeholders.retain(|l| !binding.aliases.contains(l));
                    entry
                        .shown_only
                        .retain(|r| !anchors.iter().any(|a| (a.range.start, a.range.end) == *r));
                }
                let character = state.characters.get_mut(&target).expect("accepted");
                for anchor in anchors {
                    if !character.anchors.iter().any(|a| {
                        a.source_snapshot == anchor.source_snapshot
                            && a.range == anchor.range
                            && a.quote == anchor.quote
                    }) {
                        character.anchors.push(anchor);
                    }
                }
                register::bind(state, &p.proposal, &binding.candidate_id, &target);
                register::publish_labels(state, &target);
            }
            state.cast_proposal = Some(p.proposal);
            state.cast_revision += 1;
            let snap = cast_snapshot(state);
            state.cast_snapshot_ref = Some(st.write_json(&snap)?);
            if state.scripts.is_empty() && state.windows.is_none() {
                register::ensure_fresh(state, st)?;
            } else {
                rebuild_overlays(state, st, &mut voices)?;
                refresh_script(state, store)?;
            }
            structural(json!({"cast_snapshot": cast_snapshot(state)}))
        }
        "merge_characters" => {
            let p: MergeCharacters = decode(&cmd.payload)?;
            let st = store_required(store)?;
            let from = register::accept_for_listener(state, &p.logical_character_id, "merged", st)?;
            let into =
                register::accept_for_listener(state, &p.into_logical_character_id, "merged", st)?;
            if from == into {
                return Err(Error::domain(
                    "invalid_cast",
                    "a character cannot be merged into itself",
                ));
            }
            let before = state.utterances.clone();
            register::merge(state, &from, &into);
            state.cast_revision += 1;
            state.cast_snapshot_ref = Some(st.write_json(&cast_snapshot(state))?);
            rebuild_overlays(state, st, &mut voices)?;
            refresh_script(state, store)?;
            let affected = state
                .utterances
                .iter()
                .filter(|u| {
                    before.iter().any(|old| {
                        old.logical_utterance_id == u.logical_utterance_id
                            && (old.logical_character_id != u.logical_character_id
                                || old.voice_id != u.voice_id)
                    })
                })
                .map(|u| u.logical_utterance_id.clone())
                .collect::<Vec<_>>();
            structural(json!({
                "logical_character_id": from,
                "into_logical_character_id": into,
                "affected_utterance_ids": affected,
                "finish_current_utterance": state.playback.active_take.is_some(),
                "cast_snapshot": cast_snapshot(state),
            }))
        }
        "separate_characters" => {
            let p: SeparateCharacters = decode(&cmd.payload)?;
            let st = store_required(store)?;
            let [a, b] = p.logical_character_ids;
            let a = register::accept_for_listener(state, &a, "separated", st)?;
            let b = register::accept_for_listener(state, &b, "separated", st)?;
            if a == b {
                return Err(Error::domain(
                    "invalid_cast",
                    "a character cannot be separated from itself",
                ));
            }
            register::separate(state, &a, &b);
            if state.scripts.is_empty() && state.windows.is_none() {
                register::ensure_fresh(state, st)?;
            } else {
                rebuild_overlays(state, st, &mut voices)?;
                refresh_script(state, store)?;
            }
            state.cast_snapshot_ref = Some(st.write_json(&cast_snapshot(state))?);
            structural(json!({
                "logical_character_ids": [a, b],
                "cast_snapshot": cast_snapshot(state),
            }))
        }
        "set_voice" => {
            let mut p: Voice = decode(&cmd.payload)?;
            if p.voice_id.is_empty() {
                return Err(Error::domain("invalid_voice", "empty voice"));
            }
            if !register::NOT_CHARACTERS.contains(&p.logical_character_id.as_str()) {
                let id = register::resolve(state, &p.logical_character_id);
                if !state.characters.contains_key(&id) {
                    if !state.identity.derived.contains_key(&id) {
                        return Err(Error::domain("unknown_character", p.logical_character_id));
                    }
                    register::promote(state, &id, "voice", store_required(store)?)?;
                }
                p.logical_character_id = id;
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
            if !register::NOT_CHARACTERS.contains(&p.logical_character_id.as_str()) {
                state.cast_revision += 1;
                if let Some(st) = store {
                    state.cast_snapshot_ref = Some(st.write_json(&cast_snapshot(state))?);
                } else {
                    state.cast_snapshot_ref =
                        Some(crate::artifact::reference(&cast_snapshot(state))?);
                }
            }
            let mut affected = vec![];
            let mut bindings = BTreeMap::new();
            let rule = read_as_rule(state)?;
            let speaks = |u: &Utterance, st: &BookState| {
                windows::covered(st, u)
                    && (u.logical_character_id == p.logical_character_id
                        || (p.logical_character_id == "narrator"
                            && u.logical_character_id == "unknown"
                            && !register::voice_chosen(st, "unknown")))
            };
            for u in &state.utterances {
                if speaks(u, state) {
                    let script = windows::base(state, u)?;
                    let base_binding =
                        voice_binding(script, &p.voice_id, store_required(store)?, &mut voices)?;
                    bindings.insert(
                        u.logical_utterance_id.clone(),
                        crate::language::utterance_binding(
                            base_binding,
                            script,
                            &u.script_utterance_id,
                            rule.as_ref(),
                        )?,
                    );
                }
            }
            let mask: Vec<bool> = state.utterances.iter().map(|u| speaks(u, state)).collect();
            for (u, hit) in state.utterances.iter_mut().zip(mask) {
                if hit {
                    u.voice_id = p.voice_id.clone();
                    u.voice_binding = bindings[&u.logical_utterance_id].clone();
                    refresh_wanted(u, &state.profile, state.pronunciations.as_ref())?;
                    affected.push(u.logical_utterance_id.clone());
                }
            }
            if !state.scripts.is_empty() || state.windows.is_some() {
                rebuild_overlays(state, store_required(store)?, &mut voices)?;
                refresh_script(state, store)?;
            }
            structural(json!({
                "affected_utterance_ids": affected,
                "finish_current_utterance": state.playback.active_take.is_some(),
            }))
        }
        "correct" => {
            let p: Correct = decode(&cmd.payload)?;
            if p.correction.kind == "role" {
                return Err(Error::domain(
                    "unsupported_correction",
                    "passage role changes require a new accepted reading/segmentation",
                ));
            }
            if p.correction.correction_id.is_empty() || p.correction.logical_target_id.is_empty() {
                return Err(Error::domain("invalid_correction", "IDs must not be empty"));
            }
            if state
                .corrections
                .iter()
                .any(|r| r.correction.correction_id == p.correction.correction_id)
            {
                return Err(Error::domain(
                    "correction_id_conflict",
                    "correction IDs are immutable; issue a new correction",
                ));
            }
            if ![
                "speaker",
                "role",
                "text",
                "inclusion",
                "voice",
                "regenerate",
            ]
            .contains(&p.correction.kind.as_str())
            {
                return Err(Error::domain(
                    "invalid_correction",
                    "unknown correction kind",
                ));
            }
            validate_anchor(state, &p.correction.anchor, store)?;
            let speaker = register::resolve(state, &p.correction.value);
            if p.correction.kind == "speaker"
                && !state.characters.contains_key(&speaker)
                && state.identity.derived.contains_key(&speaker)
            {
                register::promote(state, &speaker, "corrected", store_required(store)?)?;
                register::ensure_fresh(state, store_required(store)?)?;
            }
            let placement = place(state, &p.correction.anchor, store_required(store)?)?;
            let affected = apply_correction(state, &p.correction, &placement, store, &mut voices)?;
            let correction_id = p.correction.correction_id.clone();
            state.corrections.push(CorrectionRecord {
                correction: p.correction,
                placement: placement.clone(),
                placement_history: vec![placement.clone()],
                active: true,
            });
            apply_chapter_selection(state);
            refresh_script(state, store)?;
            let pending = state.utterances.iter().any(|u| {
                affected.contains(&u.logical_utterance_id)
                    && u.included
                    && !u
                        .adopted_take
                        .as_ref()
                        .is_some_and(|t| t.wanted_key == u.wanted_key)
            });
            structural(json!({
                "correction_id": correction_id,
                "placement": placement,
                "affected_utterance_ids": affected,
                "regeneration_pending": pending,
            }))
        }
        "set_chapter_selection" => {
            let p: ChapterSelection = decode(&cmd.payload)?;
            let facts = state.reading_facts().ok_or_else(|| {
                Error::domain(
                    "reading_required",
                    "accept reading before chapter selection",
                )
            })?;
            let chapters = arr(facts.outline(), "chapters")?;
            let mut seen = BTreeSet::new();
            for id in &p.chapter_ids {
                if id.is_empty()
                    || !seen.insert(id)
                    || !chapters.iter().any(|c| c["chapter_id"] == *id)
                {
                    return Err(Error::domain(
                        "invalid_chapter_selection",
                        "unknown or duplicate chapter ID",
                    ));
                }
            }
            let previous: Vec<bool> = state.utterances.iter().map(|u| u.included).collect();
            state.chapter_selection = Some(p.chapter_ids.clone());
            apply_chapter_selection(state);
            refresh_script(state, store)?;
            let affected: Vec<&String> = state
                .utterances
                .iter()
                .zip(previous)
                .filter(|(u, old)| u.included != *old)
                .map(|(u, _)| &u.logical_utterance_id)
                .collect();
            structural(json!({
                "chapter_ids": p.chapter_ids,
                "affected_utterance_ids": affected,
                "finish_current_utterance": state.playback.active_take.is_some(),
            }))
        }
        "undo_correction" => {
            let p: UndoCorrection = decode(&cmd.payload)?;
            let record = state
                .corrections
                .iter_mut()
                .find(|r| r.correction.correction_id == p.correction_id && r.active)
                .ok_or_else(|| {
                    Error::domain(
                        "invalid_correction",
                        "unknown or already inactive correction",
                    )
                })?;
            record.active = false;
            let previous = state.utterances.clone();
            rebuild_overlays(state, store_required(store)?, &mut voices)?;
            refresh_script(state, store)?;
            let affected: Vec<String> = state
                .utterances
                .iter()
                .filter(|u| {
                    previous.iter().any(|old| {
                        old.logical_utterance_id == u.logical_utterance_id
                            && (old.semantic_key != u.semantic_key || old.included != u.included)
                    })
                })
                .map(|u| u.logical_utterance_id.clone())
                .collect();
            let pending = state.utterances.iter().any(|u| {
                affected.contains(&u.logical_utterance_id) && u.included && u.adopted_take.is_none()
            });
            structural(json!({
                "correction_id": p.correction_id,
                "affected_utterance_ids": affected,
                "regeneration_pending": pending,
            }))
        }
        "set_listening_position" => {
            let p: Position = decode(&cmd.payload)?;
            let u = find_u(state, &p.logical_utterance_id)?;
            if !placement_current(state, u) {
                return Err(Error::domain(
                    "stale_placement",
                    "accept a script for the current reading before seeking",
                ));
            }
            let same_utterance =
                state.playback.logical_utterance_id.as_ref() == Some(&p.logical_utterance_id);
            let pinned = state
                .playback
                .active_take
                .as_ref()
                .filter(|_| same_utterance);
            if let Some(t) = pinned.or(u.adopted_take.as_ref()) {
                if p.sample_frame > t.sample_frames {
                    return Err(Error::domain("invalid_range", "seek beyond take"));
                }
            } else if p.sample_frame != 0 {
                return Err(Error::domain(
                    "not_ready",
                    "cannot seek within unavailable audio",
                ));
            }
            state.playback.logical_utterance_id = Some(p.logical_utterance_id);
            if let Some(w) = &mut state.windows {
                w.waiting = None;
            }
            state.playback.sample_frame = p.sample_frame;
            state.pending_chapter_id = None;
            if !same_utterance {
                state.playback.active_take = None;
            }
            Ok(ApplyOutcome {
                result: json!({"position": state.playback, "heard_ranges_changed": false}),
                event_kind: "playback",
                persist: PersistMode::HotPlayback {
                    bump_revision: true,
                    heard_update: None,
                },
            })
        }
        "set_playback" => {
            let p: PlaybackIntent = decode(&cmd.payload)?;
            if !["playing", "paused"].contains(&p.intent.as_str()) {
                return Err(Error::domain("invalid_command", "invalid playback intent"));
            }
            state.playback.intent = p.intent;
            let current_index = state.playback.logical_utterance_id.as_ref().and_then(|id| {
                state
                    .utterances
                    .iter()
                    .position(|u| &u.logical_utterance_id == id)
            });
            if state.playback.active_take.is_none()
                && state.playback.logical_utterance_id.is_some()
                && current_index.is_none_or(|idx| !state.utterances[idx].included)
            {
                if let Some(idx) = current_index {
                    let previous = state.completed_through_chapter_id.clone();
                    advance_playback(state, idx);
                    state.completed_through_chapter_id = previous;
                } else {
                    state.playback.logical_utterance_id = None;
                }
            }
            if state.playback.logical_utterance_id.is_none() {
                resume_progressive_playback(state);
            }
            if state.playback.intent == "playing" && state.playback.active_take.is_none() {
                state.playback.active_take = state
                    .playback
                    .logical_utterance_id
                    .as_ref()
                    .and_then(|id| {
                        state
                            .utterances
                            .iter()
                            .find(|u| &u.logical_utterance_id == id)
                    })
                    .filter(|u| u.included && placement_current(state, u))
                    .and_then(|u| {
                        u.adopted_take
                            .as_ref()
                            .filter(|t| t.wanted_key == u.wanted_key)
                            .cloned()
                    });
            }
            Ok(ApplyOutcome {
                result: json!({"playback": state.playback}),
                event_kind: "playback",
                persist: PersistMode::HotPlayback {
                    bump_revision: true,
                    heard_update: None,
                },
            })
        }
        "set_playback_speed" => {
            let p: PlaybackSpeed = decode(&cmd.payload)?;
            if !p.playback_speed.is_finite() || !(0.5..=3.0).contains(&p.playback_speed) {
                return Err(Error::domain(
                    "invalid_command",
                    "playback_speed must be between 0.5 and 3.0",
                ));
            }
            state.playback.playback_speed = p.playback_speed;
            Ok(ApplyOutcome {
                result: json!({"playback_speed": state.playback.playback_speed}),
                event_kind: "playback",
                persist: PersistMode::HotPlayback {
                    bump_revision: true,
                    heard_update: None,
                },
            })
        }
        "record_playback" => record_playback(state, decode(&cmd.payload)?, store, &mut voices),
        "set_conditions" => {
            let p: Conditions = decode(&cmd.payload)?;
            if !["normal", "warm", "hot", "critical"].contains(&p.thermal_state.as_str()) {
                return Err(Error::domain("invalid_conditions", "unknown thermal state"));
            }
            state.conditions = json!({
                "background_allowed": p.background_allowed,
                "thermal_state": p.thermal_state,
                "power_connected": p.power_connected,
            });
            structural(json!({"conditions": state.conditions}))
        }
        "adopt_take" => {
            let res = adopt_take(state, decode(&cmd.payload)?, store_required(store)?)?;
            structural(res)
        }
        "request_work" => {
            let p: WorkRequest = decode(&cmd.payload)?;
            if !p.required_features.is_empty() {
                return Err(Error::domain(
                    "unsupported_feature",
                    "required work features are not implemented",
                ));
            }
            for id in &p.scope.utterance_ids {
                find_u(state, id)?;
            }
            for id in &p.scope.chapter_ids {
                if !state.utterances.iter().any(|u| &u.chapter_id == id) {
                    return Err(Error::domain("unknown_chapter", id));
                }
            }
            state.requested_scope = serde_json::to_value(p.scope)?;
            structural(work_view(state, store)?)
        }
        "reanchor" => {
            let p: Reanchor = decode(&cmd.payload)?;
            if state.reading_book.as_ref() != Some(&p.reading_book) {
                return Err(Error::domain(
                    "unaccepted_reading",
                    "accept new reading first",
                ));
            }
            let mut corrections = std::mem::take(&mut state.corrections);
            for r in &mut corrections {
                let placement = place(state, &r.correction.anchor, store_required(store)?)?;
                r.placement = placement.clone();
                r.placement_history.push(placement.clone());
            }
            state.corrections = corrections;
            rebuild_overlays(state, store_required(store)?, &mut voices)?;
            refresh_script(state, store)?;
            structural(json!({
                "placements": state
                    .corrections
                    .iter()
                    .map(|r| json!({"correction_id": r.correction.correction_id, "placement": r.placement}))
                    .collect::<Vec<_>>(),
            }))
        }
        "set_profile" => {
            let p: ProfileCmd = decode(&cmd.payload)?;
            validate_profile(&p.profile)?;
            state.profile = p.profile;
            if !state.scripts.is_empty() || state.windows.is_some() {
                rebuild_overlays(state, store_required(store)?, &mut voices)?;
                refresh_script(state, store)?;
            }
            structural(json!({"profile_pinned": true, "profile": state.profile}))
        }
        "set_alternatives" => {
            let p: Alternatives = decode(&cmd.payload)?;
            for a in &p.alternatives {
                validate_ref(&a.take)?;
                if a.derivation_key.len() != 64 {
                    return Err(Error::domain(
                        "invalid_alternative",
                        "invalid derivation key",
                    ));
                }
            }
            find_u_mut(state, &p.logical_utterance_id)?.alternatives = p
                .alternatives
                .iter()
                .map(serde_json::to_value)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            structural(json!({"metadata_only": true}))
        }
        "set_cast_processor" => {
            let res = set_cast_processor(state, decode(&cmd.payload)?)?;
            structural(res)
        }
        "set_voice_capabilities" => {
            let p: VoiceCapabilities = decode(&cmd.payload)?;
            let caps = crate::capabilities::Capabilities::parse(&p.capabilities)?;
            require_voice_pinned_entry(&caps, &state.profile)?;
            state.voice_capabilities = Some(p.capabilities);
            if !state.scripts.is_empty() || state.windows.is_some() {
                rebuild_overlays(state, store_required(store)?, &mut voices)?;
                refresh_script(state, store)?;
            }
            let policy = voice_policy(state)?.ok_or_else(|| {
                Error::domain(
                    "reading_required",
                    "accept a reading before recording voice capabilities",
                )
            })?;
            structural(json!({"voice_language_policy": policy}))
        }
        "adopt_analysis" => {
            let res = adopt_analysis(state, decode(&cmd.payload)?, store_required(store)?)?;
            structural(res)
        }
        "compact_events" => {
            let p: Compact = decode(&cmd.payload)?;
            if p.through_cursor > state.event_cursor {
                return Err(Error::domain(
                    "invalid_cursor",
                    "cannot compact future events",
                ));
            }
            state.compacted_through = state.compacted_through.max(p.through_cursor);
            structural(json!({"compacted_through": state.compacted_through}))
        }
        "add_bookmark" => {
            let p: AddBookmark = decode(&cmd.payload)?;
            if p.bookmark.bookmark_id.is_empty() || p.bookmark.created_at.is_empty() {
                return Err(Error::domain(
                    "invalid_command",
                    "bookmark_id and created_at must not be empty",
                ));
            }
            if state
                .bookmarks
                .iter()
                .any(|b| b.bookmark_id == p.bookmark.bookmark_id)
            {
                return Err(Error::domain(
                    "bookmark_id_conflict",
                    "bookmark ID already exists",
                ));
            }
            validate_anchor(state, &p.bookmark.anchor, store)?;
            state.bookmarks.push(p.bookmark.clone());
            state.bookmarks.sort_by(|a, b| {
                (&a.created_at, &a.bookmark_id).cmp(&(&b.created_at, &b.bookmark_id))
            });
            Ok(ApplyOutcome {
                result: json!({"bookmark": p.bookmark}),
                event_kind: "structure",
                persist: PersistMode::HotBookmark {
                    added: Some(p.bookmark),
                    removed: None,
                },
            })
        }
        "remove_bookmark" => {
            let p: RemoveBookmark = decode(&cmd.payload)?;
            let Some(pos) = state
                .bookmarks
                .iter()
                .position(|b| b.bookmark_id == p.bookmark_id)
            else {
                return Err(Error::domain("invalid_command", "unknown bookmark_id"));
            };
            state.bookmarks.remove(pos);
            Ok(ApplyOutcome {
                result: json!({"removed_bookmark_id": p.bookmark_id}),
                event_kind: "structure",
                persist: PersistMode::HotBookmark {
                    added: None,
                    removed: Some(p.bookmark_id),
                },
            })
        }
        "set_pronunciations" => {
            let p: SetPronunciations = decode(&cmd.payload)?;
            crate::validation::reference(
                &p.pronunciations,
                "whisperbook.pronunciation_intents",
                "application/json",
            )?;
            let st = store_required(store)?;
            let doc = st.json(&p.pronunciations, std::slice::from_ref(&p.pronunciations))?;
            crate::validation::pronunciations(&doc)?;
            if !state.accepted_artifacts.contains(&p.pronunciations) {
                state.accepted_artifacts.push(p.pronunciations.clone());
            }
            let prev_keys: HashMap<String, String> = state
                .utterances
                .iter()
                .map(|u| (u.logical_utterance_id.clone(), u.wanted_key.clone()))
                .collect();
            state.pronunciations = Some(p.pronunciations.clone());
            for u in &mut state.utterances {
                refresh_wanted(u, &state.profile, state.pronunciations.as_ref())?;
            }
            if !state.scripts.is_empty() || state.windows.is_some() {
                refresh_script(state, store)?;
            }
            let affected: Vec<String> = state
                .utterances
                .iter()
                .filter(|u| prev_keys.get(&u.logical_utterance_id) != Some(&u.wanted_key))
                .map(|u| u.logical_utterance_id.clone())
                .collect();
            structural(json!({
                "pronunciations": p.pronunciations,
                "affected_utterance_ids": affected,
            }))
        }
        "evict_heard_audio" => {
            let p: EvictHeardAudio = decode(&cmd.payload)?;
            if p.chapter_ids.is_empty() {
                return Err(Error::domain(
                    "invalid_command",
                    "chapter_ids must not be empty",
                ));
            }
            let facts = state.reading_facts().ok_or_else(|| {
                Error::domain("reading_required", "accept reading before evicting audio")
            })?;
            let chapters = arr(facts.outline(), "chapters")?;
            let mut seen = BTreeSet::new();
            for cid in &p.chapter_ids {
                if cid.is_empty()
                    || !seen.insert(cid)
                    || !chapters.iter().any(|c| c["chapter_id"] == *cid)
                {
                    return Err(Error::domain(
                        "unknown_chapter",
                        format!("unknown or duplicate chapter {cid}"),
                    ));
                }
            }
            let pinned_sha = state
                .playback
                .active_take
                .as_ref()
                .map(|t| t.take.sha256.clone());
            let mut evicted_count = 0u64;
            for u in &mut state.utterances {
                if !seen.contains(&u.chapter_id) || !u.heard_complete {
                    continue;
                }
                if let Some(t) = &u.adopted_take {
                    if pinned_sha.as_deref() != Some(t.take.sha256.as_str()) {
                        u.adopted_take = None;
                        evicted_count += 1;
                    }
                }
                let before = u.prior_takes.len();
                u.prior_takes
                    .retain(|t| pinned_sha.as_deref() == Some(t.take.sha256.as_str()));
                evicted_count += (before - u.prior_takes.len()) as u64;
            }
            structural(json!({
                "evicted_chapter_ids": p.chapter_ids,
                "evicted_take_count": evicted_count,
            }))
        }
        _ => Err(Error::domain("unsupported_command", &cmd.command_type)),
    }
}

fn validate_profile(profile: &Value) -> Result<()> {
    let p: ExecutionProfile = serde_json::from_value(profile.clone())
        .map_err(|e| Error::domain("invalid_profile", e.to_string()))?;
    if p.profile_id.is_empty() || p.adapter_id.is_empty() || p.adapter_version.is_empty() {
        return Err(Error::domain(
            "invalid_profile",
            "profile fields must be pinned",
        ));
    }
    for asset in &p.model_assets {
        validate_ref(asset)?;
    }
    for reserved in ["profile_hash", "effective_key"] {
        if p.semantic_settings.contains_key(reserved) {
            return Err(Error::domain(
                "invalid_profile",
                format!("{reserved} is reserved for render helper metadata"),
            ));
        }
    }
    Ok(())
}

fn find_u<'a>(s: &'a BookState, id: &str) -> Result<&'a Utterance> {
    s.utterances
        .iter()
        .find(|u| u.logical_utterance_id == id)
        .ok_or_else(|| Error::domain("unknown_utterance", id))
}

fn find_u_mut<'a>(s: &'a mut BookState, id: &str) -> Result<&'a mut Utterance> {
    s.utterances
        .iter_mut()
        .find(|u| u.logical_utterance_id == id)
        .ok_or_else(|| Error::domain("unknown_utterance", id))
}

fn voice_binding(
    script: &Value,
    voice_id: &str,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<Value> {
    voices.binding(script, voice_id, store)
}

fn frozen_speaker_voice(
    s: &BookState,
    script: &Value,
    logical_character_id: &str,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<Option<String>> {
    let assignment_ref: ArtifactRef = decode(&script["voice_assignment"])?;
    let assignment = voices.assignment(&assignment_ref, store)?;
    if matches!(logical_character_id, "narrator" | "unknown") {
        return Ok(Some(field_str(&assignment, "narrator_voice_id")?.into()));
    }
    let mut assigned = BTreeMap::new();
    for item in arr(&assignment, "assignments")? {
        if item["speaker_kind"] != "candidate" {
            continue;
        }
        let candidate = field_str(item, "candidate_id")?;
        let explicit = decode::<ArtifactRef>(&assignment["cast_candidates"])
            .ok()
            .and_then(|artifact| register::explicit_binding(s, &artifact, candidate))
            .is_some_and(|id| id == logical_character_id);
        let by_lines = script["chapter_id"].as_str().is_some_and(|chapter| {
            register::chapter_speaker(s, chapter, candidate)
                .is_some_and(|id| id == logical_character_id)
        });
        if (explicit || by_lines)
            && assigned
                .insert(candidate, field_str(item, "voice_id")?)
                .is_some()
        {
            return Err(Error::domain(
                "invalid_voice_assignment",
                "duplicate candidate voice assignment",
            ));
        }
    }
    for item in arr(script, "utterances")? {
        if let Some(voice) = item["candidate_id"]
            .as_str()
            .and_then(|id| assigned.get(id))
        {
            return Ok(Some((*voice).into()));
        }
    }
    for item in arr(&assignment, "assignments")? {
        if let Some(voice) = item["candidate_id"]
            .as_str()
            .and_then(|id| assigned.get(id))
        {
            return Ok(Some((*voice).into()));
        }
    }
    Ok(None)
}

fn speaker_voice(
    s: &BookState,
    chapter_id: &str,
    logical_character_id: &str,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<String> {
    if let Some(voice) = s
        .characters
        .get(logical_character_id)
        .and_then(|c| c.voice_id.clone())
    {
        return Ok(voice);
    }
    if let Some(voice) = register::character_voice(s, logical_character_id) {
        return Ok(voice);
    }
    if let Some(voice) = s
        .characters
        .get("narrator")
        .filter(|_| logical_character_id == "unknown")
        .and_then(|c| c.voice_id.clone())
    {
        return Ok(voice);
    }
    let script = windows::chapter_base(s, chapter_id)
        .ok_or_else(|| Error::domain("script_required", "missing chapter"))?;
    if let Some(voice) = frozen_speaker_voice(s, script, logical_character_id, store, voices)? {
        return Ok(voice);
    }
    let mut visited = BTreeSet::from([chapter_id]);
    for u in &s.utterances {
        if !visited.insert(u.chapter_id.as_str()) {
            continue;
        }
        if let Some(script) = windows::chapter_base(s, &u.chapter_id) {
            if let Some(voice) =
                frozen_speaker_voice(s, script, logical_character_id, store, voices)?
            {
                return Ok(voice);
            }
        }
    }
    Err(Error::domain(
        "missing_voice",
        "accepted speaker has no frozen suggestion; choose a voice explicitly",
    ))
}

fn actual_voice_binding(render: &Value) -> Value {
    json!({
        "engine_id": render["engine_id"],
        "preset_id": render["preset_id"],
        "language": render["language"],
        "model_assets": render["model_assets"],
    })
}

/// Strip `runtime_hints` and `timing_granularity` so toggling threads/accelerator/word-timing
/// never invalidates cached speech takes!
fn speech_semantic_profile_value(profile: &Value) -> Value {
    let mut sem = crate::analysis::semantic_profile_value(profile);
    if let Some(obj) = sem["semantic_settings"].as_object_mut() {
        obj.remove("timing_granularity");
    }
    sem
}

fn refresh_wanted(
    u: &mut Utterance,
    profile: &Value,
    pronunciations: Option<&ArtifactRef>,
) -> Result<()> {
    let wanted = key(&json!({
        "version": ARTIFACT_SCHEMA_VERSION,
        "text": u.text,
        "voice_binding": u.voice_binding,
        "profile": speech_semantic_profile_value(profile),
        "pronunciation_digest": pronunciations.map(|r| r.sha256.as_str()),
        "variant_id": u.variant_id,
    }))?;
    if wanted == u.semantic_key {
        return Ok(());
    }
    if let Some(t) = u.adopted_take.take() {
        u.prior_takes.push(t);
    }
    u.wanted_key = wanted.clone();
    u.semantic_key = wanted;
    u.render_request = None;
    Ok(())
}

fn cast_snapshot(s: &BookState) -> Value {
    json!({
        "schema_id": "whisperbook.cast_snapshot",
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "revision_id": format!("{}:cast:{}", s.book_id, s.cast_revision),
        "characters": s
            .characters
            .values()
            .filter(|c| !register::NOT_CHARACTERS.contains(&c.logical_character_id.as_str()))
            .map(|c| {
                let mut v = json!({
                    "logical_character_id": c.logical_character_id,
                    "labels": c.aliases,
                    "anchors": c.anchors,
                });
                if let Some(voice) = &c.voice_id {
                    v["voice_id"] = json!(voice);
                }
                v
            })
            .collect::<Vec<_>>(),
        "bindings": cast_bindings(s),
        "redirects": s.identity.redirects,
    })
}

fn cast_bindings(s: &BookState) -> Vec<Value> {
    register::published_bindings(s)
}

fn candidate_anchors(
    s: &BookState,
    candidate: &Value,
    docs: &register::Docs,
) -> Result<Vec<std::rc::Rc<register::Resolved>>> {
    let mut resolved = vec![];
    for evidence in arr(candidate, "evidence")? {
        if let Some(r) = register::resolve_mention(s, docs, evidence)? {
            validate_anchor_cached(s, &r.anchor, docs)?;
            resolved.push(r);
        }
    }
    Ok(resolved)
}

fn accept_reading(
    s: &mut BookState,
    r: ArtifactRef,
    doc: Value,
    store: &Store,
    grants: &[ArtifactRef],
) -> Result<()> {
    let raw_ref: ArtifactRef = decode(&doc["raw_book"])?;
    let raw = store.json_shared(&raw_ref, grants)?;
    let source_text: ArtifactRef = decode(&raw["source_text"])?;
    if source_text.schema_id != "whisperbook.source_bytes" || source_text.media_type != "text/plain"
    {
        return Err(Error::domain(
            "invalid_artifact",
            "raw source_text must be source_bytes text/plain",
        ));
    }
    if Some(decode::<ArtifactRef>(&raw["source_snapshot"])?) != s.source_snapshot {
        return Err(Error::domain(
            "dependency_mismatch",
            "reading belongs to a different original source",
        ));
    }
    crate::language::validate_reading(&doc)?;
    let mut ids = BTreeSet::new();
    arr(&doc, "source_map")?;
    for block in arr(&doc, "blocks")? {
        let id = field_str(block, "block_id")?;
        if !ids.insert(id) {
            return Err(Error::domain("invalid_artifact", "duplicate reading block"));
        }
        field_str(block, "text")?;
        for range in arr(block, "source_ranges")? {
            let _: TextRange = decode(range)?;
        }
    }
    if s.source_text.is_none() {
        s.source_text = Some(source_text);
    }
    s.reading.accept(&r, doc);
    s.reading_book = Some(r);
    s.identity.stale = true;

    let mut records = std::mem::take(&mut s.corrections);
    for record in &mut records {
        let p = place(s, &record.correction.anchor, store)?;
        record.placement = p.clone();
        record.placement_history.push(p);
    }
    s.corrections = records;
    Ok(())
}

fn accept_script(
    s: &mut BookState,
    r: ArtifactRef,
    doc: Value,
    store: &Store,
    voices: &mut VoiceInputs,
) -> Result<()> {
    crate::validation::reference(&r, "whisperbook.script", "application/json")?;
    crate::validation::script(&doc)?;
    if arr(&doc, "utterances")?
        .iter()
        .any(|u| u.get("read_as").is_some())
    {
        return Err(Error::domain(
            "invalid_script",
            "read_as is set only by the Conductor in effective Scripts",
        ));
    }
    let rule = read_as_rule(s)?;
    let previous = s.utterances.clone();
    if Some(decode::<ArtifactRef>(&doc["reading_book"])?) != s.reading_book {
        return Err(Error::domain(
            "stale_script",
            "script does not use accepted reading",
        ));
    }
    let chapter = field_str(&doc, "chapter_id")?.to_owned();
    if s.windows
        .as_ref()
        .is_some_and(|w| w.chapters.contains_key(&chapter))
    {
        return Err(Error::domain(
            "unsupported_fragment_adoption",
            "whole Script cannot replace window coverage",
        ));
    }
    if !s.has_reading() {
        return Err(Error::domain(
            "reading_required",
            "accept reading before script",
        ));
    }

    s.scripts.insert(chapter.clone(), doc.clone());
    s.identity.stale = true;
    register::ensure_fresh(s, store)?;

    let reading_tree = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept reading before script"))?;
    let reading = &*reading_tree;
    let blocks: HashMap<&str, &Value> = arr(reading, "blocks")?
        .iter()
        .map(|v| Ok((field_str(v, "block_id")?, v)))
        .collect::<Result<_>>()?;

    let mut fresh = vec![];
    let mut ids = BTreeSet::new();
    let mut ranges = BTreeMap::<String, Vec<TextRange>>::new();
    for item in arr(&doc, "utterances")? {
        let block = field_str(item, "block_id")?.to_owned();
        let range: TextRange = decode(&item["range"])?;
        let original_text = field_str(item, "text")?.to_owned();
        let source = blocks
            .get(block.as_str())
            .ok_or_else(|| Error::domain("invalid_script", "unknown block"))?;
        if range.slice(field_str(source, "text")?)? != original_text {
            return Err(Error::domain(
                "invalid_script",
                "script text disagrees with reading byte range",
            ));
        }
        if original_text.is_empty() {
            return Err(Error::domain("invalid_script", "empty utterance"));
        }
        crate::language::check_script_utterance(reading, &doc, item)?;
        let script_id = field_str(item, "utterance_id")?.to_owned();
        if !ids.insert(script_id.clone()) {
            return Err(Error::domain(
                "invalid_script",
                "duplicate script utterance ID",
            ));
        }
        let id = format!(
            "lu-{}",
            &key(&json!({"book": s.book_id, "block": block, "range": range}))?[..24]
        );
        let logical_character_id = match register::heard_speaker(s, &id) {
            Some(heard) => heard,
            None => register::speaker(s, &chapter, item)?,
        };
        let chosen = register::character_voice(s, &logical_character_id);
        let voice =
            chosen.unwrap_or_else(|| field_str(item, "voice_id").unwrap_or_default().into());
        if voice.is_empty() {
            return Err(Error::domain("invalid_voice", "empty script voice"));
        }
        let binding = crate::language::utterance_binding(
            voice_binding(&doc, &voice, store, voices)?,
            &doc,
            &script_id,
            rule.as_ref(),
        )?;
        let old = s.utterances.iter().find(|u| u.logical_utterance_id == id);
        let mut u = if let Some(old) = old {
            old.clone()
        } else {
            Utterance {
                logical_utterance_id: id,
                script_utterance_id: script_id.clone(),
                chapter_id: chapter.clone(),
                block_id: block.clone(),
                range: range.clone(),
                original_text: original_text.clone(),
                text: original_text.clone(),
                logical_character_id: logical_character_id.clone(),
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
        if u.script_utterance_id != script_id || u.block_id != block || u.range != range {
            u.placement_epoch += 1;
        }
        u.script_utterance_id = script_id;
        u.chapter_id = chapter.clone();
        u.block_id = block.clone();
        u.range = range.clone();
        u.original_text = original_text.clone();
        u.text = original_text;
        u.logical_character_id = logical_character_id;
        u.voice_id = voice;
        u.voice_binding = binding;
        u.included = true;
        refresh_wanted(&mut u, &s.profile, s.pronunciations.as_ref())?;
        ranges.entry(block).or_default().push(range);
        fresh.push(u);
    }

    for list in ranges.values_mut() {
        list.sort_by_key(|r| r.start);
        for pair in list.windows(2) {
            if pair[0].end > pair[1].start {
                return Err(Error::domain("invalid_script", "overlapping utterances"));
            }
        }
    }

    let mut others: Vec<Utterance> = s
        .utterances
        .iter()
        .filter(|u| u.chapter_id != chapter)
        .cloned()
        .collect();
    others.extend(fresh);
    s.utterances = others;

    let mut order: HashMap<(String, String), (usize, usize)> = HashMap::new();
    for (ci, c) in arr(reading, "chapters")?.iter().enumerate() {
        let cid = field_str(c, "chapter_id")?;
        for (bi, b) in arr(c, "block_ids")?.iter().enumerate() {
            if let Some(b) = b.as_str() {
                order.insert((cid.to_owned(), b.to_owned()), (ci, bi));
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

    s.scripts.insert(chapter.clone(), doc.clone());
    s.script_refs.insert(chapter, r.clone());
    s.script = Some(doc);
    s.script_ref = Some(r);

    let records = s.corrections.clone();
    for record in records.iter().filter(|r| r.active) {
        apply_correction(
            s,
            &record.correction,
            &record.placement,
            Some(store),
            voices,
        )?;
    }
    apply_chapter_selection(s);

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
    Ok(())
}

fn validate_anchor(s: &BookState, a: &Anchor, store: Option<&Store>) -> Result<()> {
    if Some(&a.source_snapshot) != s.source_snapshot.as_ref() {
        return Err(Error::domain(
            "invalid_anchor",
            "anchor must retain original source snapshot",
        ));
    }
    let store = store_required(store)?;
    let content = s
        .source_text
        .as_ref()
        .ok_or_else(|| {
            Error::domain(
                "reading_required",
                "original extracted source_text is required for anchors",
            )
        })?
        .clone();
    let bytes = store.read(&content, std::slice::from_ref(&content))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::domain("invalid_anchor", "original source is not UTF-8"))?;
    validate_anchor_text(a, text)
}

fn validate_anchor_cached(s: &BookState, a: &Anchor, docs: &register::Docs) -> Result<()> {
    if Some(&a.source_snapshot) != s.source_snapshot.as_ref() {
        return Err(Error::domain(
            "invalid_anchor",
            "anchor must retain original source snapshot",
        ));
    }
    let content = s.source_text.as_ref().ok_or_else(|| {
        Error::domain(
            "reading_required",
            "original extracted source_text is required for anchors",
        )
    })?;
    let text = docs.text(content, "invalid_anchor", "original source is not UTF-8")?;
    validate_anchor_text(a, text.as_str())
}

fn validate_anchor_text(a: &Anchor, text: &str) -> Result<()> {
    if a.range.slice(text)? != a.quote {
        return Err(Error::domain(
            "invalid_anchor",
            "quote does not match immutable original range",
        ));
    }
    if !text[..a.range.start].ends_with(&a.prefix) || !text[a.range.end..].starts_with(&a.suffix) {
        return Err(Error::domain("invalid_anchor", "source context mismatch"));
    }
    Ok(())
}

fn place(s: &BookState, a: &Anchor, store: &Store) -> Result<Placement> {
    let reading = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept reading before correction"))?;
    let reading = &*reading;
    let mut direct_matches = vec![];
    let mut quote_matches = vec![];
    let raw_ref: ArtifactRef = decode(&reading["raw_book"])?;
    let raw = store.json_shared(&raw_ref, std::slice::from_ref(&raw_ref))?;
    let raw_blocks = arr(&raw, "blocks")?;
    let mut maps_by_block: Option<HashMap<&str, Vec<&Value>>> = None;
    let mut raw_by_id: Option<HashMap<String, &Value>> = None;

    for block in arr(reading, "blocks")? {
        let text = field_str(block, "text")?;
        let block_id = field_str(block, "block_id")?;
        let mut direct = false;
        let source_ranges = arr(block, "source_ranges")?;
        if source_ranges.len() == 1 {
            let sr: TextRange = decode(&source_ranges[0])?;
            if sr.end >= sr.start
                && sr.end - sr.start == text.len()
                && a.range.start >= sr.start
                && a.range.end <= sr.end
            {
                let r = TextRange {
                    start: a.range.start - sr.start,
                    end: a.range.end - sr.start,
                };
                if r.slice(text).ok() == Some(a.quote.as_str()) {
                    direct_matches.push((block_id.to_owned(), r));
                    direct = true;
                }
            }
        }
        if !direct {
            let mut starts = BTreeSet::new();
            let mut ends = BTreeSet::new();
            if maps_by_block.is_none() {
                let mut index: HashMap<&str, Vec<&Value>> = HashMap::new();
                for map in arr(reading, "source_map")? {
                    if let Some(id) = map["block_id"].as_str() {
                        index.entry(id).or_default().push(map);
                    }
                }
                maps_by_block = Some(index);
            }
            let maps = maps_by_block
                .as_ref()
                .and_then(|idx| idx.get(block_id))
                .map(Vec::as_slice)
                .unwrap_or_default();
            for &map in maps {
                let raw_by_id = raw_by_id.get_or_insert_with(|| {
                    let mut idx = HashMap::new();
                    for b in raw_blocks {
                        idx.entry(b["block_id"].to_string()).or_insert(b);
                    }
                    idx
                });
                let raw_block = *raw_by_id
                    .get(&map["raw_block_id"].to_string())
                    .ok_or_else(|| Error::domain("invalid_source_map", "unknown raw block"))?;
                let source: TextRange = decode(&raw_block["source_range"])?;
                let rr: TextRange = decode(&map["raw_range"])?;
                let prepared: TextRange = decode(&map["reading_range"])?;
                if rr.slice(field_str(raw_block, "text")?)? != prepared.slice(text)? {
                    return Err(Error::domain(
                        "invalid_source_map",
                        "source map bytes differ",
                    ));
                }
                let start = source
                    .start
                    .checked_add(rr.start)
                    .ok_or_else(|| Error::domain("invalid_source_map", "offset overflow"))?;
                let end = source
                    .start
                    .checked_add(rr.end)
                    .ok_or_else(|| Error::domain("invalid_source_map", "offset overflow"))?;
                if start <= a.range.start && a.range.start < end {
                    starts.insert(prepared.start + a.range.start - start);
                }
                if start < a.range.end && a.range.end <= end {
                    ends.insert(prepared.start + a.range.end - start);
                }
            }
            for start in starts {
                for end in &ends {
                    let range = TextRange { start, end: *end };
                    if range.start < range.end && range.slice(text).is_ok() {
                        direct_matches.push((block_id.to_owned(), range));
                        direct = true;
                    }
                }
            }
        }
        if !direct && !a.quote.is_empty() {
            for (start, _) in text.match_indices(&a.quote) {
                let end = start + a.quote.len();
                if text[..start].ends_with(&a.prefix) && text[end..].starts_with(&a.suffix) {
                    quote_matches.push((block_id.to_owned(), TextRange { start, end }));
                }
            }
        }
    }
    let mut matches = if direct_matches.is_empty() {
        quote_matches
    } else {
        direct_matches
    };
    if matches.len() == 1 {
        let (block_id, range) = matches.remove(0);
        Ok(Placement {
            status: "attached".into(),
            block_id: Some(block_id),
            range: Some(range),
        })
    } else {
        Ok(Placement {
            status: if matches.is_empty() {
                "unplaced"
            } else {
                "ambiguous"
            }
            .into(),
            block_id: None,
            range: None,
        })
    }
}

fn apply_correction(
    s: &mut BookState,
    c: &Correction,
    p: &Placement,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> Result<Vec<String>> {
    if p.status != "attached" {
        return Ok(vec![]);
    }
    let rule = read_as_rule(s)?;
    let block = p.block_id.as_ref().unwrap();
    let range = p.range.as_ref().unwrap();
    let targets: Vec<usize> = s
        .utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| {
            windows::covered(s, u)
                && &u.block_id == block
                && u.range.start <= range.start
                && u.range.end >= range.end
        })
        .map(|(i, _)| i)
        .collect();
    let mut affected = vec![];
    let speaker = register::resolve(s, &c.value);
    for index in targets {
        if c.kind == "speaker"
            && !register::NOT_CHARACTERS.contains(&speaker.as_str())
            && !s.characters.contains_key(&speaker)
        {
            return Err(Error::domain("unknown_character", &c.value));
        }
        let corrected_voice = if c.kind == "speaker" {
            Some(speaker_voice(
                s,
                &s.utterances[index].chapter_id,
                &speaker,
                store_required(store)?,
                voices,
            )?)
        } else {
            None
        };
        let u = &mut s.utterances[index];
        if &u.block_id != block || range.start < u.range.start || range.end > u.range.end {
            continue;
        }
        match c.kind.as_str() {
            "speaker" => {
                u.logical_character_id = speaker.clone();
                u.voice_id = corrected_voice.unwrap();
            }
            "voice" => {
                if c.value.is_empty() {
                    return Err(Error::domain("invalid_voice", "empty voice"));
                }
                u.voice_id = c.value.clone();
            }
            "text" => {
                let mut edits: Vec<(TextRange, String)> = s
                    .corrections
                    .iter()
                    .filter(|r| {
                        r.active
                            && r.correction.kind == "text"
                            && r.placement.status == "attached"
                            && r.placement.block_id.as_ref() == Some(block)
                    })
                    .filter_map(|r| {
                        r.placement
                            .range
                            .as_ref()
                            .map(|rng| (rng.clone(), r.correction.value.clone()))
                    })
                    .collect();
                if !s
                    .corrections
                    .iter()
                    .any(|r| r.correction.correction_id == c.correction_id)
                {
                    edits.push((range.clone(), c.value.clone()));
                }
                edits.retain(|(r, _)| r.start >= u.range.start && r.end <= u.range.end);
                edits.sort_by_key(|(r, _)| r.start);
                for pair in edits.windows(2) {
                    if pair[0].0.end > pair[1].0.start {
                        return Err(Error::domain(
                            "overlapping_corrections",
                            "reconcile overlapping text edits explicitly",
                        ));
                    }
                }
                let mut text = u.original_text.clone();
                for (r, value) in edits.into_iter().rev() {
                    let local = TextRange {
                        start: r.start - u.range.start,
                        end: r.end - u.range.start,
                    };
                    local.slice(&text)?;
                    text.replace_range(local.start..local.end, &value);
                }
                if u.text != text {
                    u.heard_complete = false;
                }
                u.text = text;
            }
            "inclusion" => {
                u.included = match c.value.as_str() {
                    "include" | "true" => true,
                    "skip" | "false" => false,
                    _ => {
                        return Err(Error::domain(
                            "invalid_correction",
                            "inclusion expects include/skip",
                        ));
                    }
                };
            }
            "regenerate" => {
                if c.value.is_empty() {
                    return Err(Error::domain(
                        "invalid_correction",
                        "regeneration variant must be explicit",
                    ));
                }
                u.variant_id = c.value.clone();
                u.heard_complete = false;
            }
            "role" => {}
            _ => return Err(Error::domain("invalid_correction", "invalid kind")),
        }
        if c.kind == "voice" || c.kind == "speaker" {
            let script = windows::base_parts(&s.scripts, s.windows.as_ref(), u)?;
            u.voice_binding = crate::language::utterance_binding(
                voice_binding(script, &u.voice_id, store_required(store)?, voices)?,
                script,
                &u.script_utterance_id,
                rule.as_ref(),
            )?;
        }
        if c.kind != "inclusion" {
            refresh_wanted(u, &s.profile, s.pronunciations.as_ref())?;
        }
        affected.push(u.logical_utterance_id.clone());
    }
    Ok(affected)
}

fn apply_chapter_selection(s: &mut BookState) {
    let facts = s.reading_facts();
    for u in &mut s.utterances {
        let mut passage_included = facts
            .as_ref()
            .and_then(|f| f.first_spoken(&u.block_id))
            .unwrap_or(true);
        for r in s.corrections.iter().filter(|r| {
            r.active && r.correction.kind == "inclusion" && r.placement.status == "attached"
        }) {
            if r.placement.block_id.as_ref() == Some(&u.block_id)
                && r.placement
                    .range
                    .as_ref()
                    .is_some_and(|range| u.range.start <= range.start && u.range.end >= range.end)
            {
                passage_included = matches!(r.correction.value.as_str(), "include" | "true");
            }
        }
        u.included = passage_included
            && s.chapter_selection
                .as_ref()
                .is_none_or(|ids| ids.contains(&u.chapter_id));
    }
}

fn rebuild_overlays(s: &mut BookState, store: &Store, voices: &mut VoiceInputs) -> Result<()> {
    register::ensure_fresh(s, store)?;
    let previous = s.utterances.clone();
    let rule = read_as_rule(s)?;

    let speakers = s
        .utterances
        .iter()
        .map(|u| {
            if !windows::covered(s, u) {
                return Ok(None);
            }
            let item = arr(windows::base(s, u)?, "utterances")?
                .iter()
                .find(|item| item["utterance_id"] == u.script_utterance_id)
                .ok_or_else(|| Error::domain("invalid_script", "missing base utterance"))?;
            let speaker = match register::heard_speaker(s, &u.logical_utterance_id) {
                Some(heard) => heard,
                None => register::speaker(s, &u.chapter_id, item)?,
            };
            let voice = register::character_voice(s, &speaker);
            Ok(Some((speaker, voice)))
        })
        .collect::<Result<Vec<_>>>()?;

    for (u, base) in s.utterances.iter_mut().zip(speakers) {
        let Some((speaker, voice)) = base else {
            continue;
        };
        let script = windows::base_parts(&s.scripts, s.windows.as_ref(), u)?;
        let item = arr(script, "utterances")?
            .iter()
            .find(|item| item["utterance_id"] == u.script_utterance_id)
            .ok_or_else(|| Error::domain("invalid_script", "missing base utterance"))?;
        u.logical_character_id = speaker;
        u.voice_id =
            voice.unwrap_or_else(|| field_str(item, "voice_id").unwrap_or_default().into());
        u.voice_binding = crate::language::utterance_binding(
            voice_binding(script, &u.voice_id, store, voices)?,
            script,
            &u.script_utterance_id,
            rule.as_ref(),
        )?;
        u.text = u.original_text.clone();
        u.included = true;
        u.variant_id = s.profile["semantic_settings"]["variant_id"]
            .as_str()
            .unwrap_or("initial")
            .into();
        refresh_wanted(u, &s.profile, s.pronunciations.as_ref())?;
    }

    for r in s.corrections.clone().iter().filter(|r| r.active) {
        apply_correction(s, &r.correction, &r.placement, Some(store), voices)?;
    }
    apply_chapter_selection(s);

    let mut earlier: HashMap<&str, Vec<&Utterance>> = HashMap::new();
    for old in &previous {
        earlier
            .entry(old.logical_utterance_id.as_str())
            .or_default()
            .push(old);
    }
    for u in &mut s.utterances {
        if let Some(old) = earlier
            .get(u.logical_utterance_id.as_str())
            .and_then(|olds| olds.iter().find(|old| old.semantic_key == u.semantic_key))
        {
            u.wanted_key = old.wanted_key.clone();
            u.render_request = old.render_request.clone();
            u.adopted_take = old.adopted_take.clone();
            u.prior_takes = old.prior_takes.clone();
            u.heard_complete = old.heard_complete;
        } else {
            let text_sha = crate::artifact::digest(u.text.as_bytes());
            u.heard_complete = u.adopted_take.iter().chain(u.prior_takes.iter()).any(|t| {
                t.semantic_text_sha256 == text_sha
                    && u.heard_ranges
                        .get(&t.take.sha256)
                        .is_some_and(|ranges| ranges.as_slice() == [[0, t.sample_frames]])
            });
        }
    }

    let candidates: Vec<AdoptedTake> = s
        .utterances
        .iter()
        .filter(|u| u.render_request.is_none())
        .flat_map(|u| u.prior_takes.iter().rev().cloned())
        .collect();
    for take in candidates {
        let Ok(doc) = store.json(&take.take, std::slice::from_ref(&take.take)) else {
            continue;
        };
        let Ok(render_ref) = decode::<ArtifactRef>(&doc["render_request"]) else {
            continue;
        };
        let Ok(render) = store.json(&render_ref, std::slice::from_ref(&render_ref)) else {
            continue;
        };
        let Ok(script) = decode::<ArtifactRef>(&render["script"]) else {
            continue;
        };
        let Ok(map) = decode::<ArtifactRef>(&render["realized_text_map"]) else {
            continue;
        };
        let grants = vec![render_ref.clone(), script, map];
        let _ = bind_render_checked(s, render_ref, &render, store, &grants, true);
    }
    Ok(())
}

fn refresh_script(s: &mut BookState, store: Option<&Store>) -> Result<()> {
    if s.scripts.is_empty() && s.windows.is_none() {
        return Ok(());
    }
    let facts = s
        .reading_facts()
        .ok_or_else(|| Error::domain("reading_required", "reading required for projection"))?;
    let book_language = facts.outline()["language"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let rule = read_as_rule(s)?;

    let mut edits: BTreeMap<String, Vec<(TextRange, String, String)>> = BTreeMap::new();
    for record in &s.corrections {
        if record.active
            && record.correction.kind == "text"
            && record.placement.status == "attached"
            && s.utterances.iter().any(|u| {
                record.placement.block_id.as_ref() == Some(&u.block_id)
                    && record
                        .placement
                        .range
                        .as_ref()
                        .is_some_and(|r| u.range.start <= r.start && u.range.end >= r.end)
            })
        {
            if let (Some(block), Some(range)) =
                (&record.placement.block_id, &record.placement.range)
            {
                edits.entry(block.clone()).or_default().push((
                    range.clone(),
                    record.correction.value.clone(),
                    record.correction.correction_id.clone(),
                ));
            }
        }
    }

    let mut reading = if edits.is_empty() {
        if let Some(error) = facts.block_ids_error() {
            return Err(error);
        }
        None
    } else {
        let reading_base = s
            .reading_tree()
            .ok_or_else(|| Error::domain("reading_required", "reading required for projection"))?;
        Some((*reading_base).clone())
    };

    if let Some(reading) = reading.as_mut() {
        for block in reading["blocks"]
            .as_array_mut()
            .ok_or_else(|| Error::domain("invalid_artifact", "missing reading blocks"))?
        {
            let id = field_str(block, "block_id")?.to_owned();
            if let Some(list) = edits.get_mut(&id) {
                list.sort_by_key(|(r, _, _)| r.start);
                for pair in list.windows(2) {
                    if pair[0].0.end > pair[1].0.start {
                        return Err(Error::domain(
                            "overlapping_corrections",
                            "overlapping reading projection edits",
                        ));
                    }
                }
                let replaced: Vec<(TextRange, String)> = list
                    .iter()
                    .map(|(range, value, _)| (range.clone(), value.clone()))
                    .collect();
                *block = crate::language::project_block(&book_language, block, &replaced)?;
            }
        }
        if !edits.is_empty() {
            let mut projected_map = vec![];
            for map in arr(reading, "source_map")? {
                let block = field_str(map, "block_id")?;
                let original: TextRange = decode(&map["reading_range"])?;
                let raw: TextRange = decode(&map["raw_range"])?;
                if original.end < original.start
                    || raw.end < raw.start
                    || original.end - original.start != raw.end - raw.start
                {
                    return Err(Error::domain(
                        "invalid_source_map",
                        "exact source map spans must have equal byte lengths",
                    ));
                }
                let list = edits.get(block);
                let mut pieces = vec![original.clone()];
                if let Some(list) = list {
                    for (edit, _, _) in list {
                        let mut next = vec![];
                        for piece in pieces {
                            if edit.end <= piece.start || edit.start >= piece.end {
                                next.push(piece);
                            } else {
                                if piece.start < edit.start {
                                    next.push(TextRange {
                                        start: piece.start,
                                        end: edit.start,
                                    });
                                }
                                if edit.end < piece.end {
                                    next.push(TextRange {
                                        start: edit.end,
                                        end: piece.end,
                                    });
                                }
                            }
                        }
                        pieces = next;
                    }
                }
                for piece in pieces {
                    if piece.start == piece.end {
                        continue;
                    }
                    let shift = list
                        .map(|list| {
                            list.iter()
                                .filter(|(r, _, _)| r.end <= piece.start)
                                .map(|(r, value, _)| {
                                    value.len() as i128 - (r.end - r.start) as i128
                                })
                                .sum::<i128>()
                        })
                        .unwrap_or(0);
                    let start = usize::try_from(piece.start as i128 + shift).map_err(|_| {
                        Error::domain("invalid_range", "source map offset overflow")
                    })?;
                    let mut segment = map.clone();
                    segment["reading_range"] =
                        json!({"start": start, "end": start + piece.end - piece.start});
                    segment["raw_range"] = json!({
                        "start": raw.start + piece.start - original.start,
                        "end": raw.start + piece.end - original.start,
                    });
                    projected_map.push(segment);
                }
            }
            reading["source_map"] = json!(projected_map);
            let mut correction_map = vec![];
            for (block, list) in &edits {
                for (range, value, id) in list {
                    let shift = list
                        .iter()
                        .filter(|(r, _, _)| r.end <= range.start && r != range)
                        .map(|(r, value, _)| value.len() as i128 - (r.end - r.start) as i128)
                        .sum::<i128>();
                    let start = usize::try_from(range.start as i128 + shift)
                        .map_err(|_| Error::domain("invalid_range", "correction map overflow"))?;
                    let record = s
                        .corrections
                        .iter()
                        .find(|r| &r.correction.correction_id == id)
                        .unwrap();
                    correction_map.push(json!({
                        "correction_id": id,
                        "block_id": block,
                        "reading_range": {"start": start, "end": start + value.len()},
                        "original_reading_range": range,
                        "anchor": record.correction.anchor,
                    }));
                }
            }
            reading["correction_map"] = json!(correction_map);
        }
    }

    let projected_reading = if let Some(mut reading) = reading {
        reading["projection_of"] = json!(s.reading_book);
        reading["correction_ids"] = json!(edits
            .values()
            .flatten()
            .map(|(_, _, id)| id)
            .collect::<Vec<_>>());
        Some(if let Some(store) = store {
            store.write_json(&reading)?
        } else {
            crate::artifact::reference(&reading)?
        })
    } else {
        s.reading_book.clone()
    };

    // Index utterances by (chapter_id, script_utterance_id) for O(1) script refresh.
    let utt_index: HashMap<(&str, &str), usize> = s
        .utterances
        .iter()
        .enumerate()
        .map(|(i, u)| ((u.chapter_id.as_str(), u.script_utterance_id.as_str()), i))
        .collect();

    let mut script_updates = Vec::new();
    for mut script in s.scripts.values().cloned().collect::<Vec<_>>() {
        let chapter = field_str(&script, "chapter_id")?.to_owned();
        if s.utterances
            .iter()
            .any(|u| u.chapter_id == chapter && !placement_current(s, u))
        {
            continue;
        }
        let originals = arr(&script, "utterances")?.clone();
        let mut effective = vec![];
        for original in originals {
            let id = field_str(&original, "utterance_id")?;
            if let Some(&idx) = utt_index.get(&(chapter.as_str(), id)) {
                let u = &s.utterances[idx];
                if !u.included {
                    continue;
                }
                let mut item = original;
                item["text"] = json!(u.text);
                item["voice_id"] = json!(u.voice_id);
                if let Some(read_as) =
                    crate::language::utterance_read_as(&script, &item, rule.as_ref())
                {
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
                let start = usize::try_from(u.range.start as i128 + delta)
                    .map_err(|_| Error::domain("invalid_range", "projected range overflow"))?;
                item["range"] = json!({"start": start, "end": start + u.text.len()});
                if u.logical_character_id == "narrator" || u.logical_character_id == "unknown" {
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
                effective.push(item);
            }
        }
        script["utterances"] = json!(effective);
        script["reading_book"] = json!(projected_reading);
        if let Some(pron) = &s.pronunciations {
            script["pronunciations"] = json!(pron);
        } else if let Some(obj) = script.as_object_mut() {
            obj.remove("pronunciations");
        }
        let next_ref = crate::artifact::reference(&script)?;
        if s.script_refs.get(&chapter) == Some(&next_ref) {
            continue;
        }
        let reference = if let Some(store) = store {
            store.write_json(&script)?
        } else {
            next_ref
        };
        script_updates.push((chapter, reference));
    }
    for (chapter, reference) in script_updates {
        s.script_refs.insert(chapter, reference.clone());
        s.script_ref = Some(reference);
    }
    windows::refresh(s, &projected_reading, &edits, rule.as_ref(), store)?;
    Ok(())
}

fn reading_chapter_ids(s: &BookState) -> Vec<String> {
    s.reading_facts()
        .as_ref()
        .and_then(|r| r.outline()["chapters"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| c["chapter_id"].as_str().map(str::to_owned))
        .collect()
}

fn chapter_selected(s: &BookState, chapter: &str) -> bool {
    s.chapter_selection
        .as_ref()
        .is_none_or(|ids| ids.iter().any(|id| id == chapter))
}

fn chapter_waits_for_script(s: &BookState, chapter: &str) -> bool {
    if !chapter_selected(s, chapter) {
        return false;
    }
    if let Some(c) = s.windows.as_ref().and_then(|w| w.chapters.get(chapter)) {
        return !c.complete();
    }
    if let Some(script) = s.scripts.get(chapter) {
        let utterances: Vec<&Utterance> = s
            .utterances
            .iter()
            .filter(|u| u.chapter_id == chapter)
            .collect();
        if utterances.iter().all(|u| placement_current(s, u))
            && (!utterances.is_empty() || script["reading_book"] == json!(s.reading_book))
        {
            return false;
        }
    }
    let Some(facts) = s.reading_facts() else {
        return false;
    };
    let Some(chapter) = facts.outline()["chapters"]
        .as_array()
        .and_then(|chapters| chapters.iter().find(|c| c["chapter_id"] == chapter))
    else {
        return false;
    };
    chapter["block_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|id| {
            let included_explicitly = s.corrections.iter().any(|r| {
                r.active
                    && r.correction.kind == "inclusion"
                    && matches!(r.correction.value.as_str(), "include" | "true")
                    && r.placement.status == "attached"
                    && r.placement
                        .block_id
                        .as_ref()
                        .is_some_and(|block| id == block)
            });
            included_explicitly || id.as_str().is_some_and(|id| facts.any_spoken(id))
        })
}

enum Onward {
    WindowLine(String),
    Gap(String, u64),
    Script(String),
    Line(String),
    Nothing,
}

fn onward(s: &BookState) -> Onward {
    let chapters = reading_chapter_ids(s);
    let start = s
        .pending_chapter_id
        .as_ref()
        .and_then(|id| chapters.iter().position(|c| c == id))
        .or_else(|| {
            s.completed_through_chapter_id
                .as_ref()
                .and_then(|id| chapters.iter().position(|c| c == id).map(|index| index + 1))
        })
        .unwrap_or(0);
    for chapter in chapters.into_iter().skip(start) {
        if !chapter_selected(s, &chapter) {
            continue;
        }
        let from = s
            .windows
            .as_ref()
            .and_then(|w| w.waiting.as_ref())
            .filter(|(id, _)| id == &chapter)
            .map(|(_, ordinal)| *ordinal)
            .unwrap_or(0);
        if let Some(next) = windows::next(s, &chapter, from) {
            match next {
                windows::Next::Utterance(id) => return Onward::WindowLine(id),
                windows::Next::Gap(ordinal) => return Onward::Gap(chapter, ordinal),
                windows::Next::Complete => continue,
            }
        }
        if chapter_waits_for_script(s, &chapter) {
            return Onward::Script(chapter);
        }
        if let Some(u) = s.utterances.iter().find(|u| {
            u.chapter_id == chapter && u.included && !u.heard_complete && placement_current(s, u)
        }) {
            return Onward::Line(u.logical_utterance_id.clone());
        }
    }
    Onward::Nothing
}

fn resume_progressive_playback(s: &mut BookState) {
    if s.playback.logical_utterance_id.is_some() {
        return;
    }
    s.playback.sample_frame = 0;
    match onward(s) {
        Onward::WindowLine(id) => {
            s.playback.logical_utterance_id = Some(id);
            s.pending_chapter_id = None;
            if let Some(w) = &mut s.windows {
                w.waiting = None;
            }
        }
        Onward::Gap(chapter, ordinal) => {
            s.pending_chapter_id = Some(chapter.clone());
            if let Some(w) = &mut s.windows {
                w.waiting = Some((chapter, ordinal));
            }
        }
        Onward::Script(chapter) => s.pending_chapter_id = Some(chapter),
        Onward::Line(id) => {
            s.playback.logical_utterance_id = Some(id);
            s.pending_chapter_id = None;
        }
        Onward::Nothing => s.pending_chapter_id = None,
    }
}

pub(crate) fn playback_ended(s: &BookState) -> bool {
    s.playback.logical_utterance_id.is_none()
        && s.completed_through_chapter_id.is_some()
        && matches!(onward(s), Onward::Nothing)
}

fn advance_playback(s: &mut BookState, position: usize) {
    let chapter = s.utterances[position].chapter_id.clone();
    if s.windows
        .as_ref()
        .is_some_and(|w| w.chapters.contains_key(&chapter))
    {
        let from = windows::ordinal(s, &s.utterances[position]) + 1;
        s.playback.logical_utterance_id = None;
        s.playback.sample_frame = 0;
        s.playback.active_take = None;
        match windows::next(s, &chapter, from) {
            Some(windows::Next::Utterance(id)) => {
                s.playback.logical_utterance_id = Some(id);
                s.pending_chapter_id = None;
            }
            Some(windows::Next::Gap(ordinal)) => {
                s.pending_chapter_id = Some(chapter.clone());
                if let Some(w) = &mut s.windows {
                    w.waiting = Some((chapter, ordinal));
                }
            }
            _ => {
                s.completed_through_chapter_id = Some(chapter);
                s.pending_chapter_id = None;
                if let Some(w) = &mut s.windows {
                    w.waiting = None;
                }
                resume_progressive_playback(s);
            }
        }
        return;
    }
    s.playback.logical_utterance_id = s
        .utterances
        .iter()
        .skip(position + 1)
        .take_while(|u| u.chapter_id == chapter)
        .find(|u| u.included)
        .map(|u| u.logical_utterance_id.clone());
    s.playback.sample_frame = 0;
    s.playback.active_take = None;
    s.pending_chapter_id = None;
    if s.playback.logical_utterance_id.is_none() {
        s.completed_through_chapter_id = Some(chapter);
        resume_progressive_playback(s);
    }
}

fn record_playback(
    s: &mut BookState,
    p: PlaybackRange,
    store: Option<&Store>,
    voices: &mut VoiceInputs,
) -> Result<ApplyOutcome> {
    if p.start_frame >= p.end_frame {
        return Err(Error::domain(
            "invalid_range",
            "playback range must be nonempty",
        ));
    }
    let pinned = s
        .playback
        .active_take
        .as_ref()
        .filter(|_| s.playback.logical_utterance_id.as_ref() == Some(&p.logical_utterance_id));
    if pinned.is_some_and(|take| take.take != p.take) {
        return Err(Error::domain(
            "stale_take",
            "playback evidence must bind the exact pinned sounding take",
        ));
    }
    let active = s
        .playback
        .active_take
        .as_ref()
        .filter(|t| {
            t.take == p.take
                && s.playback.logical_utterance_id.as_ref() == Some(&p.logical_utterance_id)
        })
        .cloned();
    let u = find_u_mut(s, &p.logical_utterance_id)?;
    let take = u
        .adopted_take
        .as_ref()
        .filter(|t| t.take == p.take)
        .cloned()
        .or(active)
        .ok_or_else(|| {
            Error::domain(
                "stale_take",
                "playback evidence must bind adopted or pinned active take",
            )
        })?;
    if p.end_frame > take.sample_frames {
        return Err(Error::domain(
            "invalid_range",
            "playback frames beyond exact take",
        ));
    }
    let ranges = u.heard_ranges.entry(p.take.sha256.clone()).or_default();
    ranges.push([p.start_frame, p.end_frame]);
    ranges.sort_by_key(|r| r[0]);
    let mut merged: Vec<[u64; 2]> = vec![];
    for range in ranges.iter() {
        if let Some(last) = merged.last_mut() {
            if range[0] <= last[1] {
                last[1] = last[1].max(range[1]);
                continue;
            }
        }
        merged.push(*range);
    }
    *ranges = merged.clone();
    u.heard_complete |= ranges.len() == 1
        && ranges[0] == [0, take.sample_frames]
        && take.semantic_text_sha256 == crate::artifact::digest(u.text.as_bytes());
    let complete = u.heard_complete;

    // Check if hearing this line commits a derived identity or publishes new anchors.
    let cast_rev_before = s.cast_revision;
    let identity_changed = register::record_heard(s, &p.logical_utterance_id, store, voices)?;
    let cast_published = s.cast_revision != cast_rev_before;
    if identity_changed {
        let store = store_required(store)?;
        rebuild_overlays(s, store, voices)?;
        refresh_script(s, Some(store))?;
    }

    if s.playback.logical_utterance_id.as_ref() == Some(&p.logical_utterance_id) {
        s.playback.sample_frame = p.end_frame;
        if p.end_frame == take.sample_frames {
            let pos = s
                .utterances
                .iter()
                .position(|u| u.logical_utterance_id == p.logical_utterance_id)
                .unwrap();
            advance_playback(s, pos);
        }
    }

    let result = json!({
        "logical_utterance_id": p.logical_utterance_id,
        "heard_complete": complete,
        "playback": s.playback,
    });

    // Hot path (ADR 0026): when no cast promotion/publication mutated structural state,
    // update ONLY `book_playback` + `book_heard_ranges` without rewriting `books.state_json`
    // and without bumping structural `books.revision`!
    if identity_changed || cast_published {
        Ok(ApplyOutcome {
            result,
            event_kind: "playback",
            persist: PersistMode::Structural,
        })
    } else {
        Ok(ApplyOutcome {
            result,
            event_kind: "playback",
            persist: PersistMode::HotPlayback {
                bump_revision: false,
                heard_update: Some((p.logical_utterance_id, p.take.sha256, merged, complete)),
            },
        })
    }
}

fn adopt_take(s: &mut BookState, p: Adopt, store: &Store) -> Result<Value> {
    let u = find_u(s, &p.logical_utterance_id)?;
    if !placement_current(s, u) {
        return Err(Error::domain(
            "stale_placement",
            "take placement is absent from the accepted reading",
        ));
    }
    if !u.included {
        return Err(Error::domain("excluded_utterance", "utterance is skipped"));
    }
    if !p.quality.accepted || p.quality.diagnostic || p.quality.reason.trim().is_empty() {
        return Err(Error::domain(
            "quality_rejected",
            "take needs explicit non-diagnostic quality acceptance",
        ));
    }
    let take = crate::validation::json(store, &p.take, "whisperbook.take", &p.input_artifacts)?;
    crate::validation::take(&take)?;
    let pinned = pinned_model_assets(&s.profile);
    store.verify_closure_with_pinned(&take, &p.input_artifacts, &pinned)?;

    let render_ref: ArtifactRef = decode(&take["render_request"])?;
    let render = crate::validation::json(
        store,
        &render_ref,
        "whisperbook.render_request",
        &p.input_artifacts,
    )?;
    crate::validation::render(&render)?;

    let profile = work_profile(&s.profile, &u.variant_id);
    validate_render_profile(&render, &profile)?;
    let canonical_key = render_key(&render, &profile)?;

    // Support both 2-step (`voice.prepare` -> `accept_artifacts` -> `voice.synthesize`) and
    // 1-step composite `voice.render` (where `render_request` arrives alongside `take`)!
    if u.render_request.is_some() && u.wanted_key != canonical_key {
        return Err(Error::domain(
            "stale_wanted_key",
            "take derivation disagrees with bound render_request",
        ));
    }
    if p.derivation_key != canonical_key {
        return Err(Error::domain(
            "stale_wanted_key",
            "derivation_key disagrees with canonical v2 synthesis identity",
        ));
    }

    let script_ref: ArtifactRef = decode(&render["script"])?;
    let script =
        crate::validation::json(store, &script_ref, "whisperbook.script", &p.input_artifacts)?;
    crate::validation::script(&script)?;
    let source_utterance = arr(&script, "utterances")?
        .iter()
        .find(|v| v["utterance_id"] == render["utterance_id"])
        .ok_or_else(|| Error::domain("invalid_take", "render utterance absent from script"))?;
    let realized_range: TextRange = decode(&source_utterance["range"])?;
    if source_utterance["text"] != u.text
        || source_utterance["voice_id"] != render["voice_id"]
        || actual_voice_binding(&render) != u.voice_binding
        || render["variant_id"] != u.variant_id
        || take["variant_id"] != u.variant_id
    {
        return Err(Error::domain(
            "dependency_mismatch",
            "take text/voice/variant differs from scoped wanted work",
        ));
    }
    // Pronunciation digest must match book's pinned pronunciations if set.
    let render_pron: Option<ArtifactRef> = render
        .get("pronunciations")
        .filter(|v| !v.is_null())
        .map(decode)
        .transpose()?;
    if render_pron != s.pronunciations {
        return Err(Error::domain(
            "dependency_mismatch",
            "render_request pronunciations differ from book pronunciations",
        ));
    }

    let engine = field_str(&render, "engine_id")?;
    if engine.contains("diagnostic") || render["semantic_settings"]["diagnostic"] == true {
        return Err(Error::domain(
            "quality_rejected",
            "diagnostic audio is not narration",
        ));
    }

    let map_ref: ArtifactRef = decode(&render["realized_text_map"])?;
    let map = crate::validation::json(
        store,
        &map_ref,
        "whisperbook.realized_text_map",
        &p.input_artifacts,
    )?;
    crate::validation::realization(&map)?;
    if map["script"] != render["script"]
        || map["utterance_id"] != render["utterance_id"]
        || map["engine_text"] != render["engine_text"]
    {
        return Err(Error::domain(
            "dependency_mismatch",
            "realization map does not bind actual render request",
        ));
    }
    let engine_text = field_str(&render, "engine_text")?;
    if engine_text.trim().is_empty() {
        return Err(Error::domain("invalid_take", "empty engine text"));
    }
    let mut reading_end = realized_range.start;
    let mut engine_end = 0;
    for segment in arr(&map, "segments")? {
        let rr: TextRange = decode(&segment["reading_range"])?;
        let er: TextRange = decode(&segment["engine_range"])?;
        if rr.start < realized_range.start || rr.end < realized_range.start {
            return Err(Error::domain(
                "invalid_realization_map",
                "reading map precedes utterance",
            ));
        }
        TextRange {
            start: rr.start - realized_range.start,
            end: rr.end - realized_range.start,
        }
        .slice(&u.text)?;
        er.slice(engine_text)?;
        if rr.start != reading_end || er.start != engine_end {
            return Err(Error::domain(
                "invalid_realization_map",
                "map has gaps or overlaps",
            ));
        }
        reading_end = rr.end;
        engine_end = er.end;
    }
    if reading_end != realized_range.start + u.text.len() || engine_end != engine_text.len() {
        return Err(Error::domain(
            "invalid_realization_map",
            "map does not cover submitted text",
        ));
    }

    let audio: ArtifactRef = decode(&take["audio"])?;
    let encoding = field_str(&take, "encoding")?.to_owned();
    crate::validation::audio(&audio, &encoding)?;
    let bytes = store.read(&audio, &p.input_artifacts)?;
    let frames = field_u64(&take, "sample_frames")?;
    let rate = field_u64(&take, "sample_rate")?;
    let channels = field_u64(&take, "channels")?;
    let pre_skip = take.get("pre_skip_frames").and_then(Value::as_u64);
    if frames == 0 || rate == 0 || channels == 0 || channels > 32 {
        return Err(Error::domain("invalid_audio", "invalid frame metadata"));
    }
    if render["semantic_settings"]["sample_rate"]
        .as_u64()
        .is_some_and(|expected| expected != rate)
    {
        return Err(Error::domain(
            "invalid_audio",
            "take sample rate differs from prepared output timeline",
        ));
    }
    crate::validation::validate_audio_bytes(&bytes, &encoding, frames, rate, channels, pre_skip)?;

    // Validate standalone timing if provided, or inline_timing embedded in take v2!
    let mut has_inline_timing = false;
    if let Some(inline) = take.get("inline_timing").filter(|v| !v.is_null()) {
        let intervals = arr(inline, "intervals")?;
        crate::validation::validate_timing_intervals(intervals, engine_text, frames)?;
        has_inline_timing = true;
    }
    if let Some(timing_ref) = &p.timing {
        let timing =
            crate::validation::json(store, timing_ref, "whisperbook.timing", &p.input_artifacts)?;
        crate::validation::timing(&timing)?;
        store.verify_closure_with_pinned(&timing, &p.input_artifacts, &pinned)?;
        if timing["take"] != serde_json::to_value(&p.take)?
            || timing["audio"] != serde_json::to_value(&audio)?
            || timing["render_request"] != serde_json::to_value(&render_ref)?
            || timing["sample_rate"] != rate
        {
            return Err(Error::domain(
                "stale_timing",
                "timing must bind exact take/audio/render timeline",
            ));
        }
        crate::validation::validate_timing_intervals(
            arr(&timing, "intervals")?,
            engine_text,
            frames,
        )?;
    }

    let adopted = AdoptedTake {
        take: p.take.clone(),
        audio,
        timing: p.timing,
        wanted_key: canonical_key,
        sample_frames: frames,
        sample_rate: rate,
        channels,
        semantic_text_sha256: crate::artifact::digest(u.text.as_bytes()),
        encoding: Some(encoding),
    };
    if has_inline_timing {
        s.inline_timed_takes.insert(p.take.sha256.clone());
    }
    let u = find_u_mut(s, &p.logical_utterance_id)?;
    u.wanted_key = adopted.wanted_key.clone();
    u.render_request = Some(render_ref);
    if let Some(old) = u.adopted_take.replace(adopted) {
        if old.take != p.take {
            u.prior_takes.push(old);
        }
    }
    Ok(json!({
        "logical_utterance_id": p.logical_utterance_id,
        "take": p.take,
        "playback_intent": s.playback.intent,
        "autoplay_requested": false,
    }))
}

/// Ordered voice work intentions using `awaited_index` uniformly for BOTH whole-script
/// and windowed books (ADR 0026 gap-priority fix!).
fn voice_work_order(s: &BookState) -> Result<Vec<plan::Wanted>> {
    let current = s.playback.logical_utterance_id.as_ref();
    let current_index = match current {
        Some(id) => s
            .utterances
            .iter()
            .position(|u| &u.logical_utterance_id == id),
        None => awaited_index(s),
    };
    let scope: Scope = decode(&s.requested_scope)?;
    let facts: Vec<plan::LineFacts> = s
        .utterances
        .iter()
        .map(|u| plan::LineFacts {
            included: u.included,
            placement_current: placement_current(s, u),
            prepared: u
                .adopted_take
                .as_ref()
                .is_some_and(|t| t.wanted_key == u.wanted_key),
            in_scope: (scope.utterance_ids.is_empty()
                || scope.utterance_ids.contains(&u.logical_utterance_id))
                && (scope.chapter_ids.is_empty() || scope.chapter_ids.contains(&u.chapter_id)),
            heard: u.heard_complete,
            sounding: current == Some(&u.logical_utterance_id) && s.playback.active_take.is_some(),
        })
        .collect();
    Ok(plan::voice_order(&facts, current_index))
}

fn voice_work_item(
    s: &BookState,
    priority: u64,
    index: usize,
    use_voice_render: bool,
) -> Result<Value> {
    let u = &s.utterances[index];
    let script = windows::effective(s, u)?;
    let profile = work_profile(&s.profile, &u.variant_id);
    let (operation, payload, key_phase) = if let Some(render) = &u.render_request {
        (
            "voice.synthesize",
            json!({"render_request": render}),
            "realized",
        )
    } else if use_voice_render {
        let mut pl = json!({
            "script": script,
            "utterance_id": u.script_utterance_id,
            "return_timing": true,
        });
        if let Some(pron) = &s.pronunciations {
            pl["pronunciations"] = json!(pron);
        }
        ("voice.render", pl, "semantic")
    } else {
        let mut pl = json!({
            "script": script,
            "utterance_id": u.script_utterance_id,
        });
        if let Some(pron) = &s.pronunciations {
            pl["pronunciations"] = json!(pron);
        }
        ("voice.prepare", pl, "semantic")
    };
    Ok(json!({
        "logical_utterance_id": u.logical_utterance_id,
        "script_utterance_id": u.script_utterance_id,
        "wanted_key": u.wanted_key,
        "semantic_key": u.semantic_key,
        "key_phase": key_phase,
        "placement_epoch": u.placement_epoch,
        "priority": priority,
        "operation_id": operation,
        "operation_version": OPERATION_VERSION,
        "payload": payload,
        "execution_profile": profile,
        "dependency_scope": {
            "text": u.text,
            "logical_character_id": u.logical_character_id,
            "voice_id": u.voice_id,
            "variant_id": u.variant_id,
        },
    }))
}

fn desired_work(s: &BookState) -> Result<Value> {
    let policy = voice_policy(s)?;
    let use_render = s
        .voice_capabilities
        .as_ref()
        .is_some_and(|caps| crate::language::supports_voice_render(caps, &s.profile));
    let mut work = vec![];
    if !policy.as_ref().is_some_and(|p| p.blocks_voice_work()) {
        for plan::Wanted { index, priority } in voice_work_order(s)? {
            work.push(voice_work_item(s, priority, index, use_render)?);
        }
    }
    let runnable =
        s.conditions["thermal_state"] != "critical" && s.conditions["background_allowed"] == true;
    let dep_order = if use_render {
        json!(["voice.render"])
    } else {
        json!(["voice.prepare", "voice.synthesize", "voice.timing"])
    };
    let mut view = json!({
        "schema_version": ARTIFACT_SCHEMA_VERSION,
        "book_id": s.book_id,
        "revision": s.revision,
        "runnable": runnable,
        "work": work,
        "render_dependency_order": dep_order,
        "note": "Contracts v2.0 desired work intentions; runtime_hints excluded from cache identity.",
    });
    if let Some(policy) = policy {
        view["voice_language_policy"] = json!(policy);
    }
    Ok(view)
}

fn awaited_index(s: &BookState) -> Option<usize> {
    let chapters = reading_chapter_ids(s);
    let awaited = s
        .pending_chapter_id
        .as_ref()
        .and_then(|id| chapters.iter().position(|c| c == id))?;
    Some(
        s.utterances
            .iter()
            .position(|u| {
                chapters
                    .iter()
                    .position(|c| *c == u.chapter_id)
                    .is_some_and(|at| at >= awaited)
            })
            .unwrap_or(s.utterances.len()),
    )
}

fn recorded_voice_languages(s: &BookState) -> Option<Vec<String>> {
    crate::language::voice_languages(s.voice_capabilities.as_ref()?, &s.profile)
}

fn voice_policy(s: &BookState) -> Result<Option<crate::language::VoiceLanguagePolicy>> {
    let Some(facts) = s
        .reading_facts()
        .filter(|r| r.outline()["language"].is_string())
    else {
        return Ok(None);
    };
    let mut policy = reading_voice_policy(
        s,
        &facts,
        recorded_voice_languages(s).as_deref(),
        &s.scripts,
    )?;
    if let Some(rule) = policy.read_as_rule() {
        policy
            .read_as_by_chapter
            .extend(windows::read_as_counts(s, &rule));
    }
    Ok(Some(policy))
}

fn read_as_rule(s: &BookState) -> Result<Option<crate::language::ReadAs>> {
    let Some(facts) = s
        .reading_facts()
        .filter(|r| r.outline()["language"].is_string())
    else {
        return Ok(None);
    };
    Ok(reading_voice_policy(
        s,
        &facts,
        recorded_voice_languages(s).as_deref(),
        &BTreeMap::new(),
    )?
    .read_as_rule())
}

fn reading_voice_policy(
    s: &BookState,
    facts: &ReadingFacts,
    voice_languages: Option<&[String]>,
    scripts: &BTreeMap<String, Value>,
) -> Result<crate::language::VoiceLanguagePolicy> {
    match facts.text_languages() {
        Some(languages) => crate::language::voice_language_policy_of(
            facts.outline(),
            languages,
            voice_languages,
            scripts,
        ),
        None => crate::language::voice_language_policy(
            &*s.reading_tree().ok_or_else(|| {
                Error::domain("reading_required", "reading required for languages")
            })?,
            voice_languages,
            scripts,
        ),
    }
}

fn analysis_plan(
    s: &BookState,
    store: Option<&Store>,
) -> Result<Option<(crate::analysis::AnalysisPlan, crate::analysis::ModeDecision)>> {
    let Some(cast) = &s.cast_processor else {
        return Ok(None);
    };
    if s.reading_book.is_none() {
        return Ok(None);
    }
    let Some(reading) = s.reading_tree() else {
        return Ok(None);
    };
    let Ok(caps) = crate::capabilities::Capabilities::parse(&cast.capabilities) else {
        return Ok(None);
    };
    let decision = crate::analysis::analysis_mode(&caps, &cast.profile);
    let corrections = s
        .corrections
        .iter()
        .filter(|r| r.active && r.placement.status == "attached")
        .filter_map(|r| {
            let (block_id, range) = (r.placement.block_id.clone()?, r.placement.range.clone()?);
            Some(serde_json::to_value(&r.correction).map(|correction| {
                crate::analysis::PlacedCorrection {
                    block_id,
                    range,
                    correction,
                }
            }))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let load = |r: &ArtifactRef| store_required(store)?.json(r, std::slice::from_ref(r));
    let plan = crate::analysis::plan(&crate::analysis::AnalysisInputs {
        mode: decision.mode,
        execution_profile: &cast.profile,
        reading: &reading,
        corrections: &corrections,
        adopted: &s.analyses,
        load: &load,
    })?;
    Ok(Some((plan, decision)))
}

struct AnalysisView {
    plan: crate::analysis::AnalysisPlan,
    decision: crate::analysis::ModeDecision,
}

impl AnalysisView {
    fn of(s: &BookState, store: Option<&Store>) -> Result<Option<Self>> {
        let Some((plan, decision)) = analysis_plan(s, store)? else {
            return Ok(None);
        };
        if let Some(store) = store {
            for artifact in &plan.artifacts {
                store.write_json(artifact)?;
            }
        }
        Ok(Some(Self { plan, decision }))
    }

    fn request(
        &self,
        item: &crate::analysis::AnalysisRequest,
        store: Option<&Store>,
    ) -> Result<crate::analysis::AnalysisRequest> {
        let mut item = item.clone();
        if let Some(store) = store {
            let request = &mut item.request;
            let closure = |roots: &[ArtifactRef]| store.closure(roots);
            request.input_artifacts = crate::grants::dereferenced_set(
                &request.operation_id,
                &request.payload,
                &|r| store.json(r, std::slice::from_ref(r)),
                &closure,
            )?;
        }
        Ok(item)
    }
}

fn work_view(s: &BookState, store: Option<&Store>) -> Result<Value> {
    let mut view = desired_work(s)?;
    let Some(analysis) = AnalysisView::of(s, store)? else {
        return Ok(view);
    };
    let requests = analysis
        .plan
        .pending(&s.analyses)
        .map(|item| analysis.request(item, store))
        .collect::<Result<Vec<_>>>()?;
    view["analysis"] = json!({
        "mode": analysis.plan.mode,
        "requests": requests,
        "ready": analysis.plan.ready,
    });
    if analysis.decision.mode == crate::analysis::AnalysisMode::Unavailable {
        view["analysis"]["missing_input_versions"] =
            json!(analysis.decision.missing_input_versions);
    }
    Ok(view)
}

fn require_pinned_entry(
    caps: &crate::capabilities::Capabilities,
    profile: &Value,
    operations: &[&str],
) -> Result<()> {
    if Some(caps.adapter_id.as_str()) != profile["adapter_id"].as_str()
        || Some(caps.adapter_version.as_str()) != profile["adapter_version"].as_str()
    {
        return Err(Error::domain(
            "profile_mismatch",
            "capabilities describe another adapter or adapter_version than the pinned profile",
        ));
    }
    for operation in operations {
        if caps
            .operation(operation)
            .and_then(|op| op.entry(profile))
            .is_none()
        {
            return Err(Error::domain(
                "profile_mismatch",
                format!("{operation} does not advertise the pinned profile"),
            ));
        }
    }
    Ok(())
}

fn require_voice_pinned_entry(
    caps: &crate::capabilities::Capabilities,
    profile: &Value,
) -> Result<()> {
    if Some(caps.adapter_id.as_str()) != profile["adapter_id"].as_str()
        || Some(caps.adapter_version.as_str()) != profile["adapter_version"].as_str()
    {
        return Err(Error::domain(
            "profile_mismatch",
            "voice capabilities describe another adapter or adapter_version",
        ));
    }
    let has_split = caps
        .operation("voice.prepare")
        .and_then(|op| op.entry(profile))
        .is_some()
        && caps
            .operation("voice.synthesize")
            .and_then(|op| op.entry(profile))
            .is_some();
    let has_render = caps
        .operation("voice.render")
        .and_then(|op| op.entry(profile))
        .is_some();
    if !has_split && !has_render {
        return Err(Error::domain(
            "profile_mismatch",
            "voice capabilities must advertise pinned profile on voice.render or voice.prepare+voice.synthesize",
        ));
    }
    Ok(())
}

const CAST_OPERATIONS: [&str; 4] = [
    "cast.segment",
    "cast.mentions",
    "cast.reconcile",
    "cast.attribute",
];

fn set_cast_processor(s: &mut BookState, p: CastProcessor) -> Result<Value> {
    validate_profile(&p.profile)?;
    let caps = crate::capabilities::Capabilities::parse(&p.capabilities)?;
    require_pinned_entry(&caps, &p.profile, &CAST_OPERATIONS)?;
    let mode = crate::analysis::analysis_mode(&caps, &p.profile).mode;
    s.cast_processor = Some(p);
    Ok(json!({"analysis_mode": mode}))
}

fn adopt_analysis(s: &mut BookState, p: AdoptAnalysis, store: &Store) -> Result<Value> {
    use crate::analysis::AdoptionDecision;
    let (plan, _) = analysis_plan(s, Some(store))?.ok_or_else(|| {
        Error::domain(
            "analysis_not_planned",
            "pin a Cast processor and accept a reading first",
        )
    })?;
    let document = store.json(&p.output, &p.input_artifacts)?;
    store.verify_closure(&document, &p.input_artifacts)?;
    let reading = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "reading required for analysis"))?;
    match crate::analysis::adoption_decision(
        &plan,
        &reading,
        &p.derivation_key,
        &p.operation_id,
        &p.output,
        &document,
    )? {
        AdoptionDecision::Stale(reason) => Err(Error::domain("stale_analysis", reason)),
        AdoptionDecision::Adopt(adopted) => {
            if let Some(existing) = s.analyses.get(&p.derivation_key) {
                if existing.output != adopted.output {
                    return Err(Error::domain(
                        "analysis_conflict",
                        "another result is already adopted for this derivation key",
                    ));
                }
            }
            s.analyses.insert(p.derivation_key.clone(), adopted);
            Ok(json!({
                "derivation_key": p.derivation_key,
                "operation_id": p.operation_id,
                "output": p.output,
            }))
        }
    }
}

/// Derive per-variant work profile, including deterministic retry seed derivation for
/// Supertonic 3 profiles (`supertonic3*` — fixes the v1 version-gate bug!).
fn work_profile(profile: &Value, variant: &str) -> Value {
    let mut p = profile.clone();
    let is_supertonic = profile["profile_id"]
        .as_str()
        .is_some_and(|id| id.starts_with("supertonic3"))
        || profile["semantic_settings"]["engine"]
            .as_str()
            .is_some_and(|e| e.starts_with("supertonic3"));
    if variant != "initial" && is_supertonic {
        let seed = profile["semantic_settings"]["seed"].as_u64().unwrap_or(42);
        let digest = key(&json!({"base_seed": seed, "variant_id": variant}))
            .expect("JSON scalar projection is canonicalizable");
        p["semantic_settings"]["seed"] =
            json!(u32::from_str_radix(&digest[..8], 16).expect("SHA256 hex") & 0x7fff_ffff);
    }
    if p["semantic_settings"]["variant_id"]
        .as_str()
        .unwrap_or("initial")
        != variant
    {
        p["semantic_settings"]["variant_id"] = json!(variant);
    }
    p
}

pub(crate) fn pinned_model_assets(profile: &Value) -> Vec<ArtifactRef> {
    profile["model_assets"]
        .as_array()
        .map(|assets| {
            assets
                .iter()
                .filter_map(|asset| serde_json::from_value(asset.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn validate_render_profile(render: &Value, profile: &Value) -> Result<()> {
    if render["model_assets"] != profile["model_assets"] {
        return Err(Error::domain(
            "profile_mismatch",
            "model assets differ from pinned profile",
        ));
    }
    let settings = profile["semantic_settings"]
        .as_object()
        .ok_or_else(|| Error::domain("invalid_profile", "semantic_settings must be object"))?;
    for (setting, expected) in settings {
        if setting == "timing_granularity" {
            continue;
        }
        let actual = if setting == "variant_id" {
            render.get("variant_id")
        } else if setting == "mastering" {
            render
                .get("mastering")
                .or_else(|| render["semantic_settings"].get(setting))
        } else {
            render["semantic_settings"].get(setting)
        };
        let matches = match actual {
            Some(actual) => {
                crate::artifact::canonical(actual)? == crate::artifact::canonical(expected)?
            }
            None => false,
        };
        if !matches {
            return Err(Error::domain(
                "profile_mismatch",
                format!("{setting} differs from pinned semantic setting"),
            ));
        }
    }
    Ok(())
}

/// Normative Contracts v2.0 synthesis cache key, identical bit-for-bit to `whisperbook-voice`.
pub fn render_key(render: &Value, profile: &Value) -> Result<String> {
    synthesis_key(render, profile, &[])
}

pub fn synthesis_key(
    render: &Value,
    profile: &Value,
    required_features: &[String],
) -> Result<String> {
    let mut output_settings: Map<String, Value> = render["semantic_settings"]
        .as_object()
        .ok_or_else(|| Error::domain("invalid_render", "semantic_settings must be object"))?
        .clone();
    output_settings.remove("profile_hash");
    output_settings.remove("effective_key");
    if let Some(m) = render.get("mastering").filter(|v| !v.is_null()) {
        output_settings.insert("mastering".into(), m.clone());
    }

    let exec_profile: ExecutionProfile = serde_json::from_value(profile.clone())
        .map_err(|e| Error::domain("invalid_profile", e.to_string()))?;
    let mut sem_profile = exec_profile.to_semantic();
    sem_profile.semantic_settings.remove("timing_granularity");

    let model_assets: Vec<ArtifactRef> = decode(&render["model_assets"])?;
    let pronunciation_digest = match render.get("pronunciations") {
        Some(v) if !v.is_null() => Some(decode::<ArtifactRef>(v)?.sha256),
        _ => None,
    };
    let context: Vec<SynthesisContext> = match render.get("context") {
        Some(v) if !v.is_null() => decode(v)?,
        _ => vec![],
    };
    let features: Vec<String> = required_features
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let identity = SynthesisIdentity {
        operation_id: "voice.synthesize".into(),
        operation_version: OPERATION_VERSION,
        engine_text: field_str(render, "engine_text")?.to_owned(),
        language: field_str(render, "language")?.to_owned(),
        voice_binding: SynthesisVoiceBinding {
            engine_id: field_str(render, "engine_id")?.to_owned(),
            preset_id: field_str(render, "preset_id")?.to_owned(),
            model_assets,
        },
        execution_profile: sem_profile,
        output_settings,
        pronunciation_digest,
        context,
        variant_id: field_str(render, "variant_id")?.to_owned(),
        required_features: features,
    };
    whisperbook_wire::synthesis_key(&identity).map_err(Error::from)
}

fn bind_render(
    s: &mut BookState,
    reference: ArtifactRef,
    render: &Value,
    store: &Store,
    grants: &[ArtifactRef],
) -> Result<()> {
    bind_render_checked(s, reference, render, store, grants, false)
}

fn bind_render_checked(
    s: &mut BookState,
    reference: ArtifactRef,
    render: &Value,
    store: &Store,
    grants: &[ArtifactRef],
    retained: bool,
) -> Result<()> {
    crate::validation::reference(&reference, "whisperbook.render_request", "application/json")?;
    crate::validation::render(render)?;
    let script_ref: ArtifactRef = decode(&render["script"])?;
    let script = crate::validation::json(store, &script_ref, "whisperbook.script", grants)?;
    crate::validation::script(&script)?;
    let map_ref: ArtifactRef = decode(&render["realized_text_map"])?;
    let map = crate::validation::json(store, &map_ref, "whisperbook.realized_text_map", grants)?;
    crate::validation::realization(&map)?;
    if map["script"] != render["script"]
        || map["utterance_id"] != render["utterance_id"]
        || map["engine_text"] != render["engine_text"]
    {
        return Err(Error::domain(
            "invalid_render",
            "realization map must bind the exact render script, utterance and engine text",
        ));
    }
    let chapter = field_str(&script, "chapter_id")?;
    let script_id = field_str(render, "utterance_id")?;
    let source = arr(&script, "utterances")?
        .iter()
        .find(|u| u["utterance_id"] == script_id)
        .ok_or_else(|| Error::domain("invalid_render", "utterance not in script"))?;
    let index = s
        .utterances
        .iter()
        .position(|u| u.chapter_id == chapter && u.script_utterance_id == script_id)
        .ok_or_else(|| Error::domain("stale_render", "utterance placement no longer accepted"))?;
    let u = &s.utterances[index];
    if !retained
        && s.windows.is_some()
        && windows::effective(s, u)? != &script_ref
        && u.render_request.as_ref() != Some(&reference)
    {
        return Err(Error::domain(
            "stale_render",
            "prepared render must use this placement's exact effective window Script",
        ));
    }
    if !placement_current(s, u) {
        return Err(Error::domain(
            "stale_placement",
            "prepared placement is absent from the accepted reading",
        ));
    }
    let profile = work_profile(&s.profile, &u.variant_id);
    validate_render_profile(render, &profile)?;
    if source["text"] != u.text
        || source["voice_id"] != render["voice_id"]
        || source["block_id"] != u.block_id
        || actual_voice_binding(render) != u.voice_binding
        || render["variant_id"] != u.variant_id
    {
        return Err(Error::domain(
            "stale_render",
            "prepared render does not bind current scoped text/voice/placement/profile",
        ));
    }
    let derived = render_key(render, &profile)?;
    if render["semantic_settings"]
        .get("effective_key")
        .is_some_and(|v| v != &json!(derived))
    {
        return Err(Error::domain(
            "invalid_render",
            "render effective key differs from canonical projection",
        ));
    }
    let u = &mut s.utterances[index];
    if u.wanted_key != derived {
        if let Some(t) = u.adopted_take.take() {
            u.prior_takes.push(t);
        }
    }
    u.wanted_key = derived;
    u.render_request = Some(reference);
    if u.adopted_take.is_none() {
        if let Some(idx) = u
            .prior_takes
            .iter()
            .rposition(|t| t.wanted_key == u.wanted_key)
        {
            u.adopted_take = Some(u.prior_takes.remove(idx));
        }
    }
    Ok(())
}

fn placement_current(s: &BookState, u: &Utterance) -> bool {
    if !windows::covered(s, u) {
        return false;
    }
    let Some(facts) = s.reading_facts() else {
        return false;
    };
    facts.in_chapter(&u.chapter_id, &u.block_id)
        && facts.text_at(&u.block_id, &u.range, &u.original_text)
}

fn utterance_readiness(s: &BookState, u: &Utterance) -> Value {
    let take = u
        .adopted_take
        .as_ref()
        .filter(|t| t.wanted_key == u.wanted_key && placement_current(s, u));
    json!({
        "logical_utterance_id": u.logical_utterance_id,
        "status": if !u.included {
            "skipped"
        } else if take.is_some() {
            "ready"
        } else {
            "missing_audio"
        },
        "timing_ready": take.is_some_and(|t| {
            t.timing.is_some() || s.inline_timed_takes.contains(&t.take.sha256)
        }),
        "heard_complete": u.heard_complete,
        "wanted_key": u.wanted_key,
        "placement_epoch": u.placement_epoch,
    })
}

fn playback_flags(s: &BookState) -> (bool, bool) {
    let current = s
        .playback
        .logical_utterance_id
        .as_ref()
        .and_then(|id| s.utterances.iter().find(|u| &u.logical_utterance_id == id));
    let available = current.is_some() && s.playback.active_take.is_some()
        || current.is_some_and(|u| {
            u.included
                && placement_current(s, u)
                && u.adopted_take
                    .as_ref()
                    .is_some_and(|t| t.wanted_key == u.wanted_key)
        });
    let can_play = s.playback.intent == "playing" && available;
    let finish_current = s
        .playback
        .active_take
        .as_ref()
        .is_some_and(|t| current.is_some_and(|u| !u.included || t.wanted_key != u.wanted_key));
    (can_play, finish_current)
}

fn contiguous_ready_count(s: &BookState) -> u64 {
    let current = s.playback.logical_utterance_id.as_ref().and_then(|id| {
        s.utterances
            .iter()
            .position(|u| &u.logical_utterance_id == id)
    });
    let Some(start) = current else {
        return 0;
    };
    let mut contiguous = 0u64;
    let chapters = reading_chapter_ids(s);
    let mut previous_chapter = &s.utterances[start].chapter_id;
    for u in s.utterances.iter().skip(start) {
        if previous_chapter != &u.chapter_id {
            let previous = chapters.iter().position(|id| id == previous_chapter);
            let next = chapters.iter().position(|id| id == &u.chapter_id);
            if previous.zip(next).is_some_and(|(a, b)| {
                b > a
                    && chapters[a + 1..b]
                        .iter()
                        .any(|id| chapter_waits_for_script(s, id))
            }) {
                break;
            }
            previous_chapter = &u.chapter_id;
        }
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
        contiguous += 1;
    }
    contiguous
}

fn snapshot(state: &mut BookState) -> Result<Value> {
    let s = &*state;
    let cast = cast_snapshot(s);
    let cast_ref = match &s.cast_snapshot_ref {
        Some(r) => r.clone(),
        None => crate::artifact::reference(&cast)?,
    };
    let identity_proposals = json!(register::visible_proposals(s));
    let voice_language_policy = voice_policy(s)?;
    let readiness = Value::Array(
        s.utterances
            .iter()
            .map(|u| utterance_readiness(s, u))
            .collect(),
    );
    let (can_play, finish_current_utterance) = playback_flags(s);
    let contiguous = contiguous_ready_count(s);
    let bookmarks = json!(s.bookmarks);

    let reading_book = state.reading_book.clone();
    let reading = state
        .reading
        .take_tree(reading_book.as_ref())
        .unwrap_or(Value::Null);
    let script = state.script.take().unwrap_or(Value::Null);
    let scripts = std::mem::take(&mut state.scripts);
    let mut value = serde_json::to_value(&*state)?;
    let object = value.as_object_mut().unwrap();
    object.remove("pending_chapter_id");
    object.remove("completed_through_chapter_id");
    object.remove("identity");
    object.remove("windows");
    object.remove("known_fragment_scripts");
    object.remove("inline_timed_takes");
    object.remove("cast_processor");
    object.remove("analyses");
    object.remove("voice_capabilities");
    object.insert("identity_proposals".into(), identity_proposals);
    object.insert("bookmarks".into(), bookmarks);
    if let Some(policy) = voice_language_policy {
        object.insert("voice_language_policy".into(), json!(policy));
    }
    object.insert("reading".into(), reading);
    object.insert("script".into(), script);
    object.insert(
        "scripts".into(),
        Value::Object(scripts.into_iter().collect()),
    );
    object.insert("schema_version".into(), json!(ARTIFACT_SCHEMA_VERSION));
    object.insert("cast_snapshot".into(), cast);
    object.insert("cast_snapshot_ref".into(), json!(cast_ref));
    object.insert("readiness".into(), readiness);
    object.insert("contiguous_ready_utterances".into(), json!(contiguous));
    value["playback"]["can_play"] = json!(can_play);
    value["playback"]["finish_current_utterance"] = json!(finish_current_utterance);
    Ok(value)
}

#[path = "anchor_inputs.rs"]
mod anchor_inputs;
use anchor_inputs::AnchorInputs;

#[path = "bounded_reader.rs"]
mod bounded;
#[path = "authority_windows.rs"]
mod windows;
pub use bounded::{PageCursor, PageQuery};

#[path = "voice_inputs.rs"]
mod voice_inputs;
use voice_inputs::VoiceInputs;
