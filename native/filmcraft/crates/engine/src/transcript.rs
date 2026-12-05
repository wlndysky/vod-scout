//! Text-based editing commands (`transcript.*`): the Text panel ▸ Transcript tab.
//!
//! Transcripts belong to media items (`Project::transcripts`, media time); the sequence transcript
//! is derived from them ([`filmcraft_edit::transcript::sequence_words`]). Words of the sequence
//! transcript are addressed by index (`from`, `to`, inclusive), as `transcript.inspect` lists them.
//!
//! Speech recognition goes through a [`Transcriber`]: [`Session::transcriber`] when a host or a
//! test installed one, else the Whisper model named by `model` from [`models_dir`] (needs the
//! engine feature `whisper`; without it `transcript.generate` fails with a clear error, and agents
//! can still bring their own transcript with `transcript.set`).

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use filmcraft_edit as edit;
use filmcraft_edit::transcript::{self as tx, CaptionRules, SeqWord};
use filmcraft_project::{CaptionFormat, CaptionTrack, ClipId, ItemId, ItemKind, Project, TrackId, Transcript};
use filmcraft_speech::{Options, SpeechError, Transcriber};
use filmcraft_time::{TICKS_PER_SECOND, Tick, TimeRange};

use crate::commands::{CommandSpec, always, bad, bool_p, f64_p, has_seq, str_p, u64_p};
use crate::{EngineError, Result, Session};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, PartialEq, Eq)]
struct FileVersion {
    size: u64,
    modified: std::time::SystemTime,
}

#[cfg(not(target_arch = "wasm32"))]
fn file_version(path: &std::path::Path) -> std::result::Result<FileVersion, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("source file changed or became unavailable: {e}"))?;
    Ok(FileVersion { size: meta.len(), modified: meta.modified().map_err(|e| e.to_string())? })
}

#[cfg(not(target_arch = "wasm32"))]
pub struct PendingSource {
    pub job: u64,
    pub item: ItemId,
    epoch: u64,
    media: filmcraft_project::MediaClip,
    previous: Option<Arc<Transcript>>,
    output: Arc<std::sync::Mutex<Option<std::result::Result<Transcript, String>>>>,
    file_version: Arc<std::sync::Mutex<Option<(std::path::PathBuf, FileVersion)>>>,
}

#[cfg(target_arch = "wasm32")]
pub struct PendingSource;

/// Job currently transcribing this root media source, if any.
#[cfg(not(target_arch = "wasm32"))]
pub fn source_job(s: &Session, item: ItemId) -> Option<u64> {
    s.source_transcriptions.iter().find(|p| p.item == item && p.epoch == s.document_epoch).map(|p| p.job)
}
#[cfg(target_arch = "wasm32")]
pub fn source_job(_: &Session, _: ItemId) -> Option<u64> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
pub fn poll_source(s: &mut Session) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut i = 0;
    while i < s.source_transcriptions.len() {
        let pending = &s.source_transcriptions[i];
        let result = pending.output.lock().unwrap_or_else(|e| e.into_inner()).take().or_else(|| {
            let job = s.jobs.iter().find(|j| j.id == pending.job)?;
            let result = job.result.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
            result.err().map(Err)
        });
        let Some(result) = result else {
            i += 1;
            continue;
        };
        let pending = s.source_transcriptions.remove(i);
        let job = s.jobs.iter().find(|j| j.id == pending.job).cloned();
        let applied = (|| -> std::result::Result<filmcraft_export::Report, String> {
            if job.as_ref().is_some_and(|j| j.progress.cancel.load(Relaxed)) {
                return Err("cancelled".into());
            }
            let mut transcript = result?;
            if pending.epoch != s.document_epoch {
                return Err("Project changed; discarded transcription".into());
            }
            let media = s.project.item(pending.item).and_then(|i| i.as_media()).ok_or("Source removed; discarded transcription")?;
            if media != &pending.media || s.project.transcripts.get(&pending.item) != pending.previous.as_ref() {
                return Err("Source or transcript changed; discarded transcription".into());
            }
            if let Some((path, before)) = pending.file_version.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                && file_version(path)? != *before
            {
                return Err("Source file changed; discarded transcription".into());
            }
            transcript.normalize();
            let words = transcript.words.len() as u64;
            s.edit("Transcribe Source", move |project, _| {
                project.transcripts.insert(pending.item, Arc::new(transcript));
                Ok(())
            })
            .map_err(|e| e.to_string())?;
            Ok(filmcraft_export::Report { frames: words, ..Default::default() })
        })();
        if let Some(job) = job {
            if let Err(error) = &applied {
                *job.progress.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.clone());
            }
            *job.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(applied);
            job.progress.finished.store(true, Relaxed);
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub fn poll_source(_: &mut Session) {}

#[cfg(not(target_arch = "wasm32"))]
fn speech_progress(progress: &filmcraft_export::Progress, samples: usize, fraction: f32, status: &str) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = status.into();
    progress.done.store((samples as u64).saturating_add(((fraction.clamp(0.0, 1.0) as f64) * samples as f64) as u64), Relaxed);
    !progress.cancel.load(Relaxed)
}

