use super::{asr, data, group_alignment, group_runtime, target};
use crate::{Job, JobKind, Result, Session, commands::bad};
use filmcraft_export::Progress;
use filmcraft_media::SharedSource;
use filmcraft_project::ItemId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, atomic::Ordering::Relaxed};
use vod_store::{GroupCue, GroupCueInput, GroupRun, GroupRunClaim, GroupRunKey, GroupVersion, Store};

pub(super) const START: &str = "vod.group.transcribe";
pub(super) const STATUS: &str = "vod.group.transcribe.status";
const AUDIO: &str = "primary-stream-mono-16khz-v1";
const TEXT: &str = "sensevoice-int8-segment-v1";
const CANCELLED: &str = "cancelled";
const BUSY: &str = "Speech recognition is already running; wait for it to finish";
const SOURCE_CHANGED: &str = "The recording changed before group subtitles could be published";
const RESUME_SOURCE_CHANGED: &str = "The recording must match the saved run. Start a new group recognition run.";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "source", rename_all = "camelCase")]
enum TextSource {
    Group { version: i64, hash: String },
    Ordinary { version: i64, hash: String },
    SenseVoice { language: String, model_hash: String },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Recipe {
    identity: String,
    source_generation: Option<String>,
    samples: usize,
    audio: String,
    text_revision: String,
    text: TextSource,
    alignment: String,
    expected: i64,
    runtime: Value,
}

pub struct Pending {
    job: Job,
    item: ItemId,
    document: u64,
    key: GroupRunKey,
    source: data::SourceFile,
    recipe: Arc<Recipe>,
    restart: bool,
    db: Arc<Store>,
    output: Arc<Mutex<Option<std::result::Result<(), String>>>>,
}

fn string_error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn hash(value: &impl Serialize) -> std::result::Result<String, String> {
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, value).map_err(string_error)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn requested_version(p: &Value, cmd: &str) -> Result<Option<i64>> {
    int_arg(p, "version", cmd)
}

fn int_arg(p: &Value, key: &str, cmd: &str) -> Result<Option<i64>> {
    p.get(key).filter(|v| !v.is_null()).map(|v| v.as_i64().ok_or_else(|| bad(cmd, format!("{key} must be an integer")))).transpose()
}

fn current_or_requested(db: &Store, recording: i64, id: Option<i64>) -> vod_store::Result<Option<GroupVersion>> {
    match id {
        Some(id) => db.group_version(recording, id),
        None => db.current_group(recording),
    }
}

fn group_ready(v: &GroupVersion) -> bool {
    v.assigned == v.cues
}

fn version_reply(db: &Store, recording: i64, id: i64) -> Result<Value> {
    let version = db.group_version(recording, id).map_err(|e| bad(START, e.to_string()))?.ok_or_else(|| bad(START, "Group subtitle version unavailable"))?;
    let in_use = db.current_group(recording).map_err(|e| bad(START, e.to_string()))?.is_some_and(|v| v.id == id);
    Ok(json!({"version": id, "inUse": in_use, "cues": version.cues, "assigned":version.assigned}))
}

fn source_arg<'a>(p: &'a Value, cmd: &str) -> Result<&'a str> {
    match p.get("source") {
        None => Ok("auto"),
        Some(v) => {
            v.as_str().filter(|v| matches!(*v, "auto" | "group" | "ordinary" | "sensevoice")).ok_or_else(|| bad(cmd, "Choose a group transcription source"))
        }
    }
}

fn sensevoice(db: &Store) -> Option<std::path::PathBuf> {
    let dir = asr::models_dir(db).ok()?;
    vod_asr::recommended().installed(&dir).then_some(dir)
}

