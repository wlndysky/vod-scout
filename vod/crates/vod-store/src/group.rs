use crate::{Result, Store, StoreError, now_ms};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

macro_rules! version_sql {
    ($query:literal) => {
        concat!(
            "WITH group_version_index AS (
            SELECT recording_id, id, label, source, cue_count, assigned_count, speaker_count, max_cue_ms, created_at,
                   id AS root_version_id, NULL AS parent_version_id,
                   EXISTS(SELECT 1 FROM group_runs WHERE recording_id = v.recording_id AND version_id = v.id) AS automatic
            FROM group_versions AS v
            UNION ALL
            SELECT d.recording_id, d.id, d.label, d.source, v.cue_count, d.assigned_count, d.speaker_count, v.max_cue_ms, d.created_at,
                   d.root_version_id, COALESCE(d.parent_derived_id, d.root_version_id),
                   EXISTS(SELECT 1 FROM group_runs WHERE recording_id = v.recording_id AND version_id = v.id)
            FROM group_derived_versions AS d JOIN group_versions AS v ON v.recording_id = d.recording_id AND v.id = d.root_version_id
        ) ",
            $query
        )
    };
}

macro_rules! cue_sql {
    ($query:literal) => {
        concat!("WITH group_version_cues AS (
            SELECT recording_id, version_id, cue_id, start_ms, end_ms, text, speaker FROM group_cues
            UNION ALL
            SELECT d.recording_id, d.id, c.cue_id, c.start_ms, c.end_ms, COALESCE(e.text, c.text), CASE WHEN e.cue_id IS NULL THEN c.speaker ELSE e.speaker END
            FROM group_derived_versions AS d JOIN group_cues AS c ON c.recording_id = d.recording_id AND c.version_id = d.root_version_id
            LEFT JOIN group_cue_edits AS e ON e.recording_id = d.recording_id AND e.root_version_id = d.root_version_id AND e.version_id = d.id AND e.cue_id = c.cue_id
        ) ", $query)
    };
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupCueInput {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker: Option<u8>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GroupCue {
    pub id: u64,
    #[serde(flatten)]
    pub cue: GroupCueInput,
}

#[derive(Debug, Eq, PartialEq)]
pub struct GroupVersion {
    pub id: i64,
    pub label: String,
    pub source: String,
    pub cues: usize,
    pub assigned: usize,
    pub speakers: usize,
    pub automatic: bool,
    pub parent: Option<i64>,
    pub(super) root: i64,
    max_cue_ms: i64,
}

fn version_row(row: &Row<'_>) -> rusqlite::Result<GroupVersion> {
    Ok(GroupVersion {
        id: row.get(0)?,
        label: row.get(1)?,
        source: row.get(2)?,
        cues: row.get(3)?,
        assigned: row.get(4)?,
        speakers: row.get(5)?,
        max_cue_ms: row.get(6)?,
        automatic: row.get(7)?,
        parent: row.get(8)?,
        root: row.get(9)?,
    })
}

pub(crate) fn version(conn: &Connection, recording: i64, id: Option<i64>) -> Result<Option<GroupVersion>> {
    let id = match id {
        Some(id) => Some(id),
        None => current_id(conn, recording)?,
    };
    let Some(id) = id else { return Ok(None) };
    Ok(conn
        .query_row(
            version_sql!(
                "SELECT id, label, source, cue_count, assigned_count, speaker_count, max_cue_ms, automatic, parent_version_id, root_version_id
                      FROM group_version_index WHERE recording_id = ?1 AND id = ?2"
            ),
            params![recording, id],
            version_row,
        )
        .optional()?)
}

pub(super) fn current_id(conn: &Connection, recording: i64) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT COALESCE((SELECT version_id FROM group_derived_current WHERE recording_id = ?1),
                         (SELECT version_id FROM group_run_current WHERE recording_id = ?1),
                         (SELECT version_id FROM group_current WHERE recording_id = ?1))",
        [recording],
        |row| row.get(0),
    )?)
}