#[cfg(not(target_arch = "wasm32"))]
fn generate_source(s: &mut Session, p: &Value) -> Result<Value> {
    use std::sync::atomic::Ordering::Relaxed;
    let item = u64_p(p, "item").map(ItemId).and_then(|id| media_item(s, id)).ok_or_else(|| bad("transcript.generateSource", "select a media source"))?;
    if source_job(s, item).is_some() {
        return Err(bad("transcript.generateSource", "source transcription already running"));
    }
    let media = s.project.item(item).and_then(|i| i.as_media()).ok_or_else(|| bad("transcript.generateSource", "source removed"))?;
    if media.offline || !media.info.has_audio() {
        return Err(bad("transcript.generateSource", "source has no available audio"));
    }
    let duration = media.duration();
    let media_snapshot = media.clone();
    let worker_media = media_snapshot.clone();
    let previous = s.project.transcripts.get(&item).cloned();
    let project = s.project.clone();
    let pool = s.media.clone();
    let services = s.services.clone();
    let installed = s.transcriber.clone();
    let model = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model).to_owned();
    if installed.is_none() && filmcraft_speech::models::find(&model).is_none() {
        return Err(EngineError::Other(SpeechError::UnknownModel(model).to_string()));
    }
    let ma = &s.prefs.media_analysis;
    let opts = Options {
        language: match str_p(p, "language") {
            Some(l) => Some(l).filter(|l| !l.is_empty() && *l != "auto").map(str::to_string),
            None if ma.language_auto_detect => None,
            None => Some(ma.default_language.clone()),
        },
        diarize: ma.speaker_labeling != "off",
        max_speakers: Options::default().max_speakers,
    };
    let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let job = crate::Job { id, label: "Source transcription".into(), progress: Default::default(), result: Default::default() };
    let output = Arc::new(std::sync::Mutex::new(None));
    let progress = job.progress.clone();
    let result = output.clone();
    let stamp = Arc::new(std::sync::Mutex::new(None));
    let worker_stamp = stamp.clone();
    let worker = move || {
        let work = (|| -> std::result::Result<Transcript, String> {
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Loading speech model".into();
            let recognizer = match installed {
                Some(t) => t,
                None => load_model(&model).map_err(|e| e.to_string())?,
            };
            if progress.cancel.load(Relaxed) {
                return Err("cancelled".into());
            }
            if let filmcraft_project::MediaRef::File { path } = &worker_media.media {
                let resolved = pool.follow(path).map_err(|e| e.to_string())?;
                let path = std::path::PathBuf::from(resolved);
                let before = file_version(&path)?;
                *worker_stamp.lock().unwrap_or_else(|e| e.into_inner()) = Some((path, before));
            }
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Opening source audio".into();
            let source = pool
                .own_source(&project, item, &*services)
                .or_else(|| pool.full_res_source(&project, item, &*services))
                .ok_or("source audio cannot be opened")?;
            if !source.info().has_audio() {
                return Err("source has no decodable audio".into());
            }
            let rate = filmcraft_speech::SAMPLE_RATE;
            let samples = duration.to_units_floor(rate as i64).max(0) as usize;
            if samples == 0 {
                return Err("source audio is empty".into());
            }
            progress.total.store((samples as u64).saturating_mul(2), Relaxed);
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Decoding source audio".into();
            let mut audio = Vec::with_capacity(samples);
            while audio.len() < samples {
                if progress.cancel.load(Relaxed) {
                    return Err("cancelled".into());
                }
                let count = (samples - audio.len()).min(rate as usize * 10);
                let buffer = source.audio(audio.len() as i64, count, rate).map_err(|e| e.to_string())?;
                let mono = filmcraft_speech::downmix(&buffer.channels);
                if mono.len() != count {
                    return Err("source audio ended before its declared duration".into());
                }
                audio.extend_from_slice(&mono);
                progress.done.store(audio.len() as u64, Relaxed);
            }
            *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = "Transcribing source audio".into();
            recognizer.transcribe(&audio, &opts, &mut |fraction, status| speech_progress(&progress, samples, fraction, status)).map_err(|e| e.to_string())
        })();
        *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
    };
    let worker = crate::export_tools::guard_job(job.progress.clone(), job.result.clone(), worker);
    std::thread::Builder::new().name("source-transcription".into()).spawn(worker).map_err(|e| bad("transcript.generateSource", e.to_string()))?;
    s.jobs.push(job);
    s.source_transcriptions.push(PendingSource { job: id, item, epoch: s.document_epoch, media: media_snapshot, previous, output, file_version: stamp });
    Ok(json!({"job": id, "item": item.0}))
}

type Run = fn(&mut Session, &Value) -> Result<Value>;
#[cfg(target_arch = "wasm32")]
fn generate_source(_: &mut Session, _: &Value) -> Result<Value> {
    Err(EngineError::Other("source transcription requires the native application".into()))
}
type Enabled = fn(&Session) -> std::result::Result<(), String>;

fn spec(id: &'static str, label: &'static str, menu: &'static [&'static str], params: &'static str, enabled: Enabled, run: Run, journal: bool) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut: None, params, enabled, run, journal, named: crate::commands::NamedKeys::NONE }
}

