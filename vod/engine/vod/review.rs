//! Review commands for the recording panel: select a candidate into the Source
//! monitor, edit or delete candidates. Candidates are source range markers ([`super::model`]).

use super::{Candidate, GroupAnalysisWindow, Review, model, target, title};
use crate::commands::bad;
use crate::{Result, Session};
use filmcraft_project::{ItemId, Project};
use filmcraft_time::{FrameRate, Tick};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Undo key that folds consecutive selections into one step, so browsing candidates does not
/// bury the edits behind dozens of Undo entries.
const SELECT_MERGE: &str = "vod.review.select";

fn candidate_index(candidates: &[Candidate], p: &Value, cmd: &str) -> Result<usize> {
    let id = p["id"].as_u64().ok_or_else(|| bad(cmd, "need candidate `id`"))?;
    candidates.iter().position(|c| c.id == id).ok_or_else(|| bad(cmd, "candidate not found in this recording"))
}

/// Save candidate changes in one undo step, without fetching unrelated recording data.
pub(super) fn save_candidates(s: &mut Session, item: ItemId, candidates: &[Candidate]) -> Result<Value> {
    s.edit("VOD Review", |project, _| {
        let newest = model::store_candidates(project, item, candidates)?;
        Ok(json!({"item": item.0, "candidates": candidates.len(), "newest": newest}))
    })
}

/// Put checked markers and their persistent application keys in the same project edit.
pub(super) fn save_group_results(s: &mut Session, item: ItemId, candidates: &[Candidate], applied: &BTreeSet<GroupAnalysisWindow>) -> Result<()> {
    s.edit("Group Analysis", |project, _| {
        model::store_candidates(project, item, candidates)?;
        model::store_group_applications(project, item, applied)
    })
}

/// A candidate's exclusive end is the boundary after the last source frame to show.
pub fn candidate_out(rate: FrameRate, start: Tick, end: Tick) -> Tick {
    rate.snap(Tick(end.0.saturating_sub(1))).max(start)
}

/// `vod.review.select {item?, id}`: open the recording in the Source monitor with In/Out on the
/// candidate's range and the playhead on its In. The marks are where the user refines the range.
pub(super) fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let id = p["id"].as_u64().ok_or_else(|| bad("vod.review.select", "need candidate `id`"))?;
    let (start, end) = model::candidate_bounds(&s.project, item, id)?.ok_or_else(|| bad("vod.review.select", "candidate not found in this recording"))?;
    let rate = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.frame_rate()).ok_or_else(|| bad("vod.review.select", "not root media"))?;
    let out = candidate_out(rate, start, end);
    if s.state.source_item != Some(item) {
        s.execute("source.open", json!({"item": item.0}))?;
    }
    s.edit_merged("Review Candidate", SELECT_MERGE, |project, _| {
        let media = project.item_mut(item).and_then(|i| i.as_media_mut()).ok_or_else(|| bad("vod.review.select", "source removed"))?;
        media.mark_in = Some(start);
        media.mark_out = Some(out);
        Ok(())
    })?;
    s.execute("source.setPlayhead", json!({"time": start.0}))?;
    Ok(json!({"item": item.0, "id": id, "in": start.0, "out": out.0}))
}

/// `vod.candidate.set {item?, id, title?, start?, end?, status?}`: one undo step. A title change
/// keeps the review status; a range change keeps it too but invalidates the AI evidence and score.
/// `status` is `pending`, `keep` or `skip` (legacy names accepted).
pub(super) fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let mut candidates = model::load_candidates(&s.project, item)?;
    let index = candidate_index(&candidates, p, "vod.candidate.set")?;
    let (start, end) = (p["start"].as_i64(), p["end"].as_i64());
    let c = &mut candidates[index];
    if let Some(text) = p.get("title").and_then(Value::as_str) {
        let text = title(text)?;
        c.edited |= text != c.title;
        c.title = text;
    }
    if start.is_some() || end.is_some() {
        let range = super::range(s, item, start.unwrap_or(c.start), end.unwrap_or(c.end))?;
        if (c.start, c.end) != (range.start.0, range.end().0) {
            c.start = range.start.0;
            c.end = range.end().0;
            c.invalidate_range_evidence();
        }
    }
    if let Some(status) = p.get("status").filter(|v| !v.is_null()) {
        c.status = serde_json::from_value(status.clone()).map_err(|_| bad("vod.candidate.set", "status: pending, keep or skip"))?;
    }
    save_candidates(s, item, &candidates)
}

