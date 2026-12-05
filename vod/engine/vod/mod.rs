//! VOD review data lives on the root media item in the native project, never in preferences.
//! Times are source ticks; every candidate uses [start, end), unlike the monitor's last-frame Out.
use crate::commands::{CommandSpec, NamedKeys, always, bad};
use crate::{EngineError, Result, Session};
use filmcraft_project::{ItemId, SequenceSettings};
use filmcraft_time::{Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
#[cfg(not(target_arch = "wasm32"))]
mod analysis;
#[cfg(not(target_arch = "wasm32"))]
pub mod asr;
#[cfg(not(target_arch = "wasm32"))]
mod data;
pub mod model;
#[cfg(not(target_arch = "wasm32"))]
mod proofread;
mod review;
#[cfg(not(target_arch = "wasm32"))]
mod signals;
pub use model::{Origin, Status, migrate_v1};

const MAX_TEXT: u64 = 8 * 1024 * 1024;
/// A danmaku log of a long, busy stream runs to tens of megabytes.
const MAX_DANMAKU: u64 = 64 * 1024 * 1024;
const MAX_CANDIDATES: usize = 2000;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub candidates: Vec<Candidate>,
    pub cues: Vec<Cue>,
    pub chat: Vec<Chat>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub id: u64,
    pub start: i64,
    pub end: i64,
    pub title: String,
    pub reason: String,
    pub status: Status,
    /// Alternative titles (earlier versions kept one, as `alt_title`).
    #[serde(alias = "alt_title", deserialize_with = "one_or_many")]
    pub alt_titles: Vec<String>,
    /// The AI's one-sentence reason; `reason` holds its category.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    pub source: Origin,
    pub edited: bool,
    pub start_id: Option<u64>,
    pub end_id: Option<u64>,
    pub reference_ids: Vec<u64>,
    pub score: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_sequence: Option<ItemId>,
}
/// One title or a list of them.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Titles {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Titles::deserialize(d)? {
        Titles::One(t) if t.is_empty() => Vec::new(),
        Titles::One(t) => vec![t],
        Titles::Many(list) => list,
    })
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub id: u64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Chat {
    /// Media time (the log's time plus its calibration).
    pub raw_ms: i64,
    /// A stable sender id; empty when anonymous.
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_name: String,
    pub text: String,
    /// `d` message, `sc` Super Chat, `gift`, `guard` membership.
    pub kind: String,
    /// Yuan, for paid events.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub price: i64,
}
fn is_zero(v: &i64) -> bool {
    *v == 0
}

pub fn root(s: &Session, item: ItemId) -> Result<ItemId> {
    s.project.resolve_media(item).map(|(id, _, _)| id).ok_or_else(|| bad("vod", "select a media source"))
}
/// The review of `item`'s root media: candidates come from its source range markers, the
/// subtitles in use and the chat log from the work database.
pub fn read(s: &Session, item: ItemId) -> Result<Review> {
    let item = root(s, item)?;
    let review = model::load(&s.project, item)?;
    #[cfg(not(target_arch = "wasm32"))]
    let review = {
        let mut review = review;
        data::load(s, item, &mut review);
        review
    };
    Ok(review)
}
/// One undo step: candidates to range markers plus metadata, the rest to the v1 JSON (without
/// what the work database holds). The reply names the newest candidate (the highest marker id) so
/// callers can select what they added.
fn save(s: &mut Session, item: ItemId, review: &Review) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    let review = &{
        let held = data::holds(s, item);
        let mut kept = review.clone();
        if held.cues {
            kept.cues.clear();
        }
        if held.chat {
            kept.chat.clear();
        }
        kept
    };
    s.edit("VOD Review", |p, _| {
        model::store(p, item, review)?;
        let newest = model::load(p, item)?.candidates.last().map(|c| c.id);
        Ok(json!({"item": item.0, "candidates": review.candidates.len(), "newest": newest}))
    })
}
fn target(s: &Session, p: &Value) -> Result<ItemId> {
    let item = p["item"].as_u64().map(ItemId).or(s.state.source_item).ok_or_else(|| bad("vod", "open a source first"))?;
    root(s, item)
}
fn range(s: &Session, item: ItemId, start: i64, end: i64) -> Result<TimeRange> {
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad("vod", "not root media"))?;
    let rate = media.frame_rate();
    if start < 0 || end <= start || Tick(end) > media.duration() {
        return Err(bad("vod", "range must be inside the original source"));
    }
    let a = rate.snap_nearest(Tick(start));
    let b = rate.snap_nearest(Tick(end)).min(media.duration());
    if b <= a {
        return Err(bad("vod", "range is shorter than one source frame"));
    }
    Ok(TimeRange::from_bounds(a, b))
}
fn title(text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 160 || text.chars().any(char::is_control) {
        return Err(bad("vod", "title needs 1–160 printable characters"));
    }
    Ok(text.into())
}
fn add(review: &mut Review, mut candidate: Candidate) -> Result<()> {
    if review.candidates.len() >= MAX_CANDIDATES {
        return Err(bad("vod", "candidate limit reached"));
    }
    // Id 0 means "new": saving gives it a fresh project id for its marker.
    candidate.id = 0;
    review.candidates.push(candidate);
    Ok(())
}
fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    serde_json::to_value(read(s, item)?).map_err(|e| bad("vod.inspect", e.to_string()))
}
/// `vod.candidate`: a new manual candidate; edits go through `vod.candidate.set`.
fn create(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let mut review = read(s, item)?;
    let r = range(
        s,
        item,
        p["start"].as_i64().ok_or_else(|| bad("vod.candidate", "need start ticks"))?,
        p["end"].as_i64().ok_or_else(|| bad("vod.candidate", "need exclusive end ticks"))?,
    )?;
    let name = match p["title"].as_str().filter(|t| !t.trim().is_empty()) {
        Some(text) => title(text)?,
        // A range added from the Source marks is named after what is said there.
        None => review::default_title(&review, r.start),
    };
    add(&mut review, Candidate { start: r.start.0, end: r.end().0, title: name, reason: "Manual".into(), ..Default::default() })?;
    save(s, item, &review)
}