/// Shared root for downloaded and local models. On Windows the per-user default is
/// `%APPDATA%\VOD Scout\models`; hosted, explicit and portable data roots still take precedence.
pub fn models_dir() -> Option<std::path::PathBuf> {
    crate::autosave::data_dir_with_windows_name("VOD Scout").map(|d| d.join("models"))
}

/// Whether this build can transcribe with Whisper (feature `whisper`).
pub fn speech_available() -> bool {
    filmcraft_speech::available()
}

/// The words of the active sequence's transcript.
pub fn sequence_words(s: &Session) -> Vec<SeqWord> {
    match s.active_sequence() {
        Some(q) => tx::sequence_words(q, &s.project.transcripts),
        None => Vec::new(),
    }
}

fn has_transcript(s: &Session) -> std::result::Result<(), String> {
    has_seq(s)?;
    if sequence_words(s).is_empty() { Err("the sequence has no transcript (Transcribe first)".into()) } else { Ok(()) }
}

fn has_transcripts(s: &Session) -> std::result::Result<(), String> {
    if s.project.transcripts.is_empty() { Err("there are no transcripts".into()) } else { Ok(()) }
}

/// Why speech-to-text can't run in this build (no installed transcriber, built without `whisper`).
pub(crate) const NO_SPEECH: &str =
    "speech-to-text is not available in this build (built without the `whisper` feature); import a transcript with transcript.set instead";

/// `transcript.generate` can run: a host installed a transcriber or the build has speech-to-text
/// (#97: it reported enabled and then always failed).
pub(crate) fn can_transcribe(s: &Session) -> std::result::Result<(), String> {
    if s.transcriber.is_some() || speech_available() { Ok(()) } else { Err(NO_SPEECH.into()) }
}

/// `transcript.downloadModel` can run: built with `speech-download` (#98).
fn can_download(_: &Session) -> std::result::Result<(), String> {
    if cfg!(feature = "speech-download") {
        Ok(())
    } else {
        Err("model downloads are not available in this build (built without the `speech-download` feature)".into())
    }
}

/// The media item behind a project item (subclips resolve to their parent).
fn media_item(s: &Session, item: ItemId) -> Option<ItemId> {
    s.project.resolve_media(item).map(|(root, _, _)| root)
}

fn ids_p(p: &Value, k: &str) -> Option<Vec<ItemId>> {
    p.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(ItemId).collect())
}

/// Items to transcribe: `items` / `item`, else the Project panel selection, else the media of the
/// active sequence's enabled audio clips. Subclips resolve to their media; duplicates are removed.
fn targets(s: &Session, p: &Value) -> Vec<ItemId> {
    let mut raw = ids_p(p, "items").or_else(|| u64_p(p, "item").map(|i| vec![ItemId(i)])).unwrap_or_default();
    if raw.is_empty() {
        raw = s.state.project_selection.clone();
    }
    if raw.is_empty()
        && let Some(q) = s.active_sequence()
    {
        raw = q.audio_tracks.iter().flat_map(|t| t.items.iter()).filter(|it| it.enabled).map(|it| it.item).collect();
    }
    let mut out = Vec::new();
    for i in raw {
        if let Some(m) = media_item(s, i)
            && !out.contains(&m)
        {
            out.push(m);
        }
    }
    out
}

/// Mono 16 kHz audio of a media item (None: no audio).
fn item_audio(s: &Session, item: ItemId) -> Option<Vec<f32>> {
    let dur = match &s.project.item(item)?.kind {
        ItemKind::Media(m) => m.duration(),
        _ => return None,
    };
    let src = s.source(item)?;
    if !src.info().has_audio() {
        return None;
    }
    let sr = filmcraft_speech::SAMPLE_RATE;
    let len = dur.to_units_floor(sr as i64).max(0) as usize;
    let buf = src.audio(0, len, sr).ok()?;
    Some(filmcraft_speech::downmix(&buf.channels))
}

fn speech_err(e: SpeechError) -> EngineError {
    EngineError::Other(e.to_string())
}

fn load_model(model: &str) -> Result<Arc<dyn Transcriber>> {
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    filmcraft_speech::load(&dir, model).map_err(|error| match error {
        SpeechError::NotInstalled(_) => EngineError::Other(format!("{error} in {}", dir.display())),
        _ => speech_err(error),
    })
}

/// The transcriber to use: the installed one, else the named catalogue model.
fn transcriber(s: &Session, p: &Value) -> Result<Arc<dyn Transcriber>> {
    if let Some(t) = &s.transcriber {
        return Ok(t.clone());
    }
    // Settings ▸ Media Analysis & Transcription ▸ Speech model
    let model = str_p(p, "model").unwrap_or(&s.prefs.media_analysis.whisper_model);
    if filmcraft_speech::models::find(model).is_none() {
        return Err(speech_err(SpeechError::UnknownModel(model.into())));
    }
    if !filmcraft_speech::available() {
        return Err(EngineError::Other(NO_SPEECH.into()));
    }
    load_model(model)
}

