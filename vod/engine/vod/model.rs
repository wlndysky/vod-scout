//! VOD data model v2.
//!
//! A candidate *is* a native source range marker on the recording: its name is the title, its
//! comment the reason, its range the candidate range, and its color mirrors the review status. Only
//! what a marker cannot hold lives in [`CandidateMeta`], keyed by marker id under [`V2_KEY`].
//! Any range marker without metadata is a pending manual candidate; metadata whose marker is gone
//! is ignored and dropped on the next write. Point markers are never candidates.
//!
//! Subtitles, danmaku and alignment still live in the v1 JSON under [`V1_KEY`] until they move to
//! native transcripts and the session cache; [`Review`] remains the facade that joins both.

use super::{Candidate, MAX_TEXT, Review};
use crate::EngineError;
use crate::commands::bad;
use filmcraft_project::{ItemId, ItemKind, Label, Marker, MarkerId, MarkerKind, Project};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const V1_KEY: &str = "vod-scout.review.v1";
pub(super) const V2_KEY: &str = "vod-scout.v2";

/// Review decision on a candidate. Colour on the marker mirrors it; text and icons carry it too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    #[default]
    Pending,
    /// v1 data says `accepted`.
    #[serde(alias = "accepted")]
    Keep,
    /// v1 data says `rejected`.
    #[serde(alias = "rejected")]
    Skip,
}

impl Status {
    /// Marker colour on the Source ruler and in the Markers panel.
    pub fn label(self) -> Label {
        match self {
            Self::Pending => Label::Yellow,
            Self::Keep => Label::Green,
            Self::Skip => Label::Brown,
        }
    }
}

/// Where a candidate came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    #[default]
    Manual,
    /// AI analysis of the transcript.
    Ai,
    /// A superchat / gift / membership thanks moment found in the transcript or danmaku.
    Thanks,
    /// A danmaku heat peak.
    Danmaku,
    /// Laughter or applause heard in the recording.
    Reaction,
}

/// Transcript cues an AI candidate cites. Cleared whenever the candidate range changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CueSpan {
    pub start: u64,
    pub end: u64,
    pub references: Vec<u64>,
}

/// What a candidate needs beyond its marker.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CandidateMeta {
    pub status: Status,
    pub origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    /// Alternative AI titles; the main title is the marker name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alt_titles: Vec<String>,
    /// The AI's one-sentence reason; the category is the marker comment.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cues: Option<CueSpan>,
    /// The user changed the title or range after the candidate was proposed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// Legacy per-candidate edit sequence; goes away once candidates no longer open their own sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_sequence: Option<ItemId>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VodData {
    /// [`VERSION`] when written; data from a newer build is refused rather than half-read.
    pub version: u32,
    pub candidates: BTreeMap<u64, CandidateMeta>,
}

const VERSION: u32 = 2;

fn markers(project: &Project, item: ItemId) -> Option<&Vec<Marker>> {
    project.item(item)?.as_media().map(|m| &m.markers)
}

fn parse<T: for<'de> Deserialize<'de> + Default>(project: &Project, item: ItemId, key: &str) -> crate::Result<T> {
    match project.item(item).and_then(|i| i.metadata.get(key)) {
        Some(text) if text.len() as u64 <= MAX_TEXT => serde_json::from_str(text).map_err(|e| bad("vod", format!("invalid saved VOD data: {e}"))),
        Some(_) => Err(bad("vod", "saved VOD data exceeds 8 MiB")),
        None => Ok(T::default()),
    }
}

fn candidate(marker: &Marker, meta: &CandidateMeta) -> Candidate {
    let cues = meta.cues.clone().unwrap_or_default();
    Candidate {
        id: marker.id.0,
        start: marker.start.0,
        end: marker.start.0.saturating_add(marker.duration.0),
        title: marker.name.clone(),
        reason: marker.comment.clone(),
        status: meta.status,
        alt_titles: meta.alt_titles.clone(),
        why: meta.why.clone(),
        source: meta.origin,
        edited: meta.edited,
        start_id: meta.cues.as_ref().map(|c| c.start),
        end_id: meta.cues.as_ref().map(|c| c.end),
        reference_ids: cues.references,
        score: meta.score.unwrap_or_default(),
        edit_sequence: meta.edit_sequence,
    }
}

fn meta(candidate: &Candidate) -> CandidateMeta {
    CandidateMeta {
        status: candidate.status,
        origin: candidate.source,
        score: (candidate.score > 0 || candidate.source == Origin::Ai).then_some(candidate.score),
        alt_titles: candidate.alt_titles.clone(),
        why: candidate.why.clone(),
        cues: candidate.start_id.zip(candidate.end_id).map(|(start, end)| CueSpan { start, end, references: candidate.reference_ids.clone() }),
        edited: candidate.edited,
        edit_sequence: candidate.edit_sequence,
    }
}