/// Each candidate owns an independent original-media edit. Reopening never places clips again.
/// The short leading gap is intentional: ordinary non-ripple In trims can move before the
/// candidate without crossing timeline zero. Neither these edits nor marks rewrite review bounds.
fn open_edit(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let mut review = read(s, item)?;
    let index = review.candidates.iter().position(|c| Some(c.id) == p["id"].as_u64()).ok_or_else(|| bad("vod.openEdit", "candidate not found"))?;
    let candidate = &review.candidates[index];
    let existing = candidate.edit_sequence.filter(|id| s.project.sequence(*id).is_some());
    let (sequence, created) = if let Some(sequence) = existing {
        (sequence, false)
    } else {
        let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad("vod.openEdit", "source gone"))?;
        let settings = crate::commands::default_seq_settings_for(media);
        let rate = settings.frame_rate;
        let span = range(s, item, candidate.start, candidate.end)?;
        let name = candidate.title.clone();
        // the clip and its subtitles start the sequence: no gap to delete, nothing to fall out of step
        let lines = subtitle_lines(&review.cues, span.start, span.end(), Tick::ZERO, rate);
        let sequence = s.edit_group("Open VOD Candidate Edit", |s| {
            let sequence = s.edit("Candidate Edit Sequence", |project, state| {
                let sequence = project.new_sequence(&name, settings, 1, 1, None);
                state.active_sequence = Some(sequence);
                Ok(sequence)
            })?;
            s.execute("sequence.open", json!({"item":sequence.0}))?;
            s.execute("timeline.place", json!({"item":item.0,"track":"V1","audioTrack":"A1","sourceIn":span.start.0,"duration":span.duration.0,"time":0}))?;
            s.edit_sequence("Candidate Edit Range", |sequence, _, _| {
                sequence.work_area = Some(TimeRange::new(Tick::ZERO, span.duration));
                Ok(())
            })?;
            add_subtitle_track(s, sequence, lines)?;
            review.candidates[index].edit_sequence = Some(sequence);
            save(s, item, &review)?;
            Ok(sequence)
        })?;
        (sequence, true)
    };
    if !created {
        s.execute("sequence.open", json!({"item":sequence.0}))?;
    }
    // Edited sequences may contain several clips, or none: show where the content begins.
    let first = s.project.sequence(sequence).and_then(|q| q.all_tracks().flat_map(|t| &t.items).map(|c| c.start).min()).unwrap_or_default();
    s.set_playhead(first);
    Ok(json!({"sequence":sequence.0,"created":created,"playhead":first.0,"timelineOnly":true}))
}
/// A subtitle line as it is shown: trimmed, without the comma, full stop or similar the recogniser
/// left at its end (a question or exclamation mark stays).
pub fn shown_text(text: &str) -> &str {
    text.trim().trim_end_matches(['，', ',', '、', '；', ';', '：', ':', '。', '.']).trim_end()
}
/// A caption line: sequence start, duration, text, speaker.
type Line = (Tick, Tick, String, Option<String>);

/// The cues between source times `from` and `to`, cut to that range and moved so `from` lands at
/// sequence time `at`, on the sequence's frames.
fn subtitle_lines(cues: &[Cue], from: Tick, to: Tick, at: Tick, rate: filmcraft_time::FrameRate) -> Vec<Line> {
    let first = cues.partition_point(|c| Tick::from_units(c.end_ms, 1000) <= from);
    let mut out: Vec<Line> = Vec::new();
    for c in &cues[first..] {
        let start = Tick::from_units(c.start_ms, 1000).max(from);
        if start >= to {
            break;
        }
        let end = Tick::from_units(c.end_ms, 1000).min(to);
        let start = rate.snap(at + (start - from));
        let end = rate.snap(at + (end - from));
        if end <= start || shown_text(&c.text).is_empty() {
            continue;
        }
        // a line never runs into the next one
        if let Some(last) = out.last_mut()
            && last.0 + last.1 > start
        {
            last.1 = start - last.0;
            if last.1 <= Tick::ZERO {
                out.pop();
            }
        }
        out.push((start, end - start, shown_text(&c.text).to_string(), c.speaker.clone()));
    }
    out
}

/// The lines as a new subtitle track on `sequence`, in one undo step. Nothing happens without lines.
/// Chinese sans faces for subtitle tracks, best first. Inter, the caption default, has no hanzi, so
/// each character would fall back on its own and a line would mix faces and sizes.
const CHINESE_FACES: &[&str] =
    &["Microsoft YaHei", "PingFang SC", "Noto Sans SC", "Noto Sans CJK SC", "Source Han Sans SC", "Source Han Sans CN", "DengXian", "SimHei"];

