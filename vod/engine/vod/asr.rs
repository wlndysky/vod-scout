//! Local speech recognition into subtitle versions in the work database.
//!
//! `vod.transcribe` runs in the background, a minute of audio at a time: each stretch the model
//! recognises is appended to the version with how far it got, so a stopped or crashed run resumes
//! where it left off (the same model on the same recording continues its unfinished version).
//! Models live next to the application (`<app folder>\models`), or in a folder the user chose;
//! never on the system drive by default. Recognition runs on the CPU only: a graphics driver fault
//! cannot be caught and would end the application hours into a recording.
//!
//! Individual codec errors may be concealed by the source, and isolated model errors produce no
//! subtitles. An unreadable audio window stops the run at the last readable point.

use crate::commands::bad;
use crate::media_pool::MediaPool;
use crate::{Result, Services, Session};
use filmcraft_media::SharedSource;
use filmcraft_project::{ItemId, MediaRef, Project};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use vod_asr::{ModelInfo, Recognizer};
use vod_store::{Store, TranscriptSource};

const DIR_KEY: &str = "asr.modelsDir";
const MODEL_KEY: &str = "asr.model";
pub(super) const RATE: usize = vod_asr::SAMPLE_RATE;
/// Audio decoded ahead of recognition.
const BLOCK_SECONDS: usize = 60;
/// Stretches in a row the model fails on before the run stops.
const MAX_BAD_CHUNKS: usize = 20;

fn setting_str(db: &Store, key: &str) -> Option<String> {
    db.setting(key).ok().flatten().and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty())
}

/// Whether `dir` can hold models: it can be created and written.
fn writable(dir: &Path) -> std::result::Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::environment::probe_writable(dir).map_err(|e| format!("{}: {e}", dir.display()))
}

fn on_system_drive(path: &Path) -> bool {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_lowercase();
    path.to_string_lossy().to_ascii_lowercase().starts_with(&drive)
}

/// Where models live: the folder the user chose, else `models` next to the application unless
/// that is on the system drive or not writable (then the user has to choose).
pub fn models_dir(db: &Store) -> std::result::Result<PathBuf, String> {
    if let Some(dir) = setting_str(db, DIR_KEY) {
        return Ok(PathBuf::from(dir));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = exe.parent().map(|p| p.join("models")).ok_or("the application folder is unknown")?;
    if on_system_drive(&dir) {
        return Err("Choose a folder for speech models (the application is on the system drive)".into());
    }
    writable(&dir).map_err(|e| format!("Choose a folder for speech models ({e})"))?;
    Ok(dir)
}

/// The model in use: the user's choice, else the recommended one.
fn selected(db: &Store) -> &'static ModelInfo {
    setting_str(db, MODEL_KEY).and_then(|id| vod_asr::find(&id)).unwrap_or_else(vod_asr::recommended)
}

/// The model for one run. It is loaded afresh (a second or two) and dropped when the run ends: its
/// sessions hold over a gigabyte, too much to keep for the next recording.
fn recognizer(dir: &Path, model: &'static ModelInfo) -> std::result::Result<Arc<Recognizer>, String> {
    Ok(Arc::new(Recognizer::load(dir, model, vod_asr::default_workers()).map_err(|e| e.to_string())?))
}

/// Use a private decoder when possible, then share the pool's live source. An offline fallback
/// can be a slate that supplies silence; reopen the original so the job gets the actual error.
pub(super) fn audio_source(project: &Project, pool: &MediaPool, services: &dyn Services, item: ItemId) -> std::result::Result<SharedSource, String> {
    if let Some(source) = pool.own_source(project, item, services) {
        return Ok(source);
    }
    if pool.offline_status(item).is_none()
        && let Some(source) = pool.full_res_source(project, item, services)
        && pool.offline_status(item).is_none()
        && !filmcraft_media::pending::is_set()
    {
        return Ok(source);
    }
    // The pool also reports an offline status for unsupported video with readable audio.
    let (_, media, _) = project.resolve_media(item).ok_or("source removed")?;
    let MediaRef::File { path } = &media.media else { return Err("source audio cannot be opened".into()) };
    let path = pool.follow(path).map_err(|e| e.to_string())?;
    pool.open_file(&path, services).map_err(|e| e.to_string())
}

