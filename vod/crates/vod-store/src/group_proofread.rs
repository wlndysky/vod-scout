use crate::{Result, Store, StoreError, SuggestionState, group};
use rusqlite::{Connection, TransactionBehavior, params};

pub struct GroupFix {
    pub cue_id: u64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub original: String,
    pub text: String,
    pub reason: String,
}

pub struct GroupSuggestion {
    pub fix: GroupFix,
    pub state: String,
}

fn check_current(conn: &Connection, recording: i64, version: i64) -> Result<()> {
    if group::current_id(conn, recording)? == Some(version) {
        return Ok(());
    }
    Err(StoreError::Invalid("Group subtitle version changed; reopen proofreading suggestions".into()))
}

impl Store {
    pub fn save_group_fixes(&self, recording: i64, version: i64, fixes: &[GroupFix]) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_current(&tx, recording, version)?;
        let mut added = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO group_proofread_suggestions (recording_id, version_id, cue_id, start_ms, end_ms, original, text, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) ON CONFLICT DO NOTHING",
            )?;
            for f in fixes {
                added += insert.execute(params![recording, version, f.cue_id, f.start_ms, f.end_ms, f.original, f.text, f.reason])?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn group_suggestions(&self, recording: i64, version: i64) -> Result<Vec<GroupSuggestion>> {
        let conn = self.conn();
        check_current(&conn, recording, version)?;
        let mut query = conn.prepare_cached(
            "SELECT cue_id, start_ms, end_ms, original, text, reason, state FROM group_proofread_suggestions
             WHERE recording_id = ?1 AND version_id = ?2 ORDER BY start_ms, end_ms, cue_id",
        )?;
        Ok(query
            .query_map((recording, version), |row| {
                Ok(GroupSuggestion {
                    fix: GroupFix {
                        cue_id: row.get(0)?,
                        start_ms: row.get(1)?,
                        end_ms: row.get(2)?,
                        original: row.get(3)?,
                        text: row.get(4)?,
                        reason: row.get(5)?,
                    },
                    state: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_group_suggestions(&self, recording: i64, version: i64, cues: &[u64], state: SuggestionState) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_current(&tx, recording, version)?;
        {
            let mut update =
                tx.prepare_cached("UPDATE group_proofread_suggestions SET state = ?4 WHERE recording_id = ?1 AND version_id = ?2 AND cue_id = ?3")?;
            for cue in cues {
                if update.execute(params![recording, version, cue, state.as_str()])? == 0 {
                    return Err(StoreError::NotFound);
                }
            }
        }
        Ok(tx.commit()?)
    }

    pub fn apply_group_suggestions(&self, recording: i64, version: i64) -> Result<(i64, usize)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_current(&tx, recording, version)?;
        let parent = group::version(&tx, recording, Some(version))?.ok_or(StoreError::NotFound)?;
        let accepted: usize = tx.query_row(
            "SELECT count(*) FROM group_proofread_suggestions WHERE recording_id = ?1 AND version_id = ?2 AND state = 'accepted'",
            (recording, version),
            |row| row.get(0),
        )?;
        if accepted == 0 {
            return Err(StoreError::Invalid("accept a suggestion first".into()));
        }
        let id = group::create_child(&tx, recording, &parent, "AI proofread")?;
        let changed = tx.execute(
            "INSERT INTO group_cue_edits (recording_id, root_version_id, version_id, cue_id, speaker, text)
             SELECT c.recording_id, c.version_id, ?4, c.cue_id, CASE WHEN e.cue_id IS NULL THEN c.speaker ELSE e.speaker END,
                    CASE WHEN c.text = s.text THEN NULL ELSE s.text END
             FROM group_proofread_suggestions AS s JOIN group_cues AS c ON c.recording_id = s.recording_id AND c.cue_id = s.cue_id AND c.version_id = ?3
             LEFT JOIN group_cue_edits AS e ON e.recording_id = c.recording_id AND e.root_version_id = c.version_id AND e.version_id = ?4 AND e.cue_id = c.cue_id
             WHERE s.recording_id = ?1 AND s.version_id = ?2 AND s.state = 'accepted' AND COALESCE(e.text, c.text) = s.original
               AND c.start_ms = s.start_ms AND c.end_ms = s.end_ms
             ON CONFLICT DO UPDATE SET text = excluded.text",
            params![recording, version, parent.root, id],
        )?;
        if changed != accepted {
            return Err(StoreError::Invalid("Group subtitle version changed; reopen proofreading suggestions".into()));
        }
        group::prune_edits(&tx, recording, parent.root, id)?;
        group::select_derived(&tx, recording, id)?;
        tx.commit()?;
        Ok((id, changed))
    }
}
