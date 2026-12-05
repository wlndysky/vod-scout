//! A recording's chat log: messages, Super Chats, gifts and memberships, with ten-second activity
//! buckets summed at import so the overview never scans every message.
//!
//! Times are stored as the log has them (`raw_ms`); media time is `raw_ms + offset_ms`, where the
//! offset is the calibration between the log and the recording.

use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

use crate::{Result, Store};

/// Bucket width of [`Store::danmaku_buckets`].
pub const BUCKET_MS: i64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChatKind {
    Message,
    SuperChat,
    Gift,
    Membership,
}

impl ChatKind {
    fn code(self) -> i64 {
        match self {
            ChatKind::Message => 0,
            ChatKind::SuperChat => 1,
            ChatKind::Gift => 2,
            ChatKind::Membership => 3,
        }
    }
    fn from_code(code: i64) -> ChatKind {
        match code {
            1 => ChatKind::SuperChat,
            2 => ChatKind::Gift,
            3 => ChatKind::Membership,
            _ => ChatKind::Message,
        }
    }
    /// Paid thanks-worthy events.
    pub fn is_paid(self) -> bool {
        matches!(self, ChatKind::SuperChat | ChatKind::Membership)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatEvent {
    pub id: i64,
    /// Time in the log, milliseconds.
    pub raw_ms: i64,
    pub kind: ChatKind,
    /// A stable sender id (uid or a hash of the name); 0 when anonymous.
    pub user_key: i64,
    pub user_name: String,
    pub text: String,
    /// Yuan, for Super Chats, gifts and memberships.
    pub price: i64,
}

/// Where a recording's chat log came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanmakuSource {
    pub digest: String,
    pub path: String,
    pub offset_ms: i64,
    pub events: i64,
    pub super_chats: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    /// Start of the bucket in log time: `bucket * BUCKET_MS`.
    pub bucket: i64,
    pub events: i64,
    pub users: i64,
    pub super_chats: i64,
}

impl Store {
    /// Replace the recording's chat log (one log per recording). Events need not be sorted.
    pub fn replace_danmaku(&self, recording_id: i64, digest: &str, path: &str, events: &[ChatEvent]) -> Result<DanmakuSource> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // calibration survives re-importing the same data set
        let offset: i64 = tx
            .query_row("SELECT offset_ms FROM danmaku_sources WHERE recording_id = ?1 AND digest = ?2", params![recording_id, digest], |r| r.get(0))
            .optional()?
            .unwrap_or(0);
        tx.execute("DELETE FROM danmaku WHERE recording_id = ?1", [recording_id])?;
        tx.execute("DELETE FROM danmaku_buckets WHERE recording_id = ?1", [recording_id])?;
        let mut buckets: BTreeMap<i64, (i64, BTreeSet<i64>, i64)> = BTreeMap::new();
        let mut super_chats = 0;
        {
            let mut stmt =
                tx.prepare("INSERT INTO danmaku (recording_id, raw_ms, kind, user_key, user_name, text, price) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            for e in events {
                let raw_ms = e.raw_ms.max(0);
                stmt.execute(params![recording_id, raw_ms, e.kind.code(), e.user_key, e.user_name, e.text, e.price])?;
                let b = buckets.entry(raw_ms / BUCKET_MS).or_default();
                b.0 += 1;
                if e.user_key != 0 {
                    b.1.insert(e.user_key);
                }
                if e.kind == ChatKind::SuperChat {
                    b.2 += 1;
                    super_chats += 1;
                }
            }
            let mut stmt = tx.prepare("INSERT INTO danmaku_buckets (recording_id, bucket, events, users, super_chats) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for (bucket, (events, users, sc)) in &buckets {
                stmt.execute(params![recording_id, bucket, events, i64::try_from(users.len()).unwrap_or(i64::MAX), sc])?;
            }
        }
        let count = i64::try_from(events.len()).unwrap_or(i64::MAX);
        tx.execute(
            "INSERT INTO danmaku_sources (recording_id, digest, path, offset_ms, events, super_chats) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (recording_id) DO UPDATE SET digest = excluded.digest, path = excluded.path, offset_ms = excluded.offset_ms,
                 events = excluded.events, super_chats = excluded.super_chats",
            params![recording_id, digest, path, offset, count, super_chats],
        )?;
        tx.commit()?;
        Ok(DanmakuSource { digest: digest.into(), path: path.into(), offset_ms: offset, events: count, super_chats })
    }

