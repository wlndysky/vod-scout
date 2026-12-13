//! AI proofreading: the subtitle version in use goes to the user's AI service, which points out
//! misheard words and lines that do not read smoothly. Its corrections are only suggestions in the
//! work database; the user accepts or ignores each one, and the accepted ones become a new version
//! (the old one is never changed).

use super::{data, target};
use crate::commands::bad;
use crate::{Result, Session};
use filmcraft_export::{Progress, Report};
use serde_json::{Value, json};
use std::collections::{HashMap, hash_map::Entry};
use std::sync::atomic::Ordering::Relaxed;
use vod_store::{NumberedCue, Store, StoreError, SuggestionState};

/// Requests in flight at once.
const PARALLEL: usize = 3;
const WINDOW_CUES: usize = 120;
const WINDOW_BYTES: usize = 24 * 1024;

/// The version in use, or an error naming what to do first.
fn current(s: &Session, item: filmcraft_project::ItemId, cmd: &str) -> Result<(std::sync::Arc<Store>, i64)> {
    let (db, rec) = data::recording(s, item).ok_or_else(|| bad(cmd, "this recording has no work database entry"))?;
    let version = db.recording(rec).map_err(|e| bad(cmd, e.to_string()))?.current_transcript_id;
    let version = version.ok_or_else(|| bad(cmd, "Recognise speech or import subtitles first"))?;
    Ok((db, version))
}

/// A suggested line worth showing: different from the line, about as long, sharing most of its
/// characters, printable. Returns the line and its reason.
fn checked(original: &str, fix: &Value) -> Option<(String, String)> {
    let text = fix["text"].as_str()?.trim();
    let reason = fix["reason"].as_str().filter(|r| matches!(*r, "typo" | "awkward"))?;
    let (was, now) = (original.chars().count(), text.chars().count());
    // punctuation and spaces alone are not a correction (the app drops line-end marks itself)
    let bare = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
    if text.is_empty() || bare(text) == bare(original) || now > was * 2 + 10 || text.chars().any(char::is_control) {
        return None;
    }
    // a correction keeps most of the line; a rewrite is not a correction
    let kept = original.chars().filter(|c| !c.is_whitespace() && text.contains(*c)).count();
    let letters = original.chars().filter(|c| !c.is_whitespace()).count();
    if letters >= 4 && kept * 2 < letters {
        return None;
    }
    Some((text.to_string(), reason.to_string()))
}

/// The cues cut into windows small enough for one request.
fn windows(cues: &[NumberedCue]) -> Vec<&[NumberedCue]> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < cues.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < cues.len() && end - start < WINDOW_CUES && (end == start || bytes + cues[end].cue.text.len() + 24 <= WINDOW_BYTES) {
            bytes += cues[end].cue.text.len() + 24;
            end += 1;
        }
        out.push(&cues[start..end]);
        start = end;
    }
    out
}

type Fixes = HashMap<i64, (String, String)>;

/// One window's corrections, keyed by cue id.
fn window(provider: &crate::vod_provider::ResolvedProvider, cues: &[NumberedCue], halted: &(dyn Fn() -> bool + Sync)) -> std::result::Result<Fixes, String> {
    let ids: Vec<(u64, &str)> = cues.iter().filter_map(|n| u64::try_from(n.id).ok().map(|id| (id, n.cue.text.as_str()))).collect();
    let result = crate::vod_provider::proofread(provider, &ids, halted)?;
    let mut out = Fixes::new();
    for fix in result["fixes"].as_array().into_iter().flatten().take(cues.len()) {
        let Some(id) = fix["id"].as_i64() else { continue };
        let Some(cue) = cues.iter().find(|n| n.id == id) else { continue };
        if let Entry::Vacant(entry) = out.entry(id)
            && let Some(fix) = checked(&cue.cue.text, fix)
        {
            entry.insert(fix);
        }
    }
    Ok(out)
}