pub(super) fn status(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let (db, recording) = data::recording(s, item).ok_or_else(|| bad(STATUS, "Group recognition needs a file-backed recording"))?;
    let resume = int_arg(p, "resume", STATUS)?;
    let active = s.vod_group_jobs.iter().find(|job| job.key.recording == recording && job.document == s.document_epoch);
    let run_id = resume.or_else(|| active.map(|job| job.key.id));
    let run = db.group_run(recording, run_id).map_err(|e| bad(STATUS, e.to_string()))?;
    let source = source_arg(p, STATUS)?;
    let needs_sensevoice = match source {
        _ if resume.is_some() => run.as_ref().is_some_and(|r| r.text_samples < r.duration_samples && r.text_digest.is_none()),
        "sensevoice" => true,
        "auto" => current_or_requested(&db, recording, requested_version(p, STATUS)?).map_err(|e| bad(STATUS, e.to_string()))?.is_none(),
        _ => false,
    };
    let mut out = json!({"needsSenseVoice": needs_sensevoice, "senseVoiceInstalled": sensevoice(&db).is_some(), "resumable": false});
    let Some(run) = run else { return Ok(out) };
    let job = active.filter(|job| job.key == run.key);
    let interrupted = run.state == "running" && job.is_none();
    out["state"] = json!(if job.is_some() {
        "running"
    } else if interrupted {
        "failed"
    } else {
        &run.state
    });
    out["stage"] = json!(run.stage);
    out["job"] = json!(job.map(|job| job.job.id));
    out["run"] = json!(run.key.id);
    let (chunks, skipped) = db.group_text_diagnostics(run.key).map_err(|e| bad(STATUS, e.to_string()))?;
    out["attempt"] = json!(run.key.attempt);
    out["textChunks"] = json!(chunks);
    out["skippedAudioMs"] = json!(skipped / (asr::RATE as i64 / 1000));
    out["speakersReady"] = json!(run.turns_digest.is_some());
    out["resumable"] = json!(job.is_none() && run.version.is_none() && run.error.as_deref() != Some(SOURCE_CHANGED));
    out["error"] = json!(if interrupted { Some("Group recognition stopped before completion".into()) } else { run.error });
    out["textReady"] = json!(run.text_digest.is_some());
    out["textMs"] = json!(run.text_samples / 16);
    if let Some(version) = run.version {
        let reply = version_reply(&db, recording, version)?;
        out["version"] = reply["version"].clone();
        out["inUse"] = reply["inUse"].clone();
        out["cues"] = reply["cues"].clone();
        out["assigned"] = reply["assigned"].clone();
    }
    Ok(out)
}

fn cues_for_source(db: &Store, recording: i64, group: bool, version: i64) -> std::result::Result<Vec<GroupCue>, String> {
    if group {
        return db.group_subtitles(recording, Some(version), 0, i64::MAX).map(|(_, rows)| rows).map_err(string_error);
    }
    if !db.transcripts(recording).map_err(string_error)?.iter().any(|t| t.id == version && t.complete) {
        return Err("The selected ordinary subtitle version is unavailable".into());
    }
    let rows = db.numbered_cues(version).map_err(string_error)?;
    Ok(rows
        .into_iter()
        .map(|row| GroupCue { id: row.id as u64, cue: GroupCueInput { start_ms: row.cue.start_ms, end_ms: row.cue.end_ms, text: row.cue.text, speaker: None } })
        .collect())
}

fn resolve_text(s: &Session, db: &Store, recording: i64, source: &str, version: Option<i64>, p: &Value) -> Result<(TextSource, Vec<GroupCue>)> {
    if let Some(version) = version {
        let group = source != "ordinary";
        let cues = cues_for_source(db, recording, group, version).map_err(|e| bad(START, e))?;
        if cues.is_empty() {
            return Err(bad(START, "The selected subtitle version has no dialogue"));
        }
        let hash = hash(&cues).map_err(|e| bad(START, e))?;
        let source = if group { TextSource::Group { version, hash } } else { TextSource::Ordinary { version, hash } };
        return Ok((source, cues));
    }
    let ma = &s.prefs.media_analysis;
    let preferred = if ma.language_auto_detect { "auto" } else { ma.default_language.as_str() };
    let language = p["language"].as_str().unwrap_or(preferred);
    if !matches!(language, "auto" | "zh" | "en" | "yue" | "ja" | "ko") {
        return Err(bad(START, "Choose a supported SenseVoice language"));
    }
    let model = vod_asr::recommended();
    let model_hash = hash(&model.files.iter().map(|file| file.sha256).collect::<Vec<_>>()).map_err(|e| bad(START, e))?;
    Ok((TextSource::SenseVoice { language: language.into(), model_hash }, Vec::new()))
}

