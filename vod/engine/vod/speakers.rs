//! Display names are project edits. The work store and the caption cues retain anonymous speakers.
use crate::{EngineError, Result, Session, captions::track_param, commands::bad};
use filmcraft_project::{CaptionTrack, ItemId, Project, ProjectItem, TrackId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub(super) const INFO: &str = "captions.renameTrack.info";
pub(super) const RENAME: &str = "captions.renameTrack";
const TRACKS_KEY: &str = "vod-scout.speaker-tracks.v1";
const LABELS: [&str; 8] = ["S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8"];
pub(super) type TrackSpeakers = BTreeMap<u64, u8>;
type Aliases = BTreeMap<u8, String>;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Binding {
    pub item: ItemId,
    pub version: i64,
}

impl Binding {
    pub(super) fn cue_counts(self, s: &Session) -> Option<[u64; 8]> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (db, recording) = super::data::recording(s, self.item)?;
            db.group_speaker_cue_counts(recording, self.version).ok().flatten()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = s;
            None
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct GroupTracks {
    binding: Option<Binding>,
    speakers: TrackSpeakers,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cue_counts: Option<[u64; 8]>,
}

pub(super) fn speaker_label(speaker: u8) -> Option<&'static str> {
    LABELS.get(usize::from(speaker).wrapping_sub(1)).copied()
}

pub(super) fn speaker_number(label: &str) -> Option<u8> {
    LABELS.iter().zip(1..=8).find_map(|(&canonical, number)| (canonical == label).then_some(number))
}

fn aliases_key(version: i64) -> String {
    format!("vod-scout.speaker-aliases.v1.{version}")
}

fn alias_owner<'a>(project: &'a Project, key: &str) -> Option<(&'a ProjectItem, &'a str)> {
    // Group version ids are unique across recordings. A second import of the same recording
    // in the project can still use the same aliases even if its media item id differs.
    project.items.values().filter(|item| item.as_media().is_some()).find_map(|item| item.metadata.get(key).map(|v| (item, v.as_str())))
}

pub(super) fn aliases(project: &Project, version: i64) -> Result<Aliases> {
    let key = aliases_key(version);
    alias_owner(project, &key).map_or_else(|| Ok(Aliases::new()), |(_, data)| read_aliases(data))
}

fn read_aliases(data: &str) -> Result<Aliases> {
    serde_json::from_str(data).map_err(|e| bad(RENAME, format!("Invalid saved speaker aliases: {e}")))
}

fn saved_tracks(item: &ProjectItem) -> Result<Option<GroupTracks>> {
    item.metadata
        .get(TRACKS_KEY)
        .map(|data| serde_json::from_str(data).map_err(|e| bad(RENAME, format!("Invalid saved group speaker tracks: {e}"))))
        .transpose()
}

fn save_tracks(item: &mut ProjectItem, tracks: &GroupTracks) -> Result<()> {
    let data = serde_json::to_string(tracks).map_err(|e| EngineError::Other(e.to_string()))?;
    item.metadata.insert(TRACKS_KEY.into(), data);
    Ok(())
}

pub(super) fn remember(item: &mut ProjectItem, binding: Binding, speakers: TrackSpeakers, cue_counts: [u64; 8]) -> Result<()> {
    save_tracks(item, &GroupTracks { binding: Some(binding), speakers, cue_counts: Some(cue_counts) })
}

fn legacy_speaker(track: &CaptionTrack) -> Option<u8> {
    if !track.stack_speakers {
        return None;
    }
    let mut labels = track.captions.iter().filter_map(|caption| caption.speaker.as_deref());
    let label = labels.next()?;
    let number = speaker_number(label)?;
    labels.all(|other| other == label).then_some(number)
}

