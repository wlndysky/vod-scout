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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use data::RecordingCache;
#[cfg(not(target_arch = "wasm32"))]
mod group;
#[cfg(not(target_arch = "wasm32"))]
mod group_alignment;
#[cfg(not(target_arch = "wasm32"))]
mod group_proofread;
#[cfg(not(target_arch = "wasm32"))]
mod group_runtime;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod group_transcribe;
pub mod model;
#[cfg(not(target_arch = "wasm32"))]
mod proofread;
mod review;
#[cfg(not(target_arch = "wasm32"))]
mod signals;
mod speakers;
pub use model::{Origin, Status, migrate_v1};
pub use review::{candidate_out, merge_blocker};

const MAX_TEXT: u64 = 8 * 1024 * 1024;
/// A danmaku log of a long, busy stream runs to tens of megabytes.
const MAX_DANMAKU: u64 = 64 * 1024 * 1024;
const MAX_CANDIDATES: usize = 2000;
#[cfg(not(target_arch = "wasm32"))]
const MAX_TOPIC_CHARS: usize = 30;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Review {
    pub candidates: Vec<Candidate>,
    pub cues: Vec<Cue>,
    pub chat: Vec<Chat>,
}

/// A checked quote, tied to the source interval before any candidate range edits.
#[derive(Clone, Serialize, Deserialize)]
pub struct GroupEvidence {
    pub start: i64,
    pub end: i64,
    pub quotes: Vec<Cue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<GroupAnalysisWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GroupAnalysisWindow {
    pub analysis: i64,
    pub window: usize,
    pub first: u64,
    pub last: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_id: Option<u64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl GroupAnalysisWindow {
    fn was_applied(&self, applied: &BTreeSet<Self>) -> bool {
        // Older projects applied this window and range without recording a highlight id.
        applied.contains(self) || (self.highlight_id.is_some() && applied.contains(&Self { highlight_id: None, ..self.clone() }))
    }
}

/// The rubric records points earned in each category. The final score is calculated locally.
#[derive(Serialize, Deserialize, Clone, Debug, Copy, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HighlightScores {
    pub impact: u8,
    pub story: u8,
    pub hook: u8,
    pub standalone: u8,
    pub novelty: u8,
    pub editability: u8,
}

impl HighlightScores {
    pub fn total(&self) -> Option<u8> {
        let scores = [self.impact, self.story, self.hook, self.standalone, self.novelty, self.editability];
        scores.iter().zip([25, 20, 20, 15, 10, 10]).all(|(&points, cap)| points <= cap).then(|| scores.into_iter().sum())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventEvidence {
    pub setup_id: u64,
    pub reaction_end_id: u64,
    pub callback_id: Option<u64>,
    pub context_required: bool,
    pub visual_dependency: bool,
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
    pub scores: Option<HighlightScores>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<EventEvidence>,
    /// Cue id and absolute source time of the high point as checked against the transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_ms: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_sequence: Option<ItemId>,
    /// Immutable subtitle version for a group candidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_version_id: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub group_dialogue_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_evidence: Option<GroupEvidence>,
    /// Work-library subtitle version used to derive this ordinary candidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_version_id: Option<i64>,
}

impl Candidate {
    fn invalidate_range_evidence(&mut self) {
        self.start_id = None;
        self.end_id = None;
        self.reference_ids.clear();
        self.highlight_id = None;
        self.highlight_ms = None;
        self.score = 0;
        self.scores = None;
        self.event = None;
        self.topic.clear();
        self.edited = true;
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn highlight(&self) -> Option<(u64, i64)> {
        let highlight = self.highlight_id.zip(self.highlight_ms)?;
        (self.start..self.end).contains(&Tick::from_units(highlight.1, 1000).0).then_some(highlight)
    }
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

/// The current recording row for a review, after checking the resolved path's file generation.
pub fn review_recording_id(s: &Session, item: ItemId) -> Option<i64> {
    #[cfg(not(target_arch = "wasm32"))]
    return data::recording(s, item).map(|(_, id)| id);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, item);
        None
    }
}
/// One undo step: candidates to range markers plus metadata, the rest to the v1 JSON (without
/// what the work database holds). The reply names the newest candidate (the highest marker id) so
/// callers can select what they added.
fn save(s: &mut Session, item: ItemId, review: &Review) -> Result<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    let (cues, chat) = {
        let held = data::holds(s, item);
        (if held.cues { &[][..] } else { review.cues.as_slice() }, if held.chat { &[][..] } else { review.chat.as_slice() })
    };
    #[cfg(target_arch = "wasm32")]
    let (cues, chat) = (review.cues.as_slice(), review.chat.as_slice());
    s.edit("VOD Review", |p, _| {
        let newest = model::store(p, item, &review.candidates, cues, chat)?;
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
    let title_arg = p["title"].as_str().filter(|t| !t.trim().is_empty());
    let version = p.get("group_version_id").map(|v| v.as_i64().ok_or_else(|| bad("vod.candidate", "need an integer group subtitle version"))).transpose()?;
    let r = range(
        s,
        item,
        p["start"].as_i64().ok_or_else(|| bad("vod.candidate", "need start ticks"))?,
        p["end"].as_i64().ok_or_else(|| bad("vod.candidate", "need exclusive end ticks"))?,
    )?;
    let mut review = if let Some(id) = version {
        Review { candidates: model::load_candidates(&s.project, item)?, cues: group_cues(s, item, Some(id), r)?.1, ..Default::default() }
    } else if title_arg.is_some() {
        Review { candidates: model::load_candidates(&s.project, item)?, ..Default::default() }
    } else {
        read(s, item)?
    };
    let name = match title_arg {
        Some(text) => title(text)?,
        // A range added from the Source marks is named after what is said there.
        None => review::default_title(&review, r.start),
    };
    add(&mut review, Candidate { start: r.start.0, end: r.end().0, title: name, reason: "Manual".into(), group_version_id: version, ..Default::default() })?;
    review::save_candidates(s, item, &review.candidates)
}

/// Each candidate owns an independent original-media edit. Reopening never places clips again.
/// The short leading gap is intentional: ordinary non-ripple In trims can move before the
/// candidate without crossing timeline zero. Neither these edits nor marks rewrite review bounds.
fn open_edit(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let mut candidates = model::load_candidates(&s.project, item)?;
    let index = candidates.iter().position(|c| Some(c.id) == p["id"].as_u64()).ok_or_else(|| bad("vod.openEdit", "candidate not found"))?;
    let candidate = &candidates[index];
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
        let (group, lines) = if let Some(version) = candidate.group_version_id {
            let (group, lines) = group_caption_lines(s, item, Some(version), span, rate)?;
            (Some(group), lines)
        } else if let Some(version) = candidate.transcript_version_id {
            (None, ordinary_caption_lines(&ordinary_version_cues(s, item, version)?, span, rate))
        } else {
            (None, ordinary_caption_lines(&read(s, item)?.cues, span, rate))
        };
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
            add_subtitle_tracks(s, sequence, lines, group)?;
            candidates[index].edit_sequence = Some(sequence);
            review::save_candidates(s, item, &candidates)?;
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
        if end <= start {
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
        out.push((start, end - start, c.text.clone(), c.speaker.clone()));
    }
    out
}

struct SubtitleTrackLines {
    name: String,
    speaker: Option<u8>,
    lines: Vec<Line>,
    color: Option<[u8; 4]>,
}

fn ordinary_caption_lines(cues: &[Cue], span: TimeRange, rate: filmcraft_time::FrameRate) -> Vec<SubtitleTrackLines> {
    vec![SubtitleTrackLines { name: "Subtitles".into(), speaker: None, lines: subtitle_lines(cues, span.start, span.end(), Tick::ZERO, rate), color: None }]
}

/// Keep the reviewed speaker palette; track order and auxiliary lanes do not change a voice's fill.
fn group_caption_color(speaker: Option<&str>) -> [u8; 4] {
    match speaker {
        Some("S1") => [96, 228, 255, 255],
        Some("S2") => [255, 219, 89, 255],
        Some("S3") => [255, 142, 212, 255],
        Some("S4") => [131, 245, 150, 255],
        Some("S5") => [255, 172, 101, 255],
        Some("S6") => [196, 166, 255, 255],
        Some("S7") => [125, 173, 255, 255],
        Some("S8") => [255, 121, 130, 255],
        _ => [214, 216, 220, 255],
    }
}

pub use speakers::group_caption_track_order;

/// Recognize an unassigned group lane in projects saved before lanes were placed at the bottom.
pub fn is_group_unknown_lane(track: &filmcraft_project::CaptionTrack) -> bool {
    track.stack_speakers
        && (track.name == "Unknown speaker" || track.style.color == group_caption_color(None))
        && !track.captions.iter().any(|cue| cue.speaker.as_deref().and_then(speakers::speaker_number).is_some())
}

struct GroupCaptionBuild {
    binding: speakers::Binding,
    counts: [u64; 8],
}

/// Group cues can overlap. Keep each speaker in its own tracks, allocating an extra lane only
/// when two overlapping pieces of dialogue with the same label need to coexist.
fn group_caption_lines(
    s: &Session,
    item: ItemId,
    version: Option<i64>,
    span: TimeRange,
    rate: filmcraft_time::FrameRate,
) -> Result<(GroupCaptionBuild, Vec<SubtitleTrackLines>)> {
    let (version, cues) = group_cues(s, item, version, span)?;
    let binding = speakers::Binding { item, version };
    let counts = binding.cue_counts(s).ok_or_else(|| bad("vod.group.subtitles", "Group subtitle version unavailable"))?;
    let aliases = speakers::aliases(&s.project, version)?;
    let mut tracks: Vec<SubtitleTrackLines> = Vec::new();
    for c in cues {
        let start = rate.snap(Tick::from_units(c.start_ms, 1000).max(span.start) - span.start);
        let end = rate.snap(Tick::from_units(c.end_ms, 1000).min(span.end()) - span.start);
        if end <= start {
            continue;
        }
        let speaker = c.speaker.as_deref().and_then(speakers::speaker_number);
        let lane = tracks.iter_mut().find(|t| t.speaker == speaker && t.lines.last().is_none_or(|l| l.0 + l.1 <= start));
        if let Some(track) = lane {
            track.lines.push((start, end - start, c.text, c.speaker));
        } else {
            let color = group_caption_color(c.speaker.as_deref());
            let name = speaker.and_then(|n| aliases.get(&n).map(String::as_str)).or(c.speaker.as_deref()).unwrap_or("Unknown speaker");
            tracks.push(SubtitleTrackLines { name: name.into(), speaker, lines: vec![(start, end - start, c.text, c.speaker)], color: Some(color) });
        }
    }
    Ok((GroupCaptionBuild { binding, counts }, tracks))
}

fn group_cues(s: &Session, item: ItemId, version: Option<i64>, span: TimeRange) -> Result<(i64, Vec<Cue>)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        group::bound_cues(s, item, version, span)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, item, version, span);
        Err(bad("vod.group.subtitles", "Group subtitle versions are available on desktop only"))
    }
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

fn add_subtitle_tracks(s: &mut Session, sequence: ItemId, tracks: Vec<SubtitleTrackLines>, group: Option<GroupCaptionBuild>) -> Result<usize> {
    let count = tracks.iter().map(|track| track.lines.len()).sum();
    if count == 0 {
        return Ok(0);
    }
    let font = chinese_caption_font();
    s.edit("Add Subtitles", |project, _| {
        let mut built = Vec::with_capacity(tracks.len());
        let mut speaker_tracks = speakers::TrackSpeakers::new();
        for SubtitleTrackLines { name, speaker, lines, color } in tracks.into_iter().filter(|track| !track.lines.is_empty()) {
            let id = filmcraft_project::TrackId(project.alloc_id());
            let mut track = filmcraft_project::CaptionTrack::new(id, name, filmcraft_project::CaptionFormat::Subtitle);
            track.language = "zh".into();
            track.vod_endings = Some(true);
            if let Some((family, style)) = &font {
                track.style.font.clone_from(family);
                track.style.font_style.clone_from(style);
            }
            if let Some(color) = color {
                track.stack_speakers = true;
                track.style.color = color;
                speaker_tracks.insert(id.0, speaker.unwrap_or(0));
            }
            // Default to stroke-only: no background box, 2.5 px black outline.
            track.style.background = false;
            track.style.outline = 2.5;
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
            built.push(track);
        }
        let item = project.item_mut(sequence).ok_or(EngineError::NoSequence)?;
        built.reverse();
        if let Some(group) = group {
            built.sort_by_key(|track| speakers::lane_key(speaker_tracks.get(&track.id.0).copied(), Some(&group.counts)));
            speakers::remember(item, group.binding, speaker_tracks, group.counts)?;
        }
        let q = item.as_sequence_mut().ok_or(EngineError::NoSequence)?;
        q.caption_tracks.splice(0..0, built);
        q.check().map_err(EngineError::Other)?;
        Ok(())
    })?;
    Ok(count)
}

/// `vod.openWhole {item?}`: a new sequence with the whole recording and its subtitles as a
/// caption track.
fn open_whole(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.openWhole";
    let item = target(s, p)?;
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad(CMD, "source gone"))?;
    let duration = media.duration();
    let name = s.project.item(item).map(|i| i.name.clone()).unwrap_or_default();
    let settings = crate::commands::default_seq_settings_for(media);
    let span = TimeRange::new(Tick::ZERO, duration);
    let (group, lines) = if p["group"].as_bool() == Some(true) {
        let (group, lines) = group_caption_lines(s, item, None, span, settings.frame_rate)?;
        (Some(group), lines)
    } else {
        (None, ordinary_caption_lines(&read(s, item)?.cues, span, settings.frame_rate))
    };
    let (sequence, captions) = s.edit_group("Open Whole Recording", |s| {
        let sequence = s.edit("Whole Recording Sequence", |project, state| {
            let sequence = project.new_sequence(&name, settings, 1, 1, None);
            state.active_sequence = Some(sequence);
            Ok(sequence)
        })?;
        s.execute("sequence.open", json!({"item":sequence.0}))?;
        s.execute("timeline.place", json!({"item":item.0,"track":"V1","audioTrack":"A1","sourceIn":0,"duration":duration.0,"time":0}))?;
        let captions = add_subtitle_tracks(s, sequence, lines, group)?;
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
    let (_, cues) = parse_subtitle_file(s, item, path, &bytes, "vod.subtitles")?;
    let label = subtitle_file_label(path);
    put_cues(s, item, "vod.subtitles", cues, &label, vod_source(true))
}

fn subtitle_file_label(path: &str) -> std::borrow::Cow<'_, str> {
    std::path::Path::new(path).file_name().map_or(std::borrow::Cow::Borrowed(path), |name| name.to_string_lossy())
}

fn parse_subtitle_file(s: &Session, item: ItemId, path: &str, bytes: &[u8], cmd: &str) -> Result<(filmcraft_captions::Format, Vec<Cue>)> {
    let format = crate::captions::detect(path, bytes)
        .filter(|f| matches!(f, filmcraft_captions::Format::Srt | filmcraft_captions::Format::WebVtt))
        .ok_or_else(|| bad(cmd, "choose SRT or WebVTT"))?;
    let doc = filmcraft_captions::parse(bytes, format).map_err(|e| bad(cmd, e.to_string()))?;
    let mut cues = doc
        .cues
        .into_iter()
        .map(|c| Cue { id: 0, start_ms: Tick(c.start.0).to_units_floor(1000), end_ms: Tick(c.end.0).to_units_floor(1000), text: c.text, speaker: c.speaker })
        .collect();
    normalize_cues(s, item, &mut cues);
    Ok((format, cues))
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
/// Store imported subtitles as a new work-library version. A project can hold the first
/// set inline when the library is unavailable.
fn put_cues(s: &mut Session, item: ItemId, cmd: &str, cues: Vec<Cue>, label: &str, source: VersionSource) -> Result<Value> {
    if cues.is_empty() {
        return Err(bad(cmd, "No subtitle lines fall inside the recording"));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(result) = data::add_version(s, item, source, label, "", &cues) {
        let (version, in_use) = result.map_err(|e| bad(cmd, e))?;
        if !in_use {
            s.toast("Saved as a new subtitle version; switch to it in Subtitle Version");
        }
        return Ok(json!({"item": item.0, "version": version, "inUse": in_use, "cues": cues.len()}));
    }
    let _ = (label, source);
    let mut review = read(s, item)?;
    if !review.cues.is_empty() {
        return Err(bad(cmd, "The work database is unavailable; existing subtitles were kept"));
    }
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
#[cfg(not(target_arch = "wasm32"))]
enum AnalysisInput {
    Single { cues: std::sync::Arc<[Cue]>, version: Option<i64> },
    Group(group::Binding),
}

#[cfg(not(target_arch = "wasm32"))]
type AnalysisCompletion = Option<analysis::Partial>;
#[cfg(target_arch = "wasm32")]
type AnalysisCompletion = Option<()>;

pub struct PendingAnalysis {
    job: u64,
    item: ItemId,
    epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    input: AnalysisInput,
    /// Candidates checked and waiting to be added; the job adds them as each part comes back.
    found: std::sync::Arc<std::sync::Mutex<Vec<Candidate>>>,
    /// How many this run added so far.
    added: usize,
    /// The first problem adding them (reported when the run ends; later parts still try).
    error: Option<String>,
    result: std::sync::Arc<std::sync::Mutex<Option<std::result::Result<AnalysisCompletion, String>>>>,
}

/// Add the analysis's newly checked candidates to the review. Nothing is added once the project
/// or the transcript changed under the run.
#[cfg(not(target_arch = "wasm32"))]
fn take_found(s: &mut Session, i: usize) -> std::result::Result<usize, String> {
    let pending = &s.vod_jobs[i];
    if matches!(pending.input, AnalysisInput::Group(_))
        && s.jobs.iter().any(|j| j.id == pending.job && j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed))
    {
        return Ok(0);
    }
    let found = std::mem::take(&mut *pending.found.lock().unwrap_or_else(|e| e.into_inner()));
    if found.is_empty() {
        return Ok(0);
    }
    if pending.epoch != s.document_epoch {
        return Err("Project changed; discarded analysis".into());
    }
    let item = pending.item;
    let group = matches!(pending.input, AnalysisInput::Group(_));
    let review = match &pending.input {
        AnalysisInput::Single { cues, version } => {
            let review = read(s, item).map_err(|e| e.to_string())?;
            if data::current_version(s, item) != *version || review.cues.as_slice() != cues.as_ref() {
                return Err("Transcript changed; discarded analysis".into());
            }
            review
        }
        AnalysisInput::Group(binding) => {
            binding.check_item(s, item)?;
            Review { candidates: model::load_candidates(&s.project, item).map_err(|e| e.to_string())?, ..Default::default() }
        }
    };
    let version = match &pending.input {
        AnalysisInput::Single { version, .. } => *version,
        AnalysisInput::Group(_) => None,
    };
    let (count, gone, limited) = apply_analysis_candidates(s, item, review, found, group, version)?;
    s.vod_jobs[i].added = (s.vod_jobs[i].added + count).saturating_sub(gone);
    if limited > 0 {
        s.vod_jobs[i].error.get_or_insert_with(|| "candidate limit reached".into());
    }
    Ok(count)
}

/// The same cue in the same subtitle version identifies the same highlight even when the edits
/// have very different lengths. A topic alone is too broad: require a shared cited cue as well.
#[cfg(not(target_arch = "wasm32"))]
fn analysis_duplicate(a: &Candidate, b: &Candidate) -> bool {
    if a.group_version_id != b.group_version_id || a.transcript_version_id != b.transcript_version_id || a.end.min(b.end) <= a.start.max(b.start) {
        return false;
    }
    let (a_highlight, b_highlight) = (a.highlight(), b.highlight());
    let a_topic = !a.topic.trim().is_empty() && !a.reference_ids.is_empty();
    let b_topic = !b.topic.trim().is_empty() && !b.reference_ids.is_empty();
    if a.source != Origin::Ai || b.source != Origin::Ai || !(a_highlight.is_some() || a_topic) || !(b_highlight.is_some() || b_topic) {
        return analysis::overlaps(a, b);
    }
    if a_highlight.is_some() && a_highlight == b_highlight {
        return true;
    }
    // Adjacent lines may be the punchline and its immediate response. Keep distinct beats in a longer story.
    if a.event.is_some()
        && b.event.is_some()
        && analysis::overlaps(a, b)
        && let (Some((_, x)), Some((_, y))) = (a_highlight, b_highlight)
        && x.abs_diff(y) <= 6000
        && (a.reason == b.reason || a.reference_ids.iter().any(|id| b.reference_ids.contains(id)))
    {
        return true;
    }
    fn topic_chars(text: &str) -> impl Iterator<Item = char> + '_ {
        text.split_whitespace().flat_map(|word| word.chars().flat_map(char::to_lowercase).chain(std::iter::once(' ')))
    }
    a_topic && b_topic && a.reference_ids.iter().any(|id| b.reference_ids.contains(id)) && topic_chars(&a.topic).eq(topic_chars(&b.topic))
}

#[cfg(not(target_arch = "wasm32"))]
fn apply_analysis_candidates(
    s: &mut Session,
    item: ItemId,
    mut review: Review,
    mut found: Vec<Candidate>,
    group: bool,
    version: Option<i64>,
) -> std::result::Result<(usize, usize, usize), String> {
    // A local signal the AI's clip covers gives way to it (the clip is the better candidate: whole,
    // titled, with a reason), and so does a weaker AI proposal for the same moment. Reviewed or
    // edited matches take precedence over new proposals.
    let replaceable = |old: &Candidate, new: &Candidate| {
        let local = matches!(old.source, Origin::Thanks | Origin::Danmaku | Origin::Reaction);
        let weaker_ai = old.source == Origin::Ai && old.score < new.score;
        (local || weaker_ai) && old.status == Status::Pending && !old.edited && old.edit_sequence.is_none()
    };
    let mut count = 0;
    let mut gone = 0;
    let mut limited = 0;
    let mut applied = if group { model::group_applications(&s.project, item).map_err(|e| e.to_string())? } else { BTreeSet::new() };
    let mut applications_changed = false;
    found.sort_unstable_by_key(|c| (std::cmp::Reverse(c.score), c.start, c.end, c.highlight_id));
    for mut c in found {
        c.transcript_version_id = version;
        let window = c.group_evidence.as_ref().and_then(|e| e.window.as_ref());
        if window.is_some_and(|key| key.was_applied(&applied)) {
            continue;
        }
        let Ok(r) = range(s, item, c.start, c.end) else { continue };
        if group {
            let media = s.project.item(item).and_then(|i| i.as_media()).ok_or("Recording no longer available")?;
            let rate = media.frame_rate();
            let step = rate.frame_duration();
            let start = if r.start.0 > c.start { rate.snap_nearest(r.start - step).max(Tick::ZERO) } else { r.start };
            let end = if r.end().0 < c.end { rate.snap_nearest(r.end() + step).min(media.duration()) } else { r.end() };
            if !(Tick::from_units(group::MIN_MS, 1000)..=Tick::from_units(group::MAX_MS, 1000)).contains(&(end - start)) {
                continue;
            }
            c.start = start.0;
            c.end = end.0;
            if let Some(evidence) = &mut c.group_evidence {
                (evidence.start, evidence.end) = (c.start, c.end);
            }
        } else {
            // Nearest-frame rounding can cut a highlight on the first or last cue out of the clip.
            let outside = c.highlight().map(|(_, ms)| Tick::from_units(ms, 1000)).filter(|&at| at < r.start || at >= r.end());
            c.start = r.start.0;
            c.end = r.end().0;
            if let Some(at) = outside {
                let media = s.project.item(item).and_then(|i| i.as_media()).ok_or("Recording no longer available")?;
                let rate = media.frame_rate();
                let step = rate.frame_duration();
                if at < r.start {
                    c.start = rate.snap_nearest(r.start - step).max(Tick::ZERO).0;
                } else {
                    c.end = rate.snap_nearest(r.end() + step).min(media.duration()).0;
                }
            }
        }
        let hit = |old: &Candidate| analysis_duplicate(&c, old);
        let conflict = review.candidates.iter().any(|old| hit(old) && !replaceable(old, &c));
        if !conflict && review.candidates.len() >= MAX_CANDIDATES && review.candidates.iter().filter(|old| !hit(old)).count() >= MAX_CANDIDATES {
            limited += 1;
            continue;
        }
        // an AI clip given way to was counted when it came in (in this batch or an earlier one)
        if let Some(window) = c.group_evidence.as_ref().and_then(|e| e.window.as_ref()) {
            applications_changed |= applied.insert(window.clone());
        }
        if conflict {
            continue;
        }
        review.candidates.retain(|old| {
            if !hit(old) {
                return true;
            }
            gone += usize::from(old.source == Origin::Ai);
            false
        });
        add(&mut review, c).map_err(|e| e.to_string())?;
        count += 1;
    }
    if count > 0 || applications_changed {
        if group {
            review::save_group_results(s, item, &review.candidates, &applied).map_err(|e| e.to_string())?;
        } else {
            save(s, item, &review).map_err(|e| e.to_string())?;
        }
        s.vod_epoch += 1;
    }
    Ok((count, gone, limited))
}
/// The active ordinary analysis for this original source in the current document, if any.
pub fn analysis_job(s: &Session, item: ItemId) -> Option<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        active_analysis(s, item, false)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, item);
        None
    }
}