/// Proofread this version, refreshing only successful windows. All-failed and cancelled runs
/// leave the previous suggestions alone.
fn run(
    db: &Store,
    version: i64,
    cues: &[NumberedCue],
    progress: &Progress,
    request: impl Fn(&[NumberedCue]) -> std::result::Result<Fixes, String> + Sync,
) -> std::result::Result<Report, String> {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    let parts = windows(cues);
    progress.total.store(parts.len() as u64, Relaxed);
    let next = AtomicUsize::new(0);
    let results = Mutex::new((Vec::new(), 0usize, None));
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(parts.len()) {
            scope.spawn(|| {
                while !progress.cancel.load(Relaxed) {
                    let Some(&part) = parts.get(next.fetch_add(1, Relaxed)) else { break };
                    let outcome = request(part);
                    let (successful, failed, first_error) = &mut *results.lock().unwrap_or_else(|e| e.into_inner());
                    match outcome {
                        Ok(fixes) => successful.push((part, fixes)),
                        Err(e) => {
                            *failed += 1;
                            first_error.get_or_insert(e);
                        }
                    }
                    progress.done.fetch_add(1, Relaxed);
                }
            });
        }
    });
    if progress.cancel.load(Relaxed) {
        return Err("cancelled".into());
    }
    let (successful, failed, first_error) = results.into_inner().unwrap_or_else(|e| e.into_inner());
    let checked = successful.len();
    if checked == 0
        && let Some(error) = first_error
    {
        return Err(error);
    }
    let reviewed = successful
        .iter()
        .flat_map(|(part, fixes)| part.iter().map(move |cue| (cue.id, fixes.get(&cue.id).map(|(text, reason)| (text.as_str(), reason.as_str())))));
    let added = db.replace_suggestions(version, reviewed).map_err(|e| e.to_string())?;
    let mut report = Report { frames: added as u64, ..Default::default() };
    if failed != 0 {
        report.warnings.push(format!("Proofreading partly complete: sections checked {checked}, failed {failed}; lines to check from this run: {added}"));
    }
    Ok(report)
}

/// `vod.proofread {item?, consent, destination}`: proofread the subtitles in use in the background.
pub(super) fn proofread(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.proofread";
    if p["consent"].as_bool() != Some(true) {
        return Err(bad(CMD, "Confirm transcript-only network consent first"));
    }
    let destination: crate::vod_profiles::ProviderDestination =
        serde_json::from_value(p["destination"].clone()).map_err(|_| bad(CMD, "AI provider configuration changed; confirm the destination again"))?;
    let item = target(s, p)?;
    if s.vod_proofreads.iter().any(|(_, i)| *i == item) {
        return Err(bad(CMD, "proofreading is already running"));
    }
    let (db, version) = current(s, item, CMD)?;
    let cues = db.numbered_cues(version).map_err(|e| bad(CMD, e.to_string()))?;
    if cues.is_empty() {
        return Err(bad(CMD, "Recognise speech or import subtitles first"));
    }
    let provider = crate::vod_provider::resolve_consent(&db, &destination).map_err(|e| bad(CMD, e))?;
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let job = crate::Job::new(id, "AI proofreading".into(), crate::JobKind::Other);
    let (progress, result) = (job.progress.clone(), job.result.clone());
    let work = move || {
        let halted = || progress.cancel.load(Relaxed);
        let outcome = run(&db, version, &cues, &progress, |part| window(&provider, part, &halted));
        if let Err(e) = &outcome {
            *progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        *result.lock().unwrap_or_else(|x| x.into_inner()) = Some(outcome);
        progress.finished.store(true, Relaxed);
    };
    let work = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), work);
    std::thread::Builder::new().name("vod-proofreading".into()).spawn(work).map_err(|e| bad(CMD, e.to_string()))?;
    s.jobs.push(job);
    s.vod_proofreads.push((id, item));
    Ok(json!({"job": id, "version": version}))
}

