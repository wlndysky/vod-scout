//! Highlights found without an AI service: thanks for Super Chats and memberships, laughter and
//! applause, and chat peaks ([`vod_signals`]). They are kept in the work database for the
//! overview, and the moments they form become pending candidates.

use super::{Candidate, Origin, Review, add, data, range, read, review, save, target};
use crate::commands::bad;
use crate::{Result, Session};
use filmcraft_project::ItemId;
use filmcraft_time::Tick;
use serde_json::{Value, json};
use vod_signals::{Kind, Moment, Paid, PaidKind, Signal};
use vod_store::{BUCKET_MS, ChatKind, Store};

/// Gifts below this many yuan are not worth thanking for.
const MIN_GIFT: i64 = 30;
/// At most this many candidates come from one search.
const MAX_ADDED: usize = 200;

/// What one search found.
pub(super) struct Found {
    pub signals: Vec<Signal>,
    pub moments: Vec<Moment>,
    pub calibration: Option<vod_signals::Calibration>,
}

/// Find the recording's signals and moments and store the signals. `None` when there is nothing
/// to search (no subtitles and no chat log).
fn search(db: &Store, rec: i64, duration_ms: i64, heard: &[vod_signals::Cue<'_>], ordinary: bool) -> std::result::Result<Option<Found>, String> {
    let source = db.danmaku_source(rec).map_err(|e| e.to_string())?;
    if heard.is_empty() && source.is_none() {
        return Ok(None);
    }
    let offset = source.as_ref().map_or(0, |s| s.offset_ms);
    let paid_rows = if source.is_some() { db.danmaku_paid(rec, MIN_GIFT).map_err(|e| e.to_string())? } else { Vec::new() };
    let buckets = if source.is_some() { db.danmaku_buckets(rec).map_err(|e| e.to_string())? } else { Vec::new() };

    let paid_kind = |k: ChatKind| match k {
        ChatKind::SuperChat => PaidKind::SuperChat,
        ChatKind::Membership => PaidKind::Membership,
        _ => PaidKind::Gift,
    };
    // the log's own clock, for calibration; media time for everything else
    let logged: Vec<Paid<'_>> =
        paid_rows.iter().map(|e| Paid { at_ms: e.raw_ms, kind: paid_kind(e.kind), user: &e.user_name, text: &e.text, price: e.price }).collect();
    let paid: Vec<Paid<'_>> = logged.iter().map(|p| Paid { at_ms: p.at_ms.saturating_add(offset), ..*p }).collect();
    let activity: Vec<vod_signals::Bucket> = buckets
        .iter()
        .map(|b| vod_signals::Bucket { start_ms: b.bucket.saturating_mul(BUCKET_MS).saturating_add(offset), events: b.events, users: b.users })
        .collect();

    let mut signals = vod_signals::thanks(heard, &paid, &[]);
    signals.extend(vod_signals::reactions(heard));
    signals.extend(vod_signals::peaks(&activity, BUCKET_MS));
    signals.retain(|s| s.end_ms > 0 && s.start_ms < duration_ms);
    // only a calibration that would move the chat log by a second or more is worth offering
    let calibration =
        if ordinary && !heard.is_empty() { vod_signals::calibrate(heard, &logged).filter(|c| (c.offset_ms - offset).abs() >= 1000) } else { None };

    if ordinary {
        let rows: Vec<vod_store::SignalRow> = signals
            .iter()
            .map(|s| vod_store::SignalRow {
                kind: s.kind.code().to_string(),
                source: if s.kind == Kind::ChatPeak { "danmaku" } else { "subtitles" }.to_string(),
                start_ms: s.start_ms,
                end_ms: s.end_ms,
                strength: f64::from(s.strength),
                detail: s.detail.clone(),
            })
            .collect();
        db.replace_signals(rec, &rows).map_err(|e| e.to_string())?;
    }
    let moments = vod_signals::moments(&signals, duration_ms);
    Ok(Some(Found { signals, moments, calibration }))
}

fn origin(kind: Kind) -> Origin {
    match kind {
        Kind::Thanks => Origin::Thanks,
        Kind::Laughter | Kind::Applause => Origin::Reaction,
        Kind::ChatPeak => Origin::Danmaku,
    }
}

/// Add the moments as pending candidates, skipping any that overlap one already there. Returns
/// how many were added.
fn add_moments(s: &mut Session, item: ItemId, review: &mut Review, moments: &[Moment], group: Option<(i64, bool)>) -> Result<usize> {
    let mut strongest: Vec<&Moment> = moments.iter().collect();
    strongest.sort_by(|a, b| b.strength.total_cmp(&a.strength).then(a.start_ms.cmp(&b.start_ms)));
    let mut added = 0;
    for m in strongest {
        if added >= MAX_ADDED {
            break;
        }
        let Ok(r) = range(s, item, Tick::from_units(m.start_ms, 1000).0, Tick::from_units(m.end_ms, 1000).0) else { continue };
        let mut c = Candidate {
            start: r.start.0,
            end: r.end().0,
            title: review::local_title(review, r.start, r.end()),
            reason: m.kind.code().to_string(),
            source: origin(m.kind),
            score: (m.strength.clamp(0.0, 1.0) * 100.0).round() as u8,
            group_version_id: group.map(|(version, _)| version),
            group_dialogue_only: group.is_some_and(|(_, unassigned)| unassigned),
            ..Default::default()
        };
        if m.kind == Kind::Thanks && !m.detail.is_empty() {
            c.alt_titles = vec![m.detail.clone()];
        }
        if review.candidates.iter().any(|old| old.group_version_id == c.group_version_id && super::analysis::overlaps(&c, old)) {
            continue;
        }
        if add(review, c).is_err() {
            break;
        }
        added += 1;
    }
    Ok(added)
}

/// `vod.highlights {item?}`: find highlights and add them as pending candidates. Also suggests a
/// chat-log offset when Super Chats were heard read aloud at other times than the log has them.
pub(super) fn highlights(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let (db, rec) = data::recording(s, item).ok_or_else(|| bad("vod.highlights", "this recording has no work database entry"))?;
    let duration_ms = s.project.item(item).and_then(|i| i.as_media()).map_or(0, |m| m.duration().to_units_floor(1000));
    let current = db.recording(rec).map_err(|e| bad("vod.highlights", e.to_string()))?.current_transcript_id;
    let cues = current.map(|id| db.cues(id)).transpose().map_err(|e| bad("vod.highlights", e.to_string()))?.unwrap_or_default();
    let heard: Vec<_> = cues.iter().map(|c| vod_signals::Cue { start_ms: c.start_ms, end_ms: c.end_ms, text: &c.text, event: c.event.as_deref() }).collect();
    let found = search(&db, rec, duration_ms, &heard, true)
        .map_err(|e| bad("vod.highlights", e))?
        .ok_or_else(|| bad("vod.highlights", "Recognise speech or import subtitles or a chat log first"))?;
    let mut review = read(s, item)?;
    // local candidates found before there were subtitles are named by their time; now they get words
    let mut renamed = 0;
    for i in 0..review.candidates.len() {
        let c = &review.candidates[i];
        if c.group_version_id.is_none() && matches!(c.source, Origin::Thanks | Origin::Danmaku | Origin::Reaction) && review::is_time_title(&c.title) {
            let title = review::local_title(&review, Tick(c.start), Tick(c.end));
            if !review::is_time_title(&title) {
                review.candidates[i].title = title;
                renamed += 1;
            }
        }
    }
    let added = add_moments(s, item, &mut review, &found.moments, None)?;
    if added > 0 || renamed > 0 {
        save(s, item, &review)?;
    }
    s.vod_epoch += 1;
    Ok(json!({
        "item": item.0,
        "signals": found.signals.len(),
        "moments": found.moments.len(),
        "added": added,
        "calibration": found.calibration,
    }))
}

pub(super) fn group_highlights(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.group.highlights";
    let item = target(s, p)?;
    let version = p["version"].as_i64().ok_or_else(|| bad(CMD, "Import group dialogue first"))?;
    let (db, recording, file) = data::verified_recording_source(s, item).ok_or_else(|| bad(CMD, "Import group dialogue first"))?;
    let (version, cues) = db.group_subtitles(recording.id, Some(version), 0, i64::MAX).map_err(|e| bad(CMD, e.to_string()))?;
    let heard: Vec<_> = cues.iter().map(|c| vod_signals::Cue { start_ms: c.cue.start_ms, end_ms: c.cue.end_ms, text: &c.cue.text, event: None }).collect();
    let found =
        search(&db, recording.id, recording.duration_ms, &heard, false).map_err(|e| bad(CMD, e))?.ok_or_else(|| bad(CMD, "Import group dialogue first"))?;
    if !file.unchanged() {
        return Err(bad(CMD, "Recording changed; confirm the group dialogue again"));
    }
    let mut review = read(s, item)?;
    review.cues = cues.into_iter().map(super::group::review_cue).collect();
    let added = add_moments(s, item, &mut review, &found.moments, Some((version.id, version.assigned == 0)))?;
    if added > 0 {
        review::save_candidates(s, item, &review.candidates)?;
        s.vod_epoch += 1;
    }
    Ok(json!({"item":item.0,"version":version.id,"signals":found.signals.len(),"moments":found.moments.len(),"added":added}))
}

/// After new subtitles or a new chat log: find highlights quietly. Returns how many candidates were added;
/// a failure only costs the highlights, never the subtitles.
pub(super) fn refresh(s: &mut Session, item: ItemId) -> usize {
    match highlights(s, &json!({"item": item.0})) {
        Ok(v) => v["added"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(0)),
        Err(e) => {
            log::warn!("highlights not found: {e}");
            0
        }
    }
}
