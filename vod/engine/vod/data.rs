//! Subtitles and chat logs in the work database. A recording is matched by its file identity, so
//! the work follows a moved or renamed file and is shared by every project that uses it.
//!
//! [`super::read`] joins this with the candidates on the project: the subtitle version in use and
//! the chat log come from here. Data earlier versions kept in the project (the v1 JSON) moves in
//! the first time a recording is read, and leaves the project at its next save.

use super::{Chat, Cue, Review};
use crate::Session;
use filmcraft_project::{ItemId, MediaRef};
use std::io::{Read, Seek, SeekFrom};
use vod_store::{ChatEvent, ChatKind, Store, TranscriptSource};

/// How much of each end of a file its identity reads.
const SAMPLE: u64 = 1024 * 1024;

pub(crate) fn fnv(bytes: &[u8], mut hash: u64) -> u64 {
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

/// A file's identity: its size and a fingerprint of its first and last megabyte. A file that
/// cannot be read is known by its path.
fn identity(path: &str) -> String {
    let read = || -> std::io::Result<String> {
        let mut f = std::fs::File::open(path)?;
        let size = f.metadata()?.len();
        let mut buf = vec![0; usize::try_from(SAMPLE.min(size)).unwrap_or(0)];
        f.read_exact(&mut buf)?;
        let mut hash = fnv(&buf, FNV_START);
        if size > SAMPLE {
            let tail = SAMPLE.min(size - SAMPLE);
            f.seek(SeekFrom::End(-i64::try_from(tail).unwrap_or(0)))?;
            buf.resize(usize::try_from(tail).unwrap_or(0), 0);
            f.read_exact(&mut buf)?;
            hash = fnv(&buf, hash);
        }
        Ok(format!("file:{size}:{hash:016x}"))
    };
    read().unwrap_or_else(|_| format!("path:{path}"))
}

/// The database and the recording row of `item` (a root media item from a file).
pub(crate) fn recording(s: &Session, item: ItemId) -> Option<(std::sync::Arc<Store>, i64)> {
    let db = s.vod_db().ok()?;
    let entry = s.project.item(item)?;
    let media = entry.as_media()?;
    let MediaRef::File { path } = &media.media else { return None };
    let cached = s.vod_recordings.lock().unwrap_or_else(|e| e.into_inner()).get(path).copied();
    if let Some(id) = cached {
        return Some((db, id));
    }
    let duration_ms = media.duration().to_units_floor(1000);
    let id = match db.remember_recording(&identity(path), &entry.name, duration_ms, path) {
        Ok(r) => r.id,
        Err(e) => {
            log::warn!("recording not registered in the work database: {e}");
            return None;
        }
    };
    s.vod_recordings.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), id);
    Some((db, id))
}

fn cue(c: &Cue) -> vod_store::Cue {
    vod_store::Cue { start_ms: c.start_ms, end_ms: c.end_ms, text: c.text.clone(), speaker: c.speaker.clone(), emotion: None, event: None }
}

fn kind_name(kind: ChatKind) -> &'static str {
    match kind {
        ChatKind::Message => "d",
        ChatKind::SuperChat => "sc",
        ChatKind::Gift => "gift",
        ChatKind::Membership => "guard",
    }
}

pub(crate) fn chat_kind(name: &str) -> ChatKind {
    match name {
        "sc" => ChatKind::SuperChat,
        "gift" => ChatKind::Gift,
        "guard" => ChatKind::Membership,
        _ => ChatKind::Message,
    }
}

/// A stable sender key: the numeric uid, else a hash of the name; 0 when anonymous.
pub(crate) fn user_key(user: &str) -> i64 {
    match user.parse::<i64>() {
        Ok(uid) => uid,
        Err(_) if user.is_empty() => 0,
        Err(_) => i64::from_ne_bytes(fnv(user.as_bytes(), FNV_START).to_ne_bytes()) & i64::MAX,
    }
}

pub(crate) fn event(c: &Chat) -> ChatEvent {
    ChatEvent {
        id: 0,
        raw_ms: c.raw_ms,
        kind: chat_kind(&c.kind),
        user_key: user_key(&c.user),
        user_name: c.user_name.clone(),
        text: c.text.clone(),
        price: c.price,
    }
}

/// What the review shows of the database: the subtitle version in use and the chat log (moving
/// v1 data in first). Which parts came from the database is returned, so a save leaves them out
/// of the project.
pub(crate) fn load(s: &Session, item: ItemId, review: &mut Review) -> Held {
    let Some((db, rec)) = recording(s, item) else { return Held::default() };
    let mut held = Held::default();
    let current = db.recording(rec).ok().and_then(|r| r.current_transcript_id);
    let current = match current {
        Some(id) => Some(id),
        None if !review.cues.is_empty() => {
            let cues: Vec<_> = review.cues.iter().map(cue).collect();
            db.add_transcript(rec, TranscriptSource::Imported, "Earlier subtitles", "", &cues, true).ok()
        }
        None => None,
    };
    if let Some(cues) = current.and_then(|id| db.cues(id).ok()) {
        review.cues = cues
            .into_iter()
            .enumerate()
            .map(|(i, c)| Cue { id: i as u64 + 1, start_ms: c.start_ms, end_ms: c.end_ms, text: c.text, speaker: c.speaker })
            .collect();
        held.cues = true;
    }
    let source = match db.danmaku_source(rec).ok().flatten() {
        Some(source) => Some(source),
        None if !review.chat.is_empty() => {
            let events: Vec<_> = review.chat.iter().map(event).collect();
            db.replace_danmaku(rec, "earlier-project", "", &events).ok()
        }
        None => None,
    };
    if let Some(source) = source
        && let Ok(events) = db.danmaku(rec, 0, i64::MAX, false)
    {
        review.chat = events
            .into_iter()
            .map(|e| Chat {
                raw_ms: e.raw_ms.saturating_add(source.offset_ms),
                user: if e.user_key == 0 { String::new() } else { e.user_key.to_string() },
                user_name: e.user_name,
                text: e.text,
                kind: kind_name(e.kind).into(),
                price: e.price,
            })
            .collect();
        held.chat = true;
    }
    held
}

