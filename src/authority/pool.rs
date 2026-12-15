//! Process-local SQLite connection pool, v200 normalized schema DDL, and
//! shared `Arc<BookState>` read cache (ADR 0026).

use super::BookState;
use crate::Result;
use rusqlite::Connection;
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, RwLock},
    time::Duration,
};

pub const SCHEMA_USER_VERSION: i64 = 200;

pub const SCHEMA_V200_DDL: &str = "
CREATE TABLE IF NOT EXISTS books (
    book_id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    event_cursor INTEGER NOT NULL DEFAULT 0,
    cast_revision INTEGER NOT NULL DEFAULT 0,
    cast_snapshot_ref TEXT,
    state_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS book_playback (
    book_id TEXT PRIMARY KEY REFERENCES books(book_id) ON DELETE CASCADE,
    playback_revision INTEGER NOT NULL DEFAULT 0,
    intent TEXT NOT NULL DEFAULT 'paused',
    logical_utterance_id TEXT,
    sample_frame INTEGER NOT NULL DEFAULT 0,
    active_take_json TEXT,
    playback_speed REAL NOT NULL DEFAULT 1.0,
    pending_chapter_id TEXT,
    completed_through_chapter_id TEXT,
    waiting_chapter_id TEXT,
    waiting_ordinal INTEGER,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS book_heard_ranges (
    book_id TEXT NOT NULL REFERENCES books(book_id) ON DELETE CASCADE,
    logical_utterance_id TEXT NOT NULL,
    take_sha TEXT NOT NULL,
    start_frame INTEGER NOT NULL,
    end_frame INTEGER NOT NULL,
    heard_complete INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (book_id, logical_utterance_id, take_sha, start_frame)
);
CREATE INDEX IF NOT EXISTS idx_heard_book_utt ON book_heard_ranges(book_id, logical_utterance_id);
CREATE TABLE IF NOT EXISTS book_bookmarks (
    bookmark_id TEXT PRIMARY KEY,
    book_id TEXT NOT NULL REFERENCES books(book_id) ON DELETE CASCADE,
    anchor_json TEXT NOT NULL,
    note TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_book ON book_bookmarks(book_id, created_at);
CREATE TABLE IF NOT EXISTS receipts (
    command_id TEXT PRIMARY KEY,
    book_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    command_hash TEXT NOT NULL,
    receipt_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_receipts_book_created ON receipts(book_id, created_at);
CREATE TABLE IF NOT EXISTS book_events (
    book_id TEXT NOT NULL,
    cursor INTEGER NOT NULL,
    kind TEXT NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY (book_id, cursor)
);
CREATE TABLE IF NOT EXISTS book_readings (
    book_id TEXT PRIMARY KEY REFERENCES books(book_id) ON DELETE CASCADE,
    sha256 TEXT NOT NULL,
    reading BLOB NOT NULL
);
";

/// Initialize pragmas and normalized schema v200 once per connection.
pub(crate) fn init_connection(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    // auto_vacuum must be set before tables are created on a fresh database.
    let version: i64 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    if version != SCHEMA_USER_VERSION {
        conn.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(SCHEMA_V200_DDL)?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_USER_VERSION};"))?;
    } else {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;
    }
    Ok(())
}

/// Canonical pool key for a file-backed database path (`None` for `:memory:`).
pub(crate) fn canonical_db_key(path: &Path) -> Option<PathBuf> {
    let s = path.to_string_lossy();
    if s.is_empty() || s == ":memory:" || s.starts_with("file::memory:") {
        return None;
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let dir = if parent.as_os_str().is_empty() {
            std::env::current_dir().ok()?
        } else {
            std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf())
        };
        return Some(dir.join(name));
    }
    Some(path.to_path_buf())
}

const MAX_POOLED_DBS: usize = 16;

struct PoolInner {
    entries: HashMap<PathBuf, Arc<Mutex<Connection>>>,
    order: VecDeque<PathBuf>,
}

fn pool() -> &'static Mutex<PoolInner> {
    static POOL: OnceLock<Mutex<PoolInner>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(PoolInner {
            entries: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// Acquire a shared pooled SQLite connection for `path` (or open an isolated one for `:memory:`).
pub(crate) fn acquire(path: &Path) -> Result<(Arc<Mutex<Connection>>, Option<PathBuf>)> {
    let Some(key) = canonical_db_key(path) else {
        let conn = Connection::open(path)?;
        init_connection(&conn)?;
        return Ok((Arc::new(Mutex::new(conn)), None));
    };

    let mut guard = pool().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.entries.get(&key) {
        return Ok((existing.clone(), Some(key)));
    }
    let conn = Connection::open(path)?;
    init_connection(&conn)?;
    let shared = Arc::new(Mutex::new(conn));
    while guard.order.len() >= MAX_POOLED_DBS {
        if let Some(old) = guard.order.pop_front() {
            guard.entries.remove(&old);
        }
    }
    guard.order.push_back(key.clone());
    guard.entries.insert(key.clone(), shared.clone());
    Ok((shared, Some(key)))
}

/// Remove a closed/deleted database from the pool (e.g. in tests).
#[allow(dead_code)]
pub(crate) fn evict_db(path: &Path) {
    if let Some(key) = canonical_db_key(path) {
        let mut guard = pool().lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.remove(&key);
        guard.order.retain(|k| k != &key);
    }
}

// ---------------------------------------------------------------------------
// Shared Arc<BookState> read cache (unified 64 MiB ceiling, non-destructive reads)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub db_path: PathBuf,
    pub store_root: Option<PathBuf>,
    pub book_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StateStamp {
    pub revision: u64,
    pub playback_revision: u64,
    pub event_cursor: u64,
}

struct CachedBook {
    stamp: StateStamp,
    state: Arc<BookState>,
    bytes: usize,
}

struct StateCacheInner {
    entries: HashMap<CacheKey, CachedBook>,
    order: VecDeque<CacheKey>,
    total_bytes: usize,
}

const MAX_CACHE_BOOKS: usize = 8;
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

fn state_cache() -> &'static RwLock<StateCacheInner> {
    static CACHE: OnceLock<RwLock<StateCacheInner>> = OnceLock::new();
    CACHE.get_or_init(|| {
        RwLock::new(StateCacheInner {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
        })
    })
}

pub(crate) fn get_cached(key: &CacheKey, stamp: StateStamp) -> Option<Arc<BookState>> {
    let guard = state_cache().read().ok()?;
    guard
        .entries
        .get(key)
        .filter(|entry| entry.stamp == stamp)
        .map(|entry| entry.state.clone())
}

pub(crate) fn put_cached(key: CacheKey, stamp: StateStamp, state: Arc<BookState>, bytes: usize) {
    if bytes > MAX_CACHE_BYTES {
        return;
    }
    let Ok(mut guard) = state_cache().write() else {
        return;
    };
    if let Some(old) = guard.entries.remove(&key) {
        guard.total_bytes = guard.total_bytes.saturating_sub(old.bytes);
        guard.order.retain(|k| k != &key);
    }
    while guard.entries.len() >= MAX_CACHE_BOOKS
        || guard.total_bytes.saturating_add(bytes) > MAX_CACHE_BYTES
    {
        let Some(oldest) = guard.order.pop_front() else {
            break;
        };
        if let Some(old) = guard.entries.remove(&oldest) {
            guard.total_bytes = guard.total_bytes.saturating_sub(old.bytes);
        }
    }
    guard.total_bytes += bytes;
    guard.order.push_back(key.clone());
    guard.entries.insert(
        key,
        CachedBook {
            stamp,
            state,
            bytes,
        },
    );
}

pub(crate) fn forget_cached(db_path: Option<&Path>, book_id: &str) {
    let Ok(mut guard) = state_cache().write() else {
        return;
    };
    let to_remove: Vec<CacheKey> = guard
        .entries
        .keys()
        .filter(|k| k.book_id == book_id && db_path.is_none_or(|p| k.db_path == p))
        .cloned()
        .collect();
    for key in to_remove {
        if let Some(old) = guard.entries.remove(&key) {
            guard.total_bytes = guard.total_bytes.saturating_sub(old.bytes);
        }
        guard.order.retain(|k| k != &key);
    }
}

pub(crate) fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
