//! AI services and their sealed keys.
//!
//! A service's `revision` goes up whenever what a request is sent to changes (address, model,
//! protocol, sign-in method, region or key). Sending a recording's text needs the user's
//! confirmation of the current revision, so a changed service asks again.

use rusqlite::{OptionalExtension, Row, params};
use zeroize::Zeroizing;

use crate::{Result, Store, StoreError, secret};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub id: i64,
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub format: String,
    pub auth: String,
    pub region: String,
    pub has_secret: bool,
    pub revision: i64,
    pub active: bool,
    pub confirmed_revision: Option<i64>,
    pub incarnation: String,
}

impl Service {
    /// The user confirmed sending to the service as it is now.
    pub fn confirmed(&self) -> bool {
        self.confirmed_revision == Some(self.revision)
    }
}

/// What the user edits; the key travels separately as a [`SecretChange`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceDraft {
    pub name: String,
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub format: String,
    pub auth: String,
    pub region: String,
}

#[derive(Debug, Clone, Copy)]
pub enum SecretChange<'a> {
    Keep,
    /// A new key; an empty one removes the key.
    Set(&'a [u8]),
    Clear,
}

const COLUMNS: &str = "id, name, provider, base_url, model, format, auth, region, secret IS NOT NULL, revision, active, confirmed_revision, incarnation";

fn service(r: &Row<'_>) -> rusqlite::Result<Service> {
    Ok(Service {
        id: r.get(0)?,
        name: r.get(1)?,
        provider: r.get(2)?,
        base_url: r.get(3)?,
        model: r.get(4)?,
        format: r.get(5)?,
        auth: r.get(6)?,
        region: r.get(7)?,
        has_secret: r.get(8)?,
        revision: r.get(9)?,
        active: r.get(10)?,
        confirmed_revision: r.get(11)?,
        incarnation: r.get(12)?,
    })
}

impl Store {
    /// The persisted GPU for local speaker recognition.
    pub const GROUP_DEVICE_SETTING: &str = "group.model.device";

    pub fn services(&self) -> Result<Vec<Service>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT {COLUMNS} FROM ai_services ORDER BY id"))?;
        let rows = stmt.query_map([], service)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn service(&self, id: i64) -> Result<Service> {
        self.conn().query_row(&format!("SELECT {COLUMNS} FROM ai_services WHERE id = ?1"), [id], service).optional()?.ok_or(StoreError::NotFound)
    }

    pub fn active_service(&self) -> Result<Option<Service>> {
        Ok(self.conn().query_row(&format!("SELECT {COLUMNS} FROM ai_services WHERE active = 1"), [], service).optional()?)
    }

    /// Add a service (`id` None) or change one; returns its id.
    pub fn save_service(&self, id: Option<i64>, draft: &ServiceDraft, key: SecretChange<'_>) -> Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let id = save_service(&tx, id, draft, key)?;
        tx.commit()?;
        Ok(id)
    }

    /// Apply service edits, removals, activation and the recognition device in one transaction.
    /// Activation receives the edited row IDs in order, so it can also name a newly added service.
    pub fn save_service_preferences<'a>(
        &self,
        edits: impl IntoIterator<Item = (Option<i64>, &'a ServiceDraft, SecretChange<'a>)>,
        removals: &[i64],
        activation: impl FnOnce(&[i64]) -> Option<Option<i64>>,
        device: Option<Option<&str>>,
    ) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let ids = edits.into_iter().map(|(id, draft, key)| save_service(&tx, id, draft, key)).collect::<Result<Vec<_>>>()?;
        for &id in removals {
            delete_service(&tx, id)?;
        }
        if let Some(id) = activation(&ids) {
            set_active(&tx, id)?;
        }
        if let Some(device) = device {
            let device = serde_json::json!(device).to_string();
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [Self::GROUP_DEVICE_SETTING, &device],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove a service together with its key.
    pub fn delete_service(&self, id: i64) -> Result<()> {
        delete_service(&self.conn(), id)
    }

    /// Make `id` the service AI analysis uses, or none.
    pub fn set_active(&self, id: Option<i64>) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        set_active(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    /// The key in plain form, for one request. `None` when the service has no key.
    pub fn service_secret(&self, id: i64) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let sealed: Option<Vec<u8>> =
            self.conn().query_row("SELECT secret FROM ai_services WHERE id = ?1", [id], |r| r.get(0)).optional()?.ok_or(StoreError::NotFound)?;
        unseal(sealed)
    }

    /// Reads a key only if the service still matches the approved identity and revision.
    pub fn service_secret_for(&self, id: i64, incarnation: &str, revision: i64) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let sealed = self
            .conn()
            .query_row("SELECT secret FROM ai_services WHERE id = ?1 AND incarnation = ?2 AND revision = ?3", params![id, incarnation, revision], |r| r.get(0))
            .optional()?
            .ok_or(StoreError::NotFound)?;
        unseal(sealed)
    }

    /// Records consent only while the same service and revision still exist.
    pub fn confirm(&self, id: i64, incarnation: &str, revision: i64) -> Result<()> {
        // The lock is released before `service` takes it again.
        let changed = self.conn().execute(
            "UPDATE ai_services SET confirmed_revision = ?3 WHERE id = ?1 AND incarnation = ?2 AND revision = ?3",
            params![id, incarnation, revision],
        )?;
        match changed {
            0 => {
                self.service(id)?;
                Err(StoreError::Invalid("the service changed after it was shown; confirm again".into()))
            }
            _ => Ok(()),
        }
    }
}