/// The installed Chinese face subtitle tracks use, and its boldest usual style.
fn chinese_caption_font() -> Option<(String, String)> {
    let families = filmcraft_text::fonts::picker_families();
    let (family, styles) = CHINESE_FACES.iter().find_map(|want| families.iter().find(|(f, _)| f.eq_ignore_ascii_case(want)))?;
    let style = ["Bold", "SemiBold", "Medium", "Regular"]
        .iter()
        .find_map(|want| styles.iter().find(|s| s.eq_ignore_ascii_case(want)))
        .or_else(|| styles.first())
        .cloned()
        .unwrap_or_default();
    Some((family.clone(), style))
}

fn add_subtitle_track(s: &mut Session, sequence: ItemId, lines: Vec<Line>) -> Result<usize> {
    if lines.is_empty() {
        return Ok(0);
    }
    let n = lines.len();
    let font = chinese_caption_font();
    s.edit("Add Subtitles", |project, _| {
        let id = filmcraft_project::TrackId(project.alloc_id());
        let mut track = filmcraft_project::CaptionTrack::new(id, "Subtitles".to_string(), filmcraft_project::CaptionFormat::Subtitle);
        track.language = "zh".into();
        if let Some((family, style)) = font {
            track.style.font = family;
            track.style.font_style = style;
        }
        track.captions = lines
            .into_iter()
            .map(|(start, duration, text, speaker)| filmcraft_project::Caption {
                id: filmcraft_project::ClipId(project.alloc_id()),
                start,
                duration,
                text,
                speaker,
                cue_id: None,
                settings: String::new(),
            })
            .collect();
        track.sort();
        let q = project.sequence_mut(sequence).ok_or(EngineError::NoSequence)?;
        q.caption_tracks.insert(0, track);
        q.check().map_err(EngineError::Other)?;
        Ok(())
    })?;
    Ok(n)
}

