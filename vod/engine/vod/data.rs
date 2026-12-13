//! Subtitles and chat logs in the work database. A recording is matched by its file identity, so
//! the work follows a moved or renamed file and is shared by every project that uses it.
//!
//! [`super::read`] joins this with the candidates on the project. A full review read can move
//! earlier inline subtitle and chat data into the database; candidate-only operations do not
//! open it or remove the inline data.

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(windows)]
    created: u64,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

impl FileStamp {
    fn new(meta: &std::fs::Metadata) -> Option<Self> {
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
            #[cfg(windows)]
            created: meta.creation_time(),
            #[cfg(unix)]
            inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }

    fn at(path: &str) -> Option<Self> {
        Self::new(&std::fs::metadata(path).ok()?)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SourceFile {
    path: String,
    stamp: FileStamp,
    pub(super) identity: String,
}

impl SourceFile {
    pub(super) fn unchanged(&self) -> bool {
        FileStamp::at(&self.path) == Some(self.stamp)
    }

    pub(super) fn generation(&self) -> impl serde::Serialize + '_ {
        &self.stamp
    }
}

#[derive(Default)]
pub(crate) struct RecordingCache(std::sync::Mutex<std::collections::HashMap<String, (FileStamp, i64)>>);

fn media_path(s: &Session, item: ItemId) -> Option<String> {
    let media = s.project.item(item)?.as_media()?;
    let MediaRef::File { path } = &media.media else { return None };
    s.media.follow(path).ok()
}

/// A file's work-library identity. Verify the opened file and the path still describe the same
/// generation after sampling, before assigning subtitles to that generation.
fn identify(path: String) -> Option<SourceFile> {
    let mut f = std::fs::File::open(&path).ok()?;
    let stamp = FileStamp::new(&f.metadata().ok()?)?;
    let size = stamp.len;
    let mut buf = vec![0; SAMPLE.min(size) as usize];
    f.read_exact(&mut buf).ok()?;
    let mut hash = fnv(&buf, FNV_START);
    if size > SAMPLE {
        let tail = SAMPLE.min(size - SAMPLE);
        f.seek(SeekFrom::End(-(tail as i64))).ok()?;
        f.read_exact(&mut buf[..tail as usize]).ok()?;
        hash = fnv(&buf[..tail as usize], hash);
    }
    let file = SourceFile { path, stamp, identity: format!("file:{size}:{hash:016x}") };
    file.unchanged().then_some(file)
}

pub(super) fn source_file(s: &Session, item: ItemId) -> Option<SourceFile> {
    identify(media_path(s, item)?)
}

/// The database and the recording row of `item` (a root media item from a file).
pub(crate) fn recording(s: &Session, item: ItemId) -> Option<(std::sync::Arc<Store>, i64)> {
    let db = s.vod_db().ok()?;
    let path = media_path(s, item)?;
    let stamp = FileStamp::at(&path);
    if let Some((cached, id)) = s.vod_recordings.0.lock().unwrap_or_else(|e| e.into_inner()).get(&path).copied()
        && Some(cached) == stamp
    {
        return Some((db, id));
    }
    let id = match stamp {
        Some(_) => register(s, item, &db, &identify(path)?)?.id,
        None => {
            let entry = s.project.item(item)?;
            db.remember_recording(&format!("path:{path}"), &entry.name, entry.duration().to_units_floor(1000), &path).ok()?.id
        }
    };
    Some((db, id))
}

/// A recognition run may publish later, so resolve the original bytes instead of trusting the
/// media pool's path cache. A file replaced at the same path gets a new recording identity.
pub(super) fn verified_recording_source(s: &Session, item: ItemId) -> Option<(std::sync::Arc<Store>, vod_store::Recording, SourceFile)> {
    let file = source_file(s, item)?;
    let db = s.vod_db().ok()?;
    let record = register(s, item, &db, &file)?;
    Some((db, record, file))
}

fn register(s: &Session, item: ItemId, db: &Store, file: &SourceFile) -> Option<vod_store::Recording> {
    let entry = s.project.item(item)?;
    let record = db.remember_recording(&file.identity, &entry.name, entry.duration().to_units_floor(1000), &file.path).ok()?;
    let previous = s.vod_recordings.0.lock().unwrap_or_else(|e| e.into_inner()).insert(file.path.clone(), (file.stamp, record.id));
    if previous.is_some_and(|(stamp, _)| stamp != file.stamp) {
        s.media.remove(item);
    }
    Some(record)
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

pub(super) fn current_version(s: &Session, item: ItemId) -> Option<i64> {
    let (db, recording) = recording(s, item)?;
    db.recording(recording).ok()?.current_transcript_id
}

pub(super) fn version_cues(s: &Session, item: ItemId, version: i64) -> crate::Result<Vec<Cue>> {
    let missing = || crate::commands::bad("vod", "The candidate's subtitle version is unavailable");
    let (db, recording) = recording(s, item).ok_or_else(missing)?;
    let versions = db.transcripts(recording).map_err(|e| crate::commands::bad("vod", e.to_string()))?;
    if !versions.iter().any(|entry| entry.id == version && entry.complete) {
        return Err(missing());
    }
    db.cues(version).map(number_cues).map_err(|e| crate::commands::bad("vod", e.to_string()))
}

fn number_cues(cues: Vec<vod_store::Cue>) -> Vec<Cue> {
    cues.into_iter().enumerate().map(|(i, c)| Cue { id: i as u64 + 1, start_ms: c.start_ms, end_ms: c.end_ms, text: c.text, speaker: c.speaker }).collect()
}

fn migrate_inline_cues(db: &Store, rec: i64, cues: &[Cue]) -> vod_store::Result<()> {
    if !cues.is_empty() {
        let cues: Vec<_> = cues.iter().map(cue).collect();
        db.add_transcript(rec, TranscriptSource::Imported, "Earlier subtitles", "", &cues, true)?;
    }
    Ok(())
}

/// Preserve old project subtitles before adding a database version or starting recognition.
pub(super) fn preserve_inline_cues(s: &Session, item: ItemId, db: &Store, rec: i64) -> Result<(), String> {
    if db.recording(rec).map_err(|e| e.to_string())?.current_transcript_id.is_none() {
        let earlier = super::model::load_inline_cues(&s.project, item).map_err(|e| e.to_string())?;
        migrate_inline_cues(db, rec, &earlier).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// What the review shows of the database: the subtitle version in use and the chat log (moving
/// v1 data in first). Which parts came from the database is returned, so a save leaves them out
/// of the project.
pub(crate) fn load(s: &Session, item: ItemId, review: &mut Review) -> Held {
    let Some((db, rec)) = recording(s, item) else { return Held::default() };
    let mut held = Held::default();
    let current = match db.recording(rec).map(|r| r.current_transcript_id) {
        Ok(Some(id)) => Some(id),
        Ok(None) if !review.cues.is_empty() => migrate_inline_cues(&db, rec, &review.cues).ok().and_then(|()| db.recording(rec).ok()?.current_transcript_id),
        _ => None,
    };
    if let Some(cues) = current.and_then(|id| db.cues(id).ok()) {
        review.cues = number_cues(cues);
        held.cues = true;
    }
    let source = match db.danmaku_source(rec) {
        Ok(Some(source)) => Some(source),
        Ok(None) if !review.chat.is_empty() => {
            let events: Vec<_> = review.chat.iter().map(event).collect();
            db.replace_danmaku(rec, "earlier-project", "", &events).ok()
        }
        _ => None,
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

/// Save `cues` as a new subtitle version: (its id, whether it is in use). Preserve any earlier
/// inline subtitles before importing the first database version. `None` when there is no work
/// database entry (the caller keeps the subtitles on the project instead).
pub(crate) fn add_version(
    s: &mut Session,
    item: ItemId,
    source: TranscriptSource,
    label: &str,
    model: &str,
    cues: &[Cue],
) -> Option<Result<(i64, bool), String>> {
    let (db, rec) = recording(s, item)?;
    let result = (|| {
        preserve_inline_cues(s, item, &db, rec)?;
        let cues: Vec<_> = cues.iter().map(cue).collect();
        let id = db.add_transcript(rec, source, label, model, &cues, true).map_err(|e| e.to_string())?;
        let in_use = db.recording(rec).map_err(|e| e.to_string())?.current_transcript_id == Some(id);
        Ok((id, in_use))
    })();
    s.vod_epoch += 1;
    Some(result)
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
                "hasCues": t.has_cues,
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

/// `vod.transcript.delete {item?, id}`: remove a subtitle version; only a complete version can take over.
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
/// `vod.mode`: whether the recording is reviewed as a group stream, and for how many people.
pub(super) fn mode(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    const CMD: &str = "vod.mode";
    let item = super::target(s, p)?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad(CMD, "this recording has no work database entry"))?;
    let speakers = db.group_speakers(rec).map_err(|e| crate::commands::bad(CMD, e.to_string()))?;
    Ok(mode_reply(item, speakers))
}

/// `vod.mode.set {mode: "single"|"group", speakers: 2..8}`: kept with the recording, not the app.
pub(super) fn set_mode(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    const CMD: &str = "vod.mode.set";
    let item = super::target(s, p)?;
    let speakers = match p["mode"].as_str() {
        Some("single") => 0,
        // an empty count is the default of two people; the store holds it to 2–8
        Some("group") => p["speakers"].as_i64().unwrap_or(2),
        _ => return Err(crate::commands::bad(CMD, "need `mode`: \"single\" or \"group\"")),
    };
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad(CMD, "this recording has no work database entry"))?;
    let speakers = db.set_group_speakers(rec, speakers).map_err(|e| crate::commands::bad(CMD, e.to_string()))?;
    s.vod_epoch += 1;
    Ok(mode_reply(item, speakers))
}

fn mode_reply(item: ItemId, speakers: i64) -> serde_json::Value {
    serde_json::json!({"item": item.0, "mode": if speakers > 0 { "group" } else { "single" }, "speakers": speakers})
}

pub(super) fn offset(s: &mut Session, p: &serde_json::Value) -> crate::Result<serde_json::Value> {
    let item = super::target(s, p)?;
    let ms = p["ms"].as_i64().filter(|ms| ms.abs() <= 24 * 3600 * 1000).ok_or_else(|| crate::commands::bad("vod.danmaku.offset", "need `ms` within a day"))?;
    let (db, rec) = recording(s, item).ok_or_else(|| crate::commands::bad("vod.danmaku.offset", "this recording has no work database entry"))?;
    db.set_danmaku_offset(rec, ms).map_err(|e| crate::commands::bad("vod.danmaku.offset", e.to_string()))?;
    s.vod_epoch += 1;
    Ok(serde_json::json!({"item": item.0, "offsetMs": ms}))
}