pub(super) fn mono_audio(source: &SharedSource, start: usize, count: usize) -> std::result::Result<Vec<f32>, String> {
    let mut channels = source.audio(start as i64, count, RATE as u32).map_err(|e| e.to_string())?.channels;
    Ok(if channels.len() == 1 { channels.pop().unwrap_or_default() } else { craft_asr::transcribe::downmix(&channels) })
}

pub(super) fn recognise_audio(
    dir: &Path,
    model: &'static ModelInfo,
    language: &str,
    span: std::ops::Range<usize>,
    progress: &filmcraft_export::Progress,
    mut audio: impl FnMut(usize, usize) -> std::result::Result<Vec<f32>, String>,
    save: impl FnMut(usize, usize, usize, &[vod_store::Cue]) -> std::result::Result<(), String> + Send,
) -> std::result::Result<usize, String> {
    let recognizer = recognizer(dir, model)?;
    let written = recognise_stretches(
        recognizer.workers(),
        span.clone(),
        progress,
        |to_work, halted| read(span.start, span.end, &mut audio, to_work, halted),
        |s| recognise(&recognizer, language, s),
        save,
    )?;
    Ok(written.done)
}

fn db(s: &Session, cmd: &str) -> Result<Arc<Store>> {
    s.vod_db().map_err(|e| bad(cmd, e))
}

fn downloads(s: &Session) -> impl Iterator<Item = (&crate::Job, &'static str)> {
    s.vod_asr_downloads.iter().filter_map(|&(id, model)| s.jobs.iter().find(|job| job.id == id).map(|job| (job, model)))
}

/// `vod.asr.status {}`: the recommended and selected model, the models folder and which models
/// are installed.
pub(super) fn status(s: &mut Session, _: &Value) -> Result<Value> {
    let db = db(s, "vod.asr.status")?;
    let dir = models_dir(&db);
    let recommended = vod_asr::recommended();
    let mut downloading = Vec::new();
    let mut download_errors = serde_json::Map::new();
    for (job, model) in downloads(s) {
        match job.result.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            None => downloading.push(json!({"job": job.id, "model": model})),
            Some(Err(error)) if error != "cancelled" => {
                download_errors.insert(model.into(), json!(error));
            }
            _ => {}
        }
    }
    let models: Vec<Value> = vod_asr::catalogue()
        .iter()
        .map(|m| {
            json!({
                "id": m.id, "name": m.name, "size": m.size(), "license": m.license, "licenseUrl": m.license_url,
                "source": m.source, "installed": dir.as_ref().is_ok_and(|d| m.installed(d)),
            })
        })
        .collect();
    Ok(json!({
        "recommended": recommended.id,
        "selected": selected(&db).id,
        "modelsDir": dir.as_ref().ok().map(|d| d.display().to_string()),
        "modelsDirError": dir.err(),
        "models": models,
        "downloading": downloading,
        "downloadErrors": download_errors,
    }))
}

/// `vod.asr.use {model}`: choose the model (`id`).
pub(super) fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "vod.asr.use";
    let db = db(s, cmd)?;
    if let Some(id) = p["model"].as_str() {
        let m = vod_asr::find(id).ok_or_else(|| bad(cmd, "unknown speech model"))?;
        db.set_setting(MODEL_KEY, &json!(m.id)).map_err(|e| bad(cmd, e.to_string()))?;
    }
    Ok(json!({"model": selected(&db).id}))
}