/// The active group analysis, independently of any ordinary analysis for this source.
pub fn group_analysis_job(s: &Session, item: ItemId) -> Option<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        active_analysis(s, item, true)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, item);
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn active_analysis(s: &Session, item: ItemId, group: bool) -> Option<u64> {
    s.vod_jobs.iter().find(|job| job.item == item && job.epoch == s.document_epoch && matches!(job.input, AnalysisInput::Group(_)) == group).map(|job| job.job)
}
pub struct PendingExport {
    pub(crate) queue: u64,
    path: std::path::PathBuf,
    /// The clip's `.txt`: title, alternative title, why it was picked, where it is in the recording.
    notes: String,
    subtitles: Vec<u8>,
}

/// Complete a queue item only after publishing its attachments. They stay with the queue item
/// after failure or cancellation, and a retry can reuse a matching file from a partial attempt.
pub(crate) fn publish_export_sidecars(s: &Session, queue: u64, video_path: &str) -> std::result::Result<(), String> {
    let Some(out) = s.vod_exports.iter().find(|out| out.queue == queue) else { return Ok(()) };
    for (ext, data) in [("txt", out.notes.as_bytes()), ("srt", out.subtitles.as_slice())] {
        if data.is_empty() {
            continue;
        }
        let path = std::path::Path::new(video_path).with_extension(ext);
        let path = path.to_string_lossy();
        if let Err(error) = s.services.write_file_new(&path, data) {
            if error.kind() == std::io::ErrorKind::AlreadyExists
                && s.services.read_file_bounded(&path, data.len() as u64).is_ok_and(|existing| existing == data)
            {
                continue;
            }
            return Err(format!("Video completed; sidecar failed: {path}: {error}"));
        }
    }
    Ok(())
}

