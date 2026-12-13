use crate::{GroupCue, GroupCueInput, GroupVersion, Result, Store, StoreError, group, now_ms};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupRunKey {
    pub recording: i64,
    pub id: i64,
    pub attempt: i64,
}

#[derive(Clone, Copy, Debug)]
pub struct GroupRunClaim<'a> {
    pub recipe: &'a str,
    pub text_key: &'a str,
    pub duration_samples: i64,
    pub preferred: Option<i64>,
    pub restart: bool,
    pub source: Option<(&'a [GroupCue], &'a str)>,
}

#[derive(Debug)]
pub struct GroupRun {
    pub key: GroupRunKey,
    pub recipe: String,
    pub duration_samples: i64,
    pub state: String,
    pub stage: String,
    pub text_samples: i64,
    pub text_digest: Option<String>,
    pub turns_digest: Option<String>,
    pub version: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct GroupTurn {
    pub start_ms: i64,
    pub end_ms: i64,
    pub label: String,
    pub speaker: Option<u8>,
}

#[derive(Debug)]
pub struct GroupAttribution {
    pub cue: u64,
    pub speaker: Option<u8>,
    pub source: &'static str,
    pub overlap: &'static str,
}

const FIELDS: &str = "recording_id, run_id, attempt, recipe, duration_samples, state, stage, text_samples, text_digest, turns_digest, version_id, error";
const SAMPLE_PER_MS: i64 = 16;

fn row(r: &Row<'_>) -> rusqlite::Result<GroupRun> {
    Ok(GroupRun {
        key: GroupRunKey { recording: r.get(0)?, id: r.get(1)?, attempt: r.get(2)? },
        recipe: r.get(3)?,
        duration_samples: r.get(4)?,
        state: r.get(5)?,
        stage: r.get(6)?,
        text_samples: r.get(7)?,
        text_digest: r.get(8)?,
        turns_digest: r.get(9)?,
        version: r.get(10)?,
        error: r.get(11)?,
    })
}

fn run(conn: &Connection, recording: i64, id: Option<i64>) -> Result<Option<GroupRun>> {
    Ok(conn
        .query_row(
            &format!("SELECT {FIELDS} FROM group_runs WHERE recording_id = ?1 AND (?2 IS NULL OR run_id = ?2) ORDER BY updated_ms DESC, run_id DESC LIMIT 1"),
            params![recording, id],
            row,
        )
        .optional()?)
}

fn current(conn: &Connection, key: GroupRunKey) -> Result<GroupRun> {
    run(conn, key.recording, Some(key.id))?.filter(|r| r.key == key && r.state == "running").ok_or_else(|| invalid("This group recognition attempt has ended"))
}

fn invalid(msg: &str) -> StoreError {
    StoreError::Invalid(msg.into())
}

fn insert_cues(conn: &Connection, key: GroupRunKey, duration_ms: i64, cues: &[GroupCue]) -> Result<()> {
    let mut insert = conn.prepare_cached("INSERT INTO group_run_cues VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
    for GroupCue { id, cue } in cues {
        if cue.start_ms < 0
            || cue.end_ms <= cue.start_ms
            || cue.end_ms > duration_ms
            || cue.text.trim().is_empty()
            || cue.text.len() > 4096
            || cue.text.chars().any(group::unsafe_character)
            || cue.speaker.is_some_and(|speaker| !(1..=8).contains(&speaker))
        {
            return Err(invalid("Invalid group text checkpoint"));
        }
        insert.execute(params![key.recording, key.id, id, cue.start_ms, cue.end_ms, cue.text, cue.speaker])?;
    }
    Ok(())
}

pub(super) fn select(conn: &Connection, recording: i64, id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO group_run_current VALUES (?1, ?2) ON CONFLICT(recording_id) DO UPDATE SET version_id = excluded.version_id",
        params![recording, id],
    )?;
    Ok(())
}

/// No diarization output exists yet, so retry may change only the runtime used to produce it.
fn same_frozen_inputs(previous: &str, updated: &str) -> bool {
    let without_runtime = |recipe: &str| {
        let mut fields: serde_json::Map<String, serde_json::Value> = serde_json::from_str(recipe).ok()?;
        fields.remove("runtime")?;
        Some(fields)
    };
    without_runtime(previous).zip(without_runtime(updated)).is_some_and(|(previous, updated)| previous == updated)
}

impl Store {
    pub fn group_run(&self, recording: i64, id: Option<i64>) -> Result<Option<GroupRun>> {
        run(&self.conn(), recording, id)
    }