/// `vod.asr.folder {path}`: keep models in `path` (created when missing; must be writable).
pub(super) fn folder(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "vod.asr.folder";
    if downloads(s).any(|(job, _)| job.result.lock().unwrap_or_else(|e| e.into_inner()).is_none()) {
        return Err(bad(cmd, "Wait for the speech model download to finish before changing the model folder."));
    }
    let path = p["path"].as_str().filter(|p| !p.trim().is_empty()).ok_or_else(|| bad(cmd, "need a folder `path`"))?;
    let dir = PathBuf::from(path);
    if !dir.is_absolute() {
        return Err(bad(cmd, "the folder must be an absolute path"));
    }
    writable(&dir).map_err(|e| bad(cmd, e))?;
    db(s, cmd)?.set_setting(DIR_KEY, &json!(dir.display().to_string())).map_err(|e| bad(cmd, e.to_string()))?;
    s.vod_asr_downloads.clear();
    Ok(json!({"modelsDir": dir.display().to_string()}))
}

fn new_job(s: &mut Session, label: &str) -> crate::Job {
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    crate::Job::new(id, label.into(), crate::JobKind::Other)
}

/// `vod.asr.download {model, mirror?}`: fetch a model in the background, trying ModelScope first
/// when `mirror` is true (the default) and Hugging Face first otherwise.
pub(super) fn download(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "vod.asr.download";
    let model = p["model"].as_str().and_then(vod_asr::find).ok_or_else(|| bad(cmd, "unknown speech model"))?;
    if downloads(s).any(|(job, id)| id == model.id && job.result.lock().unwrap_or_else(|e| e.into_inner()).is_none()) {
        return Err(bad(cmd, "this model is already downloading"));
    }
    let store = db(s, cmd)?;
    let dir = models_dir(&store).map_err(|e| bad(cmd, e))?;
    let mirror = p["mirror"].as_bool().unwrap_or(true);
    let job = new_job(s, "Speech model download");
    let (progress, result) = (job.progress.clone(), job.result.clone());
    let run = move || {
        let mut report = |done: u64, total: u64, file: &str| {
            progress.total.store(total, Relaxed);
            progress.done.store(done, Relaxed);
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = format!("Downloading {file}");
            !progress.cancel.load(Relaxed)
        };
        let mut r = vod_asr::download(model, &dir, mirror, &mut report).or_else(|first| {
            if progress.cancel.load(Relaxed) {
                return Err(first);
            }
            vod_asr::download(model, &dir, !mirror, &mut report).map_err(|second| {
                let (preferred, alternate) = if mirror { ("ModelScope", "Hugging Face") } else { ("Hugging Face", "ModelScope") };
                format!("{preferred}: {first}; {alternate}: {second}")
            })
        });
        if r.is_err() && progress.cancel.load(Relaxed) {
            r = Err("cancelled".into());
        }
        if let Err(e) = &r {
            *progress.error.lock().unwrap_or_else(|x| x.into_inner()) = Some(e.clone());
        }
        *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(r.map(|()| filmcraft_export::Report::default()));
        progress.finished.store(true, Relaxed);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    std::thread::Builder::new().name("vod-asr-download".into()).spawn(run).map_err(|e| bad(cmd, e.to_string()))?;
    let id = job.id;
    s.jobs.push(job);
    // Keep only the latest result for each model, including failures, for the settings page.
    s.vod_asr_downloads.retain(|(_, previous)| *previous != model.id);
    s.vod_asr_downloads.push((id, model.id));
    Ok(json!({"job": id, "model": model.id}))
}

/// A recognition run waiting to be finished on the main thread.
pub struct PendingAsr {
    job: u64,
    item: ItemId,
    document: u64,
    db: Arc<Store>,
    recording: i64,
    version: i64,
    output: Arc<Mutex<Option<std::result::Result<Outcome, String>>>>,
}

/// The running recognition job of `item`, if any.
pub fn transcribe_job(s: &Session, item: ItemId) -> Option<u64> {
    s.vod_asr.iter().find(|j| j.item == item && j.document == s.document_epoch).map(|j| j.job)
}

/// Local speech and group recognition share the worker budget.
pub fn recognition_busy(s: &Session) -> bool {
    !s.vod_asr.is_empty() || !s.vod_group_jobs.is_empty()
}

/// `vod.transcribe {item?, model?, language?}`: recognise the recording's speech into a new
/// subtitle version (or continue the unfinished one with the same model and language).
pub(super) fn transcribe(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "vod.transcribe";
    let item = super::target(s, p)?;
    // one run at a time: a run already uses every core
    if recognition_busy(s) {
        return Err(bad(cmd, "speech recognition is already running; wait for it to finish"));
    }
    let (db, rec) = super::data::recording(s, item).ok_or_else(|| bad(cmd, "this recording has no work database entry"))?;
    let dir = models_dir(&db).map_err(|e| bad(cmd, e))?;
    let model = match p["model"].as_str() {
        Some(id) => vod_asr::find(id).ok_or_else(|| bad(cmd, "unknown speech model"))?,
        None => selected(&db),
    };
    if !model.installed(&dir) {
        return Err(bad(cmd, "Download the speech model first (VOD Settings ▸ AI Services and Speech)"));
    }
    // Preferences ▸ Subtitle Recognition: the default language unless it detects the language
    let ma = &s.prefs.media_analysis;
    let preferred = if ma.language_auto_detect || ma.default_language.is_empty() { "auto" } else { ma.default_language.as_str() };
    let language = p["language"].as_str().filter(|l| !l.is_empty()).unwrap_or(preferred).to_owned();
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad(cmd, "source removed"))?;
    if media.offline || !media.info.has_audio() {
        return Err(bad(cmd, "source has no available audio"));
    }
    let total = usize::try_from(media.duration().to_units_floor(RATE as i64).max(0)).unwrap_or(0);
    if total == 0 {
        return Err(bad(cmd, "source audio is empty"));
    }
    super::data::preserve_inline_cues(s, item, &db, rec).map_err(|e| bad(cmd, e))?;
    let unfinished = db
        .transcripts(rec)
        .map_err(|e| bad(cmd, e.to_string()))?
        .into_iter()
        .find(|t| t.source == TranscriptSource::Recognized && t.model == model.id && t.language == language && !t.complete);
    let (version, from_ms) = match unfinished {
        Some(t) => (t.id, t.done_ms.max(0)),
        None => (db.add_recognition_transcript(rec, model.name, model.id, &language).map_err(|e| bad(cmd, e.to_string()))?, 0),
    };
    let start = usize::try_from(from_ms).unwrap_or(0).saturating_mul(RATE / 1000).min(total);
    let (project, pool, services) = (s.project.clone(), s.media.clone(), s.services.clone());
    let job = new_job(s, "Speech recognition");
    let progress = job.progress.clone();
    let output = Arc::new(Mutex::new(None));
    let result = output.clone();
    let worker_db = db.clone();
    let run = move || {
        let work = (|| -> std::result::Result<Outcome, String> {
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Loading speech model".into();
            let recognizer = recognizer(&dir, model)?;
            let source = audio_source(&project, &pool, &*services, item)?;
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Recognising speech".into();
            let mut audio = |at, n| mono_audio(&source, at, n);
            run(
                Run { workers: recognizer.workers(), db: &worker_db, version, start, total, progress: &progress },
                |to_work, halted| read(start, total, &mut audio, to_work, halted),
                |s| recognise(&recognizer, &language, s),
            )
        })();
        *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
    };
    let run = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), run);
    std::thread::Builder::new().name("vod-speech-recognition".into()).spawn(run).map_err(|e| bad(cmd, e.to_string()))?;
    let id = job.id;
    s.jobs.push(job);
    s.vod_epoch += 1;
    s.vod_asr.push(PendingAsr { job: id, item, document: s.document_epoch, db, recording: rec, version, output });
    Ok(json!({"job": id, "item": item.0, "recording": rec, "version": version, "resumeMs": from_ms, "model": model.id}))
}