pub(super) fn start(s: &mut Session, p: &Value) -> Result<Value> {
    let item = target(s, p)?;
    let (db, source_recording, file) =
        data::verified_recording_source(s, item).ok_or_else(|| bad(START, "Group recognition needs an available file-backed recording"))?;
    let recording = source_recording.id;
    let resume = int_arg(p, "resume", START)?;
    let restart = p["restart"].as_bool().unwrap_or(false);
    if resume.is_some() && restart {
        return Err(bad(START, "Choose either resume or restart"));
    }
    let source = source_arg(p, START)?;
    let version = requested_version(p, START)?;
    let active = s.vod_group_jobs.iter().find(|job| {
        job.item == item && job.document == s.document_epoch && job.key.recording == recording && job.source == file && !job.job.progress.cancel.load(Relaxed)
    });
    if let (Some(job), Some(id)) = (active, resume) {
        return if job.key.id == id { Ok(json!({"job":job.job.id,"run":id})) } else { Err(bad(START, BUSY)) };
    }
    let previous = resume
        .map(|id| db.group_run(recording, Some(id)).map_err(|e| bad(START, e.to_string()))?.ok_or_else(|| bad(START, "Group recognition run unavailable")))
        .transpose()?;
    if let Some(id) = previous.as_ref().and_then(|r| r.version) {
        return version_reply(&db, recording, id);
    }
    let mut group_version = None;
    if previous.is_none() {
        if matches!(source, "auto" | "group") {
            group_version = current_or_requested(&db, recording, version).map_err(|e| bad(START, e.to_string()))?;
            if group_version.is_none() && (source == "group" || version.is_some()) {
                return Err(bad(START, "Group subtitle version unavailable"));
            }
            if let Some(v) = &group_version
                && group_ready(v)
                && !restart
            {
                return version_reply(&db, recording, v.id);
            }
        } else if (source == "ordinary") != version.is_some() {
            return Err(bad(START, "Choose an ordinary subtitle version or use SenseVoice without a version"));
        }
    }
    if active.is_none() && asr::recognition_busy(s) {
        return Err(bad(START, BUSY));
    }
    let saved: Option<Recipe> = previous.as_ref().map(|run| serde_json::from_str(&run.recipe)).transpose().map_err(|e| bad(START, e.to_string()))?;
    let generation = hash(&file.generation()).map_err(|e| bad(START, e))?;
    if saved.as_ref().is_some_and(|recipe| recipe.source_generation.as_deref() != Some(generation.as_str())) {
        return Err(bad(START, RESUME_SOURCE_CHANGED));
    }
    let expected = match &saved {
        Some(recipe) => recipe.expected,
        None => db.group_speakers(recording).map_err(|e| bad(START, e.to_string()))?,
    };
    let (text, cues, saved_runtime) = if let Some(saved) = saved {
        (saved.text, Vec::new(), Some(saved.runtime))
    } else {
        let version = if source == "ordinary" { version } else { group_version.map(|v| v.id) };
        let (text, cues) = resolve_text(s, &db, recording, source, version, p)?;
        (text, cues, None)
    };
    if active.is_some_and(|job| job.restart != restart || job.recipe.expected != expected || job.recipe.text != text) {
        return Err(bad(START, BUSY));
    }
    let media = s.project.item(item).and_then(|item| item.as_media()).ok_or_else(|| bad(START, "Source removed"))?;
    if media.offline || !media.info.has_audio() {
        return Err(bad(START, "Source has no available audio"));
    }
    let samples =
        usize::try_from(media.duration().to_units_floor(asr::RATE as i64)).ok().filter(|&n| n >= 16).ok_or_else(|| bad(START, "Source audio is empty"))?;
    let (runtime, runtime_recipe) = if let Some(saved_runtime) = saved_runtime.filter(|_| previous.as_ref().is_some_and(|run| run.turns_digest.is_some())) {
        (None, saved_runtime)
    } else {
        let runtime = group_runtime::prepare(s).map_err(|e| if active.is_some() { bad(START, BUSY) } else { bad(START, e) })?;
        let recipe = runtime.recipe();
        (Some(runtime), recipe)
    };
    let recipe = Recipe {
        identity: source_recording.identity,
        source_generation: Some(generation),
        samples,
        audio: AUDIO.into(),
        text_revision: TEXT.into(),
        text,
        alignment: group_alignment::REVISION.into(),
        expected,
        runtime: runtime_recipe,
    };
    if let Some(job) = active {
        return if *job.recipe == recipe { Ok(json!({"job":job.job.id,"run":job.key.id})) } else { Err(bad(START, BUSY)) };
    }
    let text_key =
        hash(&(&recipe.identity, &recipe.source_generation, recipe.samples, &recipe.audio, &recipe.text_revision, &recipe.text)).map_err(|e| bad(START, e))?;
    let serialized = serde_json::to_string(&recipe).map_err(|e| bad(START, e.to_string()))?;
    let initial_text = match &recipe.text {
        TextSource::Group { hash, .. } | TextSource::Ordinary { hash, .. } if !cues.is_empty() => Some((cues.as_slice(), hash.as_str())),
        _ => None,
    };
    let claim = GroupRunClaim { recipe: &serialized, text_key: &text_key, duration_samples: samples as i64, preferred: resume, restart, source: initial_text };
    let run = db.claim_group_run(recording, claim).map_err(|e| bad(START, e.to_string()))?;
    if let Some(version) = run.version {
        return version_reply(&db, recording, version);
    }
    let key = run.key;
    let dir = if run.text_digest.is_none() && run.text_samples < run.duration_samples {
        match sensevoice(&db) {
            Some(dir) => Some(dir),
            None => {
                let error = "Download the SenseVoice speech model first";
                db.stop_group_run(key, false, Some(error)).map_err(|e| bad(START, e.to_string()))?;
                return Err(bad(START, error));
            }
        }
    } else {
        None
    };
    let job = Job::new(s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1, "Group recognition".into(), JobKind::Other);
    let progress = job.progress.clone();
    let output = Arc::new(Mutex::new(None));
    let worker_out = output.clone();
    let worker_db = db.clone();
    let (project, pool, services) = (s.project.clone(), s.media.clone(), s.services.clone());
    let recipe = Arc::new(recipe);
    let worker_recipe = recipe.clone();
    let work = move || {
        let open = || asr::audio_source(&project, &pool, &*services, item);
        let result = process(&worker_db, run, &worker_recipe.text, dir, runtime, &progress, open);
        *worker_out.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    };
    let work = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), work);
    if let Err(e) = std::thread::Builder::new().name("vod-group-recognition".into()).spawn(work) {
        let error = e.to_string();
        db.stop_group_run(key, false, Some(&error)).map_err(|e| bad(START, e.to_string()))?;
        return Err(bad(START, error));
    }
    let id = job.id;
    s.jobs.push(job.clone());
    s.vod_group_jobs.push(Pending { job, item, document: s.document_epoch, key, source: file, recipe, restart, db, output });
    s.vod_epoch += 1;
    Ok(json!({"job":id,"run":key.id}))
}

