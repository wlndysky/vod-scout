//! Moving the AI services earlier versions kept in the preferences, with their keys in text files
//! (`<data dir>/keys/<profile id>.txt`), into the work database. A service that moved has its key
//! file deleted; one that could not move stays in the preferences and is tried again next start.
use super::{LegacyProfile, Secret, VodProviderPrefs, adapters, store_error, wire};
use vod_store::{SecretChange, ServiceDraft, Store};
use zeroize::Zeroize;

/// The key file of a legacy profile; ids are `[A-Za-z0-9-]` only, so the name cannot leave `dir`.
fn key_path(dir: &std::path::Path, id: &str) -> Option<std::path::PathBuf> {
    (!id.is_empty() && id.len() <= 128 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).then(|| dir.join(format!("{id}.txt")))
}

fn read_key(path: &std::path::Path) -> Option<Secret> {
    let mut bytes = std::fs::read(path).ok()?;
    // Editors add line endings and BOMs; neither is part of a key.
    let text = String::from_utf8_lossy(&bytes).trim().trim_start_matches('\u{feff}').as_bytes().to_vec();
    bytes.zeroize();
    (!text.is_empty()).then_some(Secret(text))
}

fn same(db: &Store, p: &LegacyProfile) -> Option<i64> {
    let services = db.services().ok()?;
    services.into_iter().find(|s| s.name == p.name.trim() && s.base_url == p.base_url.trim() && s.model == p.model.trim()).map(|s| s.id)
}

fn move_one(db: &Store, p: &LegacyProfile, key_dir: &std::path::Path) -> Result<i64, String> {
    // already moved by a start whose preferences were not saved afterwards
    if let Some(id) = same(db, p) {
        return Ok(id);
    }
    let key = key_path(key_dir, &p.id).and_then(|path| read_key(&path)).filter(|k| adapters::validate_stored(p.auth, &k.0).is_ok());
    let draft = ServiceDraft {
        name: p.name.clone(),
        provider: "custom".into(),
        base_url: p.base_url.clone(),
        model: p.model.clone(),
        format: wire(p.format),
        auth: wire(p.auth),
        region: p.region.clone(),
    };
    let change = key.as_ref().map_or(SecretChange::Keep, |k| SecretChange::Set(&k.0));
    db.save_service(None, &draft, change).map_err(store_error)
}

/// Move `legacy` into `db`; returns how many services moved. The active service stays active.
pub fn migrate_legacy(db: &Store, legacy: &mut VodProviderPrefs, key_dir: &std::path::Path) -> usize {
    let mut moved = 0;
    let mut kept = Vec::new();
    for p in std::mem::take(&mut legacy.profiles) {
        match move_one(db, &p, key_dir) {
            Ok(id) => {
                moved += 1;
                if legacy.active_profile_id.as_deref() == Some(p.id.as_str()) {
                    if let Err(e) = db.set_active(Some(id)) {
                        log::warn!("the active AI service was moved but not selected: {}", store_error(e));
                    }
                    legacy.active_profile_id = None;
                }
                if let Some(path) = key_path(key_dir, &p.id)
                    && let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    log::warn!("an old AI key file was not deleted: {e}");
                }
            }
            Err(e) => {
                log::warn!("an AI service was not moved into the work database: {e}");
                kept.push(p);
            }
        }
    }
    if !kept.iter().any(|p| legacy.active_profile_id.as_deref() == Some(p.id.as_str())) {
        legacy.active_profile_id = None;
    }
    legacy.profiles = kept;
    moved
}