    /// Committed text chunks and skipped samples, independent of the current attempt.
    pub fn group_text_diagnostics(&self, key: GroupRunKey) -> Result<(usize, i64)> {
        Ok(self.conn().query_row(
            "SELECT count(*), coalesce(sum(skipped_samples), 0) FROM group_run_chunks WHERE recording_id = ?1 AND run_id = ?2",
            (key.recording, key.id),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    /// Claim a fresh execution of the frozen recipe. An explicit restart gets an independent run.
    pub fn claim_group_run(&self, recording: i64, claim: GroupRunClaim<'_>) -> Result<GroupRun> {
        let GroupRunClaim { recipe, text_key, duration_samples: duration, preferred, restart, source } = claim;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = if restart {
            None
        } else if let Some(id) = preferred {
            let existing = run(&tx, recording, Some(id))?
                .filter(|r| r.duration_samples == duration && (r.recipe == recipe || r.turns_digest.is_none() && same_frozen_inputs(&r.recipe, recipe)));
            Some(existing.ok_or_else(|| invalid("Group recognition settings changed since this run"))?)
        } else {
            tx.query_row(
                &format!("SELECT {FIELDS} FROM group_runs WHERE recording_id = ?1 AND recipe = ?2
                          AND (version_id IS NULL OR EXISTS (SELECT 1 FROM group_versions AS v WHERE v.id = group_runs.version_id AND v.assigned_count = v.cue_count))
                          ORDER BY updated_ms DESC, run_id DESC LIMIT 1"),
                params![recording, recipe], row,
            ).optional()?
        };
        let id = if let Some(existing) = existing {
            if existing.version.is_none() {
                check_text_prefix(&tx, &existing)?;
                tx.execute(
                    "UPDATE group_runs SET attempt = attempt + 1, state = 'running', error = NULL, updated_ms = ?3, recipe = ?4
                     WHERE recording_id = ?1 AND run_id = ?2",
                    params![recording, existing.key.id, now_ms(), recipe],
                )?;
            }
            existing.key.id
        } else {
            let id: i64 = tx.query_row(
                "INSERT INTO group_runs (recording_id, run_id, recipe, text_key, duration_samples, attempt, state, stage, updated_ms)
                 VALUES (?1, 1 + (random() & 4503599627370495), ?2, ?3, ?4, 1, 'running', 'audio', ?5) RETURNING run_id",
                params![recording, recipe, text_key, duration, now_ms()],
                |row| row.get(0),
            )?;
            let previous: Option<(i64, String)> =
                if restart || source.is_some() {
                    None
                } else {
                    tx.query_row(
                "SELECT run_id, text_digest FROM group_runs WHERE recording_id = ?1 AND text_key = ?2 AND duration_samples = ?3 AND text_digest IS NOT NULL
                 ORDER BY updated_ms DESC LIMIT 1",
                params![recording, text_key, duration], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?
                };
            let digest = if let Some((old, digest)) = previous {
                tx.execute(
                    "INSERT INTO group_run_cues SELECT recording_id, ?3, cue_id, start_ms, end_ms, text, speaker FROM group_run_cues WHERE recording_id = ?1 AND run_id = ?2",
                    params![recording, old, id],
                )?;
                tx.execute(
                    "INSERT INTO group_run_chunks SELECT recording_id, ?3, start_sample, end_sample, skipped_samples, 1 FROM group_run_chunks WHERE recording_id = ?1 AND run_id = ?2",
                    params![recording, old, id],
                )?;
                Some(digest)
            } else if let Some((cues, digest)) = source {
                insert_cues(&tx, GroupRunKey { recording, id, attempt: 1 }, duration / SAMPLE_PER_MS, cues)?;
                Some(digest.into())
            } else {
                None
            };
            if let Some(digest) = digest {
                tx.execute(
                    "UPDATE group_runs SET text_samples = duration_samples, text_digest = ?3 WHERE recording_id = ?1 AND run_id = ?2",
                    params![recording, id, digest],
                )?;
            }
            id
        };
        let result = run(&tx, recording, Some(id))?.ok_or(StoreError::NotFound)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn group_run_stage(&self, key: GroupRunKey, stage: &str) -> Result<()> {
        let changed = self.conn().execute(
            "UPDATE group_runs SET stage = ?4, updated_ms = ?5 WHERE recording_id = ?1 AND run_id = ?2 AND attempt = ?3 AND state = 'running'",
            params![key.recording, key.id, key.attempt, stage, now_ms()],
        )?;
        if changed != 1 {
            return Err(invalid("This group recognition attempt has ended"));
        }
        Ok(())
    }

    pub fn stop_group_run(&self, key: GroupRunKey, cancelled: bool, error: Option<&str>) -> Result<()> {
        self.conn().execute(
            "UPDATE group_runs SET state = ?4, error = ?5, updated_ms = ?6 WHERE recording_id = ?1 AND run_id = ?2 AND attempt = ?3 AND state = 'running'",
            params![key.recording, key.id, key.attempt, if cancelled { "cancelled" } else { "failed" }, error, now_ms()],
        )?;
        Ok(())
    }

    pub fn append_group_text(&self, key: GroupRunKey, from: i64, to: i64, skipped: i64, cues: Vec<GroupCueInput>) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = current(&tx, key)?;
        if active.text_digest.is_some() || active.text_samples != from || to <= from || to > active.duration_samples {
            return Err(invalid("Group recognition text checkpoint changed"));
        }
        let next: u64 = tx.query_row(
            "SELECT COALESCE(max(cue_id), 0) + 1 FROM group_run_cues WHERE recording_id = ?1 AND run_id = ?2",
            params![key.recording, key.id],
            |r| r.get(0),
        )?;
        let numbered: Vec<_> = cues.into_iter().zip(next..).map(|(cue, id)| GroupCue { id, cue }).collect();
        if numbered.iter().any(|c| c.cue.start_ms < from / SAMPLE_PER_MS || c.cue.end_ms > to / SAMPLE_PER_MS) {
            return Err(invalid("Group text lies outside its checkpoint"));
        }
        insert_cues(&tx, key, active.duration_samples / SAMPLE_PER_MS, &numbered)?;
        tx.execute("INSERT INTO group_run_chunks VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![key.recording, key.id, from, to, skipped, key.attempt])?;
        tx.execute(
            "UPDATE group_runs SET text_samples = ?3, updated_ms = ?4 WHERE recording_id = ?1 AND run_id = ?2",
            params![key.recording, key.id, to, now_ms()],
        )?;
        Ok(tx.commit()?)
    }

    pub fn group_run_text(&self, key: GroupRunKey) -> Result<Vec<GroupCue>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT cue_id, start_ms, end_ms, text, speaker FROM group_run_cues WHERE recording_id = ?1 AND run_id = ?2 ORDER BY start_ms, end_ms, cue_id",
        )?;
        Ok(stmt
            .query_map(params![key.recording, key.id], |r| {
                Ok(GroupCue { id: r.get(0)?, cue: GroupCueInput { start_ms: r.get(1)?, end_ms: r.get(2)?, text: r.get(3)?, speaker: r.get(4)? } })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn finish_group_text(&self, key: GroupRunKey, digest: &str) -> Result<()> {
        let changed = self.conn().execute(
            "UPDATE group_runs SET text_digest = ?4 WHERE recording_id = ?1 AND run_id = ?2 AND attempt = ?3 AND state = 'running' AND text_samples = duration_samples AND text_digest IS NULL",
            params![key.recording, key.id, key.attempt, digest],
        )?;
        if changed != 1 {
            return Err(invalid("Group recognition text is incomplete or has changed"));
        }
        Ok(())
    }

    pub fn group_run_turns(&self, key: GroupRunKey) -> Result<Vec<GroupTurn>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare_cached("SELECT start_ms, end_ms, label, speaker FROM group_turns WHERE recording_id = ?1 AND run_id = ?2 ORDER BY turn_id")?;
        Ok(stmt
            .query_map(params![key.recording, key.id], |r| Ok(GroupTurn { start_ms: r.get(0)?, end_ms: r.get(1)?, label: r.get(2)?, speaker: r.get(3)? }))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// A complete continuous session's turns and stable numbering become reusable together.
    pub fn finish_group_turns(&self, key: GroupRunKey, turns: &[GroupTurn], digest: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = current(&tx, key)?;
        if active.text_digest.is_none() || active.turns_digest.is_some() || active.stage != "diarization" {
            return Err(invalid("Group speaker checkpoint changed"));
        }
        {
            let mut add = tx.prepare_cached("INSERT OR IGNORE INTO group_speakers VALUES (?1, ?2, ?3)")?;
            for speaker in turns.iter().filter_map(|turn| turn.speaker) {
                add.execute(params![key.recording, key.id, speaker])?;
            }
            let mut insert = tx.prepare_cached("INSERT INTO group_turns VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for (i, turn) in turns.iter().enumerate() {
                if turn.start_ms < 0
                    || turn.end_ms <= turn.start_ms
                    || turn.end_ms > active.duration_samples / SAMPLE_PER_MS
                    || turn.label.is_empty()
                    || turn.label.len() > 64
                    || turn.label.chars().any(char::is_control)
                {
                    return Err(invalid("Invalid group speaker interval"));
                }
                insert.execute(params![key.recording, key.id, i + 1, turn.label, turn.start_ms, turn.end_ms, turn.speaker])?;
            }
        }
        tx.execute(
            "UPDATE group_runs SET turns_digest = ?3, stage = 'alignment', updated_ms = ?4 WHERE recording_id = ?1 AND run_id = ?2",
            params![key.recording, key.id, digest, now_ms()],
        )?;
        Ok(tx.commit()?)
    }

    pub fn finish_group_alignment(&self, key: GroupRunKey, rows: &[GroupAttribution]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = current(&tx, key)?;
        if active.turns_digest.is_none() || active.stage != "alignment" {
            return Err(invalid("Group alignment checkpoint changed"));
        }
        {
            let mut speaker = tx.prepare_cached("INSERT OR IGNORE INTO group_speakers VALUES (?1, ?2, ?3)")?;
            let mut insert = tx.prepare_cached("INSERT INTO group_run_attribution VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            for row in rows {
                if let Some(id) = row.speaker {
                    speaker.execute(params![key.recording, key.id, id])?;
                }
                insert.execute(params![key.recording, key.id, row.cue, row.speaker, row.source, row.overlap])?;
            }
        }
        let count: usize =
            tx.query_row("SELECT count(*) FROM group_run_cues WHERE recording_id = ?1 AND run_id = ?2", params![key.recording, key.id], |r| r.get(0))?;
        if rows.len() != count || count == 0 {
            return Err(invalid("Group alignment must account for every dialogue cue"));
        }
        tx.execute(
            "UPDATE group_runs SET stage = 'publish', updated_ms = ?3 WHERE recording_id = ?1 AND run_id = ?2",
            params![key.recording, key.id, now_ms()],
        )?;
        Ok(tx.commit()?)
    }

    /// Publish an immutable version and its selected state as a single transaction.
    pub fn publish_group_run(&self, key: GroupRunKey) -> Result<(GroupVersion, bool)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active = current(&tx, key)?;
        if active.stage != "publish" || active.text_digest.is_none() || active.turns_digest.is_none() {
            return Err(invalid("Group recognition is not ready to publish"));
        }
        let in_use = group::version(&tx, key.recording, None)?.is_none();
        let source = tx.query_row(
            "SELECT CASE json_extract(CASE WHEN json_valid(?1) THEN ?1 END, '$.text.source')
                WHEN 'ordinary' THEN 'Ordinary dialogue + Nemotron 3'
                WHEN 'group' THEN 'Group dialogue + Nemotron 3'
                WHEN 'senseVoice' THEN 'SenseVoice + Nemotron 3'
                ELSE 'Nemotron 3' END",
            [&active.recipe],
            |row| row.get::<_, String>(0),
        )?;
        let version: i64 = tx.query_row(
            "INSERT INTO group_versions (id, recording_id, manifest_hash, label, source, created_at, cue_count, assigned_count, speaker_count, max_cue_ms)
             SELECT 1 + (random() & 4503599627370495), ?1, ?3, 'Local group recognition', ?5,
                    max(?4, coalesce((SELECT max(created_at) + 1 FROM group_versions WHERE recording_id = ?1), 0)),
                    count(*), count(a.speaker), count(DISTINCT a.speaker), max(c.end_ms - c.start_ms)
             FROM group_run_cues AS c JOIN group_run_attribution AS a USING (recording_id, run_id, cue_id)
             WHERE c.recording_id = ?1 AND c.run_id = ?2 RETURNING id",
            params![key.recording, key.id, format!("local-group:{}", key.id), now_ms(), source],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO group_cues SELECT c.recording_id, ?3, c.cue_id, c.start_ms, c.end_ms, c.text, a.speaker
             FROM group_run_cues AS c JOIN group_run_attribution AS a USING (recording_id, run_id, cue_id)
             WHERE c.recording_id = ?1 AND c.run_id = ?2",
            params![key.recording, key.id, version],
        )?;
        tx.execute(
            "UPDATE group_runs SET state = 'complete', version_id = ?3, updated_ms = ?4 WHERE recording_id = ?1 AND run_id = ?2",
            params![key.recording, key.id, version, now_ms()],
        )?;
        if in_use {
            select(&tx, key.recording, version)?;
        }
        let info = group::version(&tx, key.recording, Some(version))?.ok_or(StoreError::NotFound)?;
        tx.commit()?;
        Ok((info, in_use))
    }
}

fn check_text_prefix(conn: &Connection, run: &GroupRun) -> Result<()> {
    let (chunks, end, breaks): (usize, i64, usize) = conn.query_row(
        "SELECT count(*), coalesce(max(end_sample), 0), count(CASE WHEN prior_end != start_sample OR attempt > ?3 THEN 1 END)
         FROM (SELECT start_sample, end_sample, attempt, lag(end_sample, 1, 0) OVER (ORDER BY start_sample) AS prior_end
               FROM group_run_chunks WHERE recording_id = ?1 AND run_id = ?2)",
        params![run.key.recording, run.key.id, run.key.attempt],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let frozen_source = chunks == 0 && run.text_digest.is_some();
    if !frozen_source && (breaks != 0 || end != run.text_samples) {
        return Err(invalid("The saved group text checkpoints are not continuous"));
    }
    Ok(())
}