fn tracks_for(item: &ProjectItem) -> Result<GroupTracks> {
    if let Some(tracks) = saved_tracks(item)? {
        return Ok(tracks);
    }
    let sequence = item.as_sequence().ok_or(EngineError::NoSequence)?;
    let speakers = sequence.caption_tracks.iter().filter_map(|track| legacy_speaker(track).map(|speaker| (track.id.0, speaker))).collect();
    Ok(GroupTracks { speakers, ..Default::default() })
}

pub(super) fn lane_key(speaker: Option<u8>, counts: Option<&[u64; 8]>) -> (u8, Reverse<u64>, u8) {
    match (speaker, counts) {
        (Some(0), _) => (2, Reverse(0), 0),
        (Some(number @ 1..=8), Some(counts)) => (0, Reverse(counts[usize::from(number - 1)]), number),
        _ => (1, Reverse(0), 0),
    }
}

/// Top-to-bottom timeline projection for a sequence whose caption tracks need reordering.
/// Existing track IDs and the stored sequence order are retained.
pub fn group_caption_track_order(s: &Session, sequence: ItemId) -> Option<Vec<TrackId>> {
    let item = s.project.item(sequence)?;
    let lanes = &item.as_sequence()?.caption_tracks;
    if lanes.len() < 2 || !lanes.iter().any(|lane| lane.stack_speakers) {
        return None;
    }
    let tracks = tracks_for(item).ok()?;
    let counts = tracks.cue_counts.or_else(|| {
        if tracks.speakers.is_empty() {
            return None;
        }
        Legacy::new(s).binding(item, &tracks)?.cue_counts(s)
    });
    let key = |lane: &CaptionTrack| {
        let speaker = tracks.speakers.get(&lane.id.0).copied().or_else(|| super::is_group_unknown_lane(lane).then_some(0));
        lane_key(speaker, counts.as_ref())
    };
    if lanes.iter().is_sorted_by_key(key) {
        return None;
    }
    let mut ranked: Vec<_> = lanes.iter().map(|lane| (key(lane), lane.id)).collect();
    ranked.sort_by_key(|&(key, _)| key);
    Some(ranked.into_iter().map(|(_, id)| id).collect())
}

// A legacy candidate already has an authoritative source/version link independent of its media
// and caption edits. A legacy whole sequence needs independent evidence from the original cues.
struct Legacy<'a> {
    session: &'a Session,
    candidates: OnceCell<BTreeMap<ItemId, Option<Binding>>>,
}

impl<'a> Legacy<'a> {
    fn new(session: &'a Session) -> Self {
        Self { session, candidates: OnceCell::new() }
    }

    fn binding(&self, sequence: &ProjectItem, tracks: &GroupTracks) -> Option<Binding> {
        let binding = tracks.binding.or_else(|| {
            let candidates = self.candidates.get_or_init(|| legacy_candidates(&self.session.project));
            match candidates.get(&sequence.id) {
                Some(binding) => *binding,
                None => self.whole_binding(sequence, &tracks.speakers),
            }
        })?;
        self.session.project.item(binding.item).is_some_and(|item| item.as_media().is_some()).then_some(binding)
    }

