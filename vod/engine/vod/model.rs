//! VOD data model v2.
//!
//! A candidate *is* a native source range marker on the recording: its name is the title, its
//! comment the reason, its range the candidate range, and its color mirrors the review status. Only
//! what a marker cannot hold lives in [`CandidateMeta`], keyed by marker id under [`V2_KEY`].
//! Any range marker without metadata is a pending manual candidate; metadata whose marker is gone
//! is ignored and dropped on the next write. Point markers are never candidates.
//!
//! Legacy inline subtitles and chat live under [`V1_KEY`]. Candidate-only reads and writes do
//! not load them; [`Review`] is the facade that joins candidates with subtitles and chat.

use super::{Candidate, Chat, Cue, GroupAnalysisWindow, GroupEvidence, HighlightScores, MAX_TEXT, Review};
use crate::EngineError;
use crate::commands::bad;
use filmcraft_project::{ItemId, ItemKind, Label, Marker, MarkerId, MarkerKind, Project};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const V1_KEY: &str = "vod-scout.review.v1";
pub(super) const V2_KEY: &str = "vod-scout.v2";
const GROUP_KEY: &str = "vod-scout.group.v1";
const GROUP_APPLICATIONS: &str = "vod-scout.group-applied.v1";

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

/// The marker state at the last VOD write, so native changes remain undoable with the marker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct MarkerState {
    start: i64,
    end: i64,
    title: String,
    comment: String,
}

/// What a candidate needs beyond its marker.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CandidateMeta {
    pub status: Status,
    pub origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scores: Option<HighlightScores>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<super::EventEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_ms: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub topic: String,
    /// Alternative AI titles; the main title is the marker name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alt_titles: Vec<String>,
    /// The AI's one-sentence reason; the category is the marker comment.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cues: Option<CueSpan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_version_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    marker_state: Option<MarkerState>,
    /// The user changed the title, comment or range after the candidate was proposed.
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

#[derive(Deserialize, Serialize)]
struct GroupMarker {
    version_id: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dialogue_only: bool,
    start: i64,
    end: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence: Option<GroupEvidence>,
}

const VERSION: u32 = 2;

fn markers(project: &Project, item: ItemId) -> Option<&[Marker]> {
    project.item(item)?.as_media().map(|m| m.markers.as_slice())
}

