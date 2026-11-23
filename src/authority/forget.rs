//! Forgetting a book, and what the database still names (1.4.6).
//!
//! A host that deletes a book for good asks the Conductor to forget it: the
//! book's state (`books`), its reading (`book_readings`), its events
//! (`book_events`) and the receipts of its commands (`receipts`, keyed by
//! command id; each receipt names its book). One transaction, so a book is
//! forgotten whole or not at all. Forgetting a book the database does not
//! hold changes nothing and is not an error, so a host can retry it.
//!
//! The artifact store is the host's. It is shared by every book and by the
//! model packs, so the Conductor deletes no object. A host reclaiming objects
//! asks for `referenced_digests`: every digest still written in the
//! database's rows. It keeps each object named there.
use super::{kept, Conductor};
use crate::Result;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// The host token for `forget_book` and `referenced_digests`. Capability
/// only: advertised on `conductor.plan`, never accepted in a request's
/// `required_features`.
pub const FORGET_BOOK_FEATURE: &str = "conductor.forget_book.v1";

impl Conductor {
    /// Forgets `book_id`: its rows in `books`, `book_readings` and
    /// `book_events`, and the receipts of its commands. Returns whether the
    /// book was held and how many rows of each table went.
    pub fn forget_book(&mut self, book_id: &str) -> Result<Value> {
        if book_id.is_empty() {
            return Err(crate::Error::domain(
                "invalid_request",
                "book_id must not be empty",
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let books = tx.execute("DELETE FROM books WHERE book_id=?1", params![book_id])?;
        let readings = tx.execute(
            "DELETE FROM book_readings WHERE book_id=?1",
            params![book_id],
        )?;
        let events = tx.execute("DELETE FROM book_events WHERE book_id=?1", params![book_id])?;
        let receipts = tx.execute(
            "DELETE FROM receipts WHERE json_extract(receipt,'$.book_id')=?1",
            params![book_id],
        )?;
        tx.commit()?;
        // A state kept in this process for the book is let go: nothing reads it again.
        kept::forget(self.conn.path(), book_id);
        Ok(json!({
            "book_id": book_id,
            "forgotten": books > 0,
            "rows": {
                "books": books,
                "book_readings": readings,
                "book_events": events,
                "receipts": receipts,
            },
        }))
    }

    /// Every digest written in the database's rows, sorted, each once: the
    /// books' states, their readings (the `sha256` column and the bytes),
    /// their events and the receipts. A digest is a run of exactly 64
    /// lowercase hexadecimal characters, so this names every artifact a row
    /// refers to and may name other digests too (derivation keys). A host
    /// that keeps each object named here keeps every object the remaining
    /// books need from the database.
    pub fn referenced_digests(&self) -> Result<Value> {
        self.conn.execute_batch("BEGIN DEFERRED")?;
        let result = (|| {
            let mut found = BTreeSet::new();
            for sql in [
                "SELECT state FROM books",
                "SELECT sha256 FROM book_readings",
                "SELECT reading FROM book_readings",
                "SELECT event FROM book_events",
                "SELECT receipt FROM receipts",
            ] {
                let mut stmt = self.conn.prepare(sql)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let value = row.get_ref(0)?;
                    let bytes = match value {
                        rusqlite::types::ValueRef::Text(bytes)
                        | rusqlite::types::ValueRef::Blob(bytes) => bytes,
                        _ => continue,
                    };
                    digests_in(bytes, &mut found);
                }
            }
            Ok(json!({ "sha256": found.into_iter().collect::<Vec<_>>() }))
        })();
        self.conn
            .execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        result
    }
}

/// Adds to `out` every run of exactly 64 lowercase hexadecimal characters in
/// `bytes` that no other ASCII letter or digit touches. Text, not a JSON
/// tree: a reading can be tens of megabytes.
pub(crate) fn digests_in(bytes: &[u8], out: &mut BTreeSet<String>) {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let mut i = 0;
    while i < bytes.len() {
        if !hex(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && hex(bytes[i]) {
            i += 1;
        }
        let before = start.checked_sub(1).map(|j| bytes[j]);
        let after = bytes.get(i).copied();
        let alone = |b: Option<u8>| b.is_none_or(|b| !b.is_ascii_alphanumeric());
        if i - start == 64 && alone(before) && alone(after) {
            // Lowercase hexadecimal is ASCII, so the run is UTF-8.
            out.insert(String::from_utf8_lossy(&bytes[start..i]).into_owned());
        }
        // A letter or digit past the run joins it to a longer word: skip that word.
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::digests_in;
    use std::collections::BTreeSet;

    fn found(text: &str) -> Vec<String> {
        let mut out = BTreeSet::new();
        digests_in(text.as_bytes(), &mut out);
        out.into_iter().collect()
    }

    #[test]
    fn a_digest_is_a_lone_run_of_64_lowercase_hex_characters() {
        let a = "a".repeat(64);
        let b = format!("{}1", "0".repeat(63));
        assert_eq!(
            found(&format!(r#"{{"sha256":"{a}","x":["{b}"]}}"#)),
            vec![b.clone(), a.clone()]
        );
        // Escaped JSON inside a string, a prefix, the very start and end.
        assert_eq!(found(&format!(r#"\"sha256\":\"{a}\""#)), vec![a.clone()]);
        assert_eq!(found(&format!("sha256:{a}")), vec![a.clone()]);
        assert_eq!(found(&a), vec![a.clone()]);
        // Too short, too long, uppercase, or part of a longer word.
        assert!(found(&"a".repeat(63)).is_empty());
        assert!(found(&"a".repeat(65)).is_empty());
        assert!(found(&"A".repeat(64)).is_empty());
        assert!(found(&format!("x{a}")).is_empty());
        assert!(found(&format!("{a}g")).is_empty());
        assert_eq!(found(&format!("{a}g {b}")), vec![b]);
    }
}