fn generate(s: &mut Session, p: &Value) -> Result<Value> {
    let items = targets(s, p);
    if items.is_empty() {
        return Err(bad("transcript.generate", "nothing to transcribe (pass `items`, select clips, or open a sequence with audio)"));
    }
    let t = transcriber(s, p)?;
    // Settings ▸ Media Analysis & Transcription: language (or auto-detect) and speaker labelling
    let ma = &s.prefs.media_analysis;
    let default_language = if ma.language_auto_detect { None } else { Some(ma.default_language.clone()) };
    let opts = Options {
        language: match str_p(p, "language") {
            Some(l) => Some(l).filter(|l| !l.is_empty() && *l != "auto").map(str::to_string),
            None => default_language,
        },
        diarize: bool_p(p, "diarize").unwrap_or(ma.speaker_labeling != "off"),
        max_speakers: u64_p(p, "maxSpeakers").map(|n| n.clamp(1, 32) as usize).unwrap_or(Options::default().max_speakers),
    };
    let mut done: Vec<(ItemId, Transcript)> = Vec::new();
    let mut skipped = Vec::new();
    for item in items {
        let Some(audio) = item_audio(s, item) else {
            skipped.push(item.0);
            continue;
        };
        let mut tr = t.transcribe(&audio, &opts, &mut |_, _| true).map_err(speech_err)?;
        tr.normalize();
        done.push((item, tr));
    }
    if done.is_empty() {
        return Err(EngineError::Other("none of the clips has audio to transcribe".into()));
    }
    let report: Vec<Value> = done
        .iter()
        .map(|(i, t)| json!({"item": i.0, "words": t.words.len(), "speakers": t.speakers.len(), "language": t.language, "source": t.source}))
        .collect();
    s.edit("Transcribe", move |pr, _| {
        for (i, t) in done {
            pr.transcripts.insert(i, Arc::new(t));
        }
        Ok(())
    })?;
    Ok(json!({"items": report, "skipped": skipped}))
}

/// Enabled audio placements, including media inside nested sequences, without recursive walks.
fn audio_placements(project: &Project) -> impl Iterator<Item = (ItemId, ClipId, ItemId)> + '_ {
    project.sequences().filter_map(|item| item.as_sequence().map(|q| (item.id, q))).flat_map(|(sequence, q)| {
        q.audio_tracks.iter().flat_map(|track| &track.items).filter(|clip| clip.enabled).map(move |clip| (sequence, clip.id, clip.item))
    })
}

/// Transcribe newly placed audio once per underlying media item. This runs after the outermost
/// editing command so every placement route shares the same scope, including paste and expansion.
pub(crate) fn auto_transcribe_sequence_clips(s: &mut Session, before: &Project) -> Result<()> {
    let old: HashSet<_> = audio_placements(before).collect();
    let items: BTreeSet<_> = audio_placements(&s.project)
        .filter(|placement| !old.contains(placement))
        .filter_map(|(_, _, item)| s.project.resolve_media(item))
        .filter(|(root, media, _)| media.info.has_audio() && !s.project.transcripts.contains_key(root))
        .map(|(root, _, _)| root.0)
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    // Fold the transcript into the placement's undo step. Preserve the whole history, including
    // its bounded oldest entry and merge key; generate's own edit must not consume another slot.
    let history = s.history.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| generate(s, &json!({"items": items}))))
        .unwrap_or_else(|_| Err(EngineError::Other("internal error during automatic transcription (see the crash log); the clips were placed".into())));
    s.history = history;
    result.map(|_| ())
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    let item = u64_p(p, "item").map(ItemId).ok_or_else(|| bad("transcript.set", "`item` is required"))?;
    let item = media_item(s, item).ok_or_else(|| bad("transcript.set", "no such media item"))?;
    let v = p.get("transcript").cloned().ok_or_else(|| bad("transcript.set", "`transcript` is required"))?;
    let mut t: Transcript = serde_json::from_value(v).map_err(|e| bad("transcript.set", e.to_string()))?;
    if t.source.is_empty() {
        t.source = "imported".into();
    }
    t.normalize();
    t.check().map_err(|e| bad("transcript.set", e))?;
    let n = t.words.len();
    s.edit("Set Transcript", move |pr, _| {
        pr.transcripts.insert(item, Arc::new(t));
        Ok(())
    })?;
    Ok(json!({"item": item.0, "words": n}))
}

fn delete(s: &mut Session, p: &Value) -> Result<Value> {
    let items: Vec<ItemId> = match ids_p(p, "items").or_else(|| u64_p(p, "item").map(|i| vec![ItemId(i)])) {
        Some(v) => v.into_iter().filter_map(|i| media_item(s, i)).collect(),
        None => s.project.transcripts.keys().copied().collect(),
    };
    let n = items.iter().filter(|i| s.project.transcripts.contains_key(i)).count();
    if n == 0 {
        return Err(EngineError::Other("no transcript to delete".into()));
    }
    s.edit("Delete Transcript", move |pr, _| {
        for i in items {
            pr.transcripts.remove(&i);
        }
        Ok(())
    })?;
    Ok(json!({"deleted": n}))
}

fn word_json(i: usize, w: &SeqWord) -> Value {
    json!({"i": i, "text": w.text, "start": w.start.0, "end": w.end.0, "speaker": w.speaker, "clip": w.clip.0, "item": w.item.0, "confidence": w.confidence})
}