/// The review of `item` (a root media item): candidates from its range markers (in creation order,
/// so the newest is last), everything else from the v1 JSON. Unmigrated v1 candidates (from data
/// written after load, e.g. by tests) are appended with their old ids and migrate on the next write.
pub(super) fn load(project: &Project, item: ItemId) -> crate::Result<Review> {
    let mut review: Review = parse(project, item, V1_KEY)?;
    let data: VodData = parse(project, item, V2_KEY)?;
    if data.version > VERSION {
        return Err(bad("vod", "this recording's review was saved by a newer version"));
    }
    let legacy = std::mem::take(&mut review.candidates);
    let mut ranges: Vec<&Marker> = markers(project, item).map(|m| m.iter().filter(|m| m.duration > Tick::ZERO).collect()).unwrap_or_default();
    ranges.sort_by_key(|m| m.id.0);
    review.candidates = ranges.into_iter().map(|m| candidate(m, data.candidates.get(&m.id.0).unwrap_or(&CandidateMeta::default()))).collect();
    review.candidates.extend(legacy);
    Ok(review)
}

/// Writes `review` back: candidates become range markers (new ones get fresh project ids, removed
/// ones are deleted, point markers are untouched) and their metadata; the rest goes to the v1 JSON.
pub(super) fn store(project: &mut Project, item: ItemId, review: &Review) -> crate::Result<()> {
    let mut v1 = review.clone();
    let candidates = std::mem::take(&mut v1.candidates);
    let text = serde_json::to_string(&v1).map_err(|e| bad("vod", e.to_string()))?;
    let existing: Vec<u64> =
        markers(project, item).ok_or_else(|| bad("vod", "source removed"))?.iter().filter(|m| m.duration > Tick::ZERO).map(|m| m.id.0).collect();
    let mut data = VodData { version: VERSION, candidates: BTreeMap::new() };
    let mut placed: Vec<Marker> = Vec::with_capacity(candidates.len());
    for c in &candidates {
        let id = if existing.contains(&c.id) && !placed.iter().any(|m| m.id.0 == c.id) { MarkerId(c.id) } else { MarkerId(project.alloc_id()) };
        let meta = meta(c);
        placed.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id,
            start: Tick(c.start),
            duration: Tick(c.end.saturating_sub(c.start)),
            name: c.title.clone(),
            comment: c.reason.clone(),
            kind: MarkerKind::Comment,
            color: meta.status.label(),
        });
        data.candidates.insert(id.0, meta);
    }
    let data = serde_json::to_string(&data).map_err(|e| bad("vod", e.to_string()))?;
    if text.len().max(data.len()) as u64 > MAX_TEXT {
        return Err(bad("vod", "VOD data exceeds 8 MiB"));
    }
    let entry = project.item_mut(item).ok_or_else(|| bad("vod", "source removed"))?;
    let ItemKind::Media(media) = &mut entry.kind else { return Err(EngineError::Other("VOD source is not media".into())) };
    // Keep each surviving marker's own fields (author, url) and replace only what a candidate owns;
    // a custom colour is cleared so the marker shows the review status. Range markers the review no
    // longer has are dropped.
    let mut kept: Vec<Marker> = std::mem::take(&mut media.markers)
        .into_iter()
        .filter_map(|old| {
            if old.duration == Tick::ZERO {
                return Some(old);
            }
            let new = placed.iter().position(|m| m.id == old.id)?;
            let new = placed.remove(new);
            Some(Marker { start: new.start, duration: new.duration, name: new.name, comment: new.comment, color: new.color, custom_color: None, ..old })
        })
        .collect();
    kept.extend(placed);
    kept.sort_by_key(|m| (m.start, m.id.0));
    media.markers = kept;
    entry.metadata.insert(V1_KEY.into(), text);
    entry.metadata.insert(V2_KEY.into(), data);
    Ok(())
}

/// Load-time migration (like `still_migration`): v1 candidates on every media item become range
/// markers. Runs without an undo step because it is part of opening the document.
pub fn migrate_v1(project: &mut Project) {
    let pending: Vec<ItemId> = project
        .items
        .values()
        .filter(|i| i.as_media().is_some() && i.metadata.get(V1_KEY).is_some_and(|t| t.contains("\"candidates\":[{")))
        .map(|i| i.id)
        .collect();
    for item in pending {
        let migrated = load(project, item).and_then(|review| store(project, item, &review));
        if let Err(e) = migrated {
            log::warn!("VOD candidates on item {} were not migrated: {e}", item.0);
        }
    }
}