fn ms(samples: usize) -> i64 {
    i64::try_from(samples / (RATE / 1000)).unwrap_or(i64::MAX)
}

/// What a finished run did.
struct Outcome {
    lines: usize,
    /// Audio the model failed to recognise, and is silent in the subtitles.
    skipped_ms: i64,
}

/// One recognition run: `start..total` (samples) of a recording into subtitle `version`.
struct Run<'a> {
    workers: usize,
    db: &'a Store,
    version: i64,
    start: usize,
    total: usize,
    progress: &'a filmcraft_export::Progress,
}

/// A stretch of the recording on its way to a worker. `audio` is `None` for silence.
struct Stretch {
    index: u64,
    start: usize,
    end: usize,
    audio: Option<Vec<f32>>,
}

/// A stretch's subtitles on their way to the writer.
struct Heard {
    index: u64,
    start: usize,
    end: usize,
    cues: Vec<vod_store::Cue>,
    failed: Option<String>,
}

/// What the writer got done.
struct Written {
    lines: usize,
    /// Samples the model failed on.
    failed: usize,
    /// Where the written subtitles end (samples).
    done: usize,
}

/// Recognise `start..total` in parallel and keep the version in step.
///
/// The calling thread decodes the recording in order and cuts it into stretches; the model's
/// workers recognise stretches side by side; one writer puts their subtitles back in order and is
/// the only thing that writes to the database: a transaction per minute of audio, and a resume
/// point that only moves past stretches that are all written. Channels are bounded, so memory
/// stays flat however long the recording is.
fn run(
    r: Run<'_>,
    feed: impl FnOnce(&SyncSender<Stretch>, &dyn Fn() -> bool) -> std::result::Result<bool, String>,
    recognise: impl Fn(Stretch) -> Heard + Sync,
) -> std::result::Result<Outcome, String> {
    let Run { workers, db, version, start, total, progress } = r;
    let previous_lines = if start == 0 { 0 } else { db.transcript_cue_count(version).map_err(|e| e.to_string())? };
    let written = recognise_stretches(workers, start..total, progress, feed, recognise, |_, to, _, batch| {
        db.append_cues(version, batch, ms(to), false).map_err(|e| e.to_string())
    })?;
    db.append_cues(version, &[], ms(written.done), true).map_err(|e| e.to_string())?;
    Ok(Outcome { lines: previous_lines + written.lines, skipped_ms: ms(written.failed) })
}

