//! VOD Scout's work database on the session: AI services and their sealed keys, recordings,
//! subtitle versions and chat logs. The desktop app opens `data\vod.db` next to the application at
//! start, or `%LOCALAPPDATA%\VOD Scout\vod.db` when that folder cannot be written; tests and
//! tools that never open one work on a database in memory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use vod_store::Store;

use crate::Session;

/// The database file.
pub const FILE: &str = "vod.db";
/// Where earlier versions kept it, in the roaming data folder.
const OLD_FILE: &str = "work.db";

/// Whether `dir` can be created and written.
fn writable(dir: &Path) -> bool {
    let probe = dir.join(".vod-scout-write-test");
    let ok = std::fs::create_dir_all(dir).is_ok() && std::fs::write(&probe, b"ok").is_ok();
    let _ = std::fs::remove_file(probe);
    ok
}

/// The folder for the database: `data` next to the application, else the local (not roaming)
/// data folder.
fn folder() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.join("data")));
    if let Some(dir) = beside.filter(|d| writable(d)) {
        return Some(dir);
    }
    match std::env::var_os("LOCALAPPDATA") {
        Some(local) => Some(PathBuf::from(local).join("VOD Scout")),
        None => crate::autosave::data_dir_with_windows_name("VOD Scout"),
    }
}

/// Bring the database an earlier version kept in the roaming folder to `to`, once, leaving the old
/// file in place. SQLite's journal files come along so nothing written last is lost.
fn bring_old(old_dir: &Path, to: &Path) {
    let old = old_dir.join(OLD_FILE);
    if to.exists() || !old.is_file() {
        return;
    }
    for suffix in ["", "-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{suffix}", old.display()));
        if from.is_file()
            && let Err(e) = std::fs::copy(&from, format!("{}{suffix}", to.display()))
        {
            log::warn!("could not bring the work database from {}: {e}", from.display());
            return;
        }
    }
    log::info!("work database brought from {} to {}", old.display(), to.display());
}

impl Session {
    /// The work database; one in memory when the app has not opened the file.
    pub fn vod_db(&self) -> Result<Arc<Store>, String> {
        if let Some(db) = self.vod_db.get() {
            return Ok(db.clone());
        }
        let db = Arc::new(Store::in_memory().map_err(|e| e.to_string())?);
        Ok(self.vod_db.get_or_init(|| db).clone())
    }

    /// Open the work database in the data folder and move in the AI services earlier versions saved
    /// in the preferences and key files. Returns how many services moved. Call once, at start,
    /// after the preferences are loaded.
    pub fn open_vod_db(&mut self) -> Result<usize, String> {
        let dir = folder().ok_or("Cannot locate the VOD Scout data folder")?;
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(FILE);
        // earlier versions kept the database and key files in the roaming data folder
        let old_dir = crate::autosave::data_dir_with_windows_name("VOD Scout");
        if let Some(old_dir) = &old_dir {
            bring_old(old_dir, &path);
        }
        let db = Store::open(&path).map_err(|e| e.to_string())?;
        if !db.aligned.is_empty() {
            log::info!("work database brought up to date: {:?}", db.aligned);
        }
        let keys = old_dir.unwrap_or(dir).join("keys");
        let moved = crate::vod_provider::migrate_legacy(&db, &mut self.prefs.vod_providers, &keys);
        self.vod_db.set(Arc::new(db)).map_err(|_| "The work database is already open")?;
        if moved > 0 {
            let prefs = self.prefs.clone();
            self.set_prefs(prefs).map_err(|e| format!("saving preferences: {e}"))?;
        }
        Ok(moved)
    }
}
