//! Durable book decisions. Execution attempts, leases and worker ownership live in hosts.
mod forget;
pub mod plan;
mod reading;
mod register;
use crate::{
    artifact::{key, ArtifactRef, Store},
    planner::TextRange,
    Error, Result,
};
pub use forget::FORGET_BOOK_FEATURE;
use reading::ReadingFacts;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::Arc,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub source_snapshot: ArtifactRef,
    pub range: TextRange,
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Character {
    pub logical_character_id: String,
    pub aliases: Vec<String>,
    pub voice_id: Option<String>,
    #[serde(default)]
    pub anchors: Vec<Anchor>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdoptedTake {
    pub take: ArtifactRef,
    pub audio: ArtifactRef,
    pub timing: Option<ArtifactRef>,
    pub wanted_key: String,
    pub sample_frames: u64,
    pub sample_rate: u64,
    pub channels: u64,
    pub semantic_text_sha256: String,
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
    pub heard_ranges: BTreeMap<String, Vec<[u64; 2]>>,
    pub heard_complete: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub intent: String,
    pub logical_utterance_id: Option<String>,
    pub sample_frame: u64,
    pub active_take: Option<AdoptedTake>,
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
    /// The accepted reading, kept out of the stored state
    /// (src/authority/reading.rs): `reading_book` names it, and the database
    /// keeps its bytes in `book_readings`. Only a reading an earlier version
    /// stored inline, and that is not yet kept there, is written here.
    #[serde(
        default,
        skip_serializing_if = "reading::ReadingSlot::not_inline",
        deserialize_with = "reading::inline"
    )]
    reading: reading::ReadingSlot,
    pub cast_proposal: Option<ArtifactRef>,
    pub cast_revision: u64,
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
    /// Pinned Cast processor (profile and advertised capabilities). Additive:
    /// absent in older databases, and then no analysis work is planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cast_processor: Option<CastProcessor>,
    /// Adopted Cast analysis results by derivation key, kept across revisions so
    /// an unchanged chapter of a new reading finds them again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub analyses: BTreeMap<String, crate::analysis::AdoptedAnalysis>,
    /// Advertised capabilities of the pinned Voice adapter, if the host supplied them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_capabilities: Option<Value>,
    /// The book is switched to the character identity rules
    /// (`enable_character_identity`). One way. False by default and then
    /// absent from the stored state and the snapshot: a book that is not
    /// switched binds its cast by candidate id, as under 1.1.0, and keeps
    /// those bytes. A window book is never switched.
    #[serde(default, skip_serializing_if = "is_false")]
    pub character_identity: bool,
    /// Character identity register and derived cast view of a switched book
    /// (src/authority/register.rs). Private: never in snapshots, and not
    /// stored while nothing is recorded, which is every book not switched.
    #[serde(default, skip_serializing_if = "register::IdentityState::is_blank")]
    identity: register::IdentityState,
    /// Script window coverage (src/authority_windows.rs). Once set, the book is
    /// a window book: it keeps the rules of 1.1.0, cast analysis, Script
    /// version 2 and the voice language policy do not apply to it, and it
    /// cannot be switched to character identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    windows: Option<windows::Windows>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    known_fragment_scripts: BTreeSet<ArtifactRef>,
}
fn is_false(value: &bool) -> bool {
    !*value
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CastProcessor {
    pub profile: Value,
    pub capabilities: Value,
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
            },
            conditions: json!({"network_allowed":false,"background_allowed":true,"thermal_state":"normal","power_connected":false}),
            requested_scope: json!({"chapter_ids":[],"utterance_ids":[]}),
            chapter_selection: None,
            pending_chapter_id: None,
            completed_through_chapter_id: None,
            cast_processor: None,
            analyses: BTreeMap::new(),
            voice_capabilities: None,
            character_identity: false,
            identity: register::IdentityState::default(),
            windows: None,
            known_fragment_scripts: BTreeSet::new(),
        }
    }
}
impl BookState {
    /// A reading is accepted.
    pub(crate) fn has_reading(&self) -> bool {
        self.reading.present(self.reading_book.as_ref())
    }
    /// The accepted reading's tree, decoded on first use. None without a
    /// reading, or when loading it fails: the entry point then returns that
    /// failure (`reading_failure`).
    pub(crate) fn reading_tree(&self) -> Option<Arc<Value>> {
        self.reading.tree(self.reading_book.as_ref())
    }
    /// What the frequent paths read of the accepted reading, without its tree.
    pub(crate) fn reading_facts(&self) -> Option<Arc<ReadingFacts>> {
        self.reading.facts(self.reading_book.as_ref())
    }
    /// The tree when it is already decoded, never loading it: a seed for
    /// verification, which decodes fresh bytes itself otherwise.
    pub(crate) fn loaded_reading_tree(&self) -> Option<Arc<Value>> {
        self.reading.loaded_tree()
    }
    /// The first failure to load the accepted reading, if any.
    pub(crate) fn reading_failure(&self) -> Option<Error> {
        self.reading.take_failure()
    }
    /// A reading held in memory only (tests build states this way).
    #[cfg(test)]
    pub(crate) fn set_reading(&mut self, tree: Value) {
        self.reading.set(tree);
    }
    #[cfg(test)]
    pub(crate) fn reading_tree_mut(&mut self) -> Option<&mut Value> {
        let reference = self.reading_book.clone();
        self.reading.tree_mut(reference.as_ref())
    }
}
/// The result of an entry point, or the failure to load the reading it met.
fn checked<T>(state: &BookState, result: Result<T>) -> Result<T> {
    match state.reading_failure() {
        Some(failure) => Err(failure),
        None => result,
    }
}
pub struct Conductor {
    conn: Connection,
    store: Option<Store>,
}
impl Conductor {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_internal(path, None)
    }
    pub fn open_with_store(path: impl AsRef<Path>, store: Store) -> Result<Self> {
        Self::open_internal(path, Some(store))
    }
    fn open_internal(path: impl AsRef<Path>, store: Option<Store>) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS books(book_id TEXT PRIMARY KEY,state TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS receipts(command_id TEXT PRIMARY KEY,command_hash TEXT NOT NULL,receipt TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS book_events(book_id TEXT NOT NULL,cursor INTEGER NOT NULL,event TEXT NOT NULL,PRIMARY KEY(book_id,cursor));")?;
        conn.execute_batch(reading::TABLE)?;
        Ok(Self { conn, store })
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
        let kept_key = kept::Key::new(self.conn.path(), self.store.as_ref(), &command.book_id);
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((old_hash, old_receipt)) = tx
            .query_row(
                "SELECT command_hash,receipt FROM receipts WHERE command_id=?1",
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
                let raw: String = tx.query_row(
                    "SELECT state FROM books WHERE book_id=?1",
                    [&command.book_id],
                    |r| r.get(0),
                )?;
                expand_stored(&mut receipt.result, &serde_json::from_str(&raw)?)?;
            }
            // The receipt artifact always holds the complete receipt: the
            // compact stored form is expanded before it is published again.
            let ack = bounded_bytes
                .map(|max| bounded::receipt_ack(&receipt, store_required(store.as_ref())?, max))
                .transpose()?;
            return Ok((receipt, ack));
        }
        let raw: Option<String> = tx
            .query_row(
                "SELECT state FROM books WHERE book_id=?1",
                [&command.book_id],
                |r| r.get(0),
            )
            .optional()?;
        let existed = raw.is_some();
        let mut state: BookState = match raw {
            Some(row) => match kept_key.as_ref().and_then(|key| kept::take(key, &row)) {
                Some(state) => {
                    // Tests check every reuse against decoding the row again.
                    #[cfg(test)]
                    {
                        let fresh: BookState = serde_json::from_str(&row).unwrap();
                        assert_eq!(
                            format!("{fresh:?}"),
                            format!("{state:?}"),
                            "a kept state is its row"
                        );
                    }
                    state
                }
                None => {
                    #[cfg(test)]
                    STATE_DECODES.with(|count| count.set(count.get() + 1));
                    serde_json::from_str(&row)?
                }
            },
            None => BookState::new(&command.book_id),
        };
        state
            .reading
            .attach(store.as_ref(), tx.path(), &command.book_id);
        // The database row remains unchanged until apply succeeds. Retain only
        // the original receipt metadata for rejection; a rejected local state
        // is discarded, so rollback needs no second copy of the reading DOM.
        let original_revision = state.revision;
        let original_cursor = state.event_cursor;
        // The compact stored form relies on accepted_artifacts only growing (see
        // `compact_stored`). Checking that needs the earlier list alone: references,
        // not the reading DOM.
        let original_accepted = state.accepted_artifacts.clone();
        let outcome = if !existed && command.command_type != "open_book" {
            Err(Error::domain("book_not_found", "open_book is required"))
        } else if !matches!(
            command.command_type.as_str(),
            "adopt_take" | "adopt_analysis"
        ) && command.expected_revision != state.revision
        {
            Err(Error::domain(
                "revision_conflict",
                format!("current revision {}", state.revision),
            ))
        } else {
            apply(&mut state, &command, store.as_ref()).and_then(|result| {
                if state.accepted_artifacts.starts_with(&original_accepted) {
                    Ok(result)
                } else {
                    Err(Error::domain(
                        "storage_invariant",
                        "accepted_artifacts may only grow",
                    ))
                }
            })
        };
        // A reading that could not be loaded fails the call, not the
        // command: no receipt, and the transaction is rolled back.
        if let Some(failure) = state.reading_failure() {
            return Err(failure);
        }
        let mut stored_result = Value::Null;
        let mut stored_row = None;
        let (accepted, result, error) = match outcome {
            Ok(mut result) => {
                state.revision += 1;
                state.event_cursor += 1;
                if command.command_type == "request_work" {
                    result["revision"] = json!(state.revision);
                }
                let event = BookEvent {
                    cursor: state.event_cursor,
                    revision: state.revision,
                    event_type: command.command_type.clone(),
                    payload: compact_stored(&command.command_type, &result),
                };
                stored_result = event.payload.clone();
                tx.execute(
                    "INSERT INTO book_events(book_id,cursor,event) VALUES(?1,?2,?3)",
                    params![
                        state.book_id,
                        state.event_cursor as i64,
                        serde_json::to_string(&event)?
                    ],
                )?;
                if state.compacted_through > 0 {
                    tx.execute(
                        "DELETE FROM book_events WHERE book_id=?1 AND cursor<=?2",
                        params![state.book_id, state.compacted_through as i64],
                    )?;
                }
                // The database keeps the accepted reading once per book, apart
                // from the state (src/authority/reading.rs).
                if let Some(reference) = state.reading_book.clone() {
                    let kept: Option<String> = tx
                        .query_row(
                            "SELECT sha256 FROM book_readings WHERE book_id=?1",
                            [&state.book_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if kept.as_deref() == Some(reference.sha256.as_str()) {
                        state.reading.drop_inline();
                    } else if let Some(bytes) = state.reading.stored_bytes(&reference) {
                        tx.execute("INSERT INTO book_readings(book_id,sha256,reading) VALUES(?1,?2,?3) ON CONFLICT(book_id) DO UPDATE SET sha256=excluded.sha256,reading=excluded.reading",params![state.book_id,reference.sha256,bytes])?;
                        state.reading.drop_inline();
                    } else if !state.reading.inline() {
                        // Never store a state whose reading is nowhere.
                        return Err(Error::domain(
                            "artifact_integrity",
                            "the accepted reading's bytes are unavailable",
                        ));
                    }
                }
                let row = serde_json::to_string(&state)?;
                tx.execute("INSERT INTO books(book_id,state) VALUES(?1,?2) ON CONFLICT(book_id) DO UPDATE SET state=excluded.state",params![state.book_id,row])?;
                stored_row = Some(row);
                (true, result, None)
            }
            Err(e) => (false, Value::Null, Some(e.json())),
        };
        let receipt = CommandReceipt {
            schema_version: 1,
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
        // Published from the complete receipt, before its result is stored compactly.
        let ack = bounded_bytes
            .map(|max| bounded::receipt_ack(&receipt, store_required(store.as_ref())?, max))
            .transpose()?;
        tx.execute(
            "INSERT INTO receipts(command_id,command_hash,receipt) VALUES(?1,?2,?3)",
            params![
                receipt.command_id,
                hash,
                serde_json::to_string(&CommandReceipt {
                    result: stored_result,
                    ..receipt.clone()
                })?
            ],
        )?;
        tx.commit()?;
        // The state just stored is its row: the reads and the command after it need not
        // decode it again.
        if let (Some(key), Some(row)) = (kept_key, stored_row) {
            kept::keep(key, row, state);
        }
        Ok((receipt, ack))
    }
    pub fn observe(&self, book_id: &str, cursor: u64) -> Result<Observation> {
        // A read transaction keeps the snapshot and events from one database version.
        self.conn.execute_batch("BEGIN DEFERRED")?;
        let result = (|| {
            let mut state = self.load(book_id)?;
            if state.windows.is_some() {
                return Err(Error::domain(
                    "unsupported_window_reader",
                    "window books require head/page snapshot version 3",
                ));
            }
            let reset = cursor < state.compacted_through || cursor > state.event_cursor;
            let mut stmt = self.conn.prepare(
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
            let snapshot = snapshot(&mut state);
            let snapshot = checked(&state, snapshot)?;
            Ok(Observation {
                schema_version: 1,
                snapshot,
                events,
                cursor: event_cursor,
                reset_required: reset,
            })
        })();
        self.conn.execute_batch("ROLLBACK")?;
        result
    }
    pub fn work(&self, book_id: &str) -> Result<Value> {
        self.with_state(book_id, |state| {
            if state.windows.is_some() {
                return Err(Error::domain(
                    "unsupported_window_reader",
                    "window books require page(work)",
                ));
            }
            let view = work_view(state, self.store.as_ref());
            checked(state, view)
        })
    }
    fn load(&self, book_id: &str) -> Result<BookState> {
        let row = self.row(book_id)?;
        self.decode(&row, book_id)
    }
    fn row(&self, book_id: &str) -> Result<String> {
        self.conn
            .query_row("SELECT state FROM books WHERE book_id=?1", [book_id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::domain("book_not_found", book_id))
    }
    fn decode(&self, row: &str, book_id: &str) -> Result<BookState> {
        #[cfg(test)]
        STATE_DECODES.with(|count| count.set(count.get() + 1));
        let mut state: BookState = serde_json::from_str(row)?;
        state
            .reading
            .attach(self.store.as_ref(), self.conn.path(), book_id);
        Ok(state)
    }
    /// The state kept for `key` if it is `row`, attached to this connection.
    fn reuse(&self, key: Option<&kept::Key>, row: &str, book_id: &str) -> Option<BookState> {
        let mut state = kept::take(key?, row)?;
        state
            .reading
            .attach(self.store.as_ref(), self.conn.path(), book_id);
        // Tests check every reuse against decoding the row again.
        #[cfg(test)]
        {
            let fresh: BookState = serde_json::from_str(row).unwrap();
            assert_eq!(
                format!("{fresh:?}"),
                format!("{state:?}"),
                "a kept state is its row"
            );
        }
        Some(state)
    }
    /// Reads the book's stored state, decoding it only if this process does not keep it as
    /// it is stored. `read` may change nothing in it but its lazily loaded reading.
    fn with_state<T>(
        &self,
        book_id: &str,
        read: impl FnOnce(&BookState) -> Result<T>,
    ) -> Result<T> {
        let row = self.row(book_id)?;
        let key = kept::Key::new(self.conn.path(), self.store.as_ref(), book_id);
        let state = match self.reuse(key.as_ref(), &row, book_id) {
            Some(state) => state,
            None => self.decode(&row, book_id)?,
        };
        let result = read(&state);
        if let (Some(key), Ok(_)) = (key, &result) {
            kept::keep(key, row, state);
        }
        result
    }
}

/// The `accept_artifacts` result lists every artifact accepted so far, so the
/// stored event and receipt would each carry a copy that grows with the book.
/// They store its length instead, `{"$prefix":N}`, and `expand_stored` restores
/// the list on the way out, so the wire is unchanged.
///
/// This is exact because `BookState::accepted_artifacts` only grows: the one
/// place that writes it after creation is the `push` in `accept_artifacts`
/// (never a removal, a reorder or a replacement), and `command` refuses any
/// result whose list does not start with the list it started from. The list at
/// the time of an event is therefore always a prefix of the current list. Rows
/// written before this form (a full array) are read back as they are.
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
    /// conductor.character_identity.v1, a switched book only: the listener
    /// confirmed that this candidate is the accepted character it is mapped
    /// to although their lines do not overlap. Absent means false. A book
    /// that is not switched refuses an entry carrying it, whatever its value.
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
struct Conditions {
    /// Deprecated in the contract: stored and echoed because the closed
    /// version-2 structures require it, never read. Consent to send work off
    /// the device belongs to the host.
    network_allowed: bool,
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
struct Profile {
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

fn apply(state: &mut BookState, cmd: &BookCommand, store: Option<&Store>) -> Result<Value> {
    let mut voices = VoiceInputs::new();
    // A window book has no Cast analysis planned by the Conductor and cannot
    // be switched to character identity: a command that asks for either is
    // refused, and what they derive is absent; see `windows::whole_script_only`.
    if state.windows.is_some() {
        if let Some(feature) = windows::whole_script_only(&cmd.command_type) {
            return Err(windows::not_available(feature));
        }
    } else if state.character_identity {
        register::migrate(state, store)?;
    }
    // Character identity is a property of the book. The commands that only
    // make sense under its rules are refused until the book is switched.
    if !state.character_identity
        && matches!(
            cmd.command_type.as_str(),
            "merge_characters" | "separate_characters"
        )
    {
        return Err(register::not_switched(&cmd.command_type));
    }
    match cmd.command_type.as_str() {
        "open_book" => {
            let p: Open = decode(&cmd.payload)?;
            if state.source_snapshot.is_some() {
                return Err(Error::domain("book_exists", "book is already open"));
            }
            validate_profile(&p.profile)?;
            if p.source_snapshot.schema_id != "whisperbook.source_snapshot" {
                return Err(Error::domain(
                    "invalid_artifact",
                    "expected source_snapshot",
                ));
            }
            let mut grants = p.input_artifacts;
            grants.push(p.source_snapshot.clone());
            let s = store_required(store)?;
            let source = s.json(&p.source_snapshot, &grants)?;
            s.verify_closure(&source, &grants)?;
            state.source_snapshot = Some(p.source_snapshot);
            state.profile = p.profile;
            Ok(json!({"opened":true,"profile_pinned":true}))
        }
        "accept_artifacts" => {
            let p: Accept = decode(&cmd.payload)?;
            if p.artifacts.is_empty() {
                return Err(Error::domain(
                    "invalid_command",
                    "artifacts must not be empty",
                ));
            }
            // A window book takes version 2 of what window planning reads and
            // emits, as a host that runs Cast itself supplies it. Any other
            // version-2 artifact belongs to a feature a window book does not
            // have; see `windows::accepts`.
            if state.windows.is_some() {
                if let Some(r) = p.artifacts.iter().find(|r| !windows::accepts(r)) {
                    return Err(windows::not_available(&format!(
                        "{} version {}",
                        r.schema_id, r.schema_version
                    )));
                }
            }
            let mut grants = p.input_artifacts;
            grants.extend(p.artifacts.clone());
            let s = store_required(store)?;
            let mut documents = vec![];
            let seed = state.loaded_reading_tree();
            let pinned = pinned_model_assets(&state.profile);
            let mut verification = crate::artifact::VerificationSession::seeded(
                s,
                &grants,
                &p.artifacts,
                state.reading_book.as_ref().zip(seed.as_deref()),
            )
            .with_pinned_models(&pinned);
            for r in &p.artifacts {
                let doc = if let Some((_, doc)) = documents.iter().find(|(known, _)| *known == r) {
                    Value::clone(doc)
                } else {
                    verification.root(r)?
                };
                documents.push((r, doc));
            }
            drop(verification);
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
            // Reading precedes scripts regardless of arrival order inside one atomic command.
            for (r, doc) in &documents {
                if r.schema_id == "whisperbook.reading_book" {
                    accept_reading(state, (*r).clone(), doc.clone(), s, &grants)?;
                }
            }
            windows::invalidate(state, &documents);
            for (r, doc) in &documents {
                match r.schema_id.as_str() {
                    "whisperbook.script" => {
                        accept_script(state, (*r).clone(), doc.clone(), s, &mut voices)?
                    }
                    "whisperbook.reading_book" => {}
                    _ => {}
                }
            }
            // Render requests alone change nothing the overlays or the script projection
            // are built from: a host registers one per passage, and rebuilding both for
            // every line of the book each time made a command grow with the book.
            let only_renders = documents
                .iter()
                .all(|(r, _)| r.schema_id == "whisperbook.render_request");
            #[cfg(test)]
            let only_renders = only_renders && !FULL_RENDER_ACCEPT.with(|full| full.get());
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
            Ok(
                json!({"accepted_artifacts":state.accepted_artifacts,"utterance_count":state.utterances.len()}),
            )
        }
        "adopt_script_fragment" => {
            let store = store_required(store)?;
            // The first fragment makes the book a window book. A switched
            // book cannot become one, nor a book using another feature that
            // window books do not have.
            if state.windows.is_none() {
                if state.character_identity {
                    return Err(Error::domain(
                        "unsupported_switched_book",
                        "a book switched to character identity cannot adopt a script fragment",
                    ));
                }
                if let Some(feature) = windows::whole_script_state(state) {
                    return Err(windows::not_available(feature));
                }
            }
            windows::adopt(state, &cmd.payload, store, &mut voices)
        }
        "enable_character_identity" => {
            // The closed empty payload.
            if !cmd.payload.as_object().is_some_and(|p| p.is_empty()) {
                return Err(Error::domain(
                    "invalid_command",
                    "enable_character_identity takes the empty payload {}",
                ));
            }
            // One way: on a switched book the command changes nothing.
            if state.character_identity {
                return Ok(json!({"changed":false}));
            }
            // A window book was refused above, before its cast is looked at.
            let before = cast_snapshot(state);
            let cast_revision = state.cast_revision;
            register::convert(state, store)?;
            // The identity of every line follows from the rules, from now on.
            if !state.scripts.is_empty() {
                rebuild_overlays(state, store_required(store)?, &mut voices)?;
                refresh_script(state, store)?;
            } else if let Some(store) = store {
                register::ensure_fresh(state, store)?;
            }
            if cast_snapshot(state) != before {
                if state.cast_revision == cast_revision {
                    state.cast_revision += 1;
                }
                store_required(store)?.write_json(&cast_snapshot(state))?;
            }
            Ok(json!({"changed":true}))
        }
        "accept_cast" => {
            let p: Cast = decode(&cmd.payload)?;
            if p.base_revision != state.revision {
                return Err(Error::domain(
                    "stale_proposal",
                    "cast proposal must be explicitly reconciled against current snapshot",
                ));
            }
            if p.proposal.schema_id != "whisperbook.cast_candidates" {
                return Err(Error::domain(
                    "invalid_artifact",
                    "expected cast_candidates",
                ));
            }
            // Proposal must have been explicitly accepted; this is not execution completion adoption.
            if !state.accepted_artifacts.contains(&p.proposal) {
                return Err(Error::domain(
                    "unaccepted_proposal",
                    "accept proposal artifact first",
                ));
            }
            let doc = store_required(store)?.json_shared(&p.proposal, &state.accepted_artifacts)?;
            let expected_base = if state.cast_revision == 0 {
                Value::Null
            } else {
                json!(crate::artifact::reference(&cast_snapshot(state))?)
            };
            if doc.get("base_cast") != Some(&expected_base) {
                return Err(Error::domain("stale_proposal","proposal base_cast must match current accepted cast; explicitly reconcile stale proposals"));
            }
            let candidates = arr(&doc, "candidates")?
                .iter()
                .map(|v| field_str(v, "candidate_id"))
                .collect::<Result<BTreeSet<_>>>()?;
            let st = store_required(store)?;
            // A book that is not switched binds by candidate id, as under 1.1.0.
            if !state.character_identity {
                return windows::accept_cast(state, p, &doc, &candidates, st, &mut voices);
            }
            // One command-local cache of verified inputs serves the placer and
            // every candidate's evidence. It is not seeded with the loaded
            // reading, as a book that is not switched is: the register is
            // updated between candidates, which needs the whole state.
            let mut anchor_inputs = AnchorInputs::seeded(st, None);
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
                // A derived speaker id is the Conductor's, never a host's
                // accept_cast id: the listener accepts it by acting on it.
                if state
                    .identity
                    .derived
                    .contains_key(&binding.logical_character_id)
                {
                    return Err(Error::domain(
                        "invalid_cast",
                        format!("{} is a derived speaker id; accept_cast cannot name it (set_voice, a speaker correction, merge_characters or separate_characters accept it)", binding.logical_character_id),
                    ));
                }
                let candidate = arr(&doc, "candidates")?
                    .iter()
                    .find(|c| c["candidate_id"] == binding.candidate_id)
                    .unwrap();
                let resolved = candidate_anchors(state, candidate, &docs)?;
                let lines = resolved
                    .iter()
                    .map(|r| placer.as_ref().map(|p| p.evidence(r)))
                    .collect::<Vec<_>>();
                // A speaker known only by a description is accepted in the
                // chapter of its first line, with that chapter's anchors (R6).
                let description = !resolved.is_empty()
                    && resolved
                        .iter()
                        .all(|r| r.kind != Some(crate::identity::MentionKind::Name));
                let scope = lines
                    .iter()
                    .flatten()
                    .filter_map(|l| l.at)
                    .min()
                    .map(|p| p.chapter)
                    .filter(|_| description);
                let (anchors, kept): (Vec<_>, Vec<_>) = resolved
                    .into_iter()
                    .zip(lines)
                    .filter(|(_, l)| {
                        !description || l.as_ref().and_then(|l| l.at).map(|p| p.chapter) == scope
                    })
                    .map(|(r, l)| (r.anchor.clone(), l))
                    .unzip();
                let kept = kept.into_iter().flatten().collect::<Vec<_>>();
                // Binding is by overlap of anchored lines, never by label (R1),
                // published or kept for matching.
                let overlapping = state
                    .characters
                    .values()
                    .filter(|c| {
                        !register::NOT_CHARACTERS.contains(&c.logical_character_id.as_str())
                    })
                    .filter(|c| {
                        placer.as_ref().is_some_and(|p| {
                            let theirs =
                                register::recognition_anchors(state, &c.logical_character_id)
                                    .into_iter()
                                    .map(|a| p.anchor(a))
                                    .collect::<Vec<_>>();
                            crate::identity::overlap(&kept, &theirs).holds()
                        })
                    })
                    .map(|c| c.logical_character_id.clone())
                    .collect::<Vec<_>>();
                let target = register::resolve(state, &binding.logical_character_id);
                if state.characters.contains_key(&target) {
                    // Two identities become one only by the listener (R3): a
                    // candidate that is not the target's lines, or is also
                    // another character's, maps there only when confirmed.
                    let rebinding =
                        register::explicit_binding(state, &p.proposal, &binding.candidate_id)
                            .as_ref()
                            == Some(&target);
                    let other = overlapping.iter().find(|id| **id != target);
                    if !binding.confirmed_merge.unwrap_or(false) && !rebinding {
                        if let Some(other) = other {
                            return Err(Error::domain(
                                "unconfirmed_merge",
                                format!("candidate {} holds the anchored lines of accepted character {other} as well as {target}; mapping it to {target} merges two people, which needs confirmed_merge from the listener", binding.candidate_id),
                            ));
                        }
                        if !overlapping.contains(&target) {
                            return Err(Error::domain(
                                "unconfirmed_merge",
                                format!("candidate {} shares no anchored lines with accepted character {target}; mapping it there merges two people, which needs confirmed_merge from the listener", binding.candidate_id),
                            ));
                        }
                    }
                } else {
                    if let Some(other) = overlapping.first() {
                        return Err(Error::domain(
                            "invalid_cast",
                            format!("the anchored lines of candidate {} are accepted character {other}'s; map it to {other}", binding.candidate_id),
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
                        .map(|(index, p)| p.order.chapters[index].clone());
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
                // The host's labels are its own: never derived, never replaced.
                if let Some(entry) = state.identity.register.get_mut(&target) {
                    entry.named_labels.retain(|l| !binding.aliases.contains(l));
                    entry.placeholders.retain(|l| !binding.aliases.contains(l));
                }
                let character = state.characters.get_mut(&target).expect("accepted");
                // The host's anchors recognise the character, also those
                // already shown from lines the listener reached.
                if let Some(entry) = state.identity.register.get_mut(&target) {
                    entry
                        .shown_only
                        .retain(|r| !anchors.iter().any(|a| (a.range.start, a.range.end) == *r));
                }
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
            st.write_json(&cast_snapshot(state))?;
            let result = json!({"cast_snapshot":cast_snapshot(state)});
            // Lines already planned may now speak as an accepted character.
            if state.scripts.is_empty() {
                register::ensure_fresh(state, st)?;
            } else {
                rebuild_overlays(state, st, &mut voices)?;
                refresh_script(state, store)?;
            }
            Ok(result)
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
            st.write_json(&cast_snapshot(state))?;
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
            Ok(
                json!({"logical_character_id":from,"into_logical_character_id":into,"affected_utterance_ids":affected,"finish_current_utterance":state.playback.active_take.is_some(),"cast_snapshot":cast_snapshot(state)}),
            )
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
            if state.scripts.is_empty() {
                register::ensure_fresh(state, st)?;
            } else {
                rebuild_overlays(state, st, &mut voices)?;
                refresh_script(state, store)?;
            }
            Ok(json!({"logical_character_ids":[a,b],"cast_snapshot":cast_snapshot(state)}))
        }
        "set_voice" => {
            let mut p: Voice = decode(&cmd.payload)?;
            if p.voice_id.is_empty() {
                return Err(Error::domain("invalid_voice", "empty voice"));
            }
            // A book that is not switched voices exactly the accepted speaker.
            if !state.character_identity {
                return windows::set_voice(state, p, store, &mut voices);
            }
            if !register::NOT_CHARACTERS.contains(&p.logical_character_id.as_str()) {
                let id = register::resolve(state, &p.logical_character_id);
                // Choosing a voice for a derived identity accepts it (R2).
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
            if !["narrator", "unknown"].contains(&p.logical_character_id.as_str()) {
                state.cast_revision += 1;
                if let Some(store) = store {
                    store.write_json(&cast_snapshot(state))?;
                }
            }
            let mut affected = vec![];
            let mut chapter_bindings = BTreeMap::new();
            let mut bindings = BTreeMap::new();
            let rule = read_as_rule(state)?;
            // The narrator's voice is also that of unattributed lines without their own.
            let speaks = |u: &Utterance, state: &BookState| {
                u.logical_character_id == p.logical_character_id
                    || (p.logical_character_id == "narrator"
                        && u.logical_character_id == "unknown"
                        && !register::voice_chosen(state, "unknown"))
            };
            for u in &state.utterances {
                if speaks(u, state) {
                    let script = state
                        .scripts
                        .get(&u.chapter_id)
                        .ok_or_else(|| Error::domain("script_required", "missing chapter"))?;
                    if !chapter_bindings.contains_key(&u.chapter_id) {
                        chapter_bindings.insert(
                            u.chapter_id.clone(),
                            voice_binding(
                                script,
                                &p.voice_id,
                                store_required(store)?,
                                &mut voices,
                            )?,
                        );
                    }
                    bindings.insert(
                        u.logical_utterance_id.clone(),
                        crate::language::utterance_binding(
                            chapter_bindings[&u.chapter_id].clone(),
                            script,
                            &u.script_utterance_id,
                            rule.as_ref(),
                        )?,
                    );
                }
            }
            let speakers = state
                .utterances
                .iter()
                .map(|u| speaks(u, state))
                .collect::<Vec<_>>();
            for (u, speaks) in state.utterances.iter_mut().zip(speakers) {
                if speaks {
                    u.voice_id = p.voice_id.clone();
                    u.voice_binding = bindings[&u.logical_utterance_id].clone();
                    refresh_wanted(u, &state.profile)?;
                    affected.push(u.logical_utterance_id.clone());
                }
            }
            rebuild_overlays(state, store_required(store)?, &mut voices)?;
            refresh_script(state, store)?;
            Ok(
                json!({"affected_utterance_ids":affected,"finish_current_utterance":state.playback.active_take.is_some()}),
            )
        }
        "correct" => {
            let p: Correct = decode(&cmd.payload)?;
            if p.correction.kind == "role" {
                return Err(Error::domain("unsupported_correction","passage role changes require a new accepted reading/segmentation; this adapter cannot yet project partial-block roles"));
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
            // Naming a derived identity as the speaker accepts it (R2).
            let speaker = register::resolve(state, &p.correction.value);
            if state.character_identity
                && p.correction.kind == "speaker"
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
            Ok(
                json!({"correction_id":correction_id,"placement":placement,"affected_utterance_ids":affected,"regeneration_pending":pending}),
            )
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
            let previous = state
                .utterances
                .iter()
                .map(|u| u.included)
                .collect::<Vec<_>>();
            state.chapter_selection = Some(p.chapter_ids.clone());
            apply_chapter_selection(state);
            refresh_script(state, store)?;
            let affected = state
                .utterances
                .iter()
                .zip(previous)
                .filter(|(u, old)| u.included != *old)
                .map(|(u, _)| &u.logical_utterance_id)
                .collect::<Vec<_>>();
            Ok(
                json!({"chapter_ids":p.chapter_ids,"affected_utterance_ids":affected,"finish_current_utterance":state.playback.active_take.is_some()}),
            )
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
            let affected = state
                .utterances
                .iter()
                .filter(|u| {
                    previous.iter().any(|old| {
                        old.logical_utterance_id == u.logical_utterance_id
                            && (old.semantic_key != u.semantic_key || old.included != u.included)
                    })
                })
                .map(|u| u.logical_utterance_id.clone())
                .collect::<Vec<_>>();
            let pending = state.utterances.iter().any(|u| {
                affected.contains(&u.logical_utterance_id) && u.included && u.adopted_take.is_none()
            });
            Ok(
                json!({"correction_id":p.correction_id,"affected_utterance_ids":affected,"regeneration_pending":pending}),
            )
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
            if let Some(windows) = &mut state.windows {
                windows.waiting = None;
            }
            state.playback.sample_frame = p.sample_frame;
            state.pending_chapter_id = None;
            if !same_utterance {
                state.playback.active_take = None;
            }
            Ok(json!({"position":state.playback,"heard_ranges_changed":false}))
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
                && current_index.is_none_or(|index| !state.utterances[index].included)
            {
                if let Some(index) = current_index {
                    let previous = state.completed_through_chapter_id.clone();
                    advance_playback(state, index);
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
            Ok(json!({"playback":state.playback}))
        }
        "record_playback" => record_playback(state, decode(&cmd.payload)?, store, &mut voices),
        "set_conditions" => {
            let p: Conditions = decode(&cmd.payload)?;
            if !["normal", "warm", "hot", "critical"].contains(&p.thermal_state.as_str()) {
                return Err(Error::domain("invalid_conditions", "unknown thermal state"));
            }
            state.conditions = json!({"network_allowed":p.network_allowed,"background_allowed":p.background_allowed,"thermal_state":p.thermal_state,"power_connected":p.power_connected});
            Ok(json!({"conditions":state.conditions}))
        }
        "adopt_take" => adopt_take(state, decode(&cmd.payload)?, store_required(store)?),
        "request_work" => {
            let p: WorkRequest = decode(&cmd.payload)?;
            // A window book can require the features it has, no others.
            let known: &[&str] = if state.windows.is_some() {
                &windows::BOOK_FEATURES
            } else {
                &crate::protocol::FEATURES
            };
            if p.required_features.iter().any(|feature| {
                feature != crate::protocol::WINDOW_FEATURE && !known.contains(&feature.as_str())
            }) {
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
            work_view(state, store)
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
            Ok(
                json!({"placements":state.corrections.iter().map(|r|json!({"correction_id":r.correction.correction_id,"placement":r.placement})).collect::<Vec<_>>()}),
            )
        }
        "set_profile" => {
            let p: Profile = decode(&cmd.payload)?;
            validate_profile(&p.profile)?;
            state.profile = p.profile;
            rebuild_overlays(state, store_required(store)?, &mut voices)?;
            refresh_script(state, store)?;
            Ok(json!({"profile_pinned":true,"profile":state.profile}))
        }
        "set_alternatives" => {
            let p: Alternatives = decode(&cmd.payload)?;
            for a in &p.alternatives {
                a.take.validate()?;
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
            Ok(json!({"metadata_only":true}))
        }
        "set_cast_processor" => set_cast_processor(state, decode(&cmd.payload)?),
        "set_voice_capabilities" => {
            let p: VoiceCapabilities = decode(&cmd.payload)?;
            let caps = crate::capabilities::Capabilities::parse(&p.capabilities)?;
            require_pinned_entry(
                &caps,
                &state.profile,
                &["voice.prepare", "voice.synthesize"],
            )?;
            state.voice_capabilities = Some(p.capabilities);
            // The render language of every Script version 2 utterance may
            // change, in a whole Script as in the fragments of a window book.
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
            Ok(json!({"voice_language_policy":policy}))
        }
        "adopt_analysis" => adopt_analysis(state, decode(&cmd.payload)?, store_required(store)?),
        "compact_events" => {
            let p: Compact = decode(&cmd.payload)?;
            if p.through_cursor > state.event_cursor {
                return Err(Error::domain(
                    "invalid_cursor",
                    "cannot compact future events",
                ));
            }
            state.compacted_through = state.compacted_through.max(p.through_cursor);
            Ok(json!({"compacted_through":state.compacted_through}))
        }
        _ => Err(Error::domain("unsupported_command", &cmd.command_type)),
    }
}

fn validate_profile(profile: &Value) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct P {
        profile_id: String,
        adapter_id: String,
        adapter_version: String,
        model_assets: Vec<ArtifactRef>,
        settings: serde_json::Map<String, Value>,
    }
    let p: P = decode(profile)?;
    if p.profile_id.is_empty() || p.adapter_id.is_empty() || p.adapter_version.is_empty() {
        return Err(Error::domain(
            "invalid_profile",
            "profile fields must be pinned",
        ));
    }
    for asset in p.model_assets {
        asset.validate()?;
    }
    for reserved in ["profile_hash", "effective_key"] {
        if p.settings.contains_key(reserved) {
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
        let bound = if !s.character_identity {
            // A book that is not switched binds a candidate by its id, for
            // the analysis it was accepted from.
            s.candidate_bindings
                .get(candidate)
                .is_some_and(|id| id == logical_character_id)
                && s.candidate_proposals
                    .get(candidate)
                    .is_some_and(|proposal| json!(proposal) == assignment["cast_candidates"])
        } else {
            // Explicitly bound for this analysis, or bound by its lines in this chapter.
            let explicit = decode::<ArtifactRef>(&assignment["cast_candidates"])
                .ok()
                .and_then(|artifact| register::explicit_binding(s, &artifact, candidate))
                .is_some_and(|id| id == logical_character_id);
            let by_lines = script["chapter_id"].as_str().is_some_and(|chapter| {
                register::chapter_speaker(s, chapter, candidate)
                    .is_some_and(|id| id == logical_character_id)
            });
            explicit || by_lines
        };
        if bound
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
    // Prefer the first source-ordered appearance when an explicitly accepted
    // identity groups several candidates. No label lookup selects a voice.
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
    // A heard character keeps the voice it was heard in (R7).
    if let Some(voice) =
        register::character_voice(s, logical_character_id).filter(|_| s.character_identity)
    {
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
    // A listener can identify a speaker in a later chapter before that chapter
    // has its own candidate assignment. Reuse the identity's frozen suggestion
    // from accepted source-ordered chapters, rather than the previous speaker.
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
    json!({"engine_id":render["engine_id"],"preset_id":render["preset_id"],"language":render["language"],"model_assets":render["model_assets"]})
}
fn refresh_wanted(u: &mut Utterance, profile: &Value) -> Result<()> {
    let wanted = key(
        &json!({"version":1,"text":u.text,"voice_binding":u.voice_binding,"profile":profile,"variant_id":u.variant_id}),
    )?;
    // An unchanged key leaves the utterance as it is, whatever the legacy keys below are.
    if wanted == u.semantic_key {
        return Ok(());
    }
    // Migrate the old semantic projection without invalidating identical audio.
    let mut legacy = false;
    for included in [false, true] {
        legacy |= u.semantic_key
            == key(
                &json!({"version":1,"text":u.text,"voice_binding":u.voice_binding,"profile":profile,"variant_id":u.variant_id,"included":included}),
            )?;
    }
    if legacy {
        u.semantic_key = wanted.clone();
    }
    if wanted != u.semantic_key {
        if let Some(t) = u.adopted_take.take() {
            u.prior_takes.push(t);
        }
        u.wanted_key = wanted.clone();
        u.semantic_key = wanted;
        u.render_request = None;
    }
    Ok(())
}
fn cast_snapshot(s: &BookState) -> Value {
    json!({"schema_id":"whisperbook.cast_snapshot","schema_version":1,"revision_id":format!("{}:cast:{}",s.book_id,s.cast_revision),"characters":s.characters.values().filter(|c|!["narrator","unknown"].contains(&c.logical_character_id.as_str())).map(|c|{let mut v=json!({"logical_character_id":c.logical_character_id,"labels":c.aliases,"anchors":c.anchors});if let Some(voice)=&c.voice_id{v["voice_id"]=json!(voice);}v}).collect::<Vec<_>>(),"bindings":cast_bindings(s),"redirects":cast_redirects(s)})
}
/// cast_snapshot bindings. A book that is not switched publishes one per
/// candidate id, the last accepted; a switched book one per bound candidate
/// of one analysis.
fn cast_bindings(s: &BookState) -> Vec<Value> {
    if !s.character_identity {
        return s.candidate_bindings.iter().map(|(candidate, id)| json!({"candidate_id":candidate,"logical_character_id":id,"cast_candidates":s.candidate_proposals.get(candidate)})).collect();
    }
    register::published_bindings(s)
}
/// cast_snapshot redirects: the listener's confirmed merges. A book that is
/// not switched has none.
fn cast_redirects(s: &BookState) -> Value {
    if !s.character_identity {
        return json!([]);
    }
    json!(s.identity.redirects)
}

/// A candidate's evidence, strictly: every item must name a present mention
/// whose text and source endpoints verify. Version-2 evidence whose slice the
/// accepted reading no longer projects gives no anchor and is never re-placed.
/// Every verified input is read once per command, however many items cite it.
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
    // A window book keeps the checks of 1.1.0 for a version-1 reading; a
    // version-2 reading has its block languages validated in every book.
    if s.windows.is_none() || doc["schema_version"] != 1 {
        crate::language::validate_reading(&doc)?;
    }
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
    // Positions, and the slices version-2 evidence must match, may have changed.
    if s.character_identity {
        s.identity.stale = true;
    }
    // Reconciliation preserves original anchors and every former placement.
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
    // read_as is set only by the Conductor, in the effective Scripts it writes.
    if arr(&doc, "utterances")?
        .iter()
        .any(|u| u.get("read_as").is_some())
    {
        return Err(Error::domain(
            "invalid_script",
            "read_as is set only by the Conductor in effective Scripts",
        ));
    }
    // A whole Script accepted into a window book follows the same rules, for
    // a chapter that has no windows. Speakers follow the book: the identity
    // rules once it is switched, the accepted candidate mapping otherwise.
    let switched = s.character_identity;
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
    if switched {
        // Who speaks each candidate's lines is decided with this Script among the
        // accepted ones; a candidate nobody accepted stays a derived identity (R2).
        s.scripts.insert(chapter.clone(), doc.clone());
        s.identity.stale = true;
        register::ensure_fresh(s, store)?;
    }
    let reading_tree = s
        .reading_tree()
        .ok_or_else(|| Error::domain("reading_required", "accept reading before script"))?;
    let reading = &*reading_tree;
    let blocks: BTreeMap<&str, &Value> = arr(reading, "blocks")?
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
        // Identity is an accepted source placement, never a worker completion counter.
        let id = format!(
            "lu-{}",
            &key(&json!({"book":s.book_id,"block":block,"range":range}))?[..24]
        );
        let (logical_character_id, chosen) = if !switched {
            windows::accepted_speaker(s, item, "accept candidate mapping before script")?
        } else {
            // A heard line keeps the speaker it was heard as (R7).
            let speaker = match register::heard_speaker(s, &id) {
                Some(heard) => heard,
                None => register::speaker(s, &chapter, item)?,
            };
            let voice = register::character_voice(s, &speaker);
            (speaker, voice)
        };
        let voice = chosen.unwrap_or(field_str(item, "voice_id")?.to_owned());
        let binding = crate::language::utterance_binding(
            voice_binding(&doc, &voice, store, voices)?,
            &doc,
            &script_id,
            rule.as_ref(),
        )?;
        if voice.is_empty() {
            return Err(Error::domain("invalid_voice", "empty script voice"));
        }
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
        refresh_wanted(&mut u, &s.profile)?;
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
    // The incoming script may be one chapter; preserve accepted other chapters.
    let mut others = s
        .utterances
        .iter()
        .filter(|u| u.chapter_id != chapter)
        .cloned()
        .collect::<Vec<_>>();
    others.extend(fresh);
    s.utterances = others;
    let mut order = BTreeMap::new();
    for (ci, c) in arr(reading, "chapters")?.iter().enumerate() {
        for (bi, b) in arr(c, "block_ids")?.iter().enumerate() {
            if let Some(b) = b.as_str() {
                order.insert(
                    (field_str(c, "chapter_id")?.to_owned(), b.to_owned()),
                    (ci, bi),
                );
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
    // Reapplying base input plus durable overlays may pass through intermediate
    // text/voice values. Preserve realized identity when its final scope is equal.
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
    // Indexed once per call, on first need: a long book has tens of thousands of blocks, and
    // scanning the whole source map and the raw blocks for each of them was quadratic (420 s
    // for one correction on a 2,390-page PDF, on a phone). Same order, same first match.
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
        // Exact provenance maps retain source position even when preparation
        // joined lines or removed a hyphen inside the original quoted passage.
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
                .and_then(|index| index.get(block_id))
                .map(Vec::as_slice)
                .unwrap_or_default();
            for &map in maps {
                // JSON text as the key: equal values serialise alike (maps are sorted).
                let raw_by_id = raw_by_id.get_or_insert_with(|| {
                    let mut index = HashMap::new();
                    for b in raw_blocks {
                        index.entry(b["block_id"].to_string()).or_insert(b);
                    }
                    index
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
    let targets = s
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
        .collect::<Vec<_>>();
    let mut affected = vec![];
    // A speaker named before a confirmed merge speaks as the surviving character.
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
                // Rebuild edits in descending original offsets, so earlier text length changes do not shift later anchors.
                let mut edits = s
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
                            .map(|range| (range.clone(), r.correction.value.clone()))
                    })
                    .collect::<Vec<_>>();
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
                        ))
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
            // A window placement binds through its own base fragment.
            let script = windows::base_parts(&s.scripts, s.windows.as_ref(), u)?;
            u.voice_binding = crate::language::utterance_binding(
                voice_binding(script, &u.voice_id, store_required(store)?, voices)?,
                script,
                &u.script_utterance_id,
                rule.as_ref(),
            )?;
        }
        if c.kind != "inclusion" {
            refresh_wanted(u, &s.profile)?;
        }
        affected.push(u.logical_utterance_id.clone());
    }
    Ok(affected)
}
fn apply_chapter_selection(s: &mut BookState) {
    let facts = s.reading_facts();
    for u in &mut s.utterances {
        // The first block with the passage's id decides, by its role.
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

// Rebuild from accepted suggestions, then replay only live source-anchored edits.
// Taking a correction out never writes a compensating edit over its old result.
fn rebuild_overlays(s: &mut BookState, store: &Store, voices: &mut VoiceInputs) -> Result<()> {
    #[cfg(test)]
    OVERLAY_REBUILDS.with(|count| count.set(count.get() + 1));
    let switched = s.character_identity;
    if switched {
        register::ensure_fresh(s, store)?;
    }
    let previous = s.utterances.clone();
    let rule = read_as_rule(s)?;
    // The base speaker and voice of every line. In a book that is not
    // switched: the accepted candidate mapping and the listener's voice (in a
    // window book, for lines with current coverage only). In a switched book:
    // the identity each line speaks as.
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
            if !switched {
                return windows::accepted_speaker(s, item, "candidate no longer bound").map(Some);
            }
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
        u.voice_id = voice.unwrap_or(field_str(item, "voice_id")?.into());
        u.voice_binding = crate::language::utterance_binding(
            voice_binding(script, &u.voice_id, store, voices)?,
            script,
            &u.script_utterance_id,
            rule.as_ref(),
        )?;
        u.text = u.original_text.clone();
        u.included = true;
        u.variant_id = s.profile["settings"]["variant_id"]
            .as_str()
            .unwrap_or("initial")
            .into();
        refresh_wanted(u, &s.profile)?;
    }
    for r in s.corrections.clone().iter().filter(|r| r.active) {
        apply_correction(s, &r.correction, &r.placement, Some(store), voices)?;
    }
    apply_chapter_selection(s);
    // The earlier utterances by id, each id's in their order: the first one with the
    // same key is the one a search of the whole list would find.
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
    // Undo can recover an already accepted preparation and take. The same
    // profile/binding/key checks used for new worker results still apply.
    let candidates = s
        .utterances
        .iter()
        .filter(|u| u.render_request.is_none())
        .flat_map(|u| u.prior_takes.iter().rev().cloned())
        .collect::<Vec<_>>();
    for take in candidates {
        let doc = store.json(&take.take, std::slice::from_ref(&take.take))?;
        let render_ref: ArtifactRef = decode(&doc["render_request"])?;
        let render = store.json(&render_ref, std::slice::from_ref(&render_ref))?;
        let script: ArtifactRef = decode(&render["script"])?;
        let map: ArtifactRef = decode(&render["realized_text_map"])?;
        let grants = vec![render_ref.clone(), script, map];
        // A previous preparation with a different current scope is simply a
        // retained undo candidate, never grounds to reject the user's edit.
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
    // A window book over a version-1 reading keeps the projection of 1.1.0.
    let plain_text = s.windows.is_some() && facts.outline()["schema_version"] == 1;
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
        // Preserve malformed-state checks without the reading's tree, without
        // cloning the book or walking mutable text/source-map projections for
        // a no-op text overlay.
        if let Some(error) = facts.block_ids_error() {
            return Err(error);
        }
        None
    } else {
        #[cfg(test)]
        READING_PROJECTION_CLONES.with(|count| count.set(count.get() + 1));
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
                if plain_text {
                    // No block languages to keep: only the text is replaced.
                    let mut text = field_str(block, "text")?.to_owned();
                    for (range, value, _) in list.iter().rev() {
                        range.slice(&text)?;
                        text.replace_range(range.start..range.end, value);
                    }
                    block["text"] = json!(text);
                } else {
                    let replaced = list
                        .iter()
                        .map(|(range, value, _)| (range.clone(), value.clone()))
                        .collect::<Vec<_>>();
                    *block = crate::language::project_block(&book_language, block, &replaced)?;
                }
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
                        json!({"start":start,"end":start+piece.end-piece.start});
                    segment["raw_range"] = json!({"start":raw.start+piece.start-original.start,"end":raw.start+piece.end-original.start});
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
                    correction_map.push(json!({"correction_id":id,"block_id":block,"reading_range":{"start":start,"end":start+value.len()},"original_reading_range":range,"anchor":record.correction.anchor}));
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
            if let Some(u) = s
                .utterances
                .iter()
                .find(|u| u.chapter_id == chapter && u.script_utterance_id == id)
            {
                if !u.included {
                    continue;
                }
                let mut item = original;
                item["text"] = json!(u.text);
                item["voice_id"] = json!(u.voice_id);
                // Only the Conductor sets read_as, and only here, in the
                // effective Script it hands to Voice.
                if let Some(read_as) =
                    crate::language::utterance_read_as(&script, &item, rule.as_ref())
                {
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
                let start = usize::try_from(u.range.start as i128 + delta)
                    .map_err(|_| Error::domain("invalid_range", "projected range overflow"))?;
                item["range"] = json!({"start":start,"end":start+u.text.len()});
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
        let reference = if let Some(store) = store {
            store.write_json(&script)?
        } else {
            crate::artifact::reference(&script)?
        };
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
        let utterances = s
            .utterances
            .iter()
            .filter(|u| u.chapter_id == chapter)
            .collect::<Vec<_>>();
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
            // Block ids are strings: a block with this id read aloud by its role.
            included_explicitly || id.as_str().is_some_and(|id| facts.any_spoken(id))
        })
}
/// Where playback goes on from its marks while it holds no line.
enum Onward {
    /// The next line of a window chapter.
    WindowLine(String),
    /// A window chapter with nothing planned at this ordinal: playback waits there.
    Gap(String, u64),
    /// A chapter whose Script is awaited.
    Script(String),
    /// The first line not heard through of a chapter with a whole Script.
    Line(String),
    /// Nothing is left to play or to wait for.
    Nothing,
}
/// Reads the marks only: from the chapter playback waits at, else after the
/// last chapter heard through, else from the first, the first selected chapter
/// that still has something to play or to wait for.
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
/// The story was heard to its end: playback holds no line because the last
/// line of a chapter was heard through, and no selected chapter after it has
/// anything left to play or to wait for. A book never played is not at its
/// end: it has heard no chapter through. Selecting a place again ends the
/// state; lines skipped on the way do not prevent it. The bounded head
/// publishes it as `playback_ended`; the snapshot keeps its released shape.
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
) -> Result<Value> {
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
        return Err(Error::domain("stale_take","playback evidence must bind the exact pinned sounding take, not a later adopted replacement"));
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
    *ranges = merged;
    u.heard_complete |= ranges.len() == 1
        && ranges[0] == [0, take.sample_frames]
        && take.semantic_text_sha256 == crate::artifact::digest(u.text.as_bytes());
    let complete = u.heard_complete;
    // Hearing a line commits its speaker's identity and voice (R2, R7).
    if s.character_identity && register::record_heard(s, &p.logical_utterance_id, store, voices)? {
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
    Ok(
        json!({"logical_utterance_id":p.logical_utterance_id,"heard_complete":complete,"playback":s.playback}),
    )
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
    let seed = s.loaded_reading_tree();
    let pinned = pinned_model_assets(&s.profile);
    let mut verification = crate::artifact::VerificationSession::seeded(
        store,
        &p.input_artifacts,
        &[],
        s.reading_book.as_ref().zip(seed.as_deref()),
    )
    .with_pinned_models(&pinned);
    verification.closure(&take)?;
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
    if u.render_request.is_none()
        || (s.windows.is_some() && u.render_request.as_ref() != Some(&render_ref))
        || u.wanted_key != canonical_key
        || p.derivation_key != canonical_key
    {
        return Err(Error::domain("stale_wanted_key","accept prepared render binding before take adoption; current realized derivation must match"));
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
    // A different whole-book revision is fine when this utterance's effective inputs match.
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
    let engine = field_str(&render, "engine_id")?;
    if engine.contains("diagnostic") || render["settings"]["diagnostic"] == true {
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
    crate::validation::audio(&audio, field_str(&take, "encoding")?)?;
    let bytes = store.read(&audio, &p.input_artifacts)?;
    let frames = field_u64(&take, "sample_frames")?;
    let rate = field_u64(&take, "sample_rate")?;
    let channels = field_u64(&take, "channels")?;
    if frames == 0 || rate == 0 || channels == 0 || channels > 32 {
        return Err(Error::domain("invalid_audio", "invalid frame metadata"));
    }
    if render["settings"]["sample_rate"]
        .as_u64()
        .is_some_and(|expected| expected != rate)
    {
        return Err(Error::domain(
            "invalid_audio",
            "take sample rate differs from the prepared output timeline",
        ));
    }
    validate_audio(
        &bytes,
        field_str(&take, "encoding")?,
        frames,
        rate,
        channels,
    )?;
    if let Some(timing_ref) = &p.timing {
        let timing =
            crate::validation::json(store, timing_ref, "whisperbook.timing", &p.input_artifacts)?;
        crate::validation::timing(&timing)?;
        verification.closure(&timing)?;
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
        let confidence = timing["confidence"]
            .as_f64()
            .ok_or_else(|| Error::domain("invalid_timing", "confidence missing"))?;
        if !(0.0..=1.0).contains(&confidence) {
            return Err(Error::domain("invalid_timing", "confidence outside [0,1]"));
        }
        let mut last_frame = 0;
        let mut last_text = 0;
        for interval in arr(&timing, "intervals")? {
            let text: TextRange = decode(&interval["text_range"])?;
            text.slice(engine_text)?;
            let start = field_u64(interval, "start_frame")?;
            let end = field_u64(interval, "end_frame")?;
            if start < last_frame
                || start >= end
                || end > frames
                || text.start < last_text
                || text.start >= text.end
            {
                return Err(Error::domain(
                    "invalid_timing",
                    "overlapping or out-of-bounds interval",
                ));
            }
            last_frame = end;
            last_text = text.end;
        }
    }
    let wanted = canonical_key;
    let adopted = AdoptedTake {
        take: p.take.clone(),
        audio,
        timing: p.timing,
        wanted_key: wanted,
        sample_frames: frames,
        sample_rate: rate,
        channels,
        semantic_text_sha256: crate::artifact::digest(u.text.as_bytes()),
    };
    let u = find_u_mut(s, &p.logical_utterance_id)?;
    u.wanted_key = adopted.wanted_key.clone();
    u.render_request = Some(render_ref);
    if let Some(old) = u.adopted_take.replace(adopted) {
        if old.take != p.take {
            u.prior_takes.push(old);
        }
    }
    Ok(
        json!({"logical_utterance_id":p.logical_utterance_id,"take":p.take,"playback_intent":s.playback.intent,"autoplay_requested":false}),
    )
}
fn validate_audio(
    bytes: &[u8],
    encoding: &str,
    frames: u64,
    rate: u64,
    channels: u64,
) -> Result<()> {
    if encoding == "pcm_s16le" {
        if frames.checked_mul(channels).and_then(|n| n.checked_mul(2)) != Some(bytes.len() as u64) {
            return Err(Error::domain(
                "invalid_audio",
                "PCM frame metadata differs from bytes",
            ));
        }
        return Ok(());
    }
    if encoding != "wav" {
        return Err(Error::domain(
            "unsupported_audio",
            "only PCM s16le and PCM WAV are supported",
        ));
    }
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(Error::domain("invalid_audio", "invalid RIFF/WAVE header"));
    }
    if u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize + 8 != bytes.len() {
        return Err(Error::domain("invalid_audio", "RIFF length mismatch"));
    }
    let mut offset = 12;
    let mut format = None;
    let mut data_len = None;
    while offset + 8 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(len)
            .ok_or_else(|| Error::domain("invalid_audio", "WAV size overflow"))?;
        if end > bytes.len() {
            return Err(Error::domain("invalid_audio", "truncated WAV chunk"));
        }
        if &bytes[offset..offset + 4] == b"fmt " {
            if len < 16 {
                return Err(Error::domain("invalid_audio", "short WAV fmt"));
            }
            format = Some((
                u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap()),
                u16::from_le_bytes(bytes[start + 2..start + 4].try_into().unwrap()) as u64,
                u32::from_le_bytes(bytes[start + 4..start + 8].try_into().unwrap()) as u64,
                u16::from_le_bytes(bytes[start + 12..start + 14].try_into().unwrap()) as u64,
                u16::from_le_bytes(bytes[start + 14..start + 16].try_into().unwrap()) as u64,
            ));
        }
        if &bytes[offset..offset + 4] == b"data" && data_len.replace(len).is_some() {
            return Err(Error::domain("invalid_audio", "multiple WAV data chunks"));
        }
        offset = end + (len % 2);
    }
    let Some((code, ch, sr, align, bits)) = format else {
        return Err(Error::domain("invalid_audio", "missing WAV fmt"));
    };
    if code != 1
        || ch != channels
        || sr != rate
        || bits != 16
        || align != channels * 2
        || data_len.map(|n| n as u64) != frames.checked_mul(align)
    {
        return Err(Error::domain("invalid_audio", "WAV PCM metadata mismatch"));
    }
    Ok(())
}
/// The lines that want voice work, lowest priority first (`plan::voice_order`).
/// A window book keeps the legacy order; in any other book the order starts
/// at the awaited chapter while playback waits for one.
fn voice_work_order(s: &BookState) -> Result<Vec<plan::Wanted>> {
    let windowed = s.windows.is_some();
    let current = s.playback.logical_utterance_id.as_ref();
    let current_index = match current {
        Some(id) => s
            .utterances
            .iter()
            .position(|u| &u.logical_utterance_id == id),
        None if windowed => None,
        None => awaited_index(s),
    };
    let scope: Scope = decode(&s.requested_scope)?;
    let facts = s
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
        .collect::<Vec<_>>();
    Ok(plan::voice_order(&facts, current_index))
}
/// One voice work intention: the line at `index`, with its priority.
fn voice_work_item(s: &BookState, priority: u64, index: usize) -> Result<Value> {
    let u = &s.utterances[index];
    // The whole chapter Script, or the exact window Script of this placement.
    let script = windows::effective(s, u)?;
    let profile = work_profile(&s.profile, &u.variant_id);
    let (operation, payload) = if let Some(render) = &u.render_request {
        ("voice.synthesize", json!({"render_request":render}))
    } else {
        (
            "voice.prepare",
            json!({"script":script,"utterance_id":u.script_utterance_id}),
        )
    };
    let mut item = json!({"logical_utterance_id":u.logical_utterance_id,"script_utterance_id":u.script_utterance_id,"wanted_key":u.wanted_key,"semantic_key":u.semantic_key,"key_phase":if u.render_request.is_some(){"realized"}else{"semantic"},"placement_epoch":u.placement_epoch,"priority":priority,"operation_id":operation,"operation_version":1,"payload":payload,"execution_profile":profile,"dependency_scope":{"text":u.text,"logical_character_id":u.logical_character_id,"voice_id":u.voice_id,"variant_id":u.variant_id}});
    // A request naming a version-2 Script must require the language
    // feature. Synthesis names a version-1 render_request and keeps the
    // feature-free key it was bound with; the field is omitted when empty.
    if operation == "voice.prepare" && script.schema_version == 2 {
        item["required_features"] = json!([crate::language::BLOCK_LANGUAGE_FEATURE]);
    }
    Ok(item)
}
/// The voice language policy a book reports and plans under. A window book
/// over a version-1 reading has one from the moment voice capabilities are
/// recorded; until then it reports none, as under 1.1.0, so nothing a
/// version-1 window book publishes changes. Every other book has one as soon
/// as its reading names a language.
fn book_voice_policy(s: &BookState) -> Result<Option<crate::language::VoiceLanguagePolicy>> {
    if s.windows.is_some()
        && s.voice_capabilities.is_none()
        && s.reading_facts()
            .is_none_or(|r| r.outline()["schema_version"] != 2)
    {
        return Ok(None);
    }
    voice_policy(s)
}
fn desired_work(s: &BookState) -> Result<Value> {
    let policy = book_voice_policy(s)?;
    let mut work = vec![];
    for plan::Wanted { index, priority } in voice_work_order(s)? {
        work.push(voice_work_item(s, priority, index)?);
    }
    // A book voice that cannot speak the book language is not voiced in a
    // substitute language; the listener must choose another voice.
    if policy.as_ref().is_some_and(|p| p.blocks_voice_work()) {
        work.clear();
    }
    let runnable =
        s.conditions["thermal_state"] != "critical" && s.conditions["background_allowed"] == true;
    let mut view = json!({"schema_version":1,"book_id":s.book_id,"revision":s.revision,"runnable":runnable,"work":work,"render_dependency_order":["voice.prepare","voice.synthesize","voice.timing"],"note":"Canonical render identity is fixed only after voice.prepare realization; wanted_key scopes book adoption."});
    if let Some(policy) = policy {
        view["voice_language_policy"] = json!(policy);
    }
    Ok(view)
}
/// While playback waits at a chapter without a Script, the order starts there:
/// the first line at or after that chapter in reading order (past the last
/// line when there is none).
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
/// Languages the pinned voice profile speaks, when recorded capabilities advertise it.
fn recorded_voice_languages(s: &BookState) -> Option<Vec<String>> {
    crate::language::voice_languages(s.voice_capabilities.as_ref()?, &s.profile)
}
/// The book-voice language policy of the accepted reading, if any.
fn voice_policy(s: &BookState) -> Result<Option<crate::language::VoiceLanguagePolicy>> {
    // A legacy accepted reading without a book language has no policy.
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
    // A window book counts the covered utterances of its fragments.
    if let Some(rule) = policy.read_as_rule() {
        policy
            .read_as_by_chapter
            .extend(windows::read_as_counts(s, &rule));
    }
    Ok(Some(policy))
}
/// The `read_as` rule in force: only under a `supported` policy. A window
/// book without recorded voice capabilities has no policy, hence no rule.
fn read_as_rule(s: &BookState) -> Result<Option<crate::language::ReadAs>> {
    if s.windows.is_some() && s.voice_capabilities.is_none() {
        return Ok(None);
    }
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
/// `language::voice_language_policy` of the accepted reading, from its facts;
/// from its tree only when its languages are not among them (reading them
/// failed, and the tree gives that error).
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
/// Runner for the pure analysis planner: current wanted Cast analysis, if a
/// Cast processor is pinned and a reading is accepted.
fn analysis_plan(
    s: &BookState,
    store: Option<&Store>,
) -> Result<Option<(crate::analysis::AnalysisPlan, crate::analysis::ModeDecision)>> {
    let (Some(cast), Some(reading_ref)) = (&s.cast_processor, &s.reading_book) else {
        return Ok(None);
    };
    let Some(reading) = s.reading_tree() else {
        return Ok(None);
    };
    let reading = &*reading;
    // A processor pinned before capabilities were validated plans nothing.
    let Ok(caps) = crate::capabilities::Capabilities::parse(&cast.capabilities) else {
        return Ok(None);
    };
    let decision = crate::analysis::analysis_mode(&caps, &cast.profile, reading_version(s));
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
    // Reconcile follows the book: one per chapter prefix once it is switched
    // to character identity, one over the whole book otherwise.
    let reconcile = if s.character_identity {
        crate::analysis::Reconcile::ChapterPrefix
    } else {
        crate::analysis::Reconcile::BookWide
    };
    let plan = crate::analysis::plan_reconciled(
        &crate::analysis::AnalysisInputs {
            mode: decision.mode,
            execution_profile: &cast.profile,
            reading_ref,
            reading,
            corrections: &corrections,
            adopted: &s.analyses,
            load: &load,
        },
        reconcile,
    )?;
    Ok(Some((plan, decision)))
}
/// The Cast analysis part of the work view: the plan, and what turns one of
/// its requests into the row a host dispatches.
struct AnalysisView {
    plan: crate::analysis::AnalysisPlan,
    decision: crate::analysis::ModeDecision,
    profile: Value,
    capabilities: crate::capabilities::Capabilities,
}
impl AnalysisView {
    /// The plan of a book without windows whose Cast processor is pinned and
    /// whose reading is accepted. Conductor-built inputs are stored first, so
    /// every artifact a request names is in the store when it is handed out.
    fn of(s: &BookState, store: Option<&Store>) -> Result<Option<Self>> {
        // Cast analysis is not planned for a window book.
        if s.windows.is_some() {
            return Ok(None);
        }
        let Some((plan, decision)) = analysis_plan(s, store)? else {
            return Ok(None);
        };
        if let Some(store) = store {
            for artifact in &plan.artifacts {
                store.write_json(artifact)?;
            }
        }
        let cast = s.cast_processor.as_ref().expect("planned");
        Ok(Some(Self {
            plan,
            decision,
            profile: cast.profile.clone(),
            capabilities: crate::capabilities::Capabilities::parse(&cast.capabilities)?,
        }))
    }
    /// One pending request as work lists it. Grants are the operation's
    /// dereferenced set when the pinned Cast operation honours
    /// `grants.dereferenced.v1`, otherwise the full transitive closure.
    fn request(
        &self,
        item: &crate::analysis::AnalysisRequest,
        store: Option<&Store>,
    ) -> Result<crate::analysis::AnalysisRequest> {
        let mut item = item.clone();
        if let Some(store) = store {
            let request = &mut item.request;
            let dereferenced = self
                .capabilities
                .operation(&request.operation_id)
                .is_some_and(|op| {
                    op.supports(
                        op.entry(&self.profile),
                        crate::capabilities::GRANTS_DEREFERENCED_FEATURE,
                    )
                });
            let closure = |roots: &[ArtifactRef]| store.closure(roots);
            request.input_artifacts = if dereferenced {
                crate::grants::dereferenced_set(
                    &request.operation_id,
                    &request.payload,
                    &|r| store.json(r, std::slice::from_ref(r)),
                    &closure,
                )?
            } else {
                closure(&request.input_artifacts)?
            };
        }
        Ok(item)
    }
}
/// Voice work plus, when a Cast processor is pinned, pending analysis requests
/// in the contract shape.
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
    view["analysis"] =
        json!({"mode":analysis.plan.mode,"requests":requests,"ready":analysis.plan.ready});
    if analysis.decision.mode == crate::analysis::AnalysisMode::Unavailable {
        view["analysis"]["missing_input_versions"] =
            json!(analysis.decision.missing_input_versions);
    }
    Ok(view)
}
/// A recorded `describe` document must be the pinned adapter's, and every
/// named operation must advertise the pinned profile as one of its entries.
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
const CAST_OPERATIONS: [&str; 4] = [
    "cast.segment",
    "cast.mentions",
    "cast.reconcile",
    "cast.attribute",
];
fn reading_version(s: &BookState) -> u64 {
    s.reading_facts()
        .and_then(|r| r.outline()["schema_version"].as_u64())
        .unwrap_or(1)
}
fn set_cast_processor(s: &mut BookState, p: CastProcessor) -> Result<Value> {
    validate_profile(&p.profile)?;
    let caps = crate::capabilities::Capabilities::parse(&p.capabilities)?;
    require_pinned_entry(&caps, &p.profile, &CAST_OPERATIONS)?;
    let mode = crate::analysis::analysis_mode(&caps, &p.profile, reading_version(s)).mode;
    s.cast_processor = Some(p);
    Ok(json!({"analysis_mode":mode}))
}
/// The Conductor is the only party that adopts analysis results; a result for
/// text the book no longer has is rejected as stale, never re-placed.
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
    let (reading_ref, reading) = (s.reading_book.as_ref().expect("planned"), &*reading);
    match crate::analysis::adoption_decision(
        &plan,
        reading_ref,
        reading,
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
            Ok(
                json!({"derivation_key":p.derivation_key,"operation_id":p.operation_id,"output":p.output}),
            )
        }
    }
}
fn work_profile(profile: &Value, variant: &str) -> Value {
    let mut p = profile.clone();
    if variant != "initial"
        && profile["profile_id"] == "supertonic3-v1"
        && matches!(profile["adapter_version"].as_str(), Some("1.0.0" | "1.1.0"))
    {
        let seed = profile["settings"]["seed"].as_u64().unwrap_or(42);
        let digest = key(&json!({"base_seed":seed,"variant_id":variant}))
            .expect("JSON scalar projection is canonicalizable");
        p["settings"]["seed"] =
            json!(u32::from_str_radix(&digest[..8], 16).expect("SHA256 hex") & 0x7fff_ffff);
    }
    if p["settings"]["variant_id"].as_str().unwrap_or("initial") != variant {
        p["settings"]["variant_id"] = json!(variant);
    }
    p
}
/// The model files a book's pinned voice profile names (`model_assets`). A
/// reference that does not decode is not one.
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
// Defaults may add render settings, but every explicit effective profile input must agree.
fn validate_render_profile(render: &Value, profile: &Value) -> Result<()> {
    if render["model_assets"] != profile["model_assets"] {
        return Err(Error::domain(
            "profile_mismatch",
            "model assets differ from pinned profile",
        ));
    }
    let settings = profile["settings"]
        .as_object()
        .ok_or_else(|| Error::domain("invalid_profile", "settings must be object"))?;
    for (setting, expected) in settings {
        let actual = if setting == "variant_id" {
            render.get("variant_id")
        } else {
            render["settings"].get(setting)
        };
        // Stored artifacts use JCS, which normalizes numbers such as 1.0 to 1.
        let matches = match actual {
            Some(actual) => {
                crate::artifact::canonical(actual)? == crate::artifact::canonical(expected)?
            }
            None => false,
        };
        if !matches {
            return Err(Error::domain(
                "profile_mismatch",
                format!("{setting} differs from pinned setting"),
            ));
        }
    }
    Ok(())
}
/// Canonical v1 synthesis projection. Artifact/provenance/display identities do not select compute.
pub fn render_key(render: &Value, profile: &Value) -> Result<String> {
    synthesis_key(render, profile, &[])
}
pub fn synthesis_key(
    render: &Value,
    profile: &Value,
    required_features: &[String],
) -> Result<String> {
    let features = required_features
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut settings = render["settings"]
        .as_object()
        .ok_or_else(|| Error::domain("invalid_render", "settings must be object"))?
        .clone();
    settings.remove("profile_hash");
    settings.remove("effective_key");
    key(
        &json!({"operation_id":"voice.synthesize","operation_version":1,"engine_text":render["engine_text"],"language":render["language"],"voice_binding":{"engine_id":render["engine_id"],"preset_id":render["preset_id"],"model_assets":render["model_assets"]},"execution_profile":profile,"output_settings":settings,"context":render.get("context").cloned().unwrap_or(json!([])),"variant_id":render["variant_id"],"required_features":features}),
    )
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
    if render["settings"]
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
        if let Some(index) = u
            .prior_takes
            .iter()
            .rposition(|t| t.wanted_key == u.wanted_key)
        {
            u.adopted_take = Some(u.prior_takes.remove(index));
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
    // Some chapter with its id lists its block, and some block with that id
    // still holds its original text at its range.
    facts.in_chapter(&u.chapter_id, &u.block_id)
        && facts.text_at(&u.block_id, &u.range, &u.original_text)
}
fn snapshot(state: &mut BookState) -> Result<Value> {
    // Derive placements from the unchanged accepted state before taking any
    // owned DOMs. The full public snapshot retains every original field.
    let s = &*state;
    let cast = cast_snapshot(s);
    let cast_ref = crate::artifact::reference(&cast)?;
    // A switched book: the merge proposals the listener may see now (reached,
    // ranked, capped), present even when there are none, beside the
    // `character_identity: true` its state serializes. A book that is not
    // switched carries neither.
    let identity_proposals = s
        .character_identity
        .then(|| json!(register::visible_proposals(s)));
    let voice_language_policy = voice_policy(s)?;
    let readiness=Value::Array(s.utterances.iter().map(|u|{
        let take=u.adopted_take.as_ref().filter(|t|t.wanted_key==u.wanted_key && placement_current(s,u));
        json!({"logical_utterance_id":u.logical_utterance_id,"status":if !u.included{"skipped"}else if take.is_some(){"ready"}else{"missing_audio"},"timing_ready":take.is_some_and(|t|t.timing.is_some()),"heard_complete":u.heard_complete,"wanted_key":u.wanted_key,"placement_epoch":u.placement_epoch})
    }).collect::<Vec<_>>());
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
    let finish_current_utterance = s
        .playback
        .active_take
        .as_ref()
        .is_some_and(|t| current.is_some_and(|u| !u.included || t.wanted_key != u.wanted_key));
    let start = current.and_then(|u| {
        s.utterances
            .iter()
            .position(|v| v.logical_utterance_id == u.logical_utterance_id)
    });
    let mut contiguous = 0;
    if let Some(start) = start {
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
    }
    // serde_json::to_value serializes by reference even for an owned input.
    // Take the large pre-existing DOMs first and move them into the result;
    // leave serialization of the remaining typed state unchanged.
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
    object.remove("known_fragment_scripts");
    if let Some(proposals) = identity_proposals {
        object.insert("identity_proposals".into(), proposals);
    }
    if let Some(policy) = voice_language_policy {
        object.insert("voice_language_policy".into(), json!(policy));
    }
    object.insert("reading".into(), reading);
    object.insert("script".into(), script);
    object.insert(
        "scripts".into(),
        Value::Object(scripts.into_iter().collect()),
    );
    object.insert("schema_version".into(), json!(2));
    object.insert("cast_snapshot".into(), cast);
    object.insert("cast_snapshot_ref".into(), json!(cast_ref));
    object.insert("readiness".into(), readiness);
    object.insert("contiguous_ready_utterances".into(), json!(contiguous));
    value["playback"]["can_play"] = json!(can_play);
    value["playback"]["finish_current_utterance"] = json!(finish_current_utterance);
    Ok(value)
}

#[cfg(test)]
#[path = "observation_tests.rs"]
mod observation_tests;

#[cfg(test)]
#[path = "command_allocation_tests.rs"]
mod command_allocation_tests;

#[path = "anchor_inputs.rs"]
mod anchor_inputs;
use anchor_inputs::AnchorInputs;
#[cfg(test)]
#[path = "anchor_tests.rs"]
mod anchor_tests;
#[cfg(test)]
#[path = "place_tests.rs"]
mod place_tests;

#[path = "bounded_reader.rs"]
mod bounded;
#[path = "authority_windows.rs"]
mod windows;
pub use bounded::{PageCursor, PageQuery};
#[cfg(test)]
#[path = "verify_once_tests.rs"]
mod verify_once_tests;
#[cfg(test)]
#[path = "window_authority_tests.rs"]
mod window_authority_tests;
#[cfg(test)]
#[path = "window_boundary_tests.rs"]
mod window_boundary_tests;

/// The states this process decoded or stored last, each with the exact stored row it is, so
/// that a read or a command on an unchanged row does not decode the whole book again. A book
/// was decoded for every head, page and command: about eleven times per prepared passage on a
/// long book, most of the preparation loop's time on a phone (whisperbook-speaker-model,
/// phase 4, step 3b). A kept state's reading is unloaded, so that a reuse is what decoding the
/// row gives, and still reads and verifies the reading when it needs it.
mod kept {
    use super::BookState;
    use std::{collections::VecDeque, path::PathBuf};

    #[derive(Clone, PartialEq)]
    pub(super) struct Key {
        database: String,
        store: Option<PathBuf>,
        book_id: String,
    }
    impl Key {
        /// `None` for a database without a path, which is kept nowhere.
        pub(super) fn new(
            database: Option<&str>,
            store: Option<&crate::artifact::Store>,
            book_id: &str,
        ) -> Option<Self> {
            Some(Self {
                database: database.filter(|path| !path.is_empty())?.to_owned(),
                store: store.map(|store| store.root().to_path_buf()),
                book_id: book_id.to_owned(),
            })
        }
    }
    pub(super) struct Entry {
        key: Key,
        row: String,
        state: BookState,
    }
    /// A worker prepares one book; a second is kept across a change of book.
    const KEPT: usize = 2;

    #[cfg(not(test))]
    pub(super) fn with<T>(f: impl FnOnce(&mut VecDeque<Entry>) -> T) -> T {
        static KEPT_STATES: std::sync::Mutex<VecDeque<Entry>> =
            std::sync::Mutex::new(VecDeque::new());
        f(&mut KEPT_STATES.lock().unwrap_or_else(|e| e.into_inner()))
    }
    // Tests: one per test thread, so that what a test decodes does not depend on the tests
    // that run beside it.
    #[cfg(test)]
    thread_local! {
        static KEPT_STATES: std::cell::RefCell<VecDeque<Entry>> =
            const { std::cell::RefCell::new(VecDeque::new()) };
    }
    #[cfg(test)]
    pub(super) fn with<T>(f: impl FnOnce(&mut VecDeque<Entry>) -> T) -> T {
        KEPT_STATES.with(|kept| f(&mut kept.borrow_mut()))
    }

    /// The state kept for `key` if its row is `row`, byte for byte; it is no longer kept.
    pub(super) fn take(key: &Key, row: &str) -> Option<BookState> {
        with(|kept| {
            let at = kept
                .iter()
                .position(|entry| entry.key == *key && entry.row == row)?;
            kept.remove(at).map(|entry| entry.state)
        })
    }
    /// Lets go of every state kept for `book_id` of `database` (a forgotten book).
    pub(super) fn forget(database: Option<&str>, book_id: &str) {
        with(|kept| {
            kept.retain(|entry| {
                !(Some(entry.key.database.as_str()) == database && entry.key.book_id == book_id)
            })
        });
    }
    /// Keeps `state`, which is `row` decoded, in place of anything kept for `key`.
    pub(super) fn keep(key: Key, row: String, mut state: BookState) {
        state.reading.forget_loaded();
        with(|kept| {
            kept.retain(|entry| entry.key != key);
            kept.push_back(Entry { key, row, state });
            while kept.len() > KEPT {
                kept.pop_front();
            }
        });
    }
}

#[path = "voice_inputs.rs"]
mod voice_inputs;
use voice_inputs::VoiceInputs;
#[cfg(test)]
thread_local! {static READING_PROJECTION_CLONES:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
#[cfg(test)]
thread_local! {static STATE_DECODES:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
/// Test only: how many times a book's stored state was decoded since the last call.
#[cfg(test)]
fn take_state_decodes() -> usize {
    STATE_DECODES.with(|count| count.replace(0))
}
/// Test only: forgets the decoded states this thread kept.
#[cfg(test)]
fn forget_decoded_states() {
    kept::with(|kept| kept.clear());
}
#[cfg(test)]
thread_local! {static OVERLAY_REBUILDS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
/// Test only: how many times the overlays were rebuilt since the last call.
#[cfg(test)]
fn take_overlay_rebuilds() -> usize {
    OVERLAY_REBUILDS.with(|count| count.replace(0))
}
#[cfg(test)]
thread_local! {static FULL_RENDER_ACCEPT:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
/// Test only: makes an acceptance of render requests alone rebuild the overlays and the
/// script projection, as it did before, to compare the two.
#[cfg(test)]
fn set_full_render_accept(full: bool) {
    FULL_RENDER_ACCEPT.with(|flag| flag.set(full));
}
#[cfg(test)]
fn take_reading_projection_clones() -> usize {
    READING_PROJECTION_CLONES.with(|count| count.replace(0))
}