/// `vod.openWhole {item?}`: a new sequence with the whole recording and its subtitles as a
/// caption track.
fn open_whole(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.openWhole";
    let item = target(s, p)?;
    let review = read(s, item)?;
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad(CMD, "source gone"))?;
    let duration = media.duration();
    let name = s.project.item(item).map(|i| i.name.clone()).unwrap_or_default();
    let settings = crate::commands::default_seq_settings_for(media);
    let lines = subtitle_lines(&review.cues, Tick::ZERO, duration, Tick::ZERO, settings.frame_rate);
    let (sequence, captions) = s.edit_group("Open Whole Recording", |s| {
        let sequence = s.edit("Whole Recording Sequence", |project, state| {
            let sequence = project.new_sequence(&name, settings, 1, 1, None);
            state.active_sequence = Some(sequence);
            Ok(sequence)
        })?;
        s.execute("sequence.open", json!({"item":sequence.0}))?;
        s.execute("timeline.place", json!({"item":item.0,"track":"V1","audioTrack":"A1","sourceIn":0,"duration":duration.0,"time":0}))?;
        let captions = add_subtitle_track(s, sequence, lines)?;
        Ok((sequence, captions))
    })?;
    s.set_playhead(Tick::ZERO);
    Ok(json!({"sequence": sequence.0, "captions": captions}))
}
/// `vod.attachments {item?}`: subtitles (`.srt`, `.vtt`) and a danmaku log (`.xml`) saved beside
/// the recording under the same name, as recorders write them, imported when the recording has
/// none yet. A file that cannot be read is skipped and named in `skipped`.
fn attachments(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let Some(filmcraft_project::MediaRef::File { path }) = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.media.clone()) else {
        return Ok(json!({"item": item.0, "subtitles": null, "danmaku": null, "skipped": []}));
    };
    let path = std::path::PathBuf::from(path);
    let beside = |ext: &str| Some(path.with_extension(ext).to_string_lossy().into_owned()).filter(|p| s.services.file_size(p).is_ok());
    let (subtitle_file, danmaku_file) = (beside("srt").or_else(|| beside("vtt")), beside("xml"));
    #[cfg(not(target_arch = "wasm32"))]
    let held = data::holds(s, item);
    #[cfg(target_arch = "wasm32")]
    let held = {
        let review = read(s, item)?;
        (!review.cues.is_empty(), !review.chat.is_empty())
    };
    #[cfg(not(target_arch = "wasm32"))]
    let held = (held.cues, held.chat);
    let (mut found_subtitles, mut found_danmaku, mut skipped) = (Value::Null, Value::Null, Vec::new());
    if !held.0
        && let Some(file) = subtitle_file
    {
        match subtitles(s, &json!({"item": item.0, "path": file})) {
            Ok(_) => found_subtitles = json!(file),
            Err(e) => skipped.push(json!({"path": file, "error": e.to_string()})),
        }
    }
    if !held.1
        && let Some(file) = danmaku_file
    {
        match danmaku(s, &json!({"item": item.0, "path": file})) {
            Ok(_) => found_danmaku = json!(file),
            Err(e) => skipped.push(json!({"path": file, "error": e.to_string()})),
        }
    }
    // the danmaku import looks for highlights itself
    #[cfg(not(target_arch = "wasm32"))]
    if found_danmaku.is_null() && !found_subtitles.is_null() {
        signals::refresh(s, item);
    }
    Ok(json!({"item": item.0, "subtitles": found_subtitles, "danmaku": found_danmaku, "skipped": skipped}))
}
fn subtitles(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let path = p["path"].as_str().ok_or_else(|| bad("vod.subtitles", "need SRT/VTT path"))?;
    let bytes = s.services.read_file_bounded(path, MAX_TEXT).map_err(|e| EngineError::Other(e.to_string()))?;
    let format = crate::captions::detect(path, &bytes)
        .filter(|f| matches!(f, filmcraft_captions::Format::Srt | filmcraft_captions::Format::WebVtt))
        .ok_or_else(|| bad("vod.subtitles", "choose SRT or WebVTT"))?;
    let doc = filmcraft_captions::parse(&bytes, format).map_err(|e| bad("vod.subtitles", e.to_string()))?;
    let mut cues: Vec<Cue> = doc
        .cues
        .into_iter()
        .map(|c| Cue { id: 0, start_ms: Tick(c.start.0).to_units_floor(1000), end_ms: Tick(c.end.0).to_units_floor(1000), text: c.text, speaker: c.speaker })
        .collect();
    normalize_cues(s, item, &mut cues);
    let label = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    put_cues(s, item, "vod.subtitles", cues, &label, vod_source(true))
}
#[cfg(not(target_arch = "wasm32"))]
type VersionSource = vod_store::TranscriptSource;
#[cfg(target_arch = "wasm32")]
type VersionSource = ();
#[cfg(not(target_arch = "wasm32"))]
fn vod_source(imported: bool) -> VersionSource {
    if imported { vod_store::TranscriptSource::Imported } else { vod_store::TranscriptSource::Recognized }
}
#[cfg(target_arch = "wasm32")]
fn vod_source(_: bool) -> VersionSource {}
/// New subtitles become a new version in the work database (in use when the recording had none);
/// without one they replace the project's copy.
fn put_cues(s: &mut Session, item: ItemId, cmd: &str, cues: Vec<Cue>, label: &str, source: VersionSource) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(result) = data::add_version(s, item, source, label, "", &cues) {
        let (version, in_use) = result.map_err(|e| bad(cmd, e))?;
        if !in_use {
            s.toast("Saved as a new subtitle version; switch to it in Subtitle Version");
        }
        return Ok(json!({"item": item.0, "version": version, "inUse": in_use, "cues": cues.len()}));
    }
    let _ = (cmd, label, source);
    let mut review = read(s, item)?;
    review.cues = cues;
    save(s, item, &review)
}
fn transcript(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let tx = s.project.transcripts.get(&item).ok_or_else(|| bad("vod.transcript", "Transcribe this source in the native Text panel first"))?;
    let mut review = Review::default();
    for w in &tx.words {
        let speaker = w.speaker.and_then(|i| tx.speakers.get(i as usize)).map(|s| s.name.as_str());
        let a = w.start.to_units_floor(1000);
        let b = w.end.to_units_floor(1000);
        if let Some(c) = review
            .cues
            .last_mut()
            .filter(|c| c.speaker.as_deref() == speaker && b.saturating_sub(c.start_ms) <= 6000 && a.saturating_sub(c.end_ms) < 700 && c.text.len() < 320)
        {
            c.text.push(' ');
            c.text.push_str(&w.text);
            c.end_ms = b.max(c.end_ms);
        } else {
            review.cues.push(Cue { id: 0, start_ms: a, end_ms: b, text: w.text.clone(), speaker: speaker.map(str::to_owned) });
        }
    }
    normalize_cues(s, item, &mut review.cues);
    put_cues(s, item, "vod.transcript", review.cues, "Text panel transcript", vod_source(false))
}
fn normalize_cues(s: &Session, item: ItemId, cues: &mut Vec<Cue>) {
    let duration = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.duration().to_units_floor(1000)).unwrap_or(0);
    cues.retain_mut(|c| {
        c.start_ms = c.start_ms.max(0);
        c.end_ms = c.end_ms.min(duration);
        c.end_ms > c.start_ms && !c.text.trim().is_empty()
    });
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    for (i, c) in cues.iter_mut().enumerate() {
        c.id = i as u64 + 1;
    }
}
pub struct PendingAnalysis {
    job: u64,
    item: ItemId,
    epoch: u64,
    cues: Vec<Cue>,
    /// Candidates checked and waiting to be added; the job adds them as each part comes back.
    found: std::sync::Arc<std::sync::Mutex<Vec<Candidate>>>,
    /// How many this run added so far.
    added: usize,
    /// The first problem adding them (reported when the run ends; later parts still try).
    error: Option<String>,
    result: std::sync::Arc<std::sync::Mutex<Option<std::result::Result<(), String>>>>,
}