/// A scoped run of clips from one VOD batch can report its shared output folder.
pub(crate) fn export_batch_folder<'a>(s: &'a Session, ids: &BTreeSet<u64>) -> Option<&'a std::path::Path> {
    let mut outputs = s.vod_exports.iter().filter(|out| ids.contains(&out.queue));
    let folder = outputs.next()?.path.parent()?;
    let mut count = 1;
    for out in outputs {
        if out.path.parent() != Some(folder) {
            return None;
        }
        count += 1;
    }
    (count == ids.len()).then_some(folder)
}

#[derive(Clone, Copy)]
enum ExportSpan {
    Source(TimeRange),
    EmptyEdit(TimeRange),
    Refined { sequence: ItemId, span: TimeRange },
}

fn export_span(s: &Session, item: ItemId, c: &Candidate) -> Result<ExportSpan> {
    if let Some(sequence) = c.edit_sequence {
        if let Some(q) = s.project.sequence(sequence)
            && let Some(start) = q.all_tracks().flat_map(|t| &t.items).map(|i| i.start).min()
        {
            let end = q.export_end(start);
            if end > start {
                return Ok(ExportSpan::Refined { sequence, span: TimeRange::from_bounds(start, end) });
            }
        }
        return Ok(ExportSpan::EmptyEdit(range(s, item, c.start, c.end)?));
    }
    Ok(ExportSpan::Source(range(s, item, c.start, c.end)?))
}

