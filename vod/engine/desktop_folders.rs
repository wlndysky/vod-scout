use std::path::{Path, PathBuf};

use crate::Session;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderPrefs {
    /// Empty means the folder next to the running executable.
    pub projects: String,
    pub materials: String,
    pub exports: String,
    /// Successful default paths, including prior executable locations. Legacy booleans had no
    /// location, so serde ignores them and each default is initialized once under this scheme.
    pub(crate) initialized_defaults: Vec<PathBuf>,
}

/// The three default folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Folder {
    Projects,
    Materials,
    Exports,
}

impl Folder {
    pub const ALL: [Folder; 3] = [Folder::Projects, Folder::Materials, Folder::Exports];

    /// The folder's name beside the executable when no custom path is set.
    fn default_name(self) -> &'static str {
        match self {
            Folder::Projects => "项目",
            Folder::Materials => "素材",
            Folder::Exports => "成品",
        }
    }

    fn custom(self, prefs: &FolderPrefs) -> &str {
        match self {
            Folder::Projects => &prefs.projects,
            Folder::Materials => &prefs.materials,
            Folder::Exports => &prefs.exports,
        }
    }

    /// The custom path, else the default beside `exe_dir`.
    pub fn resolve(self, prefs: &FolderPrefs, exe_dir: &Path) -> PathBuf {
        let custom = self.custom(prefs).trim();
        if custom.is_empty() { exe_dir.join(self.default_name()) } else { PathBuf::from(custom) }
    }

    pub(crate) fn resolve_draft(self, custom: &str, exe_dir: Option<&Path>) -> Option<PathBuf> {
        let custom = custom.trim();
        if custom.is_empty() { exe_dir.map(|dir| dir.join(self.default_name())) } else { Some(PathBuf::from(custom)) }
    }
}

pub fn projects(s: &Session) -> Option<PathBuf> {
    Some(Folder::Projects.resolve(&s.prefs.folders, s.desktop_exe_dir.as_ref()?))
}

pub fn materials(s: &Session) -> Option<PathBuf> {
    Some(Folder::Materials.resolve(&s.prefs.folders, s.desktop_exe_dir.as_ref()?))
}

pub fn exports(s: &Session) -> Option<PathBuf> {
    Some(Folder::Exports.resolve(&s.prefs.folders, s.desktop_exe_dir.as_ref()?))
}

/// No fallback: a blocked, deleted, or unwritable destination must be fixed or customized.
pub fn require_dir(path: &Path) -> Result<(), String> {
    let metadata =
        path.metadata().map_err(|e| format!("Cannot use folder {}: {e}. Fix it or choose a custom path in Settings > Default Folders.", path.display()))?;
    if !metadata.is_dir() {
        return Err(format!("{} is not a folder. Remove the conflicting file or choose a custom path in Settings > Default Folders.", path.display()));
    }
    Ok(())
}

/// Called once by the desktop host, after preferences load. Never alters an existing folder.
/// Successful initialization is persisted; later launches never recreate deliberately removed folders.
pub fn initialize(s: &mut Session, exe_dir: PathBuf) -> Result<(), String> {
    let mut errors = Vec::new();
    let prefs = &mut s.prefs.folders;
    let mut changed = false;
    for folder in Folder::ALL {
        let path = folder.resolve(prefs, &exe_dir);
        if !folder.custom(prefs).trim().is_empty() {
            if let Err(error) = require_dir(&path) {
                errors.push(error);
            }
            continue;
        }
        let name = folder.default_name();
        if prefs.initialized_defaults.contains(&path) {
            continue;
        }
        match std::fs::create_dir(&path).or_else(|e| if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() { Ok(()) } else { Err(e) }) {
            Ok(()) => {
                prefs.initialized_defaults.push(path);
                changed = true;
            }
            Err(e) => errors.push(format!(
                "Cannot initialize {name} at {}: {e}. Fix the executable folder or choose a custom path in Settings > Default Folders.",
                path.display()
            )),
        }
    }
    s.desktop_exe_dir = Some(exe_dir);
    if changed
        && let Some(path) = &s.prefs_path
        && let Err(e) = s.prefs.save(path)
    {
        errors.push(format!("Cannot save default folder initialization: {e}"));
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}
