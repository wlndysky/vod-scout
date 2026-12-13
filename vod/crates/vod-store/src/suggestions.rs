//! AI proofreading suggestions (the `suggestions` table): a corrected line for one cue of a
//! subtitle version. The user accepts or ignores each one; accepted ones become a new version.

use rusqlite::{OptionalExtension, params};

use crate::recordings::insert_cues;
use crate::{Cue, Result, Store, StoreError, TranscriptSource, now_ms};

/// A cue with its database id, which suggestions point at.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberedCue {
    pub id: i64,
    pub cue: Cue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionState {
    Pending,
    Accepted,
    Ignored,
}

impl SuggestionState {
    pub fn as_str(self) -> &'static str {
        match self {
            SuggestionState::Pending => "pending",
            SuggestionState::Accepted => "accepted",
            SuggestionState::Ignored => "ignored",
        }
    }
    pub fn parse(s: &str) -> Option<SuggestionState> {
        [SuggestionState::Pending, SuggestionState::Accepted, SuggestionState::Ignored].into_iter().find(|v| v.as_str() == s)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub id: i64,
    pub cue_id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    /// The line as the version has it.
    pub original: String,
    /// The suggested line.
    pub text: String,
    /// `typo` or `awkward`.
    pub reason: String,
    pub state: SuggestionState,
}

impl Store {
    /// The version's cues with their ids, in time order.
    pub fn numbered_cues(&self, transcript_id: i64) -> Result<Vec<NumberedCue>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, start_ms, end_ms, text, speaker, emotion, event FROM cues WHERE transcript_id = ?1 ORDER BY start_ms, id")?;
        let rows = stmt
            .query_map([transcript_id], |r| {
                Ok(NumberedCue {
                    id: r.get(0)?,
                    cue: Cue { start_ms: r.get(1)?, end_ms: r.get(2)?, text: r.get(3)?, speaker: r.get(4)?, emotion: r.get(5)?, event: r.get(6)? },
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Replace pending suggestions for just the reviewed cues, including cues reviewed without
    /// corrections. Answered suggestions and cues outside the review stay as they were.
    pub fn replace_suggestions<'a>(&self, transcript_id: i64, reviewed: impl IntoIterator<Item = (i64, Option<(&'a str, &'a str)>)>) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut added = 0;
        {
            let mut delete = tx.prepare("DELETE FROM suggestions WHERE transcript_id = ?1 AND cue_id = ?2 AND state = 'pending'")?;
            let mut insert = tx.prepare(
                "INSERT INTO suggestions (transcript_id, cue_id, text, reason)
                 SELECT ?1, ?2, ?3, ?4 FROM cues WHERE id = ?2 AND transcript_id = ?1
                 AND NOT EXISTS (SELECT 1 FROM suggestions WHERE transcript_id = ?1 AND cue_id = ?2)",
            )?;
            for (cue, fix) in reviewed {
                delete.execute(params![transcript_id, cue])?;
                if let Some((text, reason)) = fix {
                    added += insert.execute(params![transcript_id, cue, text, reason])?;
                }
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// The version's suggestions, in time order.
    pub fn suggestions(&self, transcript_id: i64) -> Result<Vec<Suggestion>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.id, s.cue_id, c.start_ms, c.end_ms, c.text, s.text, s.reason, s.state FROM suggestions s
             JOIN cues c ON c.id = s.cue_id WHERE s.transcript_id = ?1 ORDER BY c.start_ms, s.id",
        )?;
        let rows = stmt
            .query_map([transcript_id], |r| {
                let state: String = r.get(7)?;
                Ok(Suggestion {
                    id: r.get(0)?,
                    cue_id: r.get(1)?,
                    start_ms: r.get(2)?,
                    end_ms: r.get(3)?,
                    original: r.get(4)?,
                    text: r.get(5)?,
                    reason: r.get(6)?,
                    state: SuggestionState::parse(&state).unwrap_or(SuggestionState::Pending),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Answer these suggestions in one transaction. An id outside this version fails the batch.
    pub fn set_suggestions(&self, transcript_id: i64, ids: &[i64], state: SuggestionState) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut update = tx.prepare("UPDATE suggestions SET state = ?3 WHERE transcript_id = ?1 AND id = ?2")?;
            for id in ids {
                if update.execute(params![transcript_id, id, state.as_str()])? == 0 {
                    return Err(StoreError::NotFound);
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A new version of `transcript_id` with its accepted suggestions in place, put in use.
    /// Returns the new version's id and how many lines changed; `None` when none were accepted.
    pub fn apply_suggestions(&self, transcript_id: i64, label: &str) -> Result<Option<(i64, usize)>> {
        let cues = self.numbered_cues(transcript_id)?;
        let accepted: std::collections::HashMap<i64, String> =
            self.suggestions(transcript_id)?.into_iter().filter(|s| s.state == SuggestionState::Accepted).map(|s| (s.cue_id, s.text)).collect();
        if accepted.is_empty() {
            return Ok(None);
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (recording_id, model): (i64, String) = tx
            .query_row("SELECT recording_id, model FROM transcripts WHERE id = ?1", [transcript_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or(StoreError::NotFound)?;
        let mut changed = 0;
        let fixed: Vec<Cue> = cues
            .into_iter()
            .map(|n| match accepted.get(&n.id) {
                Some(text) => {
                    changed += 1;
                    Cue { text: text.clone(), ..n.cue }
                }
                None => n.cue,
            })
            .collect();
        let done = fixed.iter().map(|c| c.end_ms).max().unwrap_or(0);
        tx.execute(
            "INSERT INTO transcripts (recording_id, source, label, model, created_at, done_ms, complete) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![recording_id, TranscriptSource::Proofread.as_str(), label, model, now_ms(), done],
        )?;
        let id = tx.last_insert_rowid();
        insert_cues(&tx, id, &fixed)?;
        tx.execute("UPDATE recordings SET current_transcript_id = ?2 WHERE id = ?1", [recording_id, id])?;
        tx.commit()?;
        Ok(Some((id, changed)))
    }
}