    #[cfg(target_arch = "wasm32")]
    fn whole_binding(&self, _: &ProjectItem, _: &TrackSpeakers) -> Option<Binding> {
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn whole_binding(&self, item: &ProjectItem, speakers: &TrackSpeakers) -> Option<Binding> {
        use filmcraft_time::Tick;
        use std::collections::BTreeSet;

        let sequence = item.as_sequence()?;
        let mut clips = sequence.all_tracks().flat_map(|track| &track.items);
        let first = clips.next()?;
        let offset = first.source_in - first.start;
        let original = |clip: &filmcraft_project::TrackItem| {
            clip.item == first.item && clip.source_in - clip.start == offset && clip.speed == 1.0 && !clip.reverse && clip.frame_hold.is_none()
        };
        if !original(first) || !clips.all(original) {
            return None;
        }
        let source = first.item;
        let (db, recording) = super::data::recording(self.session, source)?;
        let rate = sequence.frame_rate();
        let tolerance = rate.frame_duration().to_units_floor(1000) + 1;
        let mut versions: Option<BTreeSet<i64>> = None;
        for track in &sequence.caption_tracks {
            let Some(&speaker) = speakers.get(&track.id.0) else { continue };
            // Spread a small number of lookups across a long recording. Ambiguous evidence
            // leaves the track rename local rather than assuming today's selected version.
            let samples = 12.min(track.captions.len());
            for i in 0..samples {
                let cue = &track.captions[i * (track.captions.len() - 1) / (samples - 1).max(1)];
                let start = cue.start + offset;
                let end = cue.end() + offset;
                if start < Tick::ZERO {
                    continue;
                }
                let matches: BTreeSet<_> = db
                    .group_cue_matches(recording, speaker, &cue.text, start.to_units_floor(1000), end.to_units_floor(1000), tolerance)
                    .ok()?
                    .into_iter()
                    .filter(|&(_, a, b)| {
                        rate.snap(Tick::from_units(a, 1000) - offset) == cue.start && rate.snap(Tick::from_units(b, 1000) - offset) == cue.end()
                    })
                    .map(|(version, _, _)| version)
                    .collect();
                if matches.is_empty() {
                    // A caption can have been edited after it was generated.
                    continue;
                }
                if let Some(versions) = &mut versions {
                    versions.retain(|version| matches.contains(version));
                    if versions.is_empty() {
                        return None;
                    }
                } else {
                    versions = Some(matches);
                }
            }
        }
        let versions = versions?;
        if versions.len() != 1 {
            return None;
        }
        Some(Binding { item: source, version: *versions.first()? })
    }
}

fn legacy_candidates(project: &Project) -> BTreeMap<ItemId, Option<Binding>> {
    let mut edits = BTreeMap::new();
    for item in project
        .items
        .values()
        .filter(|item| item.as_media().is_some() && (item.metadata.contains_key(super::model::V2_KEY) || item.metadata.contains_key(super::model::V1_KEY)))
    {
        let Ok(candidates) = super::model::load_candidates(project, item.id) else { continue };
        for candidate in candidates {
            let Some(sequence) = candidate.edit_sequence else { continue };
            let binding = candidate.group_version_id.map(|version| Binding { item: item.id, version });
            edits
                .entry(sequence)
                .and_modify(|previous| {
                    if *previous != binding {
                        *previous = None;
                    }
                })
                .or_insert(binding);
        }
    }
    edits
}

fn selected<'a>(s: &'a Session, p: &Value, cmd: &str) -> Result<(&'a ProjectItem, &'a CaptionTrack)> {
    let item = s.state.active_sequence.and_then(|id| s.project.item(id)).ok_or(EngineError::NoSequence)?;
    let track = track_param(s, p).and_then(|id| item.as_sequence()?.caption_track(id)).ok_or_else(|| bad(cmd, "No such caption track"))?;
    Ok((item, track))
}

fn default_name(track: &CaptionTrack, speaker: Option<u8>) -> &'static str {
    if let Some(label) = speaker.and_then(speaker_label) {
        label
    } else if track.stack_speakers {
        "Unknown speaker"
    } else {
        track.format.label()
    }
}

pub(super) fn info(s: &mut Session, p: &Value) -> Result<Value> {
    let (item, track) = selected(s, p, INFO)?;
    let tracks = tracks_for(item)?;
    let speaker = tracks.speakers.get(&track.id.0).copied().filter(|&n| speaker_label(n).is_some());
    let can_sync = speaker.is_some() && Legacy::new(s).binding(item, &tracks).is_some();
    Ok(json!({"name":track.name,"defaultName":default_name(track, speaker),"speaker":speaker,"canSync":can_sync}))
}