/// Report finished proofreading runs.
pub(super) fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.vod_proofreads.len() {
        let (job, _) = s.vod_proofreads[i];
        let outcome = s.jobs.iter().find(|j| j.id == job).map(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let outcome = match outcome {
            // still running
            Some(None) => {
                i += 1;
                continue;
            }
            Some(Some(o)) => Some(o),
            None => None,
        };
        s.vod_proofreads.remove(i);
        s.vod_epoch += 1;
        match outcome {
            Some(Ok(r)) if !r.warnings.is_empty() => {
                for warning in r.warnings {
                    s.toast(warning);
                }
            }
            Some(Ok(r)) if r.frames == 0 => s.toast("Proofreading complete: nothing to correct"),
            Some(Ok(r)) => s.toast(format!("Proofreading complete: {} lines to check", r.frames)),
            Some(Err(e)) if e == "cancelled" => {}
            Some(Err(e)) => s.toast(format!("Proofreading stopped: {e}")),
            None => {}
        }
    }
}

/// `vod.suggestions {item?}`: the proofreading suggestions for the subtitles in use.
pub(super) fn list(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.suggestions";
    let item = target(s, p)?;
    let (db, version) = current(s, item, CMD)?;
    let rows = db.suggestions(version).map_err(|e| bad(CMD, e.to_string()))?;
    let rows: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({"id": r.id, "startMs": r.start_ms, "endMs": r.end_ms, "original": r.original, "text": r.text, "reason": r.reason, "state": r.state.as_str()})
        })
        .collect();
    Ok(json!({"item": item.0, "version": version, "suggestions": rows}))
}

/// `vod.suggestion.set {item?, id, state}`: accept, ignore or reopen a suggestion.
pub(super) fn set(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.suggestion.set";
    let item = target(s, p)?;
    let id = p["id"].as_i64().ok_or_else(|| bad(CMD, "need suggestion `id`"))?;
    let state = set_states(s, item, CMD, p, &[id])?;
    Ok(json!({"item": item.0, "id": id, "state": state.as_str()}))
}

/// `vod.suggestions.set {item?, ids, state}`: answer all selected suggestions together.
pub(super) fn set_batch(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.suggestions.set";
    let item = target(s, p)?;
    let ids = p["ids"]
        .as_array()
        .and_then(|ids| ids.iter().map(Value::as_i64).collect::<Option<Vec<_>>>())
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| bad(CMD, "need suggestion `ids` (a non-empty list of integers)"))?;
    let state = set_states(s, item, CMD, p, &ids)?;
    Ok(json!({"item": item.0, "ids": ids, "state": state.as_str()}))
}

fn set_states(s: &mut Session, item: filmcraft_project::ItemId, cmd: &str, p: &Value, ids: &[i64]) -> Result<SuggestionState> {
    let state = p["state"].as_str().and_then(SuggestionState::parse).ok_or_else(|| bad(cmd, "state is pending, accepted or ignored"))?;
    let (db, version) = current(s, item, cmd)?;
    db.set_suggestions(version, ids, state).map_err(|e| match e {
        StoreError::NotFound => bad(cmd, "suggestion not found for the subtitles in use"),
        other => bad(cmd, other.to_string()),
    })?;
    s.vod_epoch += 1;
    Ok(state)
}

/// `vod.suggestions.apply {item?}`: a new subtitle version with the accepted suggestions, put in use.
pub(super) fn apply(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "vod.suggestions.apply";
    let item = target(s, p)?;
    let (db, version) = current(s, item, CMD)?;
    let (id, changed) =
        db.apply_suggestions(version, "AI proofread").map_err(|e| bad(CMD, e.to_string()))?.ok_or_else(|| bad(CMD, "accept a suggestion first"))?;
    s.vod_epoch += 1;
    Ok(json!({"item": item.0, "version": id, "changed": changed}))
}