/// Both source ranges must have the same subtitle provenance. A live timeline edit must stay
/// paired with its own candidate because combining ranges cannot faithfully combine its edits.
pub fn merge_blocker(project: &Project, first: &Candidate, next: &Candidate) -> Option<&'static str> {
    if first.group_version_id != next.group_version_id || first.transcript_version_id != next.transcript_version_id {
        return Some("Candidates use different subtitle versions");
    }
    if [first, next].iter().any(|c| c.edit_sequence.is_some_and(|id| project.sequence(id).is_some())) {
        return Some("Candidates with timeline edits cannot be merged");
    }
    None
}

/// Merge exactly the pair chosen in the review list, as one undoable edit.
pub(super) fn merge(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "vod.candidate.merge";
    let item = target(s, p)?;
    let mut candidates = model::load_candidates(&s.project, item)?;
    let first = candidate_index(&candidates, p, cmd)?;
    let id = p["next"].as_u64().ok_or_else(|| bad(cmd, "need next candidate `id`"))?;
    let next = candidates.iter().position(|c| c.id == id && id != candidates[first].id).ok_or_else(|| bad(cmd, "candidate not found in this recording"))?;
    let (a, b) = (&candidates[first], &candidates[next]);
    if let Some(reason) = merge_blocker(&s.project, a, b) {
        return Err(bad(cmd, reason));
    }
    let range = super::range(s, item, a.start.min(b.start), a.end.max(b.end))?;
    let c = &mut candidates[first];
    c.start = range.start.0;
    c.end = range.end().0;
    c.invalidate_range_evidence();
    c.edit_sequence = None;
    candidates.remove(next);
    s.edit_group("Merge VOD Candidates", |s| {
        save_candidates(s, item, &candidates)?;
        select(s, p)
    })
}

/// `vod.candidate.delete {item?, ids}`: removes the candidates (their range markers) in one step.
pub(super) fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let ids: BTreeSet<u64> = p["ids"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
    if ids.is_empty() {
        return Err(bad("vod.candidate.delete", "need candidate `ids`"));
    }
    let mut candidates = model::load_candidates(&s.project, item)?;
    let before = candidates.len();
    candidates.retain(|c| !ids.contains(&c.id));
    if candidates.len() == before {
        return Err(bad("vod.candidate.delete", "candidate not found in this recording"));
    }
    save_candidates(s, item, &candidates)
}

/// A default title for a range: the subtitle spoken at its start, else its start timecode.
/// A title for a range found on this computer: the fullest subtitle line inside it (the moment's own
/// words), else [`default_title`].
pub(super) fn local_title(review: &Review, start: Tick, end: Tick) -> String {
    let (a, b) = (start.to_units_floor(1000), end.to_units_floor(1000));
    review
        .cues
        .iter()
        .filter(|q| q.end_ms > a && q.start_ms < b)
        .map(|q| {
            // Keep the existing auto-title behavior independent of subtitle presentation.
            q.text.trim().trim_end_matches(['，', ',', '、', '；', ';', '：', ':', '。', '.']).split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .max_by_key(|t| t.chars().count())
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().take(30).collect())
        .unwrap_or_else(|| default_title(review, start))
}

/// A title [`default_title`] made from the time alone (no subtitles yet), such as `01:36:00`.
pub(super) fn is_time_title(title: &str) -> bool {
    let b = title.as_bytes();
    b.len() == 8 && b[2] == b':' && b[5] == b':' && title.chars().filter(char::is_ascii_digit).count() == 6
}

pub(super) fn default_title(review: &Review, start: Tick) -> String {
    let ms = start.to_units_floor(1000);
    let spoken = review.cues.iter().find(|q| q.end_ms > ms).map(|q| q.text.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|t| !t.is_empty());
    match spoken {
        Some(text) => text.chars().take(40).collect(),
        None => {
            let s = ms / 1000;
            format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        }
    }
}