fn recognise_stretches(
    workers: usize,
    span: std::ops::Range<usize>,
    progress: &filmcraft_export::Progress,
    feed: impl FnOnce(&SyncSender<Stretch>, &dyn Fn() -> bool) -> std::result::Result<bool, String>,
    recognise: impl Fn(Stretch) -> Heard + Sync,
    save: impl FnMut(usize, usize, usize, &[vod_store::Cue]) -> std::result::Result<(), String> + Send,
) -> std::result::Result<Written, String> {
    let start = span.start;
    progress.total.store(span.end.saturating_sub(start) as u64, Relaxed);
    // set when the writer gives up; the reader and the workers stop too
    let stop = AtomicBool::new(false);
    let halted = || stop.load(Relaxed) || progress.cancel.load(Relaxed);
    let (to_work, work) = sync_channel::<Stretch>(workers * 2);
    let work = Arc::new(Mutex::new(work));
    let (to_write, heard) = sync_channel::<Heard>(workers * 4);
    let (written, read) = std::thread::scope(|scope| {
        for _ in 0..workers {
            let (work, to_write, halted, recognise) = (work.clone(), to_write.clone(), &halted, &recognise);
            scope.spawn(move || {
                while !halted() {
                    let next = work.lock().unwrap_or_else(|e| e.into_inner()).recv();
                    let Ok(s) = next else { break };
                    if halted() {
                        break;
                    }
                    if to_write.send(recognise(s)).is_err() {
                        break;
                    }
                }
            });
        }
        // A blocked send must wake when the last worker exits, even with a full queue.
        drop(work);
        drop(to_write);
        let writer = scope.spawn(|| write(start, progress, heard, &stop, save));
        let read = feed(&to_work, &halted);
        drop(to_work);
        let written = writer.join().unwrap_or_else(|_| Err("the subtitle writer stopped unexpectedly".to_string()));
        (written, read)
    });
    // the writer's own failure explains a stop best
    let written = written?;
    let reached_end = read?;
    if progress.cancel.load(Relaxed) {
        return Err("cancelled".into());
    }
    if !reached_end {
        return Err("recognition stopped before the end".into());
    }
    Ok(written)
}

