use std::path::{Path, PathBuf};

use crate::{Session, desktop_folders::Folder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    Missing,
    Blocked,
}

#[derive(Clone, Debug)]
pub struct Check {
    pub id: &'static str,
    pub label: &'static str,
    pub status: Status,
    pub required: bool,
    pub source: &'static str,
    pub path: Option<String>,
    pub detail: String,
    pub repair: String,
}

/// Every check, by id and label, in the order [`EnvironmentRequest::inspect`] returns them.
pub const ROWS: &[(&str, &str)] = &[("projects", "Projects folder"), ("materials", "Materials folder"), ("exports", "Finished exports folder")];

fn label(id: &str) -> &'static str {
    ROWS.iter().find(|r| r.0 == id).map_or("", |r| r.1)
}

#[derive(Clone, Debug)]
pub struct EnvironmentRequest {
    pub projects: Option<PathBuf>,
    pub materials: Option<PathBuf>,
    pub exports: Option<PathBuf>,
    folder_custom: [bool; 3],
}

impl EnvironmentRequest {
    pub fn from_draft(s: &Session, paths: [&str; 3]) -> Self {
        let exe_dir = s.desktop_exe_dir.as_deref();
        let [projects, materials, exports] = std::array::from_fn(|i| Folder::ALL[i].resolve_draft(paths[i], exe_dir));
        Self { projects, materials, exports, folder_custom: paths.map(|p| !p.trim().is_empty()) }
    }

    /// Offline checks; run on a worker thread so bounded local probes never block the UI.
    pub fn inspect(&self) -> Vec<Check> {
        let mut checks = Vec::with_capacity(ROWS.len());
        for (index, (id, folder)) in [("projects", &self.projects), ("materials", &self.materials), ("exports", &self.exports)].into_iter().enumerate() {
            let (status, source, path, detail) = match folder {
                Some(path) => {
                    let source = if self.folder_custom[index] { "configured" } else { "beside VOD executable" };
                    let (status, detail) = inspect_folder(path);
                    (status, source, Some(path.to_string_lossy().into_owned()), detail)
                }
                None => (Status::Blocked, "unknown", None, "Executable directory unavailable; cannot resolve default folder.".into()),
            };
            checks.push(Check {
                id,
                label: label(id),
                status,
                required: true,
                source,
                path,
                detail,
                repair: "Fix the folder beside VOD or select a custom path in Default Folders settings.".into(),
            });
        }
        checks
    }
}

fn inspect_folder(path: &Path) -> (Status, String) {
    let meta = match path.metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return inspect_missing_folder(path),
        Err(error) => return (Status::Blocked, format!("Folder is inaccessible: {error}")),
    };
    if !meta.is_dir() {
        return (Status::Blocked, "A file blocks this folder.".into());
    }
    if let Err(error) = std::fs::read_dir(path) {
        return (Status::Blocked, format!("Folder cannot be read: {error}"));
    }
    match probe_writable(path) {
        Ok(()) => (Status::Ready, "Folder is readable and writable.".into()),
        Err(error) => (Status::Blocked, error),
    }
}

/// Verify that the application can create, write and remove its own temporary file.
pub(crate) fn probe_writable(path: &Path) -> Result<(), String> {
    use std::io::Write;

    let not_writable = |error| format!("Folder is not writable: {error}");
    let mut probe = tempfile::Builder::new().prefix(".vod-scout-write-test-").tempfile_in(path).map_err(not_writable)?;
    probe.write_all(b"VOD Scout folder check").map_err(not_writable)?;
    probe.close().map_err(|error| format!("Folder is writable, but its temporary check file could not be removed: {error}"))
}

fn inspect_missing_folder(path: &Path) -> (Status, String) {
    // Some platforms report NotFound even when a file in the parent chain blocks the path.
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        match ancestor.symlink_metadata() {
            Ok(meta) if meta.is_dir() => break,
            Ok(meta) if meta.is_symlink() && ancestor.is_dir() => break,
            Ok(_) => return (Status::Blocked, "A file blocks this folder.".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return (Status::Blocked, format!("Folder is inaccessible: {error}")),
        }
    }
    (Status::Missing, "Folder is missing.".into())
}