    pub fn danmaku_source(&self, recording_id: i64) -> Result<Option<DanmakuSource>> {
        Ok(self
            .conn()
            .query_row("SELECT digest, path, offset_ms, events, super_chats FROM danmaku_sources WHERE recording_id = ?1", [recording_id], |r| {
                Ok(DanmakuSource { digest: r.get(0)?, path: r.get(1)?, offset_ms: r.get(2)?, events: r.get(3)?, super_chats: r.get(4)? })
            })
            .optional()?)
    }

    /// Calibrate the chat log against the recording: media time = log time + `offset_ms`.
    pub fn set_danmaku_offset(&self, recording_id: i64, offset_ms: i64) -> Result<()> {
        self.conn().execute("UPDATE danmaku_sources SET offset_ms = ?2 WHERE recording_id = ?1", params![recording_id, offset_ms])?;
        Ok(())
    }

    /// Events with `from_ms <= raw_ms < to_ms` (log time), in time order; `paid_only` keeps
    /// Super Chats and memberships.
    pub fn danmaku(&self, recording_id: i64, from_ms: i64, to_ms: i64, paid_only: bool) -> Result<Vec<ChatEvent>> {
        let conn = self.conn();
        let sql = if paid_only {
            "SELECT id, raw_ms, kind, user_key, user_name, text, price FROM danmaku WHERE recording_id = ?1 AND raw_ms >= ?2 AND raw_ms < ?3 AND kind IN (1, 3) ORDER BY raw_ms, id"
        } else {
            "SELECT id, raw_ms, kind, user_key, user_name, text, price FROM danmaku WHERE recording_id = ?1 AND raw_ms >= ?2 AND raw_ms < ?3 ORDER BY raw_ms, id"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params![recording_id, from_ms, to_ms], |r| {
                Ok(ChatEvent {
                    id: r.get(0)?,
                    raw_ms: r.get(1)?,
                    kind: ChatKind::from_code(r.get(2)?),
                    user_key: r.get(3)?,
                    user_name: r.get(4)?,
                    text: r.get(5)?,
                    price: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Super Chats and memberships, and gifts worth at least `min_gift` yuan, in time order (log time).
    pub fn danmaku_paid(&self, recording_id: i64, min_gift: i64) -> Result<Vec<ChatEvent>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, raw_ms, kind, user_key, user_name, text, price FROM danmaku
             WHERE recording_id = ?1 AND (kind IN (1, 3) OR (kind = 2 AND price >= ?2)) ORDER BY raw_ms, id",
        )?;
        let rows = stmt
            .query_map(params![recording_id, min_gift], |r| {
                Ok(ChatEvent {
                    id: r.get(0)?,
                    raw_ms: r.get(1)?,
                    kind: ChatKind::from_code(r.get(2)?),
                    user_key: r.get(3)?,
                    user_name: r.get(4)?,
                    text: r.get(5)?,
                    price: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Ten-second activity buckets, in time order.
    pub fn danmaku_buckets(&self, recording_id: i64) -> Result<Vec<Bucket>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT bucket, events, users, super_chats FROM danmaku_buckets WHERE recording_id = ?1 ORDER BY bucket")?;
        let rows = stmt
            .query_map([recording_id], |r| Ok(Bucket { bucket: r.get(0)?, events: r.get(1)?, users: r.get(2)?, super_chats: r.get(3)? }))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}