/// Which parts of a review the database holds.
#[derive(Clone, Copy, Default)]
pub(crate) struct Held {
    pub cues: bool,
    pub chat: bool,
}

/// [`Held`] without reading the data.
pub(crate) fn holds(s: &Session, item: ItemId) -> Held {
    let Some((db, rec)) = recording(s, item) else { return Held::default() };
    Held { cues: db.recording(rec).ok().and_then(|r| r.current_transcript_id).is_some(), chat: db.danmaku_source(rec).ok().flatten().is_some() }
}

/// Save `cues` as a new subtitle version: (its id, whether it is in use). It is put in use only
/// when the recording had no subtitles; otherwise the user switches to it. `None`
/// when there is no database (the caller keeps them on the project instead).
pub(crate) fn add_version(
    s: &mut Session,
    item: ItemId,
    source: TranscriptSource,
    label: &str,
    model: &str,
    cues: &[Cue],
) -> Option<Result<(i64, bool), String>> {
    let (db, rec) = recording(s, item)?;
    let cues: Vec<_> = cues.iter().map(cue).collect();
    let result = db.add_transcript(rec, source, label, model, &cues, true).and_then(|id| Ok((id, db.recording(rec)?.current_transcript_id == Some(id))));
    s.vod_epoch += 1;
    Some(result.map_err(|e| e.to_string()))
}

/// Replace the recording's chat log. `None` without a database.
pub(crate) fn replace_chat(s: &mut Session, item: ItemId, digest: &str, path: &str, chat: &[Chat]) -> Option<Result<vod_store::DanmakuSource, String>> {
    let (db, rec) = recording(s, item)?;
    let events: Vec<_> = chat.iter().map(event).collect();
    let result = db.replace_danmaku(rec, digest, path, &events);
    s.vod_epoch += 1;
    Some(result.map_err(|e| e.to_string()))
}

/// `vod.transcripts {item?}`: the recording's subtitle versions, newest first, and the one in use.
pub(super) fn versions(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    let item = super::target(s, p)?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad("vod.transcripts", "this recording has no work database entry"))?;
    let current = db.recording(rec).map_err(|e| crate::commands::bad("vod.transcripts", e.to_string()))?.current_transcript_id;
    let list = db.transcripts(rec).map_err(|e| crate::commands::bad("vod.transcripts", e.to_string()))?;
    let versions: Vec<_> = list
        .iter()
        .map(|t| {
            serde_json::json!({
                "id": t.id,
                "source": t.source.as_str(),
                "label": t.label,
                "model": t.model,
                "createdAt": t.created_at,
                "doneMs": t.done_ms,
                "complete": t.complete,
                "current": Some(t.id) == current,
            })
        })
        .collect();
    Ok(serde_json::json!({"item": item.0, "versions": versions}))
}

/// `vod.transcript.use {item?, id}`: put a subtitle version in use.
pub(super) fn use_version(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    let item = super::target(s, p)?;
    let id = p["id"].as_i64().ok_or_else(|| crate::commands::bad("vod.transcript.use", "need version `id`"))?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad("vod.transcript.use", "this recording has no work database entry"))?;
    db.set_current_transcript(rec, id).map_err(|e| crate::commands::bad("vod.transcript.use", e.to_string()))?;
    s.vod_epoch += 1;
    Ok(serde_json::json!({"item": item.0, "current": id}))
}

/// `vod.transcript.delete {item?, id}`: remove a subtitle version; the newest other one takes over.
pub(super) fn delete_version(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    let item = super::target(s, p)?;
    let id = p["id"].as_i64().ok_or_else(|| crate::commands::bad("vod.transcript.delete", "need version `id`"))?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad("vod.transcript.delete", "this recording has no work database entry"))?;
    if !db.transcripts(rec).is_ok_and(|list| list.iter().any(|t| t.id == id)) {
        return Err(crate::commands::bad("vod.transcript.delete", "version not found in this recording"));
    }
    db.delete_transcript(id).map_err(|e| crate::commands::bad("vod.transcript.delete", e.to_string()))?;
    s.vod_epoch += 1;
    Ok(serde_json::json!({"item": item.0, "deleted": id}))
}

/// `vod.danmaku.offset {item?, ms}`: calibrate the chat log: media time = log time + `ms`.
pub(super) fn offset(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    let item = super::target(s, p)?;
    let ms = p["ms"].as_i64().filter(|ms| ms.abs() <= 24 * 3600 * 1000).ok_or_else(|| crate::commands::bad("vod.danmaku.offset", "need `ms` within a day"))?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad("vod.danmaku.offset", "this recording has no work database entry"))?;
    db.set_danmaku_offset(rec, ms).map_err(|e| crate::commands::bad("vod.danmaku.offset", e.to_string()))?;
    s.vod_epoch += 1;
    Ok(serde_json::json!({"item": item.0, "offsetMs": ms}))
}
