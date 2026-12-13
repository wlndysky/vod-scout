//! VOD Scout's work database (SQLite): AI services and their keys, recordings, subtitle versions,
//! chat logs, signals and background work.
//!
//! The structure is one file, [`SCHEMA`]. A new database runs it; an existing one is brought in
//! step when it opens ([`align`]), so there are no numbered migration scripts. Keys are sealed with
//! Windows DPAPI before they are written (`secret.rs`) and unsealed only when a request needs them.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod align;
mod danmaku;
mod group;
mod group_analysis;
mod group_proofread;
mod group_run;
mod recordings;
mod secret;
mod services;
mod signals;
mod suggestions;

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension};

pub use align::Aligned;
pub use danmaku::{BUCKET_MS, Bucket, ChatEvent, ChatKind, DanmakuSource};
pub use group::{GroupCue, GroupCueInput, GroupVersion};
pub use group_analysis::{GroupAnalysisClaim, GroupWindowState};
pub use group_proofread::{GroupFix, GroupSuggestion};
pub use group_run::{GroupAttribution, GroupRun, GroupRunClaim, GroupRunKey, GroupTurn};
pub use recordings::{Cue, Recording, Transcript, TranscriptSource};
pub use services::{SecretChange, Service, ServiceDraft};
pub use signals::SignalRow;
pub use suggestions::{NumberedCue, Suggestion, SuggestionState};
pub use zeroize::Zeroizing;

/// The complete current structure.
pub const SCHEMA: &str = include_str!("schema.sql");

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    /// A key could not be sealed or unsealed.
    Key(String),
    /// The row asked for does not exist.
    NotFound,
    /// The request breaks a rule of the store (a message for the user).
    Invalid(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "work database: {e}"),
            StoreError::Key(e) | StoreError::Invalid(e) => f.write_str(e),
            StoreError::NotFound => f.write_str("no longer in the work database"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// The open database. One connection behind a lock: writes are short and batched in transactions.
pub struct Store {
    conn: Mutex<Connection>,
    /// What opening changed in an existing database.
    pub aligned: Aligned,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("aligned", &self.aligned).finish_non_exhaustive()
    }
}

impl Store {
    /// Open (or create) the database at `path`, creating its folder.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| StoreError::Invalid(format!("cannot create {}: {e}", dir.display())))?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::with(conn)
    }

    /// A database in memory (tests and previews).
    pub fn in_memory() -> Result<Store> {
        Self::with(Connection::open_in_memory()?)
    }

    fn with(mut conn: Connection) -> Result<Store> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let aligned = align::align(&mut conn)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // work that was running when the app last stopped did not finish
        conn.execute("UPDATE jobs SET state = 'interrupted' WHERE state IN ('queued', 'running')", [])?;
        Ok(Store { conn: Mutex::new(conn), aligned })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A setting's JSON value.
    pub fn setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let text: Option<String> = self.conn().query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.conn()
            .execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [key, &value.to_string()])?;
        Ok(())
    }
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