pub(super) fn rename(s: &mut Session, p: &Value) -> Result<Value> {
    let (item, track) = selected(s, p, RENAME)?;
    let name = p["name"].as_str().ok_or_else(|| bad(RENAME, "Enter a caption track name"))?.trim();
    if name.chars().count() > 240 || name.chars().any(|c| c.is_control()) {
        return Err(bad(RENAME, "The track name must have at most 240 printable characters"));
    }
    let sync = p.get("syncRecording").map(|v| v.as_bool().ok_or_else(|| bad(RENAME, "syncRecording must be a boolean"))).transpose()?.unwrap_or(false);
    let mut tracks = tracks_for(item)?;
    let speaker = tracks.speakers.get(&track.id.0).copied();
    let default_name = default_name(track, speaker);
    let name = if name.is_empty() { default_name } else { name };
    let Some(speaker) = speaker.filter(|&n| speaker_label(n).is_some()) else {
        if sync {
            return Err(bad(RENAME, "This caption track is not linked to a recording speaker"));
        }
        if name != track.name {
            s.execute("captions.setTrack", json!({"track":track.id.0,"name":name}))?;
        }
        return Ok(json!({"name":name,"synced":false}));
    };
    let item_id = item.id;
    let legacy = Legacy::new(s);
    let mut changes = Vec::new();
    let mut defaults = None;
    if sync {
        let binding =
            legacy.binding(item, &tracks).ok_or_else(|| bad(RENAME, "This speaker track's recording and subtitle version could not be established"))?;
        tracks.binding = Some(binding);
        let key = aliases_key(binding.version);
        let (owner, mut aliases) = match alias_owner(&s.project, &key) {
            Some((owner, data)) => (owner.id, read_aliases(data)?),
            None => (binding.item, Aliases::new()),
        };
        let default = (name != default_name).then_some(name);
        if aliases.get(&speaker).map(String::as_str) != default {
            if let Some(default) = default {
                aliases.insert(speaker, default.into());
            } else {
                aliases.remove(&speaker);
            }
            defaults = Some((owner, key, aliases));
        }
        for other in s.project.sequences().filter(|other| other.id != item_id) {
            let mut other_tracks = tracks_for(other)?;
            if needs_name(other, &other_tracks.speakers, speaker, name)
                && let Some(other_binding) = legacy.binding(other, &other_tracks)
                && other_binding.version == binding.version
            {
                other_tracks.binding = Some(other_binding);
                changes.push((other.id, other_tracks));
            }
        }
    }
    if needs_name(item, &tracks.speakers, speaker, name) {
        changes.push((item_id, tracks));
    }
    if !changes.is_empty() || defaults.is_some() {
        s.edit("Rename Caption Track", |project, _| {
            if let Some((owner, key, aliases)) = defaults {
                let item = project.item_mut(owner).ok_or_else(|| bad(RENAME, "Recording is no longer in the project"))?;
                if aliases.is_empty() {
                    item.metadata.remove(&key);
                } else {
                    item.metadata.insert(key, serde_json::to_string(&aliases).map_err(|e| EngineError::Other(e.to_string()))?);
                }
            }
            for (id, tracks) in changes {
                let item = project.item_mut(id).ok_or(EngineError::NoSequence)?;
                for track in &mut item.as_sequence_mut().ok_or(EngineError::NoSequence)?.caption_tracks {
                    if tracks.speakers.get(&track.id.0) == Some(&speaker) && track.name != name {
                        track.name.clear();
                        track.name.push_str(name);
                    }
                }
                save_tracks(item, &tracks)?;
            }
            Ok(())
        })?;
    }
    Ok(json!({"name":name,"synced":sync}))
}

fn needs_name(item: &ProjectItem, tracks: &TrackSpeakers, speaker: u8, name: &str) -> bool {
    item.as_sequence().is_some_and(|sequence| sequence.caption_tracks.iter().any(|track| tracks.get(&track.id.0) == Some(&speaker) && track.name != name))
}