fn refined_captions(q: &filmcraft_project::Sequence, group: bool, span: TimeRange) -> Option<filmcraft_captions::Document> {
    let first = span.start;
    let end = span.end();
    // The edit sequence owns its captions, including later wording and track visibility changes.
    let mut captions = if group {
        let mut doc = filmcraft_captions::Document::default();
        for track in q.caption_tracks.iter().filter(|t| t.enabled) {
            doc.cues.extend(filmcraft_captions::vod_srt_document(track, first).cues);
        }
        doc.cues.sort_by_key(|c| (c.start, c.end));
        Some(doc)
    } else {
        q.caption_tracks.iter().find(|t| t.enabled).map(|t| filmcraft_captions::vod_srt_document(t, first))
    };
    if let Some(doc) = &mut captions {
        let duration = filmcraft_captions::Tick((end - first).0);
        doc.cues.retain_mut(|cue| {
            cue.end = cue.end.min(duration);
            cue.end > cue.start
        });
    }
    captions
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
    // Create the base directory (and parents) if it was deleted since the last launch.
    if !base.is_dir() {
        std::fs::create_dir_all(base)?;
    }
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
        group_transcribe::poll(s);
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
        let result = if stopping && result.is_none() { Some(Ok(None)) } else { result };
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
        s.vod_unfinished_parts.retain(|id, _| s.jobs.iter().any(|job| job.id == *id));
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(pending.input, AnalysisInput::Group(_)) {
            s.vod_epoch += 1;
        }
        let applied = (|| -> std::result::Result<filmcraft_export::Report, String> {
            // a stopped run keeps the candidates it found before it stopped
            let stopped = progress.as_ref().is_some_and(|p| p.cancel.load(Relaxed));
            if let Some(e) = pending.error {
                return Err(e);
            }
            let _partial = result?;
            let count = pending.added;
            #[cfg(not(target_arch = "wasm32"))]
            if !stopped && let Some(partial) = _partial {
                if partial.failed_parts.len() < partial.total {
                    s.vod_unfinished_parts.insert(pending.job, partial.failed_parts.len());
                }
                let parts = partial.failed_parts.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
                return Err(format!(
                    "AI analysis incomplete: parts {parts} of {} failed, {count} verified candidates kept: {}",
                    partial.total, partial.first_error
                ));
            }
            if stopped {
                s.toast(format!("Analysis stopped: {count} candidates kept"));
            } else {
                s.toast(format!("Analysis complete: {count} new locally verified candidates"));
            }
            Ok(filmcraft_export::Report { frames: count as u64, ..Default::default() })
        })();
        if let Some(parts) = s.vod_unfinished_parts.get(&pending.job) {
            s.toast(format!("Analysis partly complete: {parts} parts unfinished"));
        } else if let Err(error) = &applied {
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
    if analysis_job(s, item).is_some() {
        return Err(bad("vod.analyze", "analysis already running"));
    }
    let cues: std::sync::Arc<[Cue]> = read(s, item)?.cues.into();
    if cues.is_empty() {
        return Err(bad("vod.analyze", "Import subtitles or transcribe the recording first"));
    }
    let version = data::current_version(s, item);
    // what was found on this computer goes along as hints (kinds only: no names, no chat text)
    let hints: Vec<analysis::Hint> = data::recording(s, item)
        .and_then(|(db, rec)| db.signals(rec).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|r| analysis::Hint { at_ms: r.start_ms, kind: r.kind })
        .collect();
    let count = cues.len();
    spawn_analysis(s, item, AnalysisInput::Single { cues: cues.clone(), version }, count, move |progress, found| {
        analysis::analyze(&cues, &hints, progress, &provider, found)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_analysis(
    s: &mut Session,
    item: ItemId,
    input: AnalysisInput,
    count: usize,
    run: impl FnOnce(&filmcraft_export::Progress, &std::sync::Mutex<Vec<Candidate>>) -> std::result::Result<AnalysisCompletion, String> + Send + 'static,
) -> Result<Value> {
    let (cmd, label, thread) = if matches!(input, AnalysisInput::Group(_)) {
        (group::ANALYZE, "VOD group dialogue analysis", "vod-group-analysis")
    } else {
        ("vod.analyze", "VOD transcript analysis", "vod-transcript-analysis")
    };
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let job = crate::Job::new(id, label.into(), crate::JobKind::Other);
    let output = std::sync::Arc::new(std::sync::Mutex::new(None));
    let found = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let pending = PendingAnalysis { job: id, item, epoch: s.document_epoch, input, found: found.clone(), added: 0, error: None, result: output.clone() };
    let progress = job.progress.clone();
    let run = move || {
        let result = run(&progress, &found);
        *output.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    std::thread::Builder::new().name(thread.into()).spawn(run).map_err(|e| bad(cmd, e.to_string()))?;
    s.jobs.push(job);
    s.vod_jobs.push(pending);
    Ok(json!({"job":id,"cues":count}))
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
fn ordinary_version_cues(s: &Session, item: ItemId, version: i64) -> Result<Vec<Cue>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        data::version_cues(s, item, version)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, item, version);
        Err(bad("vod", "Saved subtitle versions are available on desktop only"))
    }
}

fn candidate_subtitles(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let version = p["version"].as_i64().ok_or_else(|| bad("vod.candidate.subtitles", "need a subtitle version"))?;
    let start = p["start_ms"].as_i64().unwrap_or(0);
    let end = p["end_ms"].as_i64().unwrap_or(i64::MAX);
    let mut cues = ordinary_version_cues(s, item, version)?;
    cues.retain(|cue| cue.end_ms > start && cue.start_ms < end);
    Ok(json!(cues))
}

#[cfg(not(target_arch = "wasm32"))]
fn export_versions(s: &Session, item: ItemId, group: bool) -> Result<BTreeSet<i64>> {
    let (db, recording) = data::recording(s, item).ok_or_else(|| bad("vod.export", "The candidate's subtitle version is unavailable"))?;
    if group {
        let versions = db.group_versions(recording).map_err(|e| bad("vod.export", e.to_string()))?;
        Ok(versions.into_iter().map(|(version, _)| version.id).collect())
    } else {
        let versions = db.transcripts(recording).map_err(|e| bad("vod.export", e.to_string()))?;
        Ok(versions.into_iter().filter(|version| version.complete).map(|version| version.id).collect())
    }
}

#[cfg(target_arch = "wasm32")]
fn export_versions(_: &Session, _: ItemId, _: bool) -> Result<BTreeSet<i64>> {
    Err(bad("vod.export", "Saved subtitle versions are available on desktop only"))
}

fn export(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let group = p["group"].as_bool() == Some(true);
    let mut review = if group { Review { candidates: model::load_candidates(&s.project, item)?, ..Default::default() } } else { read(s, item)? };
    let mut accepted = std::mem::take(&mut review.candidates);
    accepted.retain(|c| c.status == Status::Keep && c.group_version_id.is_some() == group);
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
    let spans = accepted.iter().map(|c| export_span(s, item, c)).collect::<Result<Vec<_>>>()?;
    let bound_version = |candidate: &Candidate| candidate.group_version_id.or(candidate.transcript_version_id);
    let versions = if accepted.iter().zip(&spans).any(|(c, span)| bound_version(c).is_some() && !matches!(span, ExportSpan::Refined { .. })) {
        export_versions(s, item, group)?
    } else {
        BTreeSet::new()
    };
    let missing_subtitles = |candidate: &Candidate, span: ExportSpan| {
        !matches!(span, ExportSpan::Refined { .. }) && bound_version(candidate).is_some_and(|id| !versions.contains(&id))
    };
    let mut source_ranges = Vec::new();
    let mut without_subtitles = Vec::new();
    for (c, &span) in accepted.iter().zip(&spans) {
        if matches!(span, ExportSpan::EmptyEdit(_)) {
            source_ranges.push(json!({"id":c.id, "title":c.title}));
        }
        if missing_subtitles(c, span) {
            without_subtitles.push(json!({"id":c.id, "title":c.title}));
        }
    }
    if !source_ranges.is_empty() || !without_subtitles.is_empty() || p.get("confirm").is_some() {
        let confirmation = json!({
            "item":item.0, "group":group, "path":base, "document":s.document_epoch, "revision":s.revision, "vodEpoch":s.vod_epoch,
            "sourceRanges":source_ranges, "withoutSubtitles":without_subtitles,
        });
        match p.get("confirm") {
            None => return Ok(json!({"confirmation":confirmation})),
            Some(shown) if shown != &confirmation => return Err(bad("vod.export", "The export changed. Choose Export again.")),
            Some(_) => {}
        }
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
    let mut refined_count = 0;
    let mut ordinary_versions = std::collections::BTreeMap::new();
    let prepared = (|| -> Result<Vec<PendingExport>> {
        let mut outputs = Vec::new();
        for (index, (c, &span)) in accepted.iter().zip(&spans).enumerate() {
            let title: String = filmcraft_format::autosave::file_stem(&c.title).chars().take(60).collect();
            let path = folder.join(format!("{:03} {title}.mp4", index + 1));
            let r = match span {
                ExportSpan::Source(r) | ExportSpan::EmptyEdit(r) => r,
                ExportSpan::Refined { sequence, span } => {
                    refined_count += 1;
                    let q = s.project.sequence(sequence).ok_or(EngineError::NoSequence)?;
                    let subtitles = refined_captions(q, group, span)
                        .filter(|d| !d.cues.is_empty())
                        .map(|d| filmcraft_captions::write(&d, filmcraft_captions::Format::Srt, filmcraft_captions::WriteOptions::default()))
                        .unwrap_or_default();
                    isolated.project = s.project.clone();
                    isolated.state.active_sequence = Some(sequence);
                    isolated.history.undo.clear();
                    let range = json!({"mode": "custom", "startTime": span.start.0, "endTime": span.end().0});
                    let queued = isolated.execute("export.queue.add", json!({"sequences":[sequence.0],"range":range,"path":path.to_string_lossy()}))?;
                    let queue = queued["added"][0].as_u64().ok_or_else(|| bad("vod.export", "queue did not accept the refined sequence"))?;
                    outputs.push(PendingExport { queue, path, notes: notes(c), subtitles });
                    continue;
                }
            };
            isolated.project = source_project.clone();
            isolated.history.undo.clear();
            let seq = isolated.edit("Source-only Sequence", |p, st| {
                let id = p.new_sequence(&c.title, settings.clone(), 1, 1, None);
                st.active_sequence = Some(id);
                Ok(id)
            })?;
            isolated.execute("timeline.place", json!({"item":item.0,"sourceIn":r.start.0,"duration":r.duration.0,"time":0}))?;
            let mut doc = filmcraft_captions::Document::default();
            let group_lines;
            let lines = if missing_subtitles(c, span) {
                &[]
            } else if let Some(version) = c.group_version_id {
                group_lines = group_cues(s, item, Some(version), r)?.1;
                group_lines.as_slice()
            } else if let Some(version) = c.transcript_version_id {
                use std::collections::btree_map::Entry;
                match ordinary_versions.entry(version) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(ordinary_version_cues(s, item, version)?),
                }
                .as_slice()
            } else {
                &review.cues
            };
            for q in lines {
                let a = Tick::from_units(q.start_ms, 1000).max(r.start);
                let b = Tick::from_units(q.end_ms, 1000).min(r.end());
                if b > a {
                    let Some(text) = filmcraft_captions::vod_srt_text(&q.text) else { continue };
                    doc.cues.push(filmcraft_captions::Cue {
                        start: filmcraft_captions::Tick((a - r.start).0),
                        end: filmcraft_captions::Tick((b - r.start).0),
                        text: text.into_owned(),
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
    Ok(json!({"folder":folder.to_string_lossy(),"added":added,"refined":refined_count}))
}
pub fn commands() -> Vec<CommandSpec> {
    let mut commands = vec![
        spec("vod.inspect", "Inspect VOD Review", r#"{"item":id?}"#, inspect, false),
        spec("vod.candidate", "Add VOD Candidate", r#"{"item":id?,"start":ticks,"end":ticks,"title":str?,"group_version_id":int?}"#, create, true),
        spec(
            "vod.candidate.set",
            "Edit VOD Candidate",
            r#"{"item":id?,"id":id,"title":str?,"start":ticks?,"end":ticks?,"status":"pending"|"keep"|"skip"?}"#,
            review::set,
            true,
        ),
        spec("vod.candidate.delete", "Delete VOD Candidates", r#"{"item":id?,"ids":[id]}"#, review::delete, true),
        spec("vod.candidate.merge", "Merge VOD Candidates", r#"{"item":id?,"id":id,"next":id}"#, review::merge, true),
        spec("vod.review.select", "Review VOD Candidate in Source", r#"{"item":id?,"id":id}"#, review::select, true),
        spec(
            "vod.folders.ensure",
            "Ensure VOD Default Folders",
            "{}",
            |s, _| {
                if let Some(exe_dir) = s.desktop_exe_dir.clone() {
                    for folder in crate::desktop_folders::Folder::ALL {
                        let path = folder.resolve(&s.prefs.folders, &exe_dir);
                        let custom = match folder {
                            crate::desktop_folders::Folder::Projects => &s.prefs.folders.projects,
                            crate::desktop_folders::Folder::Materials => &s.prefs.folders.materials,
                            crate::desktop_folders::Folder::Exports => &s.prefs.folders.exports,
                        };
                        if custom.trim().is_empty() && !path.is_dir() {
                            std::fs::create_dir_all(&path).map_err(|e| bad("vod.folders.ensure", format!("{}: {e}", path.display())))?;
                        }
                    }
                }
                Ok(Value::Null)
            },
            false,
        ),
        spec(speakers::INFO, "Inspect Caption Track Name", r#"{"track":id|"C1"}"#, speakers::info, false),
        spec(speakers::RENAME, "Rename Caption Track", r#"{"track":id|"C1","name":str,"syncRecording":bool?}"#, speakers::rename, true),
        spec("vod.openEdit", "Open Candidate Edit", r#"{"item":id?,"id":id}"#, open_edit, true),
        spec("vod.openWhole", "Open Whole Recording with Subtitles", r#"{"item":id?,"group":bool?}"#, open_whole, true),
        spec("vod.subtitles", "Import Source Subtitles", r#"{"item":id?,"path":str}"#, subtitles, true),
        spec(
            "vod.candidate.subtitles",
            "Read Candidate Subtitle Version",
            r#"{"item":id?,"version":int,"start_ms":int?,"end_ms":int?}"#,
            candidate_subtitles,
            false,
        ),
        spec("vod.attachments", "Import Subtitles and Danmaku Saved Beside the Recording", r#"{"item":id?}"#, attachments, true),
        spec("vod.transcript", "Use Source Transcript", r#"{"item":id?}"#, transcript, true),
        spec("vod.danmaku", "Import Source Danmaku", r#"{"item":id?,"path":str}"#, danmaku, true),
        spec("vod.export", "Queue Accepted Clip Exports", r#"{"item":id?,"path":str,"group":bool?,"confirm":object?}"#, export, true),
    ];
    #[cfg(not(target_arch = "wasm32"))]
    commands.extend([
        spec("vod.analyze", "Analyze Source Transcript", r#"{"item":id?,"consent":true,"destination":object}"#, analyze, false),
        spec("vod.group.importSubtitles", "Import Group Subtitles", r#"{"item":id?,"path":str}"#, group::import_subtitles, false),
        spec("vod.group.versions", "List Group Subtitle Versions", r#"{"item":id?}"#, group::versions, false),
        spec("vod.group.switch", "Use Group Subtitle Version", r#"{"item":id?,"version":int}"#, group::switch, false),
        spec("vod.group.status", "Status of Prepared Group Subtitles", r#"{"item":id?}"#, group::status, false),
        spec("vod.group.subtitles", "Read Group Subtitle Version", r#"{"item":id?,"version_id":int?,"start_ms":int?,"end_ms":int?}"#, group::subtitles, false),
        spec(group::CORRECT_SPEAKERS, "Correct Group Subtitle Speakers", r#"{"item":id?,"version":int,"edits":object}"#, group::correct_speakers, false),
        spec(group::FREEZE_DIALOGUE, "Use Ordinary Dialogue in Group Mode", r#"{"item":id?,"version":int}"#, group::freeze_dialogue, false),
        spec("vod.group.highlights", "Find Group Highlights Locally", r#"{"item":id?,"version":int}"#, signals::group_highlights, true),
        spec(group::PREPARE, "Prepare Group Dialogue Confirmation", r#"{"item":id?,"version":int?,"dialogueOnly":bool?}"#, group::prepare, false),
        spec(
            group::ANALYZE,
            "Analyze Group Dialogue",
            r#"{"item":id?,"version":int?,"dialogueOnly":bool?,"consent":true,"destination":object,"receipt":str}"#,
            group::start,
            false,
        ),
        spec(group::RESTORE, "Restore Group Suggestions", r#"{"item":id?,"version":int}"#, group::restore, true),
        spec(group_proofread::PREPARE, "Prepare Group Proofreading", r#"{"item":id?,"version":int}"#, group_proofread::prepare, false),
        spec(
            group_proofread::START,
            "Proofread Group Subtitles",
            r#"{"item":id?,"version":int,"consent":true,"destination":object,"receipt":str}"#,
            group_proofread::start,
            false,
        ),
        spec(group_proofread::LIST, "List Group Proofreading Suggestions", r#"{"item":id?,"version":int}"#, group_proofread::list, false),
        spec(
            group_proofread::SET,
            "Answer Group Proofreading Suggestions",
            r#"{"item":id?,"version":int,"ids":[int],"state":"pending|accepted|ignored"}"#,
            group_proofread::set,
            false,
        ),
        spec(group_proofread::APPLY, "Apply Group Proofreading Suggestions", r#"{"item":id?,"version":int}"#, group_proofread::apply, false),
        spec(
            group_transcribe::START,
            "Recognize Group Speech",
            r#"{"item":id?,"source":"auto|group|ordinary|sensevoice"?,"version":int?,"resume":int?,"restart":bool?,"language":"auto|zh|en|yue|ja|ko"?}"#,
            group_transcribe::start,
            false,
        ),
        spec(
            group_transcribe::STATUS,
            "Group Recognition Status",
            r#"{"item":id?,"source":"auto|group|ordinary|sensevoice"?,"version":int?,"resume":int?}"#,
            group_transcribe::status,
            false,
        ),
        spec("vod.transcripts", "List Subtitle Versions", r#"{"item":id?}"#, data::versions, false),
        spec("vod.transcript.use", "Use Subtitle Version", r#"{"item":id?,"id":int}"#, data::use_version, true),
        spec("vod.transcript.delete", "Delete Subtitle Version", r#"{"item":id?,"id":int}"#, data::delete_version, true),
        spec("vod.proofread", "Proofread Subtitles with AI", r#"{"item":id?,"consent":true,"destination":object}"#, proofread::proofread, false),
        spec("vod.suggestions", "List Proofreading Suggestions", r#"{"item":id?}"#, proofread::list, false),
        spec("vod.suggestion.set", "Answer Proofreading Suggestion", r#"{"item":id?,"id":int,"state":"pending|accepted|ignored"}"#, proofread::set, false),
        spec(
            "vod.suggestions.set",
            "Answer Proofreading Suggestions",
            r#"{"item":id?,"ids":[int],"state":"pending|accepted|ignored"}"#,
            proofread::set_batch,
            false,
        ),
        spec("vod.suggestions.apply", "Apply Accepted Suggestions", r#"{"item":id?}"#, proofread::apply, false),
        spec("vod.highlights", "Find Highlights", r#"{"item":id?}"#, signals::highlights, true),
        spec("vod.danmaku.offset", "Calibrate Danmaku", r#"{"item":id?,"ms":int}"#, data::offset, true),
        spec("vod.mode", "Review Mode", r#"{"item":id?}"#, data::mode, false),
        spec("vod.mode.set", "Set Review Mode", r#"{"item":id?,"mode":"single|group","speakers":int?}"#, data::set_mode, false),
        spec("vod.transcribe", "Recognize Speech", r#"{"item":id?,"model":"id?","language":"auto|zh|en|yue|ja|ko?"}"#, asr::transcribe, false),
        spec("vod.asr.status", "Speech Models", "{}", asr::status, false),
        spec("vod.asr.use", "Choose Speech Model", r#"{"model":"id?","device":"auto|cpu?"}"#, asr::select, false),
        spec("vod.asr.folder", "Speech Model Folder", r#"{"path":"string"}"#, asr::folder, false),
        spec("vod.asr.download", "Download Speech Model", r#"{"model":"id","mirror":bool?}"#, asr::download, false),
    ]);
    #[cfg(not(target_arch = "wasm32"))]
    commands.extend(group_runtime::commands());
    #[cfg(all(not(target_arch = "wasm32"), debug_assertions))]
    commands.push(spec("vod.group.import", "Debug: Import Group JSON Manifest", r#"{"item":id?,"path":str}"#, group::import_manifest, false));
    commands
}
fn spec(id: &'static str, label: &'static str, params: &'static str, run: fn(&mut Session, &Value) -> Result<Value>, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu: &[], shortcut: None, params, enabled: always, run, journal, named: NamedKeys::NONE }
}