fn inspect(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let gap = Tick::from_seconds_f64(f64_p(p, "paragraphGapSeconds").unwrap_or(1.5));
    let paras: Vec<Value> = tx::paragraphs(&words, gap)
        .into_iter()
        .map(|r| {
            let text = words[r.clone()].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
            json!({"from": r.start, "to": r.end - 1, "speaker": words[r.start].speaker, "start": words[r.start].start.0, "end": words[r.end - 1].end.0, "text": text})
        })
        .collect();
    let speakers: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        for w in &words {
            if let Some(n) = &w.speaker
                && !v.contains(n)
            {
                v.push(n.clone());
            }
        }
        v
    };
    let current = tx::word_at(&words, s.playhead());
    Ok(json!({
        "words": words.iter().enumerate().map(|(i, w)| word_json(i, w)).collect::<Vec<_>>(),
        "paragraphs": paras,
        "speakers": speakers,
        "current": current,
        "items": s.project.transcripts.iter().map(|(i, t)| json!({"item": i.0, "words": t.words.len(), "language": t.language, "source": t.source, "speakers": t.speakers.iter().map(|k| &k.name).collect::<Vec<_>>()})).collect::<Vec<_>>(),
    }))
}

fn search(s: &mut Session, p: &Value) -> Result<Value> {
    let q = str_p(p, "query").ok_or_else(|| bad("transcript.search", "`query` is required"))?;
    let words = sequence_words(s);
    let hits: Vec<Value> = tx::search(&words, q)
        .into_iter()
        .map(|r| json!({"from": r.start, "to": r.end - 1, "start": words[r.start].start.0, "end": words[r.end - 1].end.0}))
        .collect();
    Ok(json!({"matches": hits}))
}

/// Timeline range of the words `from..=to` (frame-snapped outward).
fn range_p(s: &Session, p: &Value, cmd: &str) -> Result<TimeRange> {
    let words = sequence_words(s);
    let from = u64_p(p, "from").ok_or_else(|| bad(cmd, "`from` (word index) is required"))? as usize;
    let to = u64_p(p, "to").map(|n| n as usize).unwrap_or(from);
    tx::word_range(&words, from, to, s.sequence_rate()).ok_or_else(|| bad(cmd, format!("word index out of range (the transcript has {} words)", words.len())))
}

fn range_json(r: TimeRange) -> Value {
    json!({"start": r.start.0, "end": r.end().0})
}

fn select(s: &mut Session, p: &Value) -> Result<Value> {
    let r = range_p(s, p, "transcript.select")?;
    let fd = s.sequence_rate().frame_duration();
    s.edit_sequence("Mark Transcript Selection", |q, _, _| {
        q.mark_in = Some(r.start);
        q.mark_out = Some(r.end() - fd);
        Ok(())
    })?;
    s.set_playhead(r.start);
    Ok(range_json(r))
}

fn extract_or_lift(s: &mut Session, p: &Value, extract: bool) -> Result<Value> {
    let cmd = if extract { "transcript.extract" } else { "transcript.lift" };
    let r = range_p(s, p, cmd)?;
    let tg = s.targeting().targeted;
    s.edit_sequence(if extract { "Extract Text" } else { "Lift Text" }, |q, ctx, _| {
        if extract {
            edit::extract(q, &tg, r, ctx);
        } else {
            edit::lift(q, &tg, r, ctx);
        }
        q.mark_in = None;
        q.mark_out = None;
        Ok(())
    })?;
    s.set_playhead(r.start);
    Ok(range_json(r))
}

fn rename_speaker(s: &mut Session, p: &Value) -> Result<Value> {
    let name = str_p(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("transcript.renameSpeaker", "`name` is required"))?.to_string();
    let item = u64_p(p, "item").map(ItemId).and_then(|i| media_item(s, i));
    // `speaker`: the current name (every transcript), or an index (needs `item`)
    let (old_name, index) = match p.get("speaker") {
        Some(Value::String(n)) => (Some(n.clone()), None),
        Some(v) if v.is_u64() => (None, v.as_u64().map(|n| n as usize)),
        _ => return Err(bad("transcript.renameSpeaker", "`speaker` (name, or index with `item`) is required")),
    };
    if index.is_some() && item.is_none() {
        return Err(bad("transcript.renameSpeaker", "a speaker index needs `item`"));
    }
    let mut n = 0;
    let mut next = s.project.transcripts.clone();
    for (i, t) in next.iter_mut() {
        if item.is_some_and(|x| x != *i) {
            continue;
        }
        let tt = Arc::make_mut(t);
        for (k, sp) in tt.speakers.iter_mut().enumerate() {
            if old_name.as_ref().is_some_and(|o| *o == sp.name) || index == Some(k) {
                sp.name = name.clone();
                n += 1;
            }
        }
    }
    if n == 0 {
        return Err(EngineError::Other("no such speaker".into()));
    }
    s.edit("Rename Speaker", move |pr, _| {
        pr.transcripts = next;
        Ok(())
    })?;
    Ok(json!({"renamed": n}))
}

fn remove_ranges(s: &mut Session, label: &str, ranges: Vec<TimeRange>) -> Result<Value> {
    let n = ranges.len();
    if n == 0 {
        return Ok(json!({"removed": 0, "ticks": 0}));
    }
    let total = s.edit_sequence(label, |q, ctx, _| Ok(tx::ripple_delete_ranges(q, ranges, ctx)))?;
    Ok(json!({"removed": n, "ticks": total.0, "seconds": total.0 as f64 / TICKS_PER_SECOND as f64}))
}