pub(super) fn select_derived(conn: &Connection, recording: i64, version: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO group_derived_current VALUES (?1, ?2) ON CONFLICT(recording_id) DO UPDATE SET version_id = excluded.version_id",
        (recording, version),
    )?;
    Ok(())
}

fn select_version(conn: &Connection, recording: i64, id: i64) -> Result<()> {
    let matched = conn.execute(
        "INSERT INTO group_current (recording_id, version_id)
         SELECT recording_id, id FROM group_versions WHERE recording_id = ?1 AND id = ?2
         ON CONFLICT (recording_id) DO UPDATE SET version_id = excluded.version_id",
        params![recording, id],
    )?;
    if matched == 0 { Err(StoreError::NotFound) } else { Ok(()) }
}

pub(crate) fn unsafe_character(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t')) || matches!(c, '\u{200B}' | '\u{FEFF}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

impl Store {
    /// Publish an immutable external version, reusing the same content for this recording.
    /// Only the first import becomes current unless the caller explicitly requests selection.
    pub fn import_group(
        &self,
        recording: i64,
        digest: &str,
        label: &str,
        source: &str,
        cues: &[GroupCueInput],
        make_current: bool,
    ) -> Result<(GroupVersion, bool)> {
        if cues.is_empty() {
            return Err(StoreError::Invalid("Group subtitles have no dialogue cues".into()));
        }
        if [label, source].iter().any(|s| s.trim().is_empty() || s.chars().count() > 240 || s.chars().any(|c| c.is_control() || unsafe_character(c))) {
            return Err(StoreError::Invalid("Group label and source need 1–240 printable characters".into()));
        }
        let mut speakers = 0u8;
        let mut assigned = 0;
        let mut last_end = 0;
        let mut longest = 0;
        for (i, cue) in cues.iter().enumerate() {
            if cue.start_ms < 0
                || cue.end_ms <= cue.start_ms
                || cue.text.trim().is_empty()
                || cue.text.len() > 4096
                || cue.text.chars().any(unsafe_character)
                || cue.speaker.is_some_and(|n| !(1..=8).contains(&n))
            {
                return Err(StoreError::Invalid(format!("Invalid group cue {}: check times, dialogue and anonymous speaker (1–8 or null)", i + 1)));
            }
            if let Some(n) = cue.speaker {
                speakers |= 1 << (n - 1);
                assigned += 1;
            }
            last_end = last_end.max(cue.end_ms);
            longest = longest.max(cue.end_ms - cue.start_ms);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let duration: i64 =
            tx.query_row("SELECT duration_ms FROM recordings WHERE id = ?1", [recording], |r| r.get(0)).optional()?.ok_or(StoreError::NotFound)?;
        if last_end > duration {
            return Err(StoreError::Invalid("A group cue extends beyond the recording".into()));
        }
        let existing: Option<i64> = tx
            .query_row("SELECT id FROM group_versions WHERE recording_id = ?1 AND manifest_hash = ?2", params![recording, digest], |r| r.get(0))
            .optional()?;
        let id = if let Some(id) = existing {
            id
        } else {
            tx.execute(
                "INSERT INTO group_versions (id, recording_id, manifest_hash, label, source, created_at, cue_count, assigned_count, speaker_count, max_cue_ms)
                 VALUES (1 + (random() & 4503599627370495), ?1, ?2, ?3, ?4,
                         max(?5, COALESCE((SELECT max(created_at) + 1 FROM group_versions WHERE recording_id = ?1), ?5)), ?6, ?7, ?8, ?9)",
                params![recording, digest, label, source, now_ms(), cues.len(), assigned, speakers.count_ones(), longest],
            )?;
            let id = tx.last_insert_rowid();
            let mut insert = tx.prepare("INSERT INTO group_cues VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for (i, cue) in cues.iter().enumerate() {
                insert.execute(params![recording, id, i + 1, cue.start_ms, cue.end_ms, cue.text, cue.speaker])?;
            }
            id
        };
        let current = version(&tx, recording, None)?.map(|v| v.id);
        if current != Some(id) && (make_current || current.is_none()) {
            tx.execute("DELETE FROM group_derived_current WHERE recording_id = ?1", [recording])?;
            tx.execute("DELETE FROM group_run_current WHERE recording_id = ?1", [recording])?;
            select_version(&tx, recording, id)?;
        }
        let info = version(&tx, recording, Some(id))?.ok_or(StoreError::NotFound)?;
        tx.commit()?;
        Ok((info, make_current || current.is_none_or(|current| current == id)))
    }

    pub fn current_group(&self, recording: i64) -> Result<Option<GroupVersion>> {
        version(&self.conn(), recording, None)
    }

    /// List this recording's immutable versions from oldest to newest, with their active flag.
    pub fn group_versions(&self, recording: i64) -> Result<Vec<(GroupVersion, bool)>> {
        let conn = self.conn();
        let current = current_id(&conn, recording)?;
        let mut stmt = conn.prepare_cached(version_sql!(
            "SELECT id, label, source, cue_count, assigned_count, speaker_count, max_cue_ms, automatic, parent_version_id, root_version_id
                          FROM group_version_index WHERE recording_id = ?1 ORDER BY created_at, id"
        ))?;
        Ok(stmt
            .query_map([recording], |row| {
                let version = version_row(row)?;
                let selected = Some(version.id) == current;
                Ok((version, selected))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Find versions with the same anonymous cue near these source times. The caller checks
    /// exact alignment after snapping cue bounds to its sequence's frame rate.
    pub fn group_cue_matches(&self, recording: i64, speaker: u8, text: &str, start_ms: i64, end_ms: i64, tolerance_ms: i64) -> Result<Vec<(i64, i64, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(cue_sql!(
            "SELECT version_id, start_ms, end_ms FROM group_version_cues
                      WHERE recording_id = ?1 AND start_ms BETWEEN ?2 AND ?3 AND end_ms BETWEEN ?4 AND ?5 AND speaker = ?6 AND text = ?7"
        ))?;
        let params = params![
            recording,
            start_ms.saturating_sub(tolerance_ms),
            start_ms.saturating_add(tolerance_ms),
            end_ms.saturating_sub(tolerance_ms),
            end_ms.saturating_add(tolerance_ms),
            speaker,
            text,
        ];
        Ok(stmt.query_map(params, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    /// Switch only this recording's group pointer; existing projects can still read old versions.
    pub fn set_current_group(&self, recording: i64, id: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = version(&tx, recording, Some(id))?.ok_or(StoreError::NotFound)?;
        if version.parent.is_some() {
            select_derived(&tx, recording, id)?;
            return Ok(tx.commit()?);
        }
        tx.execute("DELETE FROM group_derived_current WHERE recording_id = ?1", [recording])?;
        if version.automatic {
            super::group_run::select(&tx, recording, id)?;
        } else {
            select_version(&tx, recording, id)?;
            tx.execute("DELETE FROM group_run_current WHERE recording_id = ?1", [recording])?;
        }
        Ok(tx.commit()?)
    }

    pub fn group_version(&self, recording: i64, id: i64) -> Result<Option<GroupVersion>> {
        version(&self.conn(), recording, Some(id))
    }

    /// Attribution for a published version, including changes to speakers in derived versions.
    pub fn group_cue_evidence(&self, recording: i64, id: i64) -> Result<std::collections::BTreeMap<u64, (&'static str, &'static str)>> {
        let conn = self.conn();
        let info = version(&conn, recording, Some(id))?.ok_or(StoreError::NotFound)?;
        let mut query = conn.prepare_cached(
            "SELECT c.cue_id, CASE WHEN e.cue_id IS NOT NULL AND e.speaker IS NOT c.speaker THEN 'human'
                                    ELSE coalesce(a.source, CASE WHEN c.speaker IS NULL THEN 'unknown' ELSE 'import' END) END,
                                    coalesce(a.overlap, 'uncertain')
             FROM group_cues AS c
             LEFT JOIN group_runs AS r ON r.recording_id = c.recording_id AND r.version_id = c.version_id
             LEFT JOIN group_run_attribution AS a ON a.recording_id = c.recording_id AND a.run_id = r.run_id AND a.cue_id = c.cue_id
             LEFT JOIN group_cue_edits AS e ON e.recording_id = c.recording_id AND e.root_version_id = c.version_id
                 AND e.version_id = ?3 AND e.cue_id = c.cue_id
             WHERE c.recording_id = ?1 AND c.version_id = ?2",
        )?;
        Ok(query
            .query_map((recording, info.root, id), |row| {
                let source = match row.get_ref(1)?.as_str()? {
                    "human" => "human",
                    "auto" => "auto",
                    "import" => "import",
                    _ => "unknown",
                };
                let overlap = match row.get_ref(2)?.as_str()? {
                    "yes" => "yes",
                    "none" => "none",
                    _ => "uncertain",
                };
                Ok((row.get(0)?, (source, overlap)))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Full recording cue totals by anonymous speaker for this exact subtitle version.
    pub fn group_speaker_cue_counts(&self, recording: i64, id: i64) -> Result<Option<[u64; 8]>> {
        let conn = self.conn();
        let Some(info) = version(&conn, recording, Some(id))? else { return Ok(None) };
        let mut stmt = conn.prepare_cached(cue_sql!(
            "SELECT speaker, count(*) FROM group_version_cues WHERE recording_id = ?1 AND version_id = ?2 AND speaker IS NOT NULL GROUP BY speaker"
        ))?;
        let mut rows = stmt.query((recording, info.id))?;
        let mut counts = [0; 8];
        while let Some(row) = rows.next()? {
            let speaker = row.get::<_, u8>(0)?;
            counts[usize::from(speaker - 1)] = row.get(1)?;
        }
        Ok(Some(counts))
    }

    /// Read the selected version and indexed intersecting cues under one connection lock. Overlap
    /// is retained; the longest stored cue bounds how far before the window a match can start.
    pub fn group_subtitles(&self, recording: i64, id: Option<i64>, from_ms: i64, to_ms: i64) -> Result<(GroupVersion, Vec<GroupCue>)> {
        let conn = self.conn();
        let info = version(&conn, recording, id)?.ok_or(StoreError::NotFound)?;
        let mut stmt = conn.prepare_cached(cue_sql!(
            "SELECT cue_id, start_ms, end_ms, text, speaker FROM group_version_cues WHERE recording_id = ?1 AND version_id = ?2
                      AND start_ms >= ?3 AND start_ms < ?4 AND end_ms > ?5 ORDER BY start_ms, end_ms, cue_id"
        ))?;
        let cues = stmt
            .query_map(params![recording, info.id, from_ms.saturating_sub(info.max_cue_ms), to_ms, from_ms], |row| {
                Ok(GroupCue { id: row.get(0)?, cue: GroupCueInput { start_ms: row.get(1)?, end_ms: row.get(2)?, text: row.get(3)?, speaker: row.get(4)? } })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok((info, cues))
    }

    /// Apply confirmed attribution corrections to the current version and publish one child.
    /// `None` assigns a cue back to unknown. Existing versions and candidates stay readable.
    pub fn correct_group_speakers(&self, recording: i64, parent: i64, edits: &std::collections::BTreeMap<u64, Option<u8>>) -> Result<(i64, usize)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if current_id(&tx, recording)? != Some(parent) {
            return Err(StoreError::Invalid("Group subtitle version changed; reopen speaker correction".into()));
        }
        let base = version(&tx, recording, Some(parent))?.ok_or(StoreError::NotFound)?;
        if edits.is_empty() || edits.values().flatten().any(|speaker| !(1..=8).contains(speaker)) {
            return Err(StoreError::Invalid("Choose cue changes and a speaker from 1 to 8 or Unknown".into()));
        }
        let id = create_child(&tx, recording, &base, "Speaker correction")?;
        let changed = {
            let mut select = tx.prepare_cached(
                "SELECT CASE WHEN e.cue_id IS NULL THEN c.speaker ELSE e.speaker END FROM group_cues AS c
                 LEFT JOIN group_cue_edits AS e ON e.recording_id = c.recording_id AND e.root_version_id = c.version_id AND e.version_id = ?3 AND e.cue_id = c.cue_id
                 WHERE c.recording_id = ?1 AND c.version_id = ?2 AND c.cue_id = ?4",
            )?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO group_cue_edits (recording_id, root_version_id, version_id, cue_id, speaker)
                 VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO UPDATE SET speaker = excluded.speaker",
            )?;
            let mut changed = 0;
            for (&cue, &speaker) in edits {
                let current: Option<u8> = select.query_row(params![recording, base.root, id, cue], |row| row.get(0)).optional()?.ok_or(StoreError::NotFound)?;
                if current == speaker {
                    continue;
                }
                insert.execute(params![recording, base.root, id, cue, speaker])?;
                changed += 1;
            }
            changed
        };
        if changed == 0 {
            return Err(StoreError::Invalid("No speaker assignments changed".into()));
        }
        prune_edits(&tx, recording, base.root, id)?;
        let (assigned, speakers): (usize, usize) = tx.query_row(
            cue_sql!("SELECT count(speaker), count(DISTINCT speaker) FROM group_version_cues WHERE recording_id = ?1 AND version_id = ?2"),
            (recording, id),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        tx.execute("UPDATE group_derived_versions SET assigned_count = ?2, speaker_count = ?3 WHERE id = ?1", (id, assigned, speakers))?;
        select_derived(&tx, recording, id)?;
        tx.commit()?;
        Ok((id, changed))
    }
}

pub(super) fn create_child(conn: &Connection, recording: i64, base: &GroupVersion, source: &str) -> Result<i64> {
    let id = conn.query_row(
        version_sql!("INSERT INTO group_derived_versions (id, recording_id, root_version_id, parent_derived_id, label, created_at, assigned_count, speaker_count, source)
                      VALUES (4503599627370497 + (random() & 2251799813685247), ?1, ?2, ?3, ?4,
                              max(?5, (SELECT max(created_at) + 1 FROM group_version_index WHERE recording_id = ?1)), ?6, ?7, ?8) RETURNING id"),
        params![recording, base.root, base.parent.map(|_| base.id), base.label, now_ms(), base.assigned, base.speakers, source],
        |row| row.get(0),
    )?;
    if base.parent.is_some() {
        conn.execute(
            "INSERT INTO group_cue_edits (recording_id, root_version_id, version_id, cue_id, speaker, text)
             SELECT recording_id, root_version_id, ?4, cue_id, speaker, text FROM group_cue_edits
             WHERE recording_id = ?1 AND root_version_id = ?2 AND version_id = ?3",
            params![recording, base.root, base.id, id],
        )?;
    }
    Ok(id)
}

pub(super) fn prune_edits(conn: &Connection, recording: i64, root: i64, version: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM group_cue_edits AS e WHERE recording_id = ?1 AND root_version_id = ?2 AND version_id = ?3 AND text IS NULL
         AND speaker IS (SELECT speaker FROM group_cues WHERE recording_id = ?1 AND version_id = ?2 AND cue_id = e.cue_id)",
        params![recording, root, version],
    )?;
    Ok(())
}