/// Recognise one stretch into subtitle lines.
fn recognise(recognizer: &Recognizer, language: &str, s: Stretch) -> Heard {
    let mut h = Heard { index: s.index, start: s.start, end: s.end, cues: Vec::new(), failed: None };
    let Some(samples) = &s.audio else { return h };
    match recognizer.recognize(samples, language) {
        Ok(u) => {
            h.cues = vod_asr::lines(&u, ms(s.start), ms(s.end))
                .into_iter()
                .map(|l| vod_store::Cue {
                    start_ms: l.start_ms,
                    end_ms: l.end_ms,
                    text: l.text,
                    speaker: None,
                    emotion: u.emotion.clone(),
                    event: u.event.clone(),
                })
                .collect();
        }
        Err(e) => h.failed = Some(e.to_string()),
    }
    h
}

/// Decode `start..total` in order and hand it out in stretches cut at pauses. On a read error,
/// enqueue the remaining readable audio before returning the error; never enqueue the failed span.
fn read(
    start: usize,
    total: usize,
    audio: &mut impl FnMut(usize, usize) -> std::result::Result<Vec<f32>, String>,
    to_work: &SyncSender<Stretch>,
    halted: &dyn Fn() -> bool,
) -> std::result::Result<bool, String> {
    let (mut base, mut end, mut index) = (start, total, 0u64);
    let mut buf: Vec<f32> = Vec::new();
    loop {
        if halted() {
            return Ok(false);
        }
        let mut read_error = None;
        // keep at least a block ahead so the last stretch can still end in a pause
        while base + buf.len() < end && buf.len() < BLOCK_SECONDS * RATE {
            let at = base + buf.len();
            let n = (end - at).min(BLOCK_SECONDS * RATE);
            match audio(at, n) {
                Ok(got) => {
                    if got.len() < n {
                        end = at + got.len();
                    }
                    buf.extend_from_slice(&got);
                    if got.is_empty() {
                        break;
                    }
                }
                Err(e) => {
                    end = at;
                    read_error = Some(e);
                    break;
                }
            }
        }
        let eof = base + buf.len() >= end;
        let mut chunks = vod_asr::segment::chunks(&buf);
        let cut = if eof { buf.len() } else { chunks.pop().map_or(buf.len(), |c| c.start) };
        for c in chunks.iter().filter(|c| c.end <= cut) {
            let audio = if c.silent { None } else { buf.get(c.start..c.end).map(<[f32]>::to_vec) };
            let stretch = Stretch { index, start: base + c.start, end: base + c.end, audio };
            index += 1;
            if to_work.send(stretch).is_err() {
                return Ok(false);
            }
        }
        buf.drain(..cut.min(buf.len()));
        base += cut;
        if eof {
            return read_error.map_or(Ok(true), Err);
        }
    }
}