fn remove_pauses(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let min = Tick::from_seconds_f64(f64_p(p, "minSeconds").unwrap_or(1.0));
    let keep = Tick::from_seconds_f64(f64_p(p, "keepSeconds").unwrap_or(0.15));
    let ranges = tx::find_pauses(&words, min, keep, s.sequence_rate());
    remove_ranges(s, "Remove Pauses", ranges)
}

fn remove_fillers(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let fillers: Vec<String> = match p.get("fillers").and_then(Value::as_array) {
        Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        None => tx::DEFAULT_FILLERS.iter().map(|f| f.to_string()).collect(),
    };
    let hits = tx::find_fillers(&words, &fillers);
    let ranges = tx::filler_ranges(&words, &hits, s.sequence_rate());
    remove_ranges(s, "Remove Filler Words", ranges)
}

fn create_captions(s: &mut Session, p: &Value) -> Result<Value> {
    let words = sequence_words(s);
    let d = CaptionRules::default();
    let rules = CaptionRules {
        max_chars: u64_p(p, "maxChars").map(|n| n as usize).unwrap_or(d.max_chars),
        lines: u64_p(p, "lines").map(|n| n as usize).unwrap_or(d.lines),
        min_duration: f64_p(p, "minSeconds").map(Tick::from_seconds_f64).unwrap_or(d.min_duration),
        max_duration: f64_p(p, "maxSeconds").map(Tick::from_seconds_f64).unwrap_or(d.max_duration),
        gap_frames: p.get("gapFrames").and_then(Value::as_i64).unwrap_or(d.gap_frames),
        break_pause: d.break_pause,
    };
    let blocks = tx::caption_blocks(&words, &rules, s.sequence_rate());
    let format = str_p(p, "format").and_then(CaptionFormat::from_name).unwrap_or_default();
    let name = str_p(p, "name").unwrap_or("Transcript").to_string();
    let n = blocks.len();
    let tid = s.edit_sequence("Create Captions", |q, ctx, st| {
        let tid = TrackId(ctx.alloc());
        let mut t = CaptionTrack::new(tid, name, format);
        t.captions = tx::blocks_to_captions(&blocks, ctx);
        q.caption_tracks.insert(0, t);
        st.caption_selection.clear();
        Ok(tid)
    })?;
    Ok(json!({"track": tid.0, "captions": n}))
}

fn models(_: &mut Session, _: &Value) -> Result<Value> {
    let dir = models_dir();
    Ok(json!({
        "available": filmcraft_speech::available(),
        "default": filmcraft_speech::models::DEFAULT_MODEL,
        "dir": dir.as_ref().map(|d| d.to_string_lossy().to_string()),
        "models": filmcraft_speech::models::catalogue().iter().map(|m| json!({
            "id": m.id, "name": m.name, "multilingual": m.multilingual, "description": m.description,
            "license": m.license, "source": m.source, "size": m.size(),
            "installed": dir.as_ref().is_some_and(|d| filmcraft_speech::models::installed(d, m)),
        })).collect::<Vec<_>>(),
    }))
}

/// Download a catalogue model into [`models_dir`] (feature `speech-download`). Hosts show the
/// size, source and licence (`transcript.models`) and ask before running this.
fn download_model(_: &mut Session, p: &Value) -> Result<Value> {
    let id = str_p(p, "model").unwrap_or(filmcraft_speech::models::DEFAULT_MODEL);
    let m = filmcraft_speech::models::find(id).ok_or_else(|| speech_err(SpeechError::UnknownModel(id.into())))?;
    let dir = models_dir().ok_or_else(|| EngineError::Other("no data directory for speech models".into()))?;
    #[cfg(feature = "speech-download")]
    {
        filmcraft_speech::models::download(&dir, m, &mut |_, _, _| true).map_err(speech_err)?;
        Ok(json!({"model": m.id, "dir": filmcraft_speech::models::model_dir(&dir, m).to_string_lossy()}))
    }
    #[cfg(not(feature = "speech-download"))]
    {
        let _ = (m, dir);
        Err(EngineError::Other("model downloads are not available in this build (built without the `speech-download` feature)".into()))
    }
}

/// Whether catalogue model `id` has every file at its expected size, and its full download size.
/// A quick check for settings and the environment check: SHA-256 is verified when the model loads.
pub fn model_status(id: &str) -> Option<(bool, u64)> {
    let m = filmcraft_speech::models::find(id)?;
    let present = models_dir().is_some_and(|root| {
        let dir = filmcraft_speech::models::model_dir(&root, m);
        m.files.iter().all(|f| dir.join(f.name).metadata().is_ok_and(|meta| meta.is_file() && meta.len() == f.size))
    });
    Some((present, m.size()))
}

/// A catalogue model downloading on its own thread, so a settings page can show progress and
/// cancel instead of blocking like `transcript.downloadModel`. Dropping it cancels the download.
pub struct ModelDownload {
    done: Arc<std::sync::atomic::AtomicU64>,
    total: Arc<std::sync::atomic::AtomicU64>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    receiver: std::sync::mpsc::Receiver<std::result::Result<(), String>>,
}

