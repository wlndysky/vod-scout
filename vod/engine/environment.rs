use std::path::{Path, PathBuf};

use crate::Session;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    Missing,
    Optional,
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
    pub fn from_session(s: &Session) -> Self {
        Self {
            projects: crate::desktop_folders::projects(s),
            materials: crate::desktop_folders::materials(s),
            exports: crate::desktop_folders::exports(s),
            folder_custom: [&s.prefs.folders.projects, &s.prefs.folders.materials, &s.prefs.folders.exports].map(|p| !p.trim().is_empty()),
        }
    }

    /// Offline checks; run on a worker thread so bounded local probes never block the UI.
    pub fn inspect(&self) -> Vec<Check> {
        let mut checks = Vec::with_capacity(ROWS.len());
        for (index, (id, folder)) in [("projects", &self.projects), ("materials", &self.materials), ("exports", &self.exports)].into_iter().enumerate() {
            let (status, source, path, detail) = match folder {
                Some(path) => {
                    let source = if self.folder_custom[index] { "configured" } else { "beside VOD executable" };
                    let (status, detail) = inspect_folder(path);
                    (status, source, Some(path.to_string_lossy().into_owned()), detail.into())
                }
                None => (Status::Missing, "unknown", None, "Executable directory unavailable; cannot resolve default folder.".into()),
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

fn inspect_folder(path: &Path) -> (Status, &'static str) {
    match path.metadata() {
        Ok(meta) if !meta.is_dir() => (Status::Missing, "A file blocks this folder."),
        Ok(_) if std::fs::read_dir(path).is_ok() => (Status::Ready, "Folder is readable; write access was not tested."),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Status::Missing, "Folder is missing."),
        _ => (Status::Missing, "Folder is inaccessible."),
    }
}