fn save_service(tx: &rusqlite::Connection, id: Option<i64>, draft: &ServiceDraft, key: SecretChange<'_>) -> Result<i64> {
    if draft.name.trim().is_empty() {
        return Err(StoreError::Invalid("the service needs a name".into()));
    }
    if draft.base_url.trim().is_empty() {
        return Err(StoreError::Invalid("the service needs an address".into()));
    }
    let key = match key {
        SecretChange::Set([]) => SecretChange::Clear,
        other => other,
    };
    let id = match id {
        None => {
            let sealed = match key {
                SecretChange::Set(plain) => Some(secret::seal(plain).map_err(StoreError::Key)?),
                SecretChange::Keep | SecretChange::Clear => None,
            };
            tx.execute(
                "INSERT INTO ai_services (name, provider, base_url, model, format, auth, region, secret, incarnation) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, lower(hex(randomblob(16))))",
                params![draft.name.trim(), draft.provider, draft.base_url.trim(), draft.model.trim(), draft.format, draft.auth, draft.region, sealed],
            )?;
            tx.last_insert_rowid()
        }
        Some(id) => {
            type Old = (String, String, String, String, String, Option<Vec<u8>>);
            let old: Old = tx
                .query_row("SELECT base_url, model, format, auth, region, secret FROM ai_services WHERE id = ?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })
                .optional()?
                .ok_or(StoreError::NotFound)?;
            let target_changed =
                old.0 != draft.base_url.trim() || old.1 != draft.model.trim() || old.2 != draft.format || old.3 != draft.auth || old.4 != draft.region;
            // sealing twice gives different bytes, so compare the keys themselves
            let key_changed = match key {
                SecretChange::Keep => false,
                SecretChange::Clear => old.5.is_some(),
                SecretChange::Set(plain) => old.5.as_deref().and_then(|s| secret::unseal(s).ok()).is_none_or(|p| p.as_slice() != plain),
            };
            tx.execute(
                "UPDATE ai_services SET name = ?2, provider = ?3, base_url = ?4, model = ?5, format = ?6, auth = ?7, region = ?8, revision = revision + ?9 WHERE id = ?1",
                params![id, draft.name.trim(), draft.provider, draft.base_url.trim(), draft.model.trim(), draft.format, draft.auth, draft.region, i64::from(target_changed || key_changed)],
            )?;
            if key_changed {
                let sealed = match key {
                    SecretChange::Set(plain) => Some(secret::seal(plain).map_err(StoreError::Key)?),
                    SecretChange::Keep | SecretChange::Clear => None,
                };
                tx.execute("UPDATE ai_services SET secret = ?2 WHERE id = ?1", params![id, sealed])?;
            }
            id
        }
    };
    Ok(id)
}

fn delete_service(tx: &rusqlite::Connection, id: i64) -> Result<()> {
    match tx.execute("DELETE FROM ai_services WHERE id = ?1", [id])? {
        0 => Err(StoreError::NotFound),
        _ => Ok(()),
    }
}

fn set_active(tx: &rusqlite::Connection, id: Option<i64>) -> Result<()> {
    tx.execute("UPDATE ai_services SET active = 0 WHERE active = 1", [])?;
    if let Some(id) = id
        && tx.execute("UPDATE ai_services SET active = 1 WHERE id = ?1", [id])? == 0
    {
        return Err(StoreError::NotFound);
    }
    Ok(())
}

fn unseal(sealed: Option<Vec<u8>>) -> Result<Option<Zeroizing<Vec<u8>>>> {
    sealed.map(|s| secret::unseal(&s).map_err(StoreError::Key)).transpose()
}
