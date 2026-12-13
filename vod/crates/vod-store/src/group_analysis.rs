use crate::{Result, Store, StoreError, group};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

#[derive(Clone, Copy)]
pub struct GroupAnalysisClaim {
    pub id: i64,
    generation: i64,
}

pub enum GroupWindowState {
    Pending,
    Complete,
}

impl Store {
    /// Claim a generation of this frozen plan and return its checkpoints in window order.
    pub fn claim_group_analysis(&self, recording: i64, version: i64, plan: &str, digests: &[String]) -> Result<(GroupAnalysisClaim, Vec<GroupWindowState>)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        group::version(&tx, recording, Some(version))?.ok_or(StoreError::NotFound)?;
        let (id, generation) = tx.query_row(
            "INSERT INTO group_analysis_runs VALUES (1 + (random() & 4503599627370495), ?1, ?2, ?3, 1)
             ON CONFLICT(recording_id, version_id, plan) DO UPDATE SET generation = generation + 1 RETURNING id, generation",
            params![recording, version, plan],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let checkpoints = {
            let mut add = tx.prepare_cached("INSERT INTO group_analysis_windows (analysis_id, window, input) VALUES (?1, ?2, ?3)")?;
            let mut read = tx.prepare_cached(
                "SELECT input, output IS NOT NULL
                 FROM group_analysis_windows WHERE analysis_id = ?1 AND window = ?2",
            )?;
            let mut checkpoints = Vec::with_capacity(digests.len());
            for (index, digest) in digests.iter().enumerate() {
                if generation == 1 {
                    add.execute(params![id, index, digest])?;
                    checkpoints.push(GroupWindowState::Pending);
                    continue;
                }
                let (saved, complete): (String, bool) =
                    read.query_row(params![id, index], |row| Ok((row.get(0)?, row.get(1)?))).optional()?.ok_or(StoreError::NotFound)?;
                if saved != *digest {
                    return Err(StoreError::Invalid("Group analysis inputs changed".into()));
                }
                checkpoints.push(if complete { GroupWindowState::Complete } else { GroupWindowState::Pending });
            }
            checkpoints
        };
        tx.commit()?;
        Ok((GroupAnalysisClaim { id, generation }, checkpoints))
    }

    /// Validated local outputs are available for recovery, independently of the provider.
    pub fn completed_group_windows(&self, recording: i64, version: i64) -> Result<Vec<(i64, usize, String)>> {
        let conn = self.conn();
        let mut query = conn.prepare_cached(
            "SELECT w.analysis_id, w.window, w.output FROM group_analysis_windows AS w
             JOIN group_analysis_runs AS r ON r.id = w.analysis_id
             WHERE r.recording_id = ?1 AND r.version_id = ?2 AND w.output IS NOT NULL AND w.output != '[]'
             ORDER BY w.analysis_id, w.window",
        )?;
        Ok(query.query_map((recording, version), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn group_analysis_current(&self, claim: GroupAnalysisClaim) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM group_analysis_runs WHERE id = ?1 AND generation = ?2)",
            (claim.id, claim.generation),
            |row| row.get(0),
        )?)
    }

    /// Only a still-pending window of the active generation can accept a validated response.
    pub fn finish_group_window(&self, claim: GroupAnalysisClaim, window: usize, digest: &str, output: &str) -> Result<()> {
        let count = self.conn().execute(
            "UPDATE group_analysis_windows SET output = ?5
             WHERE analysis_id = ?1 AND window = ?3 AND input = ?4 AND output IS NULL
               AND EXISTS(SELECT 1 FROM group_analysis_runs WHERE id = ?1 AND generation = ?2)",
            params![claim.id, claim.generation, window, digest, output],
        )?;
        if count == 0 {
            return Err(StoreError::Invalid("Group analysis window is no longer active".into()));
        }
        Ok(())
    }
}