impl ModelDownload {
    /// Bytes downloaded and bytes to download (0 until the first file starts).
    pub fn progress(&self) -> (u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }
    pub fn cancel(&self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    /// The result once the download has finished, failed or been cancelled.
    pub fn poll(&mut self) -> Option<std::result::Result<(), String>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("The model download stopped unexpectedly".into())),
        }
    }
}

impl Drop for ModelDownload {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Start downloading catalogue model `id` into [`models_dir`] (feature `speech-download`).
pub fn start_model_download(id: &str) -> std::result::Result<ModelDownload, String> {
    let m = filmcraft_speech::models::find(id).ok_or_else(|| format!("Unknown speech model `{id}`"))?;
    let dir = models_dir().ok_or("No data folder for speech models")?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let download = ModelDownload { done: Arc::default(), total: Arc::default(), cancel: Arc::default(), receiver };
    #[cfg(all(feature = "speech-download", not(target_arch = "wasm32")))]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let (done, total, cancel) = (download.done.clone(), download.total.clone(), download.cancel.clone());
        std::thread::Builder::new()
            .name("speech-model-download".into())
            .spawn(move || {
                let result = filmcraft_speech::models::download(&dir, m, &mut |got, all, _| {
                    done.store(got, Relaxed);
                    total.store(all, Relaxed);
                    !cancel.load(Relaxed)
                });
                let _ = sender.send(result.map_err(|e| match e {
                    SpeechError::Cancelled => "Download cancelled".to_string(),
                    e => e.to_string(),
                }));
            })
            .map_err(|_| "Cannot start the model download")?;
        Ok(download)
    }
    #[cfg(not(all(feature = "speech-download", not(target_arch = "wasm32"))))]
    {
        let _ = (m, dir, sender, download);
        Err("Model downloads are not available in this build".into())
    }
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        spec(
            "transcript.generate",
            "Transcribe…",
            &["Sequence", "Transcript"],
            r#"{"items":[id]?,"model":"whisper-base"?,"language":"en|auto"?,"diarize":bool?,"maxSpeakers":n?}"#,
            can_transcribe,
            generate,
            true,
        ),
        spec("transcript.generateSource", "Transcribe Source", &[], r#"{"item":id,"model":str?,"language":str?}"#, can_transcribe, generate_source, false),
        spec(
            "transcript.set",
            "Import Transcript",
            &[],
            r#"{"item":id,"transcript":{"language":str,"speakers":[{"name":str}],"words":[{"text":str,"start":tick,"end":tick,"speaker":n?}]}}"#,
            always,
            set,
            true,
        ),
        spec("transcript.delete", "Delete Transcript", &["Sequence", "Transcript"], r#"{"items":[id]?}"#, has_transcripts, delete, true),
        spec("transcript.inspect", "Inspect Transcript", &[], r#"{"paragraphGapSeconds":f?}"#, always, inspect, false),
        spec("transcript.search", "Search Transcript", &[], r#"{"query":str}"#, always, search, false),
        spec("transcript.models", "List Speech Models", &[], "{}", always, models, false),
        spec("transcript.downloadModel", "Download Speech Model", &[], r#"{"model":"whisper-base"?}"#, can_download, download_model, true),
        spec("transcript.select", "Mark Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, select, true),
        spec("transcript.extract", "Extract Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, true), true),
        spec("transcript.lift", "Lift Selected Text", &[], r#"{"from":word,"to":word?}"#, has_transcript, |s, p| extract_or_lift(s, p, false), true),
        spec(
            "transcript.renameSpeaker",
            "Rename Speaker…",
            &[],
            r#"{"speaker":"Speaker 1"|index,"name":str,"item":id?}"#,
            has_transcripts,
            rename_speaker,
            true,
        ),
        spec(
            "transcript.removePauses",
            "Remove Pauses",
            &["Sequence", "Transcript"],
            r#"{"minSeconds":f?,"keepSeconds":f?}"#,
            has_transcript,
            remove_pauses,
            true,
        ),
        spec("transcript.removeFillers", "Remove Filler Words", &["Sequence", "Transcript"], r#"{"fillers":[str]?}"#, has_transcript, remove_fillers, true),
        spec(
            "transcript.createCaptions",
            "Create Captions from Transcript…",
            &["Sequence", "Transcript"],
            r#"{"maxChars":n?,"lines":1|2?,"minSeconds":f?,"maxSeconds":f?,"gapFrames":n?,"format":str?,"name":str?}"#,
            has_transcript,
            create_captions,
            true,
        ),
    ]
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod source_job_tests {
    use super::*;

    fn pending() -> (Session, ItemId, u64) {
        let mut s = Session::default();
        s.execute("file.openDemoProject", json!({})).unwrap();
        let item = s.active_sequence().unwrap().audio_tracks[0].items[0].item;
        let item = media_item(&s, item).unwrap();
        let id = 89;
        let media = s.project.item(item).unwrap().as_media().unwrap().clone();
        s.jobs.push(crate::Job { id, label: "Source transcription".into(), progress: Default::default(), result: Default::default() });
        s.source_transcriptions.push(PendingSource {
            job: id,
            item,
            epoch: s.document_epoch,
            media,
            previous: None,
            output: Arc::new(std::sync::Mutex::new(None)),
            file_version: Arc::new(std::sync::Mutex::new(None)),
        });
        (s, item, id)
    }

    fn finish(s: &mut Session, result: std::result::Result<Transcript, String>) {
        *s.source_transcriptions[0].output.lock().unwrap() = Some(result);
        poll_source(s);
    }
    #[test]
    fn source_job_uses_chinese_factory_language_and_preserves_explicit_language_snapshots() {
        struct LanguageTranscript;
        impl Transcriber for LanguageTranscript {
            fn id(&self) -> String {
                "language-proof".into()
            }
            fn transcribe(&self, _: &[f32], opts: &Options, _: filmcraft_speech::ProgressFn) -> std::result::Result<Transcript, SpeechError> {
                let mut transcript = Transcript { language: opts.language.clone().unwrap_or_else(|| "auto".into()), ..Default::default() };
                transcript.words.push(filmcraft_project::Word::new("中文", Tick::ZERO, Tick::from_seconds_f64(0.01)));
                Ok(transcript)
            }
        }
        let dir = crate::media_test_util::tmp_dir("vod-source-language");
        let path = dir.join("speech.mov");
        crate::media_test_util::make_movie(&path, filmcraft_media::DemoScene::OceanSunset, 64, 36, 1);
        for (language, auto, override_language, expected) in
            [(None, false, None, "zh"), (Some("en"), false, None, "en"), (Some("en"), true, None, "auto"), (None, false, Some("ja"), "ja")]
        {
            let mut s = Session { transcriber: Some(Arc::new(LanguageTranscript)), ..Default::default() };
            if let Some(language) = language {
                s.execute("prefs.set", json!({"key":"mediaAnalysis.defaultLanguage","value":language})).unwrap();
            }
            s.execute("prefs.set", json!({"key":"mediaAnalysis.languageAutoDetect","value":auto})).unwrap();
            let imported = s.execute("file.import", json!({"paths":[path.to_string_lossy()]})).unwrap();
            let item = ItemId(imported["items"][0].as_u64().unwrap());
            let mut params = json!({"item":item.0});
            if let Some(language) = override_language {
                params["language"] = json!(language);
            }
            s.execute("transcript.generateSource", params).unwrap();
            s.prefs.media_analysis.default_language = "fr".into();
            s.prefs.media_analysis.language_auto_detect = !auto;
            let deadline = web_time::Instant::now() + std::time::Duration::from_secs(5);
            while source_job(&s, item).is_some() {
                poll_source(&mut s);
                assert!(web_time::Instant::now() < deadline, "source transcription timed out");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert_eq!(s.project.transcripts[&item].language, expected);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn backend_progress_tracks_processed_samples_and_cancellation() {
        use std::sync::atomic::Ordering::Relaxed;
        let progress = filmcraft_export::Progress::default();
        progress.total.store(200, Relaxed);
        assert!(speech_progress(&progress, 100, 0.25, "Recognizing"));
        assert_eq!(progress.done.load(Relaxed), 125);
        assert_eq!(*progress.status.lock().unwrap(), "Recognizing");
        progress.cancel.store(true, Relaxed);
        assert!(!speech_progress(&progress, 100, 0.5, "Recognizing"));
        assert_eq!(progress.done.load(Relaxed), 150);
    }

    #[test]
    fn changed_file_version_discards_finished_transcript() {
        let (mut s, item, _) = pending();
        let path = std::env::temp_dir().join(format!("filmcraft-source-transcript-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::write(&path, b"original").unwrap();
        let before = file_version(&path).unwrap();
        *s.source_transcriptions[0].file_version.lock().unwrap() = Some((path.clone(), before));
        std::fs::write(&path, b"replacement with different size").unwrap();
        finish(&mut s, Ok(Transcript::default()));
        assert!(!s.project.transcripts.contains_key(&item));
        assert!(s.jobs.last().unwrap().to_json()["result"]["error"].as_str().unwrap().contains("Source file changed"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn completed_source_job_publishes_once_and_reports_word_count() {
        let (mut s, item, id) = pending();
        assert_eq!(source_job(&s, item), Some(id));
        let mut transcript = Transcript::default();
        transcript.words.push(filmcraft_project::Word::new("hello", Tick::ZERO, Tick::from_seconds_f64(0.2)));
        finish(&mut s, Ok(transcript));
        assert_eq!(source_job(&s, item), None);
        assert_eq!(s.project.transcripts[&item].words.len(), 1);
        assert_eq!(s.jobs.last().unwrap().to_json()["result"]["frames"], 1);
    }

    #[test]
    fn cancelled_failed_and_stale_jobs_never_publish() {
        for case in 0..4 {
            let (mut s, item, _) = pending();
            match case {
                0 => s.jobs.last().unwrap().progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed),
                1 => s.document_epoch += 1,
                2 => {
                    s.edit("Replace Transcript", |p, _| {
                        p.transcripts.insert(item, Arc::new(Transcript::default()));
                        Ok(())
                    })
                    .unwrap();
                }
                _ => (),
            }
            finish(&mut s, if case == 3 { Err("decoder failed".into()) } else { Ok(Transcript::default()) });
            assert!(s.jobs.last().unwrap().to_json()["result"]["error"].is_string());
            assert_eq!(s.project.transcripts.contains_key(&item), case == 2);
        }
    }
}
