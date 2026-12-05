//! Signals found in a recording (see the `signals` table), kept so the review can show them
//! without finding them again.

use rusqlite::params;

use crate::{Result, Store};

#[derive(Debug, Clone, PartialEq)]
pub struct SignalRow {
    /// `thanks`, `laughter`, `applause`, `chat_peak`.
    pub kind: String,
    /// What found it: `subtitles`, `chat`.
    pub source: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub strength: f64,
    pub detail: String,
}

impl Store {
    /// Replace every signal of the recording.
    pub fn replace_signals(&self, recording_id: i64, rows: &[SignalRow]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM signals WHERE recording_id = ?1", [recording_id])?;
        {
            let mut stmt =
                tx.prepare("INSERT INTO signals (recording_id, at_ms, end_ms, kind, source, strength, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for r in rows {
                stmt.execute(params![recording_id, r.start_ms, r.end_ms, r.kind, r.source, r.strength, r.detail])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The recording's signals, in time order.
    pub fn signals(&self, recording_id: i64) -> Result<Vec<SignalRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT kind, source, at_ms, end_ms, strength, detail FROM signals WHERE recording_id = ?1 ORDER BY at_ms, id")?;
        let rows = stmt
            .query_map([recording_id], |r| {
                Ok(SignalRow { kind: r.get(0)?, source: r.get(1)?, start_ms: r.get(2)?, end_ms: r.get(3)?, strength: r.get(4)?, detail: r.get(5)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}
