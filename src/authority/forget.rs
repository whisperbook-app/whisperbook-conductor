//! Host housekeeping for Contracts v2.0 (ADR 0025 & ADR 0026):
//! - `forget_book`: atomic 7-table deletion + `PRAGMA incremental_vacuum`
//! - `referenced_digests`: scan all normalized tables for live 64-hex SHA-256 digests
//! - `compact_book`: live-book CAS garbage collection (prunes superseded prior takes,
//!   historical window fragments, and old receipts, runs `PRAGMA incremental_vacuum`,
//!   and returns newly reclaimable SHA-256 digests).

use super::{pool, BookState, Conductor};
use crate::{Error, Result};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// Default number of prior takes retained per utterance for undo during `compact_book`.
pub const DEFAULT_RETAIN_UNDO_TAKES: u64 = 2;

/// Number of recent command receipts retained per book during `compact_book`.
const RETAIN_RECENT_RECEIPTS: i64 = 64;

#[derive(Debug, Clone, Serialize)]
pub struct ForgetRows {
    pub books: u64,
    pub book_playback: u64,
    pub book_heard_ranges: u64,
    pub book_bookmarks: u64,
    pub book_readings: u64,
    pub book_events: u64,
    pub receipts: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ForgetBookResult {
    pub book_id: String,
    pub forgotten: bool,
    pub rows: ForgetRows,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactBookResult {
    pub book_id: String,
    pub pruned_takes: u64,
    pub pruned_fragments: u64,
    pub pruned_receipts: u64,
    pub reclaimable_sha256: Vec<String>,
    pub vacuumed_pages: u64,
}

impl Conductor {
    /// Delete every persisted row belonging to `book_id` across all 7 normalized tables
    /// in a single transaction, using indexed lookups (zero `json_extract` table scans),
    /// then run `PRAGMA incremental_vacuum`.
    pub fn forget_book(&mut self, book_id: &str) -> Result<Value> {
        if book_id.is_empty() {
            return Err(Error::domain(
                "invalid_command",
                "book_id must not be empty",
            ));
        }
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let book_playback =
            tx.execute("DELETE FROM book_playback WHERE book_id=?1", [book_id])? as u64;
        let book_heard_ranges =
            tx.execute("DELETE FROM book_heard_ranges WHERE book_id=?1", [book_id])? as u64;
        let book_bookmarks =
            tx.execute("DELETE FROM book_bookmarks WHERE book_id=?1", [book_id])? as u64;
        let book_readings =
            tx.execute("DELETE FROM book_readings WHERE book_id=?1", [book_id])? as u64;
        let book_events = tx.execute("DELETE FROM book_events WHERE book_id=?1", [book_id])? as u64;
        let receipts = tx.execute("DELETE FROM receipts WHERE book_id=?1", [book_id])? as u64;
        let books = tx.execute("DELETE FROM books WHERE book_id=?1", [book_id])? as u64;
        tx.commit()?;
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
        drop(conn);

        pool::forget_cached(self.db_key.as_deref(), book_id);

        Ok(serde_json::to_value(ForgetBookResult {
            book_id: book_id.to_owned(),
            forgotten: books > 0,
            rows: ForgetRows {
                books,
                book_playback,
                book_heard_ranges,
                book_bookmarks,
                book_readings,
                book_events,
                receipts,
            },
        })?)
    }

    /// Return every 64-lowercase-hex SHA-256 digest still referenced across all tables.
    pub fn referenced_digests(&self) -> Result<Value> {
        let conn = self.lock_conn();
        let digests = collect_all_digests(&conn)?;
        Ok(json!({"sha256": digests.into_iter().collect::<Vec<_>>()}))
    }

    /// Live-book CAS garbage collection (ADR 0025):
    /// Prunes superseded `prior_takes` beyond `retain_undo_takes`, superseded `windows.historical`
    /// fragments, and old `receipts` (retaining the latest 64 for idempotency), runs
    /// `PRAGMA incremental_vacuum`, and reports newly reclaimable SHA-256 digests.
    pub fn compact_book(&mut self, book_id: &str, retain_undo_takes: Option<u64>) -> Result<Value> {
        if book_id.is_empty() {
            return Err(Error::domain(
                "invalid_command",
                "book_id must not be empty",
            ));
        }
        let keep_undo = retain_undo_takes.unwrap_or(DEFAULT_RETAIN_UNDO_TAKES) as usize;
        let mut conn = self.lock_conn();
        let before_digests = collect_all_digests(&conn)?;
        let freelist_before: u64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u64;

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((state_json, revision, event_cursor, cast_revision, cast_ref_json)) = tx
            .query_row(
                "SELECT state_json, revision, event_cursor, cast_revision, cast_snapshot_ref FROM books WHERE book_id=?1",
                [book_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?
        else {
            return Err(Error::domain("book_not_found", book_id));
        };

        let mut state: BookState = serde_json::from_str(&state_json)?;
        // Also fetch pinned active_take from book_playback so we never prune a currently playing take.
        let pinned_sha: Option<String> = tx
            .query_row(
                "SELECT active_take_json FROM book_playback WHERE book_id=?1",
                [book_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|s| serde_json::from_str::<super::AdoptedTake>(&s).ok())
            .map(|t| t.take.sha256);

        let mut pruned_takes = 0u64;
        let mut dropped_refs: Vec<crate::artifact::ArtifactRef> = Vec::new();
        for u in &mut state.utterances {
            if u.prior_takes.len() > keep_undo {
                let mut kept = Vec::new();
                let mut drop_budget = u.prior_takes.len() - keep_undo;
                for t in u.prior_takes.drain(..) {
                    let is_pinned = pinned_sha.as_deref() == Some(t.take.sha256.as_str());
                    if drop_budget > 0 && !is_pinned {
                        drop_budget -= 1;
                        pruned_takes += 1;
                        dropped_refs.push(t.take.clone());
                        if let Some(tr) = &t.timing {
                            dropped_refs.push(tr.clone());
                        }
                    } else {
                        kept.push(t);
                    }
                }
                u.prior_takes = kept;
            }
        }

        let mut pruned_fragments = 0u64;
        if let Some(windows) = &mut state.windows {
            for old_ch in windows.historical.drain(..) {
                pruned_fragments += old_ch.fragments.len().max(1) as u64;
            }
        }

        // Prune receipts older than the latest RETAIN_RECENT_RECEIPTS for this book.
        let pruned_receipts = tx.execute(
            "DELETE FROM receipts WHERE book_id=?1 AND command_id NOT IN (
                SELECT command_id FROM receipts WHERE book_id=?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2
             )",
            params![book_id, RETAIN_RECENT_RECEIPTS],
        )? as u64;

        // Also prune compacted events if any remain.
        if state.compacted_through > 0 {
            tx.execute(
                "DELETE FROM book_events WHERE book_id=?1 AND cursor<=?2",
                params![book_id, state.compacted_through as i64],
            )?;
        }

        if pruned_takes > 0 || pruned_fragments > 0 {
            let updated_json = serde_json::to_string(&state)?;
            tx.execute(
                "UPDATE books SET state_json=?1, revision=?2, event_cursor=?3, cast_revision=?4, cast_snapshot_ref=?5, updated_at=?6 WHERE book_id=?7",
                params![
                    updated_json,
                    revision,
                    event_cursor,
                    cast_revision,
                    cast_ref_json,
                    pool::unix_now_secs(),
                    book_id,
                ],
            )?;
        }
        tx.commit()?;

        let freelist_mid: u64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u64;
        let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
        let freelist_after: u64 = conn
            .query_row("PRAGMA freelist_count;", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0) as u64;
        let vacuumed_pages = freelist_mid
            .max(freelist_before)
            .saturating_sub(freelist_after);

        let after_digests = collect_all_digests(&conn)?;
        drop(conn);

        pool::forget_cached(self.db_key.as_deref(), book_id);

        let mut reclaimable_set: BTreeSet<String> =
            before_digests.difference(&after_digests).cloned().collect();
        // Best-effort expand dropped takes into their audio / render_request digests if store is attached.
        if let Some(store) = &self.store {
            for r in &dropped_refs {
                if !after_digests.contains(&r.sha256) {
                    reclaimable_set.insert(r.sha256.clone());
                }
                if r.schema_id == "whisperbook.take" {
                    if let Ok(doc) = store.json(r, std::slice::from_ref(r)) {
                        for field in ["audio", "render_request"] {
                            if let Some(sha) = doc[field]["sha256"].as_str() {
                                if sha.len() == 64 && !after_digests.contains(sha) {
                                    reclaimable_set.insert(sha.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
        let reclaimable_sha256: Vec<String> = reclaimable_set.into_iter().collect();

        Ok(serde_json::to_value(CompactBookResult {
            book_id: book_id.to_owned(),
            pruned_takes,
            pruned_fragments,
            pruned_receipts,
            reclaimable_sha256,
            vacuumed_pages,
        })?)
    }
}

/// Collect all 64-lowercase-hex digests referenced by live book state tables.
/// Historical audit/idempotency logs (`book_events`, `receipts`) are excluded so
/// `compact_book` can immediately reclaim pruned takes and fragments.
fn collect_all_digests(conn: &rusqlite::Connection) -> Result<BTreeSet<String>> {
    let mut digests = BTreeSet::new();
    for query in [
        "SELECT state_json FROM books",
        "SELECT cast_snapshot_ref FROM books WHERE cast_snapshot_ref IS NOT NULL",
        "SELECT active_take_json FROM book_playback WHERE active_take_json IS NOT NULL",
        "SELECT take_sha FROM book_heard_ranges",
        "SELECT anchor_json FROM book_bookmarks",
        "SELECT sha256 FROM book_readings",
    ] {
        let mut stmt = conn.prepare(query)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            scan_hex64(&row?, &mut digests);
        }
    }
    Ok(digests)
}

/// Extract every 64-lowercase-hex token from `text`.
fn scan_hex64(text: &str, out: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_lower_hex(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_lower_hex(bytes[i]) {
                i += 1;
            }
            if i - start == 64 {
                out.insert(text[start..i].to_owned());
            }
        } else {
            i += 1;
        }
    }
}

fn is_lower_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}