/// Add the analysis's newly checked candidates to the review (the ones not overlapping what is
/// there). Nothing is added once the project or the transcript changed under the run.
#[cfg(not(target_arch = "wasm32"))]
fn take_found(s: &mut Session, i: usize) -> std::result::Result<usize, String> {
    let pending = &s.vod_jobs[i];
    let found = std::mem::take(&mut *pending.found.lock().unwrap_or_else(|e| e.into_inner()));
    if found.is_empty() {
        return Ok(0);
    }
    if pending.epoch != s.document_epoch {
        return Err("Project changed; discarded analysis".into());
    }
    let item = pending.item;
    let mut review = read(s, item).map_err(|e| e.to_string())?;
    if review.cues != s.vod_jobs[i].cues {
        return Err("Transcript changed; discarded analysis".into());
    }
    // A local signal the AI's clip covers gives way to it (the clip is the better candidate: whole,
    // titled, with a reason), and so does an AI clip of another part that scored lower; never one
    // the user already reviewed or edited. Anything else the clip overlaps keeps its place and the
    // clip is left out.
    let replaceable = |old: &Candidate, new: &Candidate| {
        let local = matches!(old.source, Origin::Thanks | Origin::Danmaku | Origin::Reaction);
        let weaker_ai = old.source == Origin::Ai && old.score < new.score;
        (local || weaker_ai) && old.status == Status::Pending && !old.edited && old.edit_sequence.is_none()
    };
    let mut count = 0;
    let mut gone = 0;
    let mut changed = false;
    for mut c in found {
        let Ok(r) = range(s, item, c.start, c.end) else { continue };
        c.start = r.start.0;
        c.end = r.end().0;
        let hit: Vec<u64> = review.candidates.iter().filter(|old| analysis::overlaps(&c, old)).map(|old| old.id).collect();
        if review.candidates.iter().any(|old| hit.contains(&old.id) && !replaceable(old, &c)) {
            continue;
        }
        // an AI clip given way to was counted when it came in (in this batch or an earlier one)
        gone += review.candidates.iter().filter(|old| hit.contains(&old.id) && old.source == Origin::Ai).count();
        review.candidates.retain(|old| !hit.contains(&old.id));
        changed |= !hit.is_empty();
        if add(&mut review, c).is_err() {
            break;
        }
        count += 1;
    }
    if count > 0 || changed {
        save(s, item, &review).map_err(|e| e.to_string())?;
        s.vod_epoch += 1;
    }
    s.vod_jobs[i].added = (s.vod_jobs[i].added + count).saturating_sub(gone);
    Ok(count)
}
/// The active analysis for this original source in the current document, if any.
pub fn analysis_job(s: &Session, item: ItemId) -> Option<u64> {
    s.vod_jobs.iter().find(|job| job.item == item && job.epoch == s.document_epoch).map(|job| job.job)
}
pub struct PendingExport {
    queue: u64,
    path: std::path::PathBuf,
    /// The clip's `.txt`: title, alternative title, why it was picked, where it is in the recording.
    notes: String,
    subtitles: Vec<u8>,
}

/// A candidate's edit sequence when it still has something in it: the sequence, where its content
/// starts and ends, and its first caption track as subtitles from that start.
fn refined(s: &Session, c: &Candidate) -> Option<(ItemId, Tick, Tick, Option<filmcraft_captions::Document>)> {
    let id = c.edit_sequence?;
    let q = s.project.sequence(id)?;
    let first = q.all_tracks().flat_map(|t| &t.items).map(|i| i.start).min()?;
    let end = q.duration();
    (end > first).then(|| (id, first, end, q.caption_tracks.first().map(|t| filmcraft_captions::document_from_track(t, first))))
}

