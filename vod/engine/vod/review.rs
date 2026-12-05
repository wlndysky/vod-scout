//! Review commands for the recording panel: select a candidate into the Source
//! monitor, edit or delete candidates. Candidates are source range markers ([`super::model`]).

use super::{Review, read, save, target, title};
use crate::commands::bad;
use crate::{Result, Session};
use filmcraft_time::Tick;
use serde_json::{Value, json};

/// Undo key that folds consecutive selections into one step, so browsing candidates does not
/// bury the edits behind dozens of Undo entries.
const SELECT_MERGE: &str = "vod.review.select";

fn candidate_index(review: &Review, p: &Value, cmd: &str) -> Result<usize> {
    let id = p["id"].as_u64().ok_or_else(|| bad(cmd, "need candidate `id`"))?;
    review.candidates.iter().position(|c| c.id == id).ok_or_else(|| bad(cmd, "candidate not found in this recording"))
}

/// `vod.review.select {item?, id}`: open the recording in the Source monitor with In/Out on the
/// candidate's range and the playhead on its In. The marks are where the user refines the range.
pub(super) fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let review = read(s, item)?;
    let c = &review.candidates[candidate_index(&review, p, "vod.review.select")?];
    let (start, end) = (Tick(c.start), Tick(c.end));
    let rate = s.project.item(item).and_then(|i| i.as_media()).map(|m| m.frame_rate()).ok_or_else(|| bad("vod.review.select", "not root media"))?;
    // Source Out is the last frame shown; a candidate's end is exclusive.
    let out = Tick(end.0.saturating_sub(rate.frame_duration().0)).max(start);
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
    Ok(json!({"item": item.0, "id": c.id, "in": start.0, "out": out.0}))
}

/// `vod.candidate.set {item?, id, title?, start?, end?, status?}`: one undo step. A title change
/// keeps the review status; a range change keeps it too but drops AI cue citations that may no
/// longer lie inside the range. `status` is `pending`, `keep` or `skip` (legacy names accepted).
pub(super) fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let mut review = read(s, item)?;
    let index = candidate_index(&review, p, "vod.candidate.set")?;
    let (start, end) = (p["start"].as_i64().unwrap_or(review.candidates[index].start), p["end"].as_i64().unwrap_or(review.candidates[index].end));
    let range = super::range(s, item, start, end)?;
    let c = &mut review.candidates[index];
    if let Some(text) = p.get("title").and_then(Value::as_str) {
        let text = title(text)?;
        c.edited |= text != c.title;
        c.title = text;
    }
    if (c.start, c.end) != (range.start.0, range.end().0) {
        c.start = range.start.0;
        c.end = range.end().0;
        c.start_id = None;
        c.end_id = None;
        c.reference_ids.clear();
        c.edited = true;
    }
    if let Some(status) = p.get("status").filter(|v| !v.is_null()) {
        c.status = serde_json::from_value(status.clone()).map_err(|_| bad("vod.candidate.set", "status: pending, keep or skip"))?;
    }
    save(s, item, &review)
}

/// `vod.candidate.delete {item?, ids}`: removes the candidates (their range markers) in one step.
pub(super) fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let ids: Vec<u64> = p["ids"].as_array().map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    if ids.is_empty() {
        return Err(bad("vod.candidate.delete", "need candidate `ids`"));
    }
    let mut review = read(s, item)?;
    let before = review.candidates.len();
    review.candidates.retain(|c| !ids.contains(&c.id));
    if review.candidates.len() == before {
        return Err(bad("vod.candidate.delete", "candidate not found in this recording"));
    }
    save(s, item, &review)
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
        .map(|q| super::shown_text(&q.text).split_whitespace().collect::<Vec<_>>().join(" "))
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