fn parse<T: for<'de> Deserialize<'de> + Default>(project: &Project, item: ItemId, key: &str) -> crate::Result<T> {
    match project.item(item).and_then(|i| i.metadata.get(key)) {
        Some(text) if text.len() as u64 <= MAX_TEXT => serde_json::from_str(text).map_err(|e| bad("vod", format!("invalid saved VOD data: {e}"))),
        Some(_) => Err(bad("vod", "saved VOD data exceeds 8 MiB")),
        None => Ok(T::default()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LegacyCandidates {
    candidates: Vec<Candidate>,
}

fn check_version(version: u32) -> crate::Result<()> {
    if version > VERSION {
        return Err(bad("vod", "this recording's review was saved by a newer version"));
    }
    Ok(())
}

fn with_markers(project: &Project, item: ItemId, legacy: Vec<Candidate>) -> crate::Result<Vec<Candidate>> {
    let mut data: VodData = parse(project, item, V2_KEY)?;
    check_version(data.version)?;
    let mut group: BTreeMap<u64, GroupMarker> = parse(project, item, GROUP_KEY)?;
    let mut ranges: Vec<_> = markers(project, item).unwrap_or_default().iter().filter(|m| m.duration > Tick::ZERO).collect();
    ranges.sort_unstable_by_key(|m| m.id.0);
    let mut candidates = Vec::with_capacity(ranges.len() + legacy.len());
    candidates.extend(ranges.into_iter().map(|m| {
        let mut c = candidate(m, data.candidates.remove(&m.id.0).unwrap_or_default());
        if let Some(binding) = group.remove(&c.id) {
            c.group_version_id = Some(binding.version_id);
            c.group_dialogue_only = binding.dialogue_only;
            c.group_evidence = binding.evidence;
            if (binding.start, binding.end) != (c.start, c.end) {
                c.invalidate_range_evidence();
            }
        }
        c
    }));
    candidates.extend(legacy);
    Ok(candidates)
}

/// Candidates in marker creation order, followed by any unmigrated v1 candidates. The inline
/// subtitle and chat arrays are skipped rather than materialized.
pub(super) fn load_candidates(project: &Project, item: ItemId) -> crate::Result<Vec<Candidate>> {
    with_markers(project, item, parse::<LegacyCandidates>(project, item, V1_KEY)?.candidates)
}

/// Selecting a candidate needs only its bounds, not a copy of every marker and its metadata.
pub(super) fn candidate_bounds(project: &Project, item: ItemId, id: u64) -> crate::Result<Option<(Tick, Tick)>> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct SavedVersion {
        version: u32,
    }

    check_version(parse::<SavedVersion>(project, item, V2_KEY)?.version)?;
    if let Some(marker) = markers(project, item).unwrap_or_default().iter().find(|m| m.id.0 == id && m.duration > Tick::ZERO) {
        return Ok(Some((marker.start, Tick(marker.start.0.saturating_add(marker.duration.0)))));
    }
    let legacy: LegacyCandidates = parse(project, item, V1_KEY)?;
    Ok(legacy.candidates.into_iter().find(|c| c.id == id).map(|c| (Tick(c.start), Tick(c.end))))
}

fn candidate(marker: &Marker, meta: CandidateMeta) -> Candidate {
    let start = marker.start.0;
    let end = start.saturating_add(marker.duration.0);
    let range_changed = meta.marker_state.as_ref().is_some_and(|saved| (saved.start, saved.end) != (start, end));
    let text_changed = meta.marker_state.is_some_and(|saved| saved.title != marker.name || saved.comment != marker.comment);
    let (start_id, end_id, reference_ids) = meta.cues.map(|span| (Some(span.start), Some(span.end), span.references)).unwrap_or_default();
    let mut c = Candidate {
        id: marker.id.0,
        start,
        end,
        title: marker.name.clone(),
        reason: marker.comment.clone(),
        status: meta.status,
        alt_titles: meta.alt_titles,
        why: meta.why,
        source: meta.origin,
        edited: meta.edited || text_changed,
        start_id,
        end_id,
        reference_ids,
        score: meta.score.unwrap_or_default(),
        scores: meta.scores,
        event: meta.event,
        highlight_id: meta.highlight_id,
        highlight_ms: meta.highlight_ms,
        topic: meta.topic,
        edit_sequence: meta.edit_sequence,
        group_version_id: None,
        group_dialogue_only: false,
        group_evidence: None,
        transcript_version_id: meta.transcript_version_id,
    };
    if range_changed {
        c.invalidate_range_evidence();
    }
    c
}

fn meta(candidate: &Candidate) -> CandidateMeta {
    CandidateMeta {
        status: candidate.status,
        origin: candidate.source,
        score: (candidate.score > 0 || candidate.source == Origin::Ai).then_some(candidate.score),
        scores: candidate.scores,
        event: candidate.event,
        highlight_id: candidate.highlight_id,
        highlight_ms: candidate.highlight_ms,
        topic: candidate.topic.clone(),
        alt_titles: candidate.alt_titles.clone(),
        why: candidate.why.clone(),
        cues: candidate.start_id.zip(candidate.end_id).map(|(start, end)| CueSpan { start, end, references: candidate.reference_ids.clone() }),
        transcript_version_id: candidate.transcript_version_id,
        marker_state: Some(MarkerState { start: candidate.start, end: candidate.end, title: candidate.title.clone(), comment: candidate.reason.clone() }),
        edited: candidate.edited,
        edit_sequence: candidate.edit_sequence,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn load_inline_cues(project: &Project, item: ItemId) -> crate::Result<Vec<Cue>> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct InlineCues {
        cues: Vec<Cue>,
    }

    Ok(parse::<InlineCues>(project, item, V1_KEY)?.cues)
}

/// The review of `item` (a root media item): candidates from its range markers (in creation order,
/// so the newest is last), everything else from the v1 JSON. Unmigrated v1 candidates (from data
/// written after load, e.g. by tests) are appended with their old ids and migrate on the next write.
pub(super) fn load(project: &Project, item: ItemId) -> crate::Result<Review> {
    let mut review: Review = parse(project, item, V1_KEY)?;
    review.candidates = with_markers(project, item, std::mem::take(&mut review.candidates))?;
    Ok(review)
}

/// Write the full review, borrowing the inline subtitle and chat payloads that belong in the
/// project. The newest candidate id is known from the markers just written.
pub(super) fn store(project: &mut Project, item: ItemId, candidates: &[Candidate], cues: &[Cue], chat: &[Chat]) -> crate::Result<Option<u64>> {
    #[derive(Serialize)]
    struct InlineReview<'a> {
        candidates: [(); 0],
        cues: &'a [Cue],
        chat: &'a [Chat],
    }

    let text = serde_json::to_string(&InlineReview { candidates: [], cues, chat }).map_err(|e| bad("vod", e.to_string()))?;
    store_markers(project, item, candidates, Some(text))
}

/// Write candidates without changing the inline subtitle and chat data. The only time the v1
/// JSON needs rewriting here is when its old candidates are replaced by native range markers.
pub(super) fn store_candidates(project: &mut Project, item: ItemId, candidates: &[Candidate]) -> crate::Result<Option<u64>> {
    let legacy: LegacyCandidates = parse(project, item, V1_KEY)?;
    let inline = if legacy.candidates.is_empty() { None } else { Some(without_legacy_candidates(project, item)?) };
    store_markers(project, item, candidates, inline)
}

pub(super) fn group_applications(project: &Project, item: ItemId) -> crate::Result<BTreeSet<GroupAnalysisWindow>> {
    parse(project, item, GROUP_APPLICATIONS)
}

pub(super) fn store_group_applications(project: &mut Project, item: ItemId, applied: &BTreeSet<GroupAnalysisWindow>) -> crate::Result<()> {
    if !applied.is_empty() {
        let text = serde_json::to_string(applied).map_err(|e| bad("vod", e.to_string()))?;
        if text.len() as u64 > MAX_TEXT {
            return Err(bad("vod", "VOD data exceeds 8 MiB"));
        }
        let entry = project.item_mut(item).ok_or_else(|| bad("vod", "source removed"))?;
        entry.metadata.insert(GROUP_APPLICATIONS.into(), text);
    }
    Ok(())
}

fn without_legacy_candidates(project: &Project, item: ItemId) -> crate::Result<String> {
    let mut inline: serde_json::Map<String, serde_json::Value> = parse(project, item, V1_KEY)?;
    inline.remove("candidates");
    serde_json::to_string(&inline).map_err(|e| bad("vod", e.to_string()))
}

/// Candidates become range markers and their metadata. Point markers are untouched.
fn store_markers(project: &mut Project, item: ItemId, candidates: &[Candidate], inline: Option<String>) -> crate::Result<Option<u64>> {
    let mut existing: BTreeSet<u64> =
        markers(project, item).ok_or_else(|| bad("vod", "source removed"))?.iter().filter(|m| m.duration > Tick::ZERO).map(|m| m.id.0).collect();
    let mut data = VodData { version: VERSION, candidates: BTreeMap::new() };
    let mut group = BTreeMap::new();
    let mut placed = BTreeMap::new();
    for c in candidates {
        let id = if existing.remove(&c.id) { MarkerId(c.id) } else { MarkerId(project.alloc_id()) };
        placed.insert(id.0, c);
        data.candidates.insert(id.0, meta(c));
        if let Some(version_id) = c.group_version_id {
            group
                .insert(id.0, GroupMarker { version_id, dialogue_only: c.group_dialogue_only, start: c.start, end: c.end, evidence: c.group_evidence.clone() });
        }
    }
    let data = serde_json::to_string(&data).map_err(|e| bad("vod", e.to_string()))?;
    if inline.as_ref().map_or(0, String::len).max(data.len()) as u64 > MAX_TEXT {
        return Err(bad("vod", "VOD data exceeds 8 MiB"));
    }
    let entry = project.item_mut(item).ok_or_else(|| bad("vod", "source removed"))?;
    let ItemKind::Media(media) = &mut entry.kind else { return Err(EngineError::Other("VOD source is not media".into())) };
    // Keep each surviving marker's own fields (author, url) and replace only what a candidate owns;
    // a custom colour is cleared so the marker shows the review status. Range markers the review no
    // longer has are dropped.
    media.markers.retain_mut(|old| {
        if old.duration == Tick::ZERO {
            return true;
        }
        let Some(c) = placed.remove(&old.id.0) else { return false };
        old.start = Tick(c.start);
        old.duration = Tick(c.end.saturating_sub(c.start));
        if old.name != c.title {
            old.name.clone_from(&c.title);
        }
        if old.comment != c.reason {
            old.comment.clone_from(&c.reason);
        }
        old.color = c.status.label();
        old.custom_color = None;
        true
    });
    media.markers.extend(placed.into_iter().map(|(id, c)| Marker {
        url: String::new(),
        author: String::new(),
        custom_color: None,
        id: MarkerId(id),
        start: Tick(c.start),
        duration: Tick(c.end.saturating_sub(c.start)),
        name: c.title.clone(),
        comment: c.reason.clone(),
        kind: MarkerKind::Comment,
        color: c.status.label(),
    }));
    media.markers.sort_unstable_by_key(|m| (m.start, m.id.0));
    let newest = media.markers.iter().filter(|m| m.duration > Tick::ZERO).map(|m| m.id.0).max();
    if let Some(text) = inline {
        entry.metadata.insert(V1_KEY.into(), text);
    }
    entry.metadata.insert(V2_KEY.into(), data);
    if group.is_empty() {
        entry.metadata.remove(GROUP_KEY);
    } else {
        let group = serde_json::to_string(&group).map_err(|e| bad("vod", e.to_string()))?;
        entry.metadata.insert(GROUP_KEY.into(), group);
    }
    Ok(newest)
}

/// Seed the comparison for old v2 projects before their markers can be edited. The saved marker
/// is the only title/range baseline available for those projects.
fn seed_marker_states(project: &mut Project, item: ItemId) -> crate::Result<()> {
    let mut data: VodData = parse(project, item, V2_KEY)?;
    check_version(data.version)?;
    if data.candidates.is_empty() {
        return Ok(());
    }
    let mut changed = false;
    for marker in markers(project, item).unwrap_or_default().iter().filter(|m| m.duration > Tick::ZERO) {
        if let Some(meta) = data.candidates.get_mut(&marker.id.0)
            && meta.marker_state.is_none()
        {
            let start = marker.start.0;
            meta.marker_state =
                Some(MarkerState { start, end: start.saturating_add(marker.duration.0), title: marker.name.clone(), comment: marker.comment.clone() });
            changed = true;
        }
    }
    if changed {
        let text = serde_json::to_string(&data).map_err(|e| bad("vod", e.to_string()))?;
        if text.len() as u64 > MAX_TEXT {
            return Err(bad("vod", "VOD data exceeds 8 MiB"));
        }
        let entry = project.item_mut(item).ok_or_else(|| bad("vod", "source removed"))?;
        entry.metadata.insert(V2_KEY.into(), text);
    }
    Ok(())
}

/// Load-time migration: v1 candidates become range markers and older v2 candidates gain marker
/// comparisons. Runs without an undo step because it is part of opening the document.
pub fn migrate_v1(project: &mut Project) {
    let pending: Vec<ItemId> = project
        .items
        .values()
        .filter(|i| i.as_media().is_some() && (i.metadata.contains_key(V1_KEY) || i.metadata.contains_key(V2_KEY)))
        .map(|i| i.id)
        .collect();
    for item in pending {
        let migrated: crate::Result<()> = (|| {
            let legacy: LegacyCandidates = parse(project, item, V1_KEY)?;
            if !legacy.candidates.is_empty() {
                let candidates = with_markers(project, item, legacy.candidates)?;
                let inline = without_legacy_candidates(project, item)?;
                store_markers(project, item, &candidates, Some(inline))?;
            } else {
                seed_marker_states(project, item)?;
            }
            Ok(())
        })();
        if let Err(e) = migrated {
            log::warn!("VOD candidates on item {} were not migrated: {e}", item.0);
        }
    }
}