fn check(progress: &Progress) -> std::result::Result<(), String> {
    if progress.cancel.load(Relaxed) { Err(CANCELLED.into()) } else { Ok(()) }
}

fn stage(db: &Store, key: GroupRunKey, progress: &Progress, stage: &str, message: &str) -> std::result::Result<(), String> {
    check(progress)?;
    progress.done.store(0, Relaxed);
    progress.total.store(0, Relaxed);
    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = message.into();
    db.group_run_stage(key, stage).map_err(string_error)
}

fn process(
    db: &Store,
    run: GroupRun,
    text: &TextSource,
    models: Option<std::path::PathBuf>,
    runtime: Option<group_runtime::Runtime>,
    progress: &Progress,
    open: impl Fn() -> std::result::Result<SharedSource, String>,
) -> std::result::Result<(), String> {
    let key = run.key;
    let samples = usize::try_from(run.duration_samples).map_err(string_error)?;
    if run.stage == "publish" {
        return check(progress);
    }
    if run.text_digest.is_none() {
        let TextSource::SenseVoice { language, .. } = text else { return Err("The frozen group dialogue is missing".into()) };
        let from = usize::try_from(run.text_samples).map_err(string_error)?;
        if from < samples {
            stage(db, key, progress, "text", "Recognising group dialogue with SenseVoice")?;
            let source = open()?;
            let dir = models.as_deref().ok_or("Download the SenseVoice speech model first")?;
            let done = asr::recognise_audio(
                dir,
                vod_asr::recommended(),
                language,
                from..samples,
                progress,
                |at, n| asr::mono_audio(&source, at, n),
                |from, to, skipped, batch| {
                    check(progress)?;
                    let cues =
                        batch.iter().map(|cue| GroupCueInput { start_ms: cue.start_ms, end_ms: cue.end_ms, text: cue.text.clone(), speaker: None }).collect();
                    db.append_group_text(key, from as i64, to as i64, skipped as i64, cues).map_err(string_error)
                },
            )?;
            if done != samples {
                return Err("Group recognition stopped before the end of the source audio".into());
            }
        }
    }
    let cues = db.group_run_text(key).map_err(string_error)?;
    if cues.is_empty() {
        return Err("No speech was recognized in this recording".into());
    }
    let text_hash = hash(&cues)?;
    check(progress)?;
    if let Some(expected) = &run.text_digest {
        if *expected != text_hash {
            return Err("The saved group dialogue checkpoint failed verification".into());
        }
    } else {
        db.finish_group_text(key, &text_hash).map_err(string_error)?;
    }
    let turns = if let Some(expected) = run.turns_digest {
        let turns = db.group_run_turns(key).map_err(string_error)?;
        if hash(&turns)? != expected {
            return Err("The saved group speaker checkpoint failed verification".into());
        }
        turns
    } else {
        stage(db, key, progress, "audio", "Preparing audio for group diarization")?;
        let source = open()?;
        let temp_dir = std::env::temp_dir();
        let wav = tempfile::Builder::new().prefix("vod-group-").suffix(".wav").tempfile_in(&temp_dir).map_err(|e| temp_audio_error(&temp_dir, e))?;
        write_wav(wav.as_file(), &temp_dir, samples, progress, |at, count| asr::mono_audio(&source, at, count))?;
        stage(db, key, progress, "diarization", "Separating group speakers")?;
        let raw = runtime.ok_or("A group speaker runtime is required")?.diarize(wav.path(), progress)?;
        check(progress)?;
        let turns = group_alignment::number_turns(raw, run.duration_samples)?;
        db.finish_group_turns(key, &turns, &hash(&turns)?).map_err(string_error)?;
        turns
    };
    stage(db, key, progress, "alignment", "Matching dialogue to speaker intervals")?;
    let alignment = group_alignment::align(&cues, &turns);
    check(progress)?;
    db.finish_group_alignment(key, &alignment).map_err(string_error)?;
    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Publishing group subtitle version".into();
    Ok(())
}

