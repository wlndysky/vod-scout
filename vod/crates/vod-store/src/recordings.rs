//! Recordings and their subtitle versions.
//!
//! A recording is matched by file identity, not path, so a moved or renamed file keeps its work.
//! Every imported subtitle file and every recognition run is its own version; nothing overwrites
//! another. The first complete version becomes the one in use; after that only the user changes it.

use rusqlite::{OptionalExtension, Row, params};

use crate::{Result, Store, StoreError, now_ms};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub id: i64,
    pub identity: String,
    pub name: String,
    pub duration_ms: i64,
    pub last_path: String,
    pub last_used: i64,
    pub current_transcript_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSource {
    /// A subtitle file the user imported.
    Imported,
    /// Local speech recognition.
    Recognized,
    /// Another version with the AI proofreading suggestions the user accepted.
    Proofread,
}

impl TranscriptSource {
    /// The stored name: `imported`, `recognized` or `proofread`.
    pub fn as_str(self) -> &'static str {
        match self {
            TranscriptSource::Imported => "imported",
            TranscriptSource::Recognized => "recognized",
            TranscriptSource::Proofread => "proofread",
        }
    }
    fn parse(s: &str) -> TranscriptSource {
        match s {
            "imported" => TranscriptSource::Imported,
            "proofread" => TranscriptSource::Proofread,
            _ => TranscriptSource::Recognized,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub id: i64,
    pub recording_id: i64,
    pub source: TranscriptSource,
    pub label: String,
    pub model: String,
    /// Language requested by the recognizer. An empty value is an unknown legacy recipe.
    pub language: String,
    pub created_at: i64,
    /// How far recognition got.
    pub done_ms: i64,
    pub complete: bool,
    pub has_cues: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub speaker: Option<String>,
    pub emotion: Option<String>,
    pub event: Option<String>,
}

const RECORDING: &str = "id, identity, name, duration_ms, last_path, last_used, current_transcript_id";
const TRANSCRIPT: &str =
    "id, recording_id, source, label, model, created_at, done_ms, complete, language,\n    EXISTS (SELECT 1 FROM cues WHERE transcript_id = transcripts.id)";

fn recording(r: &Row<'_>) -> rusqlite::Result<Recording> {
    Ok(Recording {
        id: r.get(0)?,
        identity: r.get(1)?,
        name: r.get(2)?,
        duration_ms: r.get(3)?,
        last_path: r.get(4)?,
        last_used: r.get(5)?,
        current_transcript_id: r.get(6)?,
    })
}

fn transcript(r: &Row<'_>) -> rusqlite::Result<Transcript> {
    Ok(Transcript {
        id: r.get(0)?,
        recording_id: r.get(1)?,
        source: TranscriptSource::parse(&r.get::<_, String>(2)?),
        label: r.get(3)?,
        model: r.get(4)?,
        created_at: r.get(5)?,
        done_ms: r.get(6)?,
        complete: r.get(7)?,
        language: r.get(8)?,
        has_cues: r.get(9)?,
    })
}

pub(crate) fn insert_cues(tx: &rusqlite::Transaction<'_>, transcript_id: i64, cues: &[Cue]) -> Result<()> {
    let mut stmt = tx.prepare("INSERT INTO cues (transcript_id, start_ms, end_ms, text, speaker, emotion, event) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
    for c in cues {
        stmt.execute(params![transcript_id, c.start_ms, c.end_ms, c.text, c.speaker, c.emotion, c.event])?;
    }
    Ok(())
}

fn select_first_complete(tx: &rusqlite::Transaction<'_>, recording_id: i64, transcript_id: i64) -> Result<()> {
    tx.execute("UPDATE recordings SET current_transcript_id = ?2 WHERE id = ?1 AND current_transcript_id IS NULL", [recording_id, transcript_id])?;
    Ok(())
}

impl Store {
    /// The recording with this identity, created on first sight; name, length and path are
    /// brought up to date.
    pub fn remember_recording(&self, identity: &str, name: &str, duration_ms: i64, path: &str) -> Result<Recording> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO recordings (identity, name, duration_ms, last_path, last_used) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (identity) DO UPDATE SET name = excluded.name, duration_ms = excluded.duration_ms,
                 last_path = excluded.last_path, last_used = excluded.last_used",
            params![identity, name, duration_ms, path, now_ms()],
        )?;
        Ok(conn.query_row(&format!("SELECT {RECORDING} FROM recordings WHERE identity = ?1"), [identity], recording)?)
    }

    pub fn recording(&self, id: i64) -> Result<Recording> {
        self.conn().query_row(&format!("SELECT {RECORDING} FROM recordings WHERE id = ?1"), [id], recording).optional()?.ok_or(StoreError::NotFound)
    }

    /// How many people stream together in this recording: 0 for a single streamer, else 2–8
    /// (group mode).
    pub fn group_speakers(&self, id: i64) -> Result<i64> {
        self.conn().query_row("SELECT group_speakers FROM recordings WHERE id = ?1", [id], |r| r.get(0)).optional()?.ok_or(StoreError::NotFound)
    }

    /// Set the group mode of a recording: 0 turns it off, anything else is held to 2–8.
    pub fn set_group_speakers(&self, id: i64, speakers: i64) -> Result<i64> {
        let speakers = if speakers == 0 { 0 } else { speakers.clamp(2, 8) };
        let changed = self.conn().execute("UPDATE recordings SET group_speakers = ?2 WHERE id = ?1", [id, speakers])?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(speakers)
    }

    /// Most recently used first.
    pub fn recent_recordings(&self, limit: usize) -> Result<Vec<Recording>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT {RECORDING} FROM recordings ORDER BY last_used DESC, id DESC LIMIT ?1"))?;
        let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], recording)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Store a new subtitle version. An imported file is complete at once; a recognition run
    /// starts with what it has and grows through [`Store::append_cues`].
    pub fn add_transcript(&self, recording_id: i64, source: TranscriptSource, label: &str, model: &str, cues: &[Cue], complete: bool) -> Result<i64> {
        self.create_transcript(recording_id, source, label, (model, ""), cues, complete)
    }

    /// Start a resumable recognition version with its language fixed for the life of the run.
    pub fn add_recognition_transcript(&self, recording_id: i64, label: &str, model: &str, language: &str) -> Result<i64> {
        self.create_transcript(recording_id, TranscriptSource::Recognized, label, (model, language), &[], false)
    }

    fn create_transcript(&self, recording_id: i64, source: TranscriptSource, label: &str, recipe: (&str, &str), cues: &[Cue], complete: bool) -> Result<i64> {
        let (model, language) = recipe;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let done = cues.iter().map(|c| c.end_ms).max().unwrap_or(0);
        tx.execute(
            "INSERT INTO transcripts (id, recording_id, source, label, model, language, created_at, done_ms, complete)
             VALUES (1 + max(coalesce((SELECT max(id) FROM transcripts), 0),
                             coalesce((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'transcripts.deletedMaxId'), 0)),
                     ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![recording_id, source.as_str(), label, model, language, now_ms(), done, complete],
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation => StoreError::NotFound,
            e => StoreError::Sql(e),
        })?;
        let id = tx.last_insert_rowid();
        insert_cues(&tx, id, cues)?;
        if complete {
            select_first_complete(&tx, recording_id, id)?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Add what a resumed recognition run produced; `done_ms` is how far it got. Publish the
    /// completed version as current only when no other version is in use.
    pub fn append_cues(&self, transcript_id: i64, cues: &[Cue], done_ms: i64, complete: bool) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (recording_id, source, was_complete): (i64, String, bool) = tx
            .query_row("SELECT recording_id, source, complete FROM transcripts WHERE id = ?1", [transcript_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?
            .ok_or(StoreError::NotFound)?;
        if TranscriptSource::parse(&source) == TranscriptSource::Imported {
            return Err(StoreError::Invalid("an imported subtitle file is not changed".into()));
        }
        if was_complete {
            return Err(StoreError::Invalid("This subtitle version is already complete".into()));
        }
        insert_cues(&tx, transcript_id, cues)?;
        tx.execute("UPDATE transcripts SET done_ms = max(done_ms, ?2), complete = ?3 WHERE id = ?1", params![transcript_id, done_ms, complete])?;
        if complete {
            select_first_complete(&tx, recording_id, transcript_id)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Newest first.
    pub fn transcripts(&self, recording_id: i64) -> Result<Vec<Transcript>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT {TRANSCRIPT} FROM transcripts WHERE recording_id = ?1 ORDER BY id DESC"))?;
        let rows = stmt.query_map([recording_id], transcript)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub fn transcript_cue_count(&self, transcript_id: i64) -> Result<usize> {
        Ok(self.conn().query_row("SELECT count(*) FROM cues WHERE transcript_id = ?1", [transcript_id], |r| r.get(0))?)
    }

    /// In time order.
    pub fn cues(&self, transcript_id: i64) -> Result<Vec<Cue>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT start_ms, end_ms, text, speaker, emotion, event FROM cues WHERE transcript_id = ?1 ORDER BY start_ms, id")?;
        let rows = stmt
            .query_map([transcript_id], |r| {
                Ok(Cue { start_ms: r.get(0)?, end_ms: r.get(1)?, text: r.get(2)?, speaker: r.get(3)?, emotion: r.get(4)?, event: r.get(5)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// The user picks the version in use; it must be complete and belong to the recording.
    pub fn set_current_transcript(&self, recording_id: i64, transcript_id: i64) -> Result<()> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE recordings SET current_transcript_id = ?2 WHERE id = ?1
             AND EXISTS (SELECT 1 FROM transcripts WHERE id = ?2 AND recording_id = ?1 AND complete = 1)",
            [recording_id, transcript_id],
        )?;
        if changed != 0 {
            return Ok(());
        }
        let incomplete = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM transcripts WHERE id = ?2 AND recording_id = ?1 AND complete = 0)",
            [recording_id, transcript_id],
            |r| r.get::<_, bool>(0),
        )?;
        if incomplete { Err(StoreError::Invalid("Finish transcribing this subtitle version before using it".into())) } else { Err(StoreError::NotFound) }
    }

    /// Remove a version; when it was in use, the newest complete one takes its place.
    pub fn delete_transcript(&self, transcript_id: i64) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let recording_id: i64 =
            tx.query_row("SELECT recording_id FROM transcripts WHERE id = ?1", [transcript_id], |r| r.get(0)).optional()?.ok_or(StoreError::NotFound)?;
        // A project may still refer to this ID after its version has been removed from the library.
        tx.execute(
            "INSERT INTO settings (key, value) VALUES ('transcripts.deletedMaxId', CAST(?1 AS TEXT))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value WHERE CAST(settings.value AS INTEGER) < ?1",
            [transcript_id],
        )?;
        tx.execute("DELETE FROM transcripts WHERE id = ?1", [transcript_id])?;
        tx.execute(
            "UPDATE recordings SET current_transcript_id = (SELECT max(id) FROM transcripts WHERE recording_id = ?1 AND complete = 1)
             WHERE id = ?1 AND current_transcript_id = ?2",
            [recording_id, transcript_id],
        )?;
        tx.commit()?;
        Ok(())
    }
}