/// Source time as `h:mm:ss`.
fn clock(t: Tick) -> String {
    let s = t.to_units_floor(1).max(0);
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// What goes into a clip's `.txt`, for writing the post.
fn notes(c: &Candidate) -> String {
    let mut out = c.title.clone();
    for alt in c.alt_titles.iter().filter(|a| **a != c.title) {
        out.push('\n');
        out.push_str(alt);
    }
    out.push_str("\n\n");
    if c.source == Origin::Ai && !c.why.is_empty() {
        out.push_str(&c.why);
        out.push('\n');
    }
    out.push_str(&format!("{} - {}\n", clock(Tick(c.start)), clock(Tick(c.end))));
    out
}

/// A new folder for one export under `base`: the recording's name and the local time, never an
/// existing folder.
fn export_folder(s: &Session, base: &std::path::Path, recording: &str) -> std::io::Result<std::path::PathBuf> {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let when = s.persistence.as_ref().map_or_else(|| filmcraft_format::autosave::display_time(unix, 0), |p| p.local_time(unix));
    let stem = std::path::Path::new(recording).file_stem().map_or_else(|| recording.to_string(), |n| n.to_string_lossy().into_owned());
    let stem: String = filmcraft_format::autosave::file_stem(&stem).chars().take(60).collect();
    let name = format!("{stem} {}", when.replace(':', "-"));
    let mut last = None;
    for n in 1..100 {
        let folder = base.join(if n == 1 { name.clone() } else { format!("{name} ({n})") });
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free folder name")))
}
pub fn poll(s: &mut Session) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        asr::poll(s);
        proofread::poll(s);
    }
    let mut i = 0;
    while i < s.vod_jobs.len() {
        use std::sync::atomic::Ordering::Relaxed;
        // each part's candidates show up as soon as it comes back
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = take_found(s, i) {
            s.vod_jobs[i].error.get_or_insert(e);
        }
        let incoming = &s.vod_jobs[i];
        let job = s.jobs.iter().find(|j| j.id == incoming.job);
        // Stop ends the run at once: a request already sent cannot be called back, so its answer
        // (whenever it comes) goes nowhere, and the candidates found so far stay.
        let stopping = job.is_some_and(|j| j.progress.cancel.load(Relaxed));
        let result = incoming.result.lock().unwrap_or_else(|e| e.into_inner()).take().or_else(|| {
            let Err(error) = job?.result.lock().unwrap_or_else(|e| e.into_inner()).clone()? else { return None };
            Some(Err(error))
        });
        let result = if stopping && result.is_none() { Some(Ok(())) } else { result };
        let Some(result) = result else {
            i += 1;
            continue;
        };
        let progress = job.map(|j| j.progress.clone());
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = take_found(s, i) {
            s.vod_jobs[i].error.get_or_insert(e);
        }
        let pending = s.vod_jobs.remove(i);
        let applied = (|| -> std::result::Result<filmcraft_export::Report, String> {
            // a stopped run keeps the candidates it found before it stopped
            let stopped = progress.as_ref().is_some_and(|p| p.cancel.load(Relaxed));
            if let Some(e) = pending.error {
                return Err(e);
            }
            result?;
            let count = pending.added;
            if stopped {
                s.toast(format!("Analysis stopped: {count} candidates kept"));
            } else {
                s.toast(format!("Analysis complete: {count} new locally verified candidates"));
            }
            Ok(filmcraft_export::Report { frames: count as u64, ..Default::default() })
        })();
        if let Err(error) = &applied {
            s.toast(format!("AI analysis stopped: {error}"));
        }
        if let Some(job) = s.jobs.iter().find(|j| j.id == pending.job) {
            if let Err(error) = &applied {
                *job.progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
            }
            *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(applied);
            job.progress.finished.store(true, Relaxed);
        }
    }
    let mut i = 0;
    while i < s.vod_exports.len() {
        use crate::export_tools::QueueStatus;
        let status = s.export_queue.items.iter().find(|q| q.id == s.vod_exports[i].queue).map(|q| q.status);
        if matches!(status, Some(QueueStatus::Ready | QueueStatus::Encoding)) {
            i += 1;
            continue;
        }
        let out = s.vod_exports.remove(i);
        if status == Some(QueueStatus::Done) {
            let result = (|| -> std::io::Result<()> {
                s.services.write_file_new(&out.path.with_extension("txt").to_string_lossy(), out.notes.as_bytes())?;
                if !out.subtitles.is_empty() {
                    s.services.write_file_new(&out.path.with_extension("srt").to_string_lossy(), &out.subtitles)?;
                }
                Ok(())
            })();
            if let Err(e) = result {
                s.log.push(crate::panels::Level::Error, "vod.export", format!("Video completed; sidecar failed: {e}"));
            }
            let folder = out.path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
            if !s.vod_exports.iter().any(|o| o.path.parent() == Some(folder.as_path())) {
                s.toast(format!("Clips exported to {}", folder.to_string_lossy()));
            }
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
fn analyze(s: &mut Session, p: &Value) -> Result<Value> {
    if p["consent"].as_bool() != Some(true) {
        return Err(bad("vod.analyze", "Confirm transcript-only network consent first"));
    }
    let destination: crate::vod_profiles::ProviderDestination =
        serde_json::from_value(p["destination"].clone()).map_err(|_| bad("vod.analyze", "AI provider configuration changed; confirm the destination again"))?;
    let db = s.vod_db().map_err(|e| bad("vod.analyze", e))?;
    let provider = crate::vod_provider::resolve_consent(&db, &destination).map_err(|e| bad("vod.analyze", e))?;
    let item = target(s, p)?;
    if s.vod_jobs.iter().any(|j| j.item == item && j.epoch == s.document_epoch) {
        return Err(bad("vod.analyze", "analysis already running"));
    }
    let cues = read(s, item)?.cues;
    if cues.is_empty() {
        return Err(bad("vod.analyze", "Import subtitles or use a local Whisper transcript first"));
    }
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let job = crate::Job { id, label: "VOD transcript analysis".into(), progress: Default::default(), result: Default::default() };
    // what was found on this computer goes along as hints (kinds only: no names, no chat text)
    let hints: Vec<analysis::Hint> = data::recording(s, item)
        .and_then(|(db, rec)| db.signals(rec).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|r| analysis::Hint { at_ms: r.start_ms, kind: r.kind })
        .collect();
    let output = std::sync::Arc::new(std::sync::Mutex::new(None));
    let found = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let pending =
        PendingAnalysis { job: id, item, epoch: s.document_epoch, cues: cues.clone(), found: found.clone(), added: 0, error: None, result: output.clone() };
    let progress = job.progress.clone();
    let run = move || {
        let result = analysis::analyze(&cues, &hints, &progress, &provider, &found);
        *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    std::thread::Builder::new().name("vod-transcript-analysis".into()).spawn(run).map_err(|e| bad("vod.analyze", e.to_string()))?;
    s.jobs.push(job);
    s.vod_jobs.push(pending);
    Ok(json!({"job":id,"cues":s.vod_jobs.last().map(|j|j.cues.len())}))
}

/// Legacy XML policy: only direct children, UTF-8, no DTD/entities/network, bounded text/time.
/// The original src-tauri/src/danmaku/xml.rs remains the provenance for these limits and normalization.
fn danmaku(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let path = p["path"].as_str().ok_or_else(|| bad("vod.danmaku", "need XML path"))?;
    let bytes = s.services.read_file_bounded(path, MAX_DANMAKU).map_err(|e| bad("vod.danmaku", e.to_string()))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| bad("vod.danmaku", "XML must be UTF-8"))?;
    let doc = roxmltree::Document::parse_with_options(text, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 4_000_000, ..Default::default() })
        .map_err(|e| bad("vod.danmaku", e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "i" {
        return Err(bad("vod.danmaku", "XML root must be i"));
    }
    let mut review = read(s, item)?;
    let mut chat = Vec::new();
    for n in root.children().filter(|n| n.is_element()) {
        let kind = n.tag_name().name();
        if !matches!(kind, "d" | "sc" | "gift" | "guard") {
            continue;
        }
        let fields: Vec<&str> = n.attribute("p").unwrap_or("").split(',').collect();
        let seconds =
            if kind == "d" { fields.first().copied() } else { n.attribute("ts").or_else(|| fields.first().copied()) }.and_then(|t| t.parse::<f64>().ok());
        let Some(seconds) = seconds.filter(|v| v.is_finite() && (0.0..=604800.0).contains(v)) else {
            continue;
        };
        let value = if kind == "gift" {
            n.attribute("giftname").unwrap_or("")
        } else if kind == "guard" {
            "Guard"
        } else {
            n.text().unwrap_or("")
        };
        if value.chars().count() > 512 {
            continue;
        }
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() {
            continue;
        }
        let price = n.attribute("price").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).map_or(0, |v| v.round() as i64);
        chat.push(Chat {
            raw_ms: (seconds * 1000.0).round() as i64,
            user: n.attribute("uid").or_else(|| fields.get(6).copied()).or_else(|| n.attribute("user")).unwrap_or("").chars().take(64).collect(),
            user_name: n.attribute("user").unwrap_or("").chars().take(64).collect(),
            text: value,
            kind: kind.into(),
            price,
        });
    }
    if chat.is_empty() {
        return Err(bad("vod.danmaku", "no valid events"));
    }
    chat.sort_by_key(|c| c.raw_ms);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let digest = format!("{:016x}", data::fnv(&bytes, 0xcbf2_9ce4_8422_2325));
        if let Some(result) = data::replace_chat(s, item, &digest, path, &chat) {
            let source = result.map_err(|e| bad("vod.danmaku", e))?;
            let added = signals::refresh(s, item);
            return Ok(json!({"item": item.0, "events": source.events, "superChats": source.super_chats, "offsetMs": source.offset_ms, "highlights": added}));
        }
    }
    review.chat = chat;
    save(s, item, &review)
}
pub fn heat(review: &Review, start_ms: i64, end_ms: i64) -> (usize, usize) {
    let lo = review.chat.partition_point(|c| c.raw_ms < start_ms);
    let hi = review.chat.partition_point(|c| c.raw_ms < end_ms);
    let events = &review.chat[lo..hi.max(lo)];
    let users: BTreeSet<_> = events.iter().filter(|e| !e.user.is_empty() && e.user != "0").map(|e| &e.user).collect();
    (events.len(), users.len())
}
fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let review = read(s, item)?;
    let accepted: Vec<_> = review.candidates.iter().filter(|c| c.status == Status::Keep).cloned().collect();
    if accepted.is_empty() {
        return Err(bad("vod.export", "accept at least one candidate"));
    }
    let base = p["path"].as_str().ok_or_else(|| bad("vod.export", "choose output folder"))?;
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad("vod.export", "source gone"))?;
    let filmcraft_project::MediaRef::File { path: media_path } = &media.media else {
        return Err(bad("vod.export", "choose a file-backed VOD source"));
    };
    if media.offline || s.services.file_size(media_path).is_err() {
        return Err(bad("vod.export", "original media is unavailable; relink before exporting"));
    }
    let mut source = s.project.item(item).ok_or_else(|| bad("vod.export", "source gone"))?.clone();
    source.metadata.clear();
    let mut source_project = filmcraft_project::Project::new("VOD Source-only Export");
    source_project.next_id = s.project.next_id;
    source_project.items.insert(item, source);
    let source_project = std::sync::Arc::new(source_project);
    let mut settings = SequenceSettings { frame_rate: media.frame_rate(), ..Default::default() };
    if let Some(v) = &media.info.video {
        settings.width = v.width;
        settings.height = v.height;
        settings.par = media.pixel_aspect();
    }
    let recording = s.project.item(item).map(|i| i.name.clone()).unwrap_or_default();
    let folder = export_folder(s, std::path::Path::new(base), &recording).map_err(|e| bad("vod.export", e.to_string()))?;
    let mut isolated = Session::new(s.services.clone());
    isolated.media = s.media.clone();
    isolated.export_queue.next_id = s.export_queue.next_id;
    let prepared = (|| -> Result<Vec<PendingExport>> {
        let mut outputs = Vec::new();
        for (index, c) in accepted.iter().enumerate() {
            let title: String = filmcraft_format::autosave::file_stem(&c.title).chars().take(60).collect();
            let path = folder.join(format!("{:03} {title}.mp4", index + 1));
            // a candidate refined in the timeline exports as refined, with the subtitles as edited there
            if let Some((seq, first, end, captions)) = refined(s, c) {
                isolated.project = s.project.clone();
                isolated.history.undo.clear();
                let subtitles = captions
                    .filter(|d| !d.cues.is_empty())
                    .map(|d| filmcraft_captions::write(&d, filmcraft_captions::Format::Srt, filmcraft_captions::WriteOptions::default()))
                    .unwrap_or_default();
                let range = json!({"mode": "custom", "startTime": first.0, "endTime": end.0});
                let queued = isolated.execute("export.queue.add", json!({"sequences":[seq.0],"range":range,"path":path.to_string_lossy()}))?;
                let queue = queued["added"][0].as_u64().ok_or_else(|| bad("vod.export", "queue did not accept the refined sequence"))?;
                outputs.push(PendingExport { queue, path, notes: notes(c), subtitles });
                continue;
            }
            isolated.project = source_project.clone();
            isolated.history.undo.clear();
            let r = range(&isolated, item, c.start, c.end)?;
            let seq = isolated.edit("Source-only Sequence", |p, st| {
                let id = p.new_sequence(&c.title, settings.clone(), 1, 1, None);
                st.active_sequence = Some(id);
                Ok(id)
            })?;
            isolated.execute("timeline.place", json!({"item":item.0,"sourceIn":r.start.0,"duration":r.duration.0,"time":0}))?;
            let mut doc = filmcraft_captions::Document::default();
            for q in &review.cues {
                let a = Tick::from_units(q.start_ms, 1000).max(r.start);
                let b = Tick::from_units(q.end_ms, 1000).min(r.end());
                if b > a {
                    doc.cues.push(filmcraft_captions::Cue {
                        start: filmcraft_captions::Tick((a - r.start).0),
                        end: filmcraft_captions::Tick((b - r.start).0),
                        text: shown_text(&q.text).to_string(),
                        speaker: q.speaker.clone(),
                        id: None,
                        settings: Default::default(),
                    });
                }
            }
            let subtitles = if doc.cues.is_empty() {
                Vec::new()
            } else {
                filmcraft_captions::write(&doc, filmcraft_captions::Format::Srt, filmcraft_captions::WriteOptions::default())
            };
            let queued = isolated.execute("export.queue.add", json!({"sequences":[seq.0],"range":"entire","path":path.to_string_lossy()}))?;
            let queue = queued["added"][0].as_u64().ok_or_else(|| bad("vod.export", "queue did not accept source-only sequence"))?;
            outputs.push(PendingExport { queue, path, notes: notes(c), subtitles });
        }
        Ok(outputs)
    })();
    let outputs = match prepared {
        Ok(outputs) => outputs,
        Err(e) => {
            let _ = std::fs::remove_dir(&folder);
            return Err(e);
        }
    };
    let added: Vec<_> = outputs.iter().map(|o| o.queue).collect();
    s.export_queue.next_id = isolated.export_queue.next_id;
    s.export_queue.items.append(&mut isolated.export_queue.items);
    s.vod_exports.extend(outputs);
    let refined = accepted.iter().filter(|c| refined(s, c).is_some()).count();
    Ok(json!({"folder":folder.to_string_lossy(),"added":added,"refined":refined}))
}
pub fn commands() -> Vec<CommandSpec> {
    let mut commands = vec![
        spec("vod.inspect", "Inspect VOD Review", r#"{"item":id?}"#, inspect, false),
        spec("vod.candidate", "Add VOD Candidate", r#"{"item":id?,"start":ticks,"end":ticks,"title":str?}"#, create, true),
        spec(
            "vod.candidate.set",
            "Edit VOD Candidate",
            r#"{"item":id?,"id":id,"title":str?,"start":ticks?,"end":ticks?,"status":"pending"|"keep"|"skip"?}"#,
            review::set,
            true,
        ),
        spec("vod.candidate.delete", "Delete VOD Candidates", r#"{"item":id?,"ids":[id]}"#, review::delete, true),
        spec("vod.review.select", "Review VOD Candidate in Source", r#"{"item":id?,"id":id}"#, review::select, true),
        spec("vod.openEdit", "Open Candidate Edit", r#"{"item":id?,"id":id}"#, open_edit, true),
        spec("vod.openWhole", "Open Whole Recording with Subtitles", r#"{"item":id?}"#, open_whole, true),
        spec("vod.subtitles", "Import Source Subtitles", r#"{"item":id?,"path":str}"#, subtitles, true),
        spec("vod.attachments", "Import Subtitles and Danmaku Saved Beside the Recording", r#"{"item":id?}"#, attachments, true),
        spec("vod.transcript", "Use Source Transcript", r#"{"item":id?}"#, transcript, true),
        spec("vod.danmaku", "Import Source Danmaku", r#"{"item":id?,"path":str}"#, danmaku, true),
        spec("vod.export", "Queue Accepted Clip Exports", r#"{"item":id?,"path":str}"#, export, true),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    commands.extend([
        spec("vod.analyze", "Analyze Source Transcript", r#"{"item":id?,"consent":true,"destination":object}"#, analyze, false),
        spec("vod.transcripts", "List Subtitle Versions", r#"{"item":id?}"#, data::versions, false),
        spec("vod.transcript.use", "Use Subtitle Version", r#"{"item":id?,"id":int}"#, data::use_version, true),
        spec("vod.transcript.delete", "Delete Subtitle Version", r#"{"item":id?,"id":int}"#, data::delete_version, true),
        spec("vod.proofread", "Proofread Subtitles with AI", r#"{"item":id?,"consent":true,"destination":object}"#, proofread::proofread, false),
        spec("vod.suggestions", "List Proofreading Suggestions", r#"{"item":id?}"#, proofread::list, false),
        spec("vod.suggestion.set", "Answer Proofreading Suggestion", r#"{"item":id?,"id":int,"state":"pending|accepted|ignored"}"#, proofread::set, false),
        spec("vod.suggestions.apply", "Apply Accepted Suggestions", r#"{"item":id?}"#, proofread::apply, false),
        spec("vod.highlights", "Find Highlights", r#"{"item":id?}"#, signals::highlights, true),
        spec("vod.danmaku.offset", "Calibrate Danmaku", r#"{"item":id?,"ms":int}"#, data::offset, true),
        spec("vod.transcribe", "Recognize Speech", r#"{"item":id?,"model":"id?","language":"auto|zh|en|yue|ja|ko?"}"#, asr::transcribe, false),
        spec("vod.asr.status", "Speech Models", "{}", asr::status, false),
        spec("vod.asr.use", "Choose Speech Model", r#"{"model":"id?","device":"auto|cpu?"}"#, asr::select, false),
        spec("vod.asr.folder", "Speech Model Folder", r#"{"path":"string"}"#, asr::folder, false),
        spec("vod.asr.download", "Download Speech Model", r#"{"model":"id","mirror":bool?}"#, asr::download, false),
    ]);
    commands
}
fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal, named: NamedKeys::NONE }
}