fn temp_audio_error(dir: &Path, error: io::Error) -> String {
    if error.kind() == io::ErrorKind::StorageFull {
        format!("Not enough free space in the temporary audio folder: {}. Free space, then resume group recognition. ({error})", dir.display())
    } else {
        format!("Could not write temporary audio in {}: {error}. Check write access and free space, then resume group recognition.", dir.display())
    }
}

fn write_wav(
    file: impl Write,
    temp_dir: &Path,
    samples: usize,
    progress: &Progress,
    read: impl Fn(usize, usize) -> std::result::Result<Vec<f32>, String>,
) -> std::result::Result<(), String> {
    let write_error = |error| temp_audio_error(temp_dir, error);
    let bytes = u32::try_from(samples)
        .ok()
        .and_then(|n| n.checked_mul(2))
        .filter(|&n| n <= u32::MAX - 36)
        .ok_or("The audio is too long for the local group runtime")?;
    let rate = asr::RATE as u32;
    let mut out = BufWriter::with_capacity(64 * 1024, file);
    for field in [
        b"RIFF".as_slice(),
        &(bytes + 36).to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &1u16.to_le_bytes(),
        &1u16.to_le_bytes(),
        &rate.to_le_bytes(),
        &(rate * 2).to_le_bytes(),
        &2u16.to_le_bytes(),
        &16u16.to_le_bytes(),
        b"data",
        &bytes.to_le_bytes(),
    ] {
        out.write_all(field).map_err(write_error)?;
    }
    progress.total.store(samples as u64, Relaxed);
    const BLOCK: usize = asr::RATE * 30;
    let mut pcm = Vec::with_capacity(BLOCK * 2);
    for start in (0..samples).step_by(BLOCK) {
        check(progress)?;
        let len = (samples - start).min(BLOCK);
        let audio = read(start, len)?;
        if audio.len() != len {
            return Err("Source audio ended before the recording's timeline".into());
        }
        for sample in audio {
            pcm.extend(((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes());
        }
        out.write_all(&pcm).map_err(write_error)?;
        pcm.clear();
        progress.done.store((start + len) as u64, Relaxed);
    }
    out.flush().map_err(write_error)
}

pub(super) fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.vod_group_jobs.len() {
        let pending = &s.vod_group_jobs[i];
        if pending.document != s.document_epoch || s.project.item(pending.item).is_none() {
            pending.job.progress.cancel.store(true, Relaxed);
        }
        let cancelled = pending.job.progress.cancel.load(Relaxed);
        if cancelled {
            let _ = pending.db.stop_group_run(pending.key, true, None);
        }
        let outcome = pending.output.lock().unwrap_or_else(|e| e.into_inner()).take().or_else(|| {
            let guard = pending.job.result.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().and_then(|r| r.as_ref().err()).cloned().map(Err)
        });
        let Some(outcome) = outcome else {
            i += 1;
            continue;
        };
        let pending = s.vod_group_jobs.remove(i);
        let result = outcome.and_then(|()| {
            check(&pending.job.progress)?;
            if data::source_file(s, pending.item).as_ref() != Some(&pending.source) {
                return Err(SOURCE_CHANGED.into());
            }
            pending.db.publish_group_run(pending.key).map_err(string_error)
        });
        let result = if cancelled { Err(CANCELLED.into()) } else { result };
        match &result {
            Ok((_, true)) => s.toast("Group subtitles are ready"),
            Ok((_, false)) => s.toast("Saved as a new subtitle version; switch to it in Subtitle Version"),
            Err(error) => {
                let _ = pending.db.stop_group_run(pending.key, cancelled, (!cancelled).then_some(error.as_str()));
                *pending.job.progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
            }
        }
        if result.is_ok() {
            s.vod_epoch += 1;
        }
        *pending.job.result.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(result.map(|(v, _)| filmcraft_export::Report { frames: v.cues as u64, ..Default::default() }));
        pending.job.progress.finished.store(true, Relaxed);
    }
}