/// Put heard stretches back in order and write them, a transaction per minute of audio. The
/// resume point only moves past stretches that are all written, so a crash or a stop loses at
/// most the minute in flight. The version is never marked complete here.
fn write(
    start: usize,
    progress: &filmcraft_export::Progress,
    heard: std::sync::mpsc::Receiver<Heard>,
    stop: &AtomicBool,
    mut save: impl FnMut(usize, usize, usize, &[vod_store::Cue]) -> std::result::Result<(), String>,
) -> std::result::Result<Written, String> {
    let give_up = |e: String| {
        stop.store(true, Relaxed);
        e
    };
    let mut waiting: std::collections::BTreeMap<u64, Heard> = std::collections::BTreeMap::new();
    let mut out = Written { lines: 0, failed: 0, done: start };
    let (mut next, mut flushed, mut bad_chunks) = (0u64, start, 0);
    let mut flushed_failed = 0;
    let mut batch: Vec<vod_store::Cue> = Vec::new();
    for h in heard {
        waiting.insert(h.index, h);
        while let Some(h) = waiting.remove(&next) {
            next += 1;
            if h.start != out.done {
                // a stretch went missing: nothing past it is in order any more
                return Err(give_up(format!("speech recognition lost the stretch at {} ms", ms(out.done))));
            }
            out.done = h.end;
            match h.failed {
                Some(e) => {
                    bad_chunks += 1;
                    out.failed += h.end - h.start;
                    log::warn!("speech recognition skipped a stretch at {} ms: {e}", ms(h.start));
                    if bad_chunks >= MAX_BAD_CHUNKS {
                        return Err(give_up(e));
                    }
                }
                None => {
                    bad_chunks = 0;
                    batch.extend(h.cues);
                }
            }
            if out.done - flushed >= BLOCK_SECONDS * RATE {
                save(flushed, out.done, out.failed - flushed_failed, &batch).map_err(&give_up)?;
                flushed_failed = out.failed;
                out.lines += batch.len();
                batch.clear();
                flushed = out.done;
            }
            progress.done.store(out.done.saturating_sub(start) as u64, Relaxed);
        }
    }
    if out.done > flushed || !batch.is_empty() {
        save(flushed, out.done, out.failed - flushed_failed, &batch).map_err(give_up)?;
        out.lines += batch.len();
    }
    Ok(out)
}

/// Report completed recognition runs and refresh signals if the version is in use.
pub(super) fn poll(s: &mut Session) {
    let mut i = 0;
    while i < s.vod_asr.len() {
        let pending = &s.vod_asr[i];
        let job = s.jobs.iter().find(|j| j.id == pending.job);
        let output = pending.output.lock().unwrap_or_else(|e| e.into_inner()).take().or_else(|| {
            let Err(error) = job?.result.lock().unwrap_or_else(|e| e.into_inner()).clone()? else { return None };
            Some(Err(error))
        });
        let Some(output) = output else {
            i += 1;
            continue;
        };
        let pending = s.vod_asr.remove(i);
        let applied = output.and_then(|outcome| {
            let in_use = pending.db.recording(pending.recording).map_err(|e| e.to_string())?.current_transcript_id;
            Ok((outcome, in_use == Some(pending.version)))
        });
        s.vod_epoch += 1;
        let found = if matches!(applied, Ok((_, true)))
            && pending.document == s.document_epoch
            && super::review_recording_id(s, pending.item) == Some(pending.recording)
        {
            super::signals::refresh(s, pending.item)
        } else {
            0
        };
        match &applied {
            Ok((Outcome { lines: 0, .. }, _)) => s.toast("No speech was recognized in this recording"),
            Ok((Outcome { lines, skipped_ms: 0 }, _)) => s.toast(format!("Speech recognition complete: {lines} subtitle lines")),
            Ok((Outcome { lines, skipped_ms }, _)) => {
                let seconds = (skipped_ms + 999) / 1000;
                s.toast(format!("Speech recognition complete: {lines} subtitle lines; {seconds} s of damaged audio skipped"));
            }
            Err(e) if e == "cancelled" => s.toast("Speech recognition stopped; it continues from here next time"),
            Err(e) => s.toast(format!("Speech recognition stopped: {e}")),
        }
        if matches!(applied, Ok((_, false))) {
            s.toast("Saved as a new subtitle version; switch to it in Subtitle Version");
        }
        if found > 0 {
            s.toast(format!("Found {found} highlights; they are waiting in the candidates"));
        }
        if let Some(job) = s.jobs.iter().find(|j| j.id == pending.job) {
            if let Err(error) = &applied {
                *job.progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
            }
            *job.result.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(applied.map(|(o, _)| filmcraft_export::Report { frames: o.lines as u64, ..Default::default() }));
            job.progress.finished.store(true, Relaxed);
        }
    }
}
