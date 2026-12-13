//! "Analyze This Recording": subtitles (imported, or transcribed locally after the speech model is
//! downloaded when it is missing), then the highlights found on this computer, then AI picks when
//! a service is set up. The pill runs the steps still needed; its menu offers each step on its
//! own. Jobs show as Progress-panel rows at the top of the list.

use super::style::Palette;
use super::style::{self as icons, Icon};
use super::{State, View, run};
use crate::FilmcraftApp;
use craft::host::PickRequest;
use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_engine::vod;
use filmcraft_engine::vod_profiles::ProviderDestination;
use filmcraft_project::ItemId;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Relaxed;

#[path = "group_work.rs"]
mod group_work;

#[derive(Clone, Default)]
pub(super) struct Work {
    /// The recording the job fields below belong to; switching recordings starts them afresh, so
    /// a step started on one recording never lands on another.
    for_item: Option<ItemId>,
    transcript_job: Option<u64>,
    transcript_applied: Option<u64>,
    analysis_job: Option<u64>,
    group_analysis_job: Option<u64>,
    group: group_work::Work,
    /// Continue to finding highlights once the transcription it started has been applied.
    after_transcript: BTreeMap<ItemId, SpeechFollowup>,
    /// Downloads already confirmed, each bound to its recording and model.
    downloads: BTreeMap<ItemId, SpeechDownload>,
    /// Transcription waiting for the user to agree to download the speech model.
    ask_download: Option<AskDownload>,
    /// The open send dialog keeps the destinations as shown until the user acts.
    consent: Option<Consent>,
    restore_suggestions: Option<(ItemId, i64)>,
    proofread_job: Option<u64>,
    /// The proofreading suggestions window is open.
    pub(super) suggestions: bool,
    /// A chat-log offset the last highlight search suggested: (recording, ms).
    calibration: Option<(ItemId, i64)>,
    /// Destinations confirmed in this session; a changed destination asks again.
    confirmed: Vec<ProviderDestination>,
    /// The AI service settings should open (they need the egui context).
    open_services: bool,
    /// Whether the selected speech model is installed, and when that was read.
    model: Option<(std::time::Instant, bool)>,
    /// The group mode read for (recording, data epoch): 0 is a single streamer, else 2–8.
    mode: Option<(ItemId, u64, i64)>,
    /// The group size being typed while the pill is widened to set it.
    setup: Option<String>,
    /// While the size is set, the chevron has opened the way-back capsule under the pill.
    back_open: bool,
    /// Until when (egui time) the pill's width follows slowly: it is growing or shrinking for a
    /// change of mode, not following the panel's edge.
    slide_until: f64,
}

#[derive(Clone, Copy)]
struct SpeechFollowup {
    job: u64,
    recording: i64,
    version: i64,
}

#[derive(Clone)]
struct Consent {
    item: ItemId,
    kind: SendKind,
    group: Option<GroupSend>,
    selected: usize,
    destinations: Vec<ProviderDestination>,
}

#[derive(Clone, serde::Deserialize)]
struct GroupSend {
    receipt: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SendKind {
    #[default]
    Single,
    Proofread,
    GroupProofread(i64),
    Group {
        version: i64,
        dialogue_only: bool,
    },
}

impl SendKind {
    fn is_group(self) -> bool {
        matches!(self, Self::Group { .. } | Self::GroupProofread(_))
    }
}

impl Work {
    /// Another recording is shown. The engine keeps running the other one's jobs, so their rows and
    /// next steps stay with it; a send or download question asked about it is not this one's to answer.
    fn switch_to(&mut self, item: ItemId) {
        (self.transcript_job, self.analysis_job, self.proofread_job) = (None, None, None);
        self.group_analysis_job = None;
        self.group.leave_mode();
        self.consent = self.consent.take().filter(|ask| ask.item == item);
        self.ask_download = self.ask_download.take().filter(|a| a.item == item);
        self.setup = None;
        self.back_open = false;
        self.for_item = Some(item);
        self.transcript_applied = None;
        self.restore_suggestions = None;
    }

    pub(super) fn source_changed(&mut self, item: ItemId) {
        self.switch_to(item);
        self.mode = None;
        self.consent = None;
        self.ask_download = None;
        self.downloads.remove(&item);
        self.after_transcript.remove(&item);
        self.group.source_changed(item);
    }

    fn speech_jobs(&self) -> [Option<u64>; 2] {
        [self.for_item.and_then(|item| self.downloads.get(&item)).map(|d| d.job), self.transcript_job]
    }
}

#[derive(Clone)]
struct SpeechDownload {
    job: u64,
    recording: Option<i64>,
    then_analyze: bool,
    model: String,
}

#[derive(Clone)]
struct AskDownload {
    item: ItemId,
    recording: Option<i64>,
    then_analyze: bool,
    model: String,
    /// The model's name and size, as the dialog shows it.
    name: String,
}

struct JobView {
    id: u64,
    running: bool,
    failed: Option<String>,
    /// What a finished job made (subtitle lines, for speech recognition).
    made: u64,
    fraction: Option<f32>,
    recognizing_speech: bool,
}

fn job(app: &FilmcraftApp, id: Option<u64>) -> Option<JobView> {
    let id = id?;
    let job = app.session.jobs.iter().find(|j| j.id == id)?;
    let (running, made, failed) = match job.result.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        None => (true, 0, None),
        Some(Ok(stats)) => (false, stats.frames, None),
        Some(Err(error)) => (false, 0, Some(error.clone())),
    };
    let (done, total) = (job.progress.done.load(Relaxed), job.progress.total.load(Relaxed));
    let recognizing_speech = running && *job.progress.status.lock().unwrap_or_else(|e| e.into_inner()) == "Recognising speech";
    Some(JobView { id: job.id, running, made, failed, fraction: (total > 0).then(|| (done as f64 / total as f64).clamp(0.0, 1.0) as f32), recognizing_speech })
}

fn any_running(app: &FilmcraftApp, ids: impl IntoIterator<Item = Option<u64>>) -> bool {
    ids.into_iter()
        .flatten()
        .any(|id| app.session.jobs.iter().find(|j| j.id == id).is_some_and(|j| j.result.lock().unwrap_or_else(|e| e.into_inner()).is_none()))
}

pub(super) fn busy(app: &FilmcraftApp, state: &State, group: bool) -> bool {
    let w = &state.work;
    let analysis = [if group { w.group_analysis_job } else { w.analysis_job }, w.proofread_job];
    any_running(app, w.speech_jobs().into_iter().chain(analysis)) || group && w.group.running()
}

/// The selected local speech model is downloaded (read again every few seconds, so a download
/// finishing elsewhere is noticed).
fn speech_ready(app: &mut FilmcraftApp, work: &mut Work) -> bool {
    if work.model.is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_secs(3)) {
        let installed = app.session.execute("vod.asr.status", json!({})).ok().is_some_and(|m| {
            let selected = m["selected"].as_str().unwrap_or_default().to_string();
            m["models"].as_array().is_some_and(|l| l.iter().any(|x| x["id"].as_str() == Some(&selected) && x["installed"] == true))
        });
        work.model = Some((std::time::Instant::now(), installed));
    }
    work.model.is_some_and(|(_, ok)| ok)
}

/// Picks up jobs started elsewhere, applies a finished transcription to the recording's subtitles
/// and continues to AI analysis when the user asked for the whole pipeline.
pub(super) fn poll(app: &mut FilmcraftApp, state: &mut State, item: ItemId, group: bool) {
    let w = &mut state.work;
    if w.for_item != Some(item) {
        w.switch_to(item);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if !group
        && !vod::asr::recognition_busy(&app.session)
        && let Some(download) = w.downloads.get(&item)
        && let Some(completed) = job(app, Some(download.job)).filter(|j| !j.running)
        && let Some(download) = w.downloads.remove(&item)
    {
        w.model = None;
        match completed.failed {
            Some(e) if e != "cancelled" => app.ui.status = crate::i18n::vod_text(&e).into_owned(),
            Some(_) => {}
            None if vod::review_recording_id(&app.session, item) == download.recording => {
                transcribe(app, w, item, download.then_analyze, Some(&download.model));
            }
            None => {}
        }
    }
    if let Some(id) = vod::analysis_job(&app.session, item) {
        w.analysis_job = Some(id);
    }
    if group {
        group_work::poll(app, w, item);
    } else {
        w.group.leave_mode();
    }
    if let Some(id) = vod::group_analysis_job(&app.session, item) {
        w.group_analysis_job = Some(id);
    }
    // proofreading done: its suggestions open by themselves
    if let Some(j) = job(app, w.proofread_job)
        && !j.running
    {
        w.proofread_job = None;
        w.suggestions |= j.failed.is_none();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(id) = vod::asr::transcribe_job(&app.session, item) {
        w.transcript_job = Some(id);
    }
    let followup = w.after_transcript.get(&item).copied();
    if w.transcript_job.is_none() {
        w.transcript_job = followup.map(|next| next.job);
    }
    let Some(j) = job(app, w.transcript_job) else { return };
    if j.running {
        return;
    }
    if w.transcript_applied != Some(j.id) {
        w.transcript_applied = Some(j.id);
        state.view = None;
        if let Some(e) = &j.failed {
            app.ui.status = crate::i18n::vod_text(e).into_owned();
        } else if j.made == 0 {
            app.ui.status = tl!("No speech was recognized in this recording").into();
        }
    }
    if let Some(next) = followup.filter(|next| next.job == j.id)
        && (!group || j.failed.is_some() || j.made == 0)
    {
        w.after_transcript.remove(&item);
        if j.failed.is_none()
            && j.made > 0
            && vod::review_recording_id(&app.session, item) == Some(next.recording)
            && app.session.execute("vod.transcripts", json!({"item": item.0})).is_ok_and(|result| {
                result["versions"]
                    .as_array()
                    .is_some_and(|versions| versions.iter().any(|version| version["id"].as_i64() == Some(next.version) && version["current"] == true))
            })
        {
            // The engine already looked for local highlights in the new subtitles.
            find(app, w, item, false);
        }
    }
}

/// The main action: subtitles when the recording has none, then highlights.
fn start(app: &mut FilmcraftApp, state: &mut State, view: &View) {
    if view.review.cues.is_empty() {
        transcribe_with_model(app, &mut state.work, view.item, true);
    } else {
        // local highlights only the first time: running them again would bring back the ones the
        // user deleted
        find(app, &mut state.work, view.item, view.review.candidates.is_empty());
    }
}

/// Transcribe; when the selected speech model is missing, ask once to download it first (a
/// download already running, started in the settings, is followed instead).
fn transcribe_with_model(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, then_analyze: bool) {
    if speech_ready(app, work) {
        transcribe(app, work, item, then_analyze, None);
        return;
    }
    let status = app.session.execute("vod.asr.status", json!({})).unwrap_or_default();
    let id = status["selected"].as_str().unwrap_or_default().to_string();
    let recording = vod::review_recording_id(&app.session, item);
    let running = status["downloading"].as_array().and_then(|l| l.iter().find(|d| d["model"] == id.as_str())?["job"].as_u64());
    if let Some(job) = running {
        work.downloads.insert(item, SpeechDownload { job, recording, then_analyze, model: id });
        app.ui.status = tl!("Downloading the speech model; transcription starts when it finishes.").into();
        return;
    }
    let model = status["models"].as_array().and_then(|l| l.iter().find(|m| m["id"] == id.as_str())).cloned().unwrap_or_default();
    if model["installed"] == true {
        transcribe(app, work, item, then_analyze, Some(&id));
        return;
    }
    let size = format!("{:.0} MB", model["size"].as_u64().unwrap_or(0) as f64 / (1u64 << 20) as f64);
    let name = format!("{} ({size})", model["name"].as_str().unwrap_or(&id));
    work.ask_download = Some(AskDownload { item, recording, then_analyze, model: id, name });
}

/// Start the confirmed download; with no folder for models, the speech settings open to choose one.
fn download(app: &mut FilmcraftApp, work: &mut Work, ask: AskDownload) {
    match run(app, "vod.asr.download", json!({"model": ask.model, "mirror": true})).and_then(|r| r["job"].as_u64()) {
        Some(job) => {
            work.downloads.insert(ask.item, SpeechDownload { job, recording: ask.recording, then_analyze: ask.then_analyze, model: ask.model });
            app.ui.status = tl!("Downloading the speech model; transcription starts when it finishes.").into();
        }
        None => work.open_services = true,
    }
}

fn transcribe(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, then_analyze: bool, model: Option<&str>) {
    if let Some(r) = run(app, "vod.transcribe", json!({"item": item.0, "model": model})) {
        work.transcript_job = r["job"].as_u64();
        work.downloads.remove(&item);
        work.after_transcript.remove(&item);
        if then_analyze && let (Some(job), Some(recording), Some(version)) = (work.transcript_job, r["recording"].as_i64(), r["version"].as_i64()) {
            work.after_transcript.insert(item, SpeechFollowup { job, recording, version });
        }
    }
}

/// Highlights found on this computer (when `local`), then AI picks when a service is set up;
/// without one the local candidates are the result.
fn find(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, local: bool) {
    if local {
        highlights(app, work, item);
    }
    if !usable_services(app).is_empty() {
        analyze(app, work, item);
    }
}

fn analyze(app: &mut FilmcraftApp, work: &mut Work, item: ItemId) {
    ask(app, work, item, SendKind::Single);
}

/// Saved services with a valid destination.
fn usable_services(app: &FilmcraftApp) -> Vec<ProviderDestination> {
    app.session.vod_db().and_then(|db| filmcraft_engine::vod_provider::destinations(&db)).unwrap_or_default()
}

/// Send the subtitles to the AI service. The dialog opens to choose the service when there is more
/// than one, or when this one was not confirmed yet.
fn ask(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, kind: SendKind) {
    let group = match kind {
        SendKind::Group { version, dialogue_only } => {
            let Some(response) = run(app, "vod.group.analyze.prepare", json!({"item":item.0,"version":version,"dialogueOnly":dialogue_only})) else {
                return;
            };
            let Ok(group) = serde_json::from_value(response) else { return };
            Some(group)
        }
        SendKind::GroupProofread(version) => {
            let Some(response) = run(app, "vod.group.proofread.prepare", json!({"item":item.0,"version":version})) else { return };
            let Ok(group) = serde_json::from_value(response) else { return };
            Some(group)
        }
        _ => None,
    };
    #[cfg(not(target_arch = "wasm32"))]
    let db = app.session.vod_db();
    let mut services = db.as_deref().ok().and_then(|db| filmcraft_engine::vod_provider::destinations(db).ok()).unwrap_or_default();
    let several = services.len() > 1;
    match db.as_deref().map_err(String::clone).and_then(filmcraft_engine::vod_provider::active_destination) {
        // one service, confirmed in this session or saved as confirmed as it is now
        Ok(d)
            if !kind.is_group()
                && !several
                && (work.confirmed.contains(&d) || db.as_deref().is_ok_and(|db| filmcraft_engine::vod_provider::is_confirmed(db, &d))) =>
        {
            send(app, work, item, kind, None, d)
        }
        Ok(d) => {
            let selected = services.iter().position(|service| service.profile_id == d.profile_id).unwrap_or_else(|| {
                services.push(d);
                services.len() - 1
            });
            work.consent = Some(Consent { item, kind, group, selected, destinations: services });
        }
        Err(_) if several || kind.is_group() && !services.is_empty() => {
            work.consent = Some(Consent { item, kind, group, selected: 0, destinations: services });
        }
        Err(_) => {
            app.ui.status = tl!("Set up an AI service first.").into();
            work.model = None;
            work.open_services = true;
        }
    }
}

fn send(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, kind: SendKind, group: Option<GroupSend>, destination: ProviderDestination) {
    let command = match kind {
        SendKind::Single => "vod.analyze",
        SendKind::Proofread => "vod.proofread",
        SendKind::GroupProofread(_) => "vod.group.proofread",
        SendKind::Group { .. } => "vod.group.analyze",
    };
    let mut params = json!({"item": item.0, "consent": true, "destination": destination});
    if let Some(group) = group {
        match kind {
            SendKind::Group { version, dialogue_only } => {
                params["version"] = json!(version);
                params["dialogueOnly"] = json!(dialogue_only);
            }
            SendKind::GroupProofread(version) => params["version"] = json!(version),
            _ => {}
        }
        params["receipt"] = json!(group.receipt);
    }
    if let Some(r) = run(app, command, params) {
        let slot = match kind {
            SendKind::Single => &mut work.analysis_job,
            SendKind::Proofread | SendKind::GroupProofread(_) => &mut work.proofread_job,
            SendKind::Group { .. } => &mut work.group_analysis_job,
        };
        *slot = r["job"].as_u64();
    }
}

/// Thanks, laughter and chat peaks as pending candidates, found on this computer.
fn highlights(app: &mut FilmcraftApp, work: &mut Work, item: ItemId) {
    if let Some(r) = run(app, "vod.highlights", json!({"item": item.0})) {
        work.calibration = r["calibration"]["offsetMs"].as_i64().map(|ms| (item, ms));
        report_highlights(app, &r);
    }
}

fn report_highlights(app: &mut FilmcraftApp, result: &Value) {
    let found = result["added"].as_u64().unwrap_or_default();
    app.ui.status = if found == 0 {
        tl!("No new highlights found").into()
    } else {
        tlf!("Found {found} highlights; they are waiting in the candidates", found = found.to_string())
    };
}

/// The subtitle versions, the one in use checked; choosing one puts it in use.
fn versions(app: &mut FilmcraftApp, ui: &mut egui::Ui, work: &mut Work, item: ItemId, has_cues: bool, group: bool) -> bool {
    let label = tl!("Subtitle Version");
    let command = if group { "vod.group.versions" } else { "vod.transcripts" };
    let list = app.session.execute(command, json!({"item": item.0})).ok().and_then(|mut v| v["versions"].take().as_array_mut().map(std::mem::take));
    let list = list.as_deref().unwrap_or_default();
    let available = !list.is_empty();
    // the entry stays in the menu even without subtitles, greyed out and saying why
    let menu = ui.add_enabled_ui(available, |ui| {
        ui.menu_button(label, |ui| {
            for v in list.iter().rev() {
                let source = match v["source"].as_str() {
                    Some("imported") => tl!("Imported"),
                    Some("proofread") => tl!("AI proofread"),
                    Some("speakerCorrection") => tl!("Speaker correction"),
                    Some("ordinaryDialogue") => tl!("Ordinary dialogue"),
                    Some("ordinaryDiarized") => tl!("Ordinary dialogue + Nemotron 3"),
                    Some("groupDiarized") => tl!("Group dialogue + Nemotron 3"),
                    Some("senseVoiceDiarized") => tl!("SenseVoice + Nemotron 3"),
                    _ => tl!("Recognized"),
                };
                let label = v["label"].as_str().unwrap_or_default();
                let text = if label.is_empty() || label == source { source.to_string() } else { format!("{source} · {label}") };
                let current = v["current"].as_bool() == Some(true);
                let id = v["id"].as_i64().unwrap_or_default();
                let complete = group || v["complete"] == true;
                let text = if complete { text } else { tlf!("{name} · resume transcription first", name = text) };
                let r = ui.add_enabled(complete, egui::Button::selectable(current, &text));
                app.auto.add_response(&format!("vod.version.{id}"), &r, &text);
                if r.clicked() {
                    let (command, params) = if group {
                        ("vod.group.switch", json!({"item": item.0, "version": id}))
                    } else {
                        ("vod.transcript.use", json!({"item": item.0, "id": id}))
                    };
                    if !current && run(app, command, params).is_some() {
                        if group {
                            work.group.dismiss_ready_version(item);
                        }
                        app.ui.status = tlf!("Using subtitles: {name}", name = text);
                    }
                    ui.close();
                }
            }
            if group && has_cues {
                ui.separator();
                let label = tl!("Correct Speakers…");
                let r = ui.button(label);
                app.auto.add_response("vod.step.correctSpeakers", &r, label);
                if r.clicked() {
                    ui.close();
                    return true;
                }
            }
            false
        })
    });
    let opened = menu.inner.inner == Some(true);
    let menu = menu.inner.response;
    let menu = if available { menu } else { menu.on_disabled_hover_text(tl!("Needs subtitles first")) };
    app.auto.add_response("vod.step.versions", &menu, label);
    opened
}

fn import_subtitles(app: &mut FilmcraftApp, item: ItemId, group: bool) {
    let dialog = PickRequest::open("vod-material").filter(tl!("Subtitle files"), &["srt", "vtt"]);
    if group {
        group_work::import(app, dialog, item);
    } else {
        pick(app, dialog, item, "vod.subtitles");
    }
}

fn open_whole(app: &mut FilmcraftApp, item: ItemId, group: bool) {
    if let Some(r) = run(app, "vod.openWhole", json!({"item": item.0, "group": group})) {
        let lines = r["captions"].as_u64().unwrap_or(0).to_string();
        app.ui.status = tlf!("Opened the whole recording as a sequence with {lines} subtitle lines", lines);
        app.show_panel(crate::dock::PanelKind::Timeline);
    }
}

fn pick(app: &mut FilmcraftApp, dialog: PickRequest, item: ItemId, command: &'static str) {
    let epoch = app.session.document_epoch;
    app.pick_ui(dialog, move |app, picked| {
        if app.session.document_epoch == epoch
            && let Some(path) = picked.first_path()
        {
            run(app, command, json!({"item": item.0, "path": path}));
        }
    });
}

/// The pill's width with only its icon and chevron.
pub(super) const COMPACT_W: f32 = 52.0;
/// The group size field and the tick inside the widened pill.
const FIELD_W: f32 = 26.0;
const TICK_W: f32 = 22.0;
/// How long a change of mode lets the pill's width follow slowly (seconds).
const SLIDE: f64 = 0.45;

/// A label's width in the pill's font.
fn text_w(ui: &egui::Ui, text: &str) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), Palette::semibold(12.0), egui::Color32::WHITE).size().x
}

/// 0 for a single streamer, else how many people stream together (read again when the work
/// database changes).
pub(super) fn speakers(app: &mut FilmcraftApp, work: &mut Work, item: ItemId) -> i64 {
    let epoch = app.session.vod_epoch;
    if let Some((i, e, n)) = work.mode
        && i == item
        && e == epoch
    {
        return n;
    }
    let n = app.session.execute("vod.mode", json!({"item": item.0})).ok().and_then(|r| r["speakers"].as_i64()).unwrap_or(0);
    work.mode = Some((item, epoch, n));
    n
}

/// The pill's widths: the one it grows to with room, and the least it takes (its icon and chevron;
/// while the group size is set, the whole row of words, the field and the tick).
pub(super) fn pill_target(app: &mut FilmcraftApp, ui: &egui::Ui, state: &mut State, item: ItemId) -> (f32, f32) {
    if state.work.setup.is_some() {
        let w = 28.0 + text_w(ui, tl!("Group stream:")) + 6.0 + FIELD_W + 6.0 + text_w(ui, tl!("people in this group")) + 8.0 + TICK_W + 6.0 + 24.0;
        return (w, w);
    }
    let label = if speakers(app, &mut state.work, item) > 0 { tl!("Analyze This Group Stream") } else { tl!("Analyze This Recording") };
    (text_w(ui, label) + 34.0 + 24.0, COMPACT_W)
}

/// The pill is growing or shrinking for a change of mode.
pub(super) fn sliding(state: &State, now: f64) -> bool {
    now < state.work.slide_until
}

fn open_group_settings(app: &mut FilmcraftApp) {
    super::group::reveal_in_settings();
    if let Err(e) = crate::panels::settings::open(app, "vod") {
        app.ui.status = e;
    }
}

/// The width of the menu's capsules: the rainbow one is its words and padding, and the blue one
/// at the foot is made as long, so the two read as one control.
fn capsule_width(ui: &egui::Ui) -> f32 {
    ui.painter().layout_no_wrap(tl!("Switch to Group Mode").to_owned(), Palette::semibold(12.0), egui::Color32::WHITE).size().x + 28.0
}

/// "Back to Recording Analysis": the accent capsule, as long as the rainbow one.
fn back_capsule(ui: &mut egui::Ui, app: &mut FilmcraftApp, t: &Palette, width: f32) -> bool {
    let label = tl!("Back to Recording Analysis");
    let (r, resp) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click());
    let fill = if resp.hovered() { t.accent_hover } else { t.accent };
    ui.painter().rect_filled(r.shrink2(vec2(0.0, 2.0)), 11.0, fill);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Palette::semibold(12.0), egui::Color32::WHITE);
    app.auto.add_response("vod.step.singleMode", &resp, label);
    resp.clicked()
}

/// The group size row inside the widened pill: words, a one-digit field, words and a tick. While
/// the pill is still growing it is only drawn, not used. Returns the size (2–8) when ticked.
fn setup_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, main: Rect, reveal: f32, work: &mut Work, item: ItemId) -> Option<i64> {
    let cy = main.center().y;
    let font = Palette::semibold(12.0);
    let ink = egui::Color32::WHITE.gamma_multiply(reveal);
    let painter = ui.painter().with_clip_rect(main.intersect(ui.clip_rect()));
    let ready = reveal >= 0.99;
    let words = |x: f32, s: &str| painter.text(pos2(x, cy), Align2::LEFT_CENTER, s, font.clone(), ink).width();
    let mut x = main.min.x + 28.0;
    x += words(x, tl!("Group stream:")) + 6.0;
    let field = Rect::from_min_size(pos2(x, cy - 9.0), vec2(FIELD_W, 18.0));
    let draft = work.setup.get_or_insert_with(String::new);
    if ready {
        let name = tl!("People in this group stream");
        let edit = egui::TextEdit::singleline(draft)
            .id(egui::Id::unique(("vod-group-count", item.0)))
            .font(font.clone())
            .hint_text("2")
            .char_limit(2)
            .align(egui::Align2::CENTER_CENTER)
            .desired_width(FIELD_W);
        // as tall as the field rect, inside the pill (the default interact height is taller)
        let edit = edit.margin(egui::Margin::symmetric(2, 1));
        let r = ui
            .scope(|ui| {
                ui.spacing_mut().interact_size.y = field.height();
                ui.put(field, edit)
            })
            .inner;
        if r.clicked() {
            r.request_focus();
        }
        app.auto.add_response("vod.group.count", &r, name);
        // Invalid and multi-digit inputs must not silently select the default.
    } else {
        painter.rect_filled(field, 4.0, egui::Color32::from_black_alpha((90.0 * reveal) as u8));
        painter.text(field.center(), Align2::CENTER_CENTER, if draft.is_empty() { "2" } else { draft.as_str() }, font.clone(), ink);
    }
    x += FIELD_W + 6.0;
    x += words(x, tl!("people in this group")) + 8.0;
    let tick = Rect::from_min_size(pos2(x, cy - 9.0), vec2(TICK_W, 18.0));
    if !ready {
        icons::paint(ui, tick.shrink(3.0), Icon::Check, ink);
        return None;
    }
    let count = if draft.is_empty() { Some(2) } else { draft.parse::<i64>().ok().filter(|n| (2..=8).contains(n)) };
    if count.is_none() {
        icons::paint(ui, tick.shrink(3.0), Icon::Info, egui::Color32::WHITE);
        ui.interact(tick, egui::Id::unique("vod-group-invalid"), Sense::hover()).on_hover_text(tl!("Enter 2–8 people"));
        return None;
    }
    let tip = tl!("Enter Group Mode");
    let resp = ui.interact(tick, egui::Id::unique("vod-group-confirm"), Sense::click()).on_hover_text(tip);
    if resp.hovered() {
        painter.rect_filled(tick, 4.0, egui::Color32::from_white_alpha(50));
    }
    icons::paint(ui, tick.shrink(3.0), Icon::Check, egui::Color32::WHITE);
    app.auto.add_response("vod.group.confirm", &resp, tip);
    // an empty field is the default of two people; other numbers are held to 2–8
    count.filter(|_| resp.clicked())
}

/// The split pill: main action on the left, the step menu behind the chevron on the right. Its
/// width follows the room it has without steps: the words slide out from under its edge as it
/// grows. A group stream draws it in the rainbow; setting the group size widens it for the field.
pub(super) fn pill(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    let t = Palette::of(ui);
    let item = view.item;
    let running = busy(app, state, view.group);
    let group = view.group;
    // read setup fresh every frame; it may be cleared mid-frame by the ✓ click above
    let setup = state.work.setup.is_some();
    let now = ui.input(|i| i.time);
    let (want, _) = pill_target(app, ui, state, item);
    // how far the words have come out: 0 at the icon-only width, 1 at the full width
    let reveal = ((r.width() - COMPACT_W) / (want - COMPACT_W).max(1.0)).clamp(0.0, 1.0);
    let main = Rect::from_min_max(r.min, pos2(r.max.x - 24.0, r.max.y));
    let more = Rect::from_min_max(pos2(main.max.x, r.min.y), r.max);
    let resp = ui.interact(main, egui::Id::unique("vod-analyze"), if running || setup { Sense::hover() } else { Sense::click() });
    // while the size is set, the chevron's menu hangs from the whole pill, so it lines up with it;
    // it is claimed before the size row, whose field then takes its own clicks
    let menu = ui.interact(more, egui::Id::unique("vod-analyze-more"), Sense::click()).on_hover_text(tl!("Analysis steps"));
    let hovered = resp.hovered() || ui.rect_contains_pointer(r);
    let fade = if craft::ui::runtime::env::Env::of(ui).motion.mode == craft::behavior::MotionMode::Off { 0.0 } else { ui.style().animation_time * 2.5 };
    let rainbow = ui.ctx().animate_bool_with_time(egui::Id::unique("vod-analyze-rainbow"), group || setup, fade);
    if running {
        ui.painter().rect_filled(r, r.height() / 2.0, t.separator);
    } else {
        let base = if hovered { t.accent_hover } else { t.accent };
        super::group::capsule(ui.painter(), r, rainbow, base, if hovered && rainbow > 0.0 { 0.12 } else { 0.0 });
    }
    ui.painter().line_segment([pos2(more.min.x, r.min.y + 5.0), pos2(more.min.x, r.max.y - 5.0)], Stroke::new(1.0, egui::Color32::from_white_alpha(90)));
    let text = if running {
        tl!("Analyzing…")
    } else if group {
        tl!("Analyze This Group Stream")
    } else {
        tl!("Analyze This Recording")
    };
    let fg = if running { t.text_dim } else { egui::Color32::WHITE };
    let cy = main.center().y;
    // the sparkle moves from the middle of the icon-only pill to before the words
    let icon_x = egui::lerp((main.center().x + 2.0)..=(main.min.x + 16.0), reveal);
    icons::paint(ui, Rect::from_center_size(pos2(icon_x, cy), vec2(12.0, 12.0)), Icon::Sparkle, fg);
    let mut confirmed = None;
    if setup {
        if r.width() + 0.5 < want && !sliding(state, now) {
            egui::Area::new(egui::Id::unique("vod-count-popup")).order(egui::Order::Foreground).fixed_pos(pos2(r.left(), r.top() - 32.0)).show(
                ui.ctx(),
                |ui| {
                    let (row, _) = ui.allocate_exact_size(vec2(want - 24.0, 26.0), Sense::hover());
                    super::group::capsule(ui.painter(), row, 1.0, t.accent, 0.0);
                    confirmed = setup_row(app, ui, row, 1.0, &mut state.work, item);
                },
            );
        } else {
            confirmed = setup_row(app, ui, main, reveal, &mut state.work, item);
            if reveal < 0.99 {
                ui.ctx().request_repaint();
            }
        }
    } else if reveal > 0.0 {
        let painter = ui.painter().with_clip_rect(main.intersect(ui.clip_rect()));
        let width = text_w(ui, text);
        let opacity = ((main.width() - 28.0 - width) / 6.0).clamp(0.0, 1.0);
        if opacity > 0.0 {
            painter.text(pos2(main.min.x + 28.0, cy), Align2::LEFT_CENTER, text, Palette::semibold(12.0), fg.gamma_multiply(opacity));
        }
    }
    let resp = resp.on_hover_text(text);
    icons::paint(ui, Rect::from_center_size(more.center() - vec2(2.0, 0.0), vec2(10.0, 10.0)), Icon::ChevronDown, egui::Color32::WHITE);
    app.auto.add_response("vod.analyze", &resp, text);
    app.auto.add_response("vod.analyze.menu", &menu, tl!("Analysis steps"));
    if let Some(n) = confirmed
        && run(app, "vod.mode.set", json!({"item": item.0, "mode": "group", "speakers": n})).is_some()
    {
        // must clear setup before the Area check below, so the floating capsule vanishes
        state.work.setup = None;
        state.work.back_open = false;
        state.work.slide_until = now + SLIDE;
    }
    if resp.clicked() {
        if !group {
            start(app, state, view);
        } else {
            group_work::start(app, &mut state.work, view, true);
        }
    }
    let has_cues = !view.review.cues.is_empty();
    let has_chat = !view.review.chat.is_empty();
    // check state directly so the capsule disappears the same frame the ✓ clears setup
    if state.work.setup.is_some() {
        // the chevron opens the way back: a capsule under the pill, its length and height, no frame
        if menu.clicked() {
            state.work.back_open = !state.work.back_open;
        }
        if !state.work.back_open {
            return;
        }
        let at = pos2(r.min.x, r.max.y + 6.0);
        let label = tl!("Back to Recording Analysis");
        let ctx = ui.ctx().clone();
        let mut back = false;
        let mut over = false;
        egui::Area::new(egui::Id::unique("vod-group-back")).fixed_pos(at).order(egui::Order::Foreground).show(&ctx, |ui| {
            let (r, resp) = ui.allocate_exact_size(vec2(r.width(), 24.0), Sense::click());
            let fill = if resp.hovered() { t.accent_hover } else { t.accent };
            ui.painter().rect_filled(r, r.height() / 2.0, fill);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Palette::semibold(12.0), egui::Color32::WHITE);
            app.auto.add_response("vod.step.singleMode", &resp, label);
            back = resp.clicked();
            over = resp.hovered();
        });
        if back {
            state.work.setup = None;
            state.work.back_open = false;
            state.work.slide_until = now + SLIDE;
        } else if !over && !menu.clicked() && ctx.input(|i| i.pointer.any_click()) {
            // a click anywhere else closes it, as a menu would
            state.work.back_open = false;
        }
        return;
    }
    egui::Popup::menu(&menu).show(|ui| {
        let entry = |ui: &mut egui::Ui, app: &mut FilmcraftApp, id: &str, label: &str, enabled: bool, tip: &str| {
            let tip = if running && id != "vod.step.suggestions" { tl!("Analyzing…") } else { tip };
            let r = ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(tip);
            app.auto.add_response(id, &r, label);
            r.clicked()
        };
        // The menu is the same in both modes, item for item: only the toggle at its foot
        // changes, plus the model line at its head when group mode has no model yet.
        if group && !state.work.group.model_ready(app) {
            let label = tl!("Check Group Recognition Settings");
            let r = ui.button(egui::RichText::new(label).color(t.text_dim)).on_hover_text(tl!("Open the group stream model settings"));
            app.auto.add_response("vod.step.groupModel", &r, label);
            if r.clicked() {
                open_group_settings(app);
                ui.close();
            }
            ui.separator();
        }
        if entry(ui, app, "vod.step.subtitles", tl!("Import Subtitles…"), !running, tl!("Analyzing…")) {
            import_subtitles(app, item, group);
            ui.close();
        }
        if entry(ui, app, "vod.step.transcribe", tl!("Transcribe Locally"), !running, tl!("Analyzing…")) {
            if group {
                group_work::transcribe(app, &mut state.work, item);
            } else {
                transcribe_with_model(app, &mut state.work, item, false);
            }
            ui.close();
        }
        if entry(ui, app, "vod.step.ai", tl!("Find Highlights with AI"), !running && (has_cues || group), tl!("Needs subtitles first")) {
            if group {
                group_work::start(app, &mut state.work, view, false);
            } else {
                analyze(app, &mut state.work, item);
            }
            ui.close();
        }
        if group
            && !running
            && view.group_status.cached_windows > 0
            && let Some(version) = view.group_status.version_id
            && entry(ui, app, "vod.group.analysis.restore", tl!("Restore Analysis Results…"), true, "")
        {
            state.work.restore_suggestions = Some((item, version));
            ui.close();
        }
        if entry(ui, app, "vod.step.proofread", tl!("Proofread Subtitles with AI"), !running && has_cues, tl!("Needs subtitles first")) {
            if group {
                if let Some(version) = view.group_status.version_id {
                    ask(app, &mut state.work, item, SendKind::GroupProofread(version));
                }
            } else {
                ask(app, &mut state.work, item, SendKind::Proofread);
            }
            ui.close();
        }
        if entry(ui, app, "vod.step.suggestions", tl!("Proofreading Suggestions…"), has_cues, tl!("Needs subtitles first")) {
            state.work.suggestions = true;
            ui.close();
        }
        let can_find_locally = has_cues || !group && has_chat;
        let local_hint = if group { tl!("Import group dialogue first") } else { tl!("Needs subtitles or danmaku first") };
        if entry(ui, app, "vod.step.highlights", tl!("Find Highlights Without AI"), !running && can_find_locally, local_hint) {
            if !group {
                highlights(app, &mut state.work, item);
            } else if let Some(version) = view.group_status.version_id {
                group_work::highlights(app, item, version);
            }
            ui.close();
        }
        if let Some(ms) = state.work.calibration.filter(|(i, _)| !group && *i == item).map(|(_, ms)| ms) {
            let seconds = format!("{:+.1}", ms as f64 / 1000.0);
            let label = tlf!("Align Danmaku with Subtitles ({seconds} s)", seconds);
            let r = ui.add(egui::Button::new(&label));
            app.auto.add_response("vod.step.align", &r, &label);
            if r.clicked() {
                if run(app, "vod.danmaku.offset", json!({"item": item.0, "ms": ms})).is_some() {
                    // the chat-based highlights still waiting for review move to the new timing
                    let stale: Vec<u64> = view
                        .review
                        .candidates
                        .iter()
                        .filter(|c| {
                            c.group_version_id.is_none() && c.status == vod::Status::Pending && matches!(c.source, vod::Origin::Danmaku | vod::Origin::Thanks)
                        })
                        .map(|c| c.id)
                        .collect();
                    if !stale.is_empty() {
                        run(app, "vod.candidate.delete", json!({"item": item.0, "ids": stale}));
                    }
                    highlights(app, &mut state.work, item);
                }
                state.work.calibration = None;
                ui.close();
            }
        }
        if versions(app, ui, &mut state.work, item, has_cues, group) {
            super::corrections::open(app, state, view);
        }
        if group {
            group_work::source_menu(app, ui, &mut state.work, view, running);
        }
        if entry(ui, app, "vod.step.whole", tl!("Open Whole Recording with Subtitles"), !running && has_cues, tl!("Needs subtitles first")) {
            open_whole(app, item, group);
            ui.close();
        }
        ui.separator();
        if entry(ui, app, "vod.step.danmaku", tl!("Import Danmaku XML…"), true, "") {
            pick(app, PickRequest::open("vod-material").filter(tl!("Danmaku XML"), &["xml"]), item, "vod.danmaku");
            ui.close();
        }
        // AI services and the speech model live in VOD Settings only.
        // the capsule spans the menu: as wide as its widest entry, so no strip is left empty
        let foot = ui.min_rect().width().max(capsule_width(ui));
        if group {
            if back_capsule(ui, app, &t, foot) {
                if run(app, "vod.mode.set", json!({"item": item.0, "mode": "single"})).is_some() {
                    state.work.slide_until = now + SLIDE;
                }
                ui.close();
            }
        } else {
            let label = tl!("Switch to Group Mode");
            let (r, resp) = ui.allocate_exact_size(vec2(foot, 24.0), Sense::click());
            super::group::capsule(ui.painter(), r.shrink2(vec2(0.0, 2.0)), 1.0, t.accent, if resp.hovered() { 0.12 } else { 0.0 });
            ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Palette::semibold(12.0), egui::Color32::WHITE);
            app.auto.add_response("vod.step.groupMode", &resp, label);
            if resp.clicked() {
                state.work.setup = Some(String::new());
                state.work.back_open = false;
                state.work.slide_until = now + SLIDE;
                ui.close();
            }
        }
    });
}

/// Analysis results remain reviewable without pinning a completed job over the list.
pub(super) fn progress_rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, view: &View) {
    #[derive(Clone)]
    enum Row<'a> {
        Group(group_work::Notice),
        Job(&'static str, &'a JobView),
    }

    let [download, transcript] = state.work.speech_jobs();
    let recognition = if view.group { state.work.group.progress() } else { None };
    let (highlight_job, highlight_label) =
        if view.group { (state.work.group_analysis_job, tl!("AI finding group highlights")) } else { (state.work.analysis_job, tl!("AI finding highlights")) };
    let jobs = [
        (download, tl!("Downloading the speech model")),
        (transcript, tl!("Transcribing subtitles")),
        (recognition.map(|(id, _)| id), recognition.map_or("", |(_, label)| label)),
        (highlight_job, highlight_label),
        (state.work.proofread_job, tl!("AI proofreading")),
    ]
    .map(|(id, label)| job(app, id).map(|job| (label, job)));
    let jobs = || jobs.iter().flatten();
    let running = jobs().any(|(_, job)| job.running);
    if running {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
    let (failures, notices) = if view.group { (state.work.group.failures(view.item), state.work.group.notices(view.item)) } else { ([None; 2], [None; 3]) };
    let recognition_id = recognition.map(|(id, _)| id);
    let rows = failures
        .into_iter()
        .flatten()
        .map(Row::Group)
        .chain(
            jobs()
                .filter(|(_, job)| {
                    Some(job.id) != highlight_job
                        && Some(job.id) != recognition_id
                        && job.failed.as_deref().is_some_and(|error| !error.eq_ignore_ascii_case("cancelled"))
                })
                .map(|(label, job)| Row::Job(label, job)),
        )
        .chain(jobs().filter(|(_, job)| job.running).map(|(label, job)| {
            let label = if Some(job.id) == transcript && !job.recognizing_speech { tl!("Preparing recording audio") } else { label };
            Row::Job(label, job)
        }))
        .chain(notices.into_iter().flatten().map(Row::Group));
    let t = Palette::of(ui);
    for row in rows {
        match row {
            Row::Group(notice) => {
                ui.horizontal_wrapped(|ui| group_work::notice_row(app, ui, &mut state.work, view.item, notice));
            }
            Row::Job(label, job) => {
                if let Some(error) = &job.failed {
                    ui.horizontal_wrapped(|ui| {
                        let summary = tlf!("{task} failed", task = label);
                        let details = tl!("View Details");
                        let room =
                            (ui.available_width() - text_w(ui, details) - ui.spacing().button_padding.x * 2.0 - ui.spacing().item_spacing.x - 6.0).max(0.0);
                        ui.allocate_ui_with_layout(vec2(room, ui.spacing().interact_size.y), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(egui::Label::new(egui::RichText::new(&summary).color(t.danger)).truncate()).on_hover_text(&summary);
                        });
                        app.auto.add(&format!("vod.job.{}", job.id), ui.min_rect(), &summary);
                        let response = ui.menu_button(details, |ui| {
                            ui.set_max_width(310.0);
                            ui.add(egui::Label::new(crate::i18n::vod_text(error)).wrap());
                        });
                        app.auto.add_response(&format!("vod.job.{}.details", job.id), &response.response, details);
                    });
                    continue;
                }
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
                ui.painter().rect_filled(r.shrink(1.0), 3.0, t.row_alt);
                let bar = Rect::from_min_max(r.min + vec2(8.0, 24.0), pos2(r.max.x - 36.0, r.min.y + 30.0));
                icons::row_label(ui, pos2(bar.left(), r.top() + 13.0), label, bar.width(), Palette::semibold(12.0), t.text);
                ui.painter().rect_filled(bar, 3.0, t.field_bg);
                let status = if let Some(fraction) = job.fraction {
                    ui.painter().rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * fraction, bar.bottom())), 3.0, t.accent);
                    format!("{:.0} %", fraction * 100.0)
                } else {
                    "…".to_owned()
                };
                ui.painter().text(pos2(bar.left(), r.bottom() - 3.0), Align2::LEFT_BOTTOM, &status, Palette::ui(10.5), t.text_dim);
                let cr = Rect::from_center_size(pos2(r.right() - 18.0, bar.center().y), vec2(20.0, 20.0));
                let tip = tlf!("Cancel task: {task}", task = label);
                let response = ui.interact(cr, egui::Id::unique(("vod-cancel", job.id)), Sense::click()).on_hover_text(&tip);
                icons::paint(ui, cr.shrink(4.0), Icon::Close, if response.hovered() { t.danger } else { t.icon });
                app.auto.add_response(&format!("vod.job.{}.cancel", job.id), &response, &tip);
                app.auto.add(&format!("vod.job.{}", job.id), r, &format!("{label}: {status}"));
                if response.clicked() {
                    if Some(job.id) == transcript {
                        state.work.after_transcript.remove(&view.item);
                    }
                    if Some(job.id) == download {
                        state.work.downloads.remove(&view.item);
                    }
                    if Some(job.id) == recognition_id {
                        state.work.group.cancel_followup(view.item);
                    }
                    run(app, "jobs.cancel", json!({"job": job.id}));
                }
            }
        }
    }
}

/// Asks before downloading the speech model transcription needs (a native modal, like Revert).
fn download_dialog(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State) {
    let Some(ask) = state.work.ask_download.clone() else { return };
    let ctx = ui.ctx().clone();
    let t = Palette::of(ui);
    let mut decision = None;
    egui::Modal::new(egui::Id::unique("vod-download-model")).frame(super::style::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(440.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            ui.label(egui::RichText::new(tl!("Download Speech Model?")).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            let text = tlf!("Transcription needs the speech model {name} first. It starts by itself once the download finishes.", name = ask.name);
            ui.label(egui::RichText::new(text).size(13.5).color(t.text));
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if super::style::dialog_button(ui, "vod.download.confirm", tl!("Download"), true) {
                    decision = Some(true);
                }
                if super::style::dialog_button(ui, "vod.download.cancel", tl!("Cancel"), false) {
                    decision = Some(false);
                }
            });
        });
    });
    if crate::framework::escape_pressed(&ctx) {
        decision = Some(false);
    }
    if let Some(yes) = decision {
        state.work.ask_download = None;
        if yes {
            download(app, &mut state.work, ask);
        }
    }
}

pub(super) fn group_job_visible(state: &State, view: &View) -> bool {
    view.group && state.work.group.attention(view.item)
}

/// The send dialog, a native modal: which AI service gets the subtitles.
pub(super) fn dialogs(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, group: bool) {
    if std::mem::take(&mut state.work.open_services)
        && let Err(e) = crate::panels::settings::open(app, "vod")
    {
        app.ui.status = e;
    }
    download_dialog(app, ui, state);
    if group {
        group_work::dialog(app, ui, &mut state.work);
        if let Some((item, version)) = state.work.restore_suggestions.take() {
            let ctx = ui.ctx().clone();
            let palette = Palette::of(ui);
            let mut decision = None;
            egui::Modal::new(egui::Id::unique("vod-group-restore")).frame(super::style::modal_frame(&palette)).show(&ctx, |ui| {
                ui.set_width(360.0);
                ui.heading(tl!("Restore Analysis Results"));
                ui.label(tl!("Add verified suggestions saved on this computer to the current recording."));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if super::style::dialog_button(ui, "vod.group.analysis.restore.confirm", tl!("Restore"), true) {
                        decision = Some(true);
                    }
                    if super::style::dialog_button(ui, "vod.group.analysis.restore.cancel", tl!("Cancel"), false) {
                        decision = Some(false);
                    }
                });
            });
            match decision {
                Some(true) => {
                    if let Some(result) = run(app, "vod.group.analyze.restore", json!({"item":item.0,"version":version})) {
                        report_highlights(app, &result);
                    }
                }
                Some(false) => {}
                None if !crate::framework::escape_pressed(&ctx) => state.work.restore_suggestions = Some((item, version)),
                None => {}
            }
        }
    }
    let Some(mut consent) = state.work.consent.take() else { return };
    if consent.kind.is_group() != group {
        return;
    }
    let ctx = ui.ctx().clone();
    let t = Palette::of(ui);
    let mut decision = None;
    egui::Modal::new(egui::Id::unique("vod-consent")).frame(super::style::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(440.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            let title = match consent.kind {
                SendKind::Single => tl!("Analyze with AI"),
                SendKind::Proofread | SendKind::GroupProofread(_) => tl!("Proofread with AI"),
                SendKind::Group { .. } => tl!("Analyze Group Dialogue with AI"),
            };
            ui.label(egui::RichText::new(title).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tl!("AI Service")).size(13.0).color(t.text));
                use craft::ui::contract::{Bind, Entry, Props as _, Show as _, Sizing};
                let entries: Vec<_> = consent
                    .destinations
                    .iter()
                    .enumerate()
                    .map(|(index, d)| Entry::new(index, format!("{} · {}", d.profile_name, d.model)).full_key(format!("vod.consent.service.{}", d.profile_id)))
                    .collect();
                craft::ui::pickers::Select::new(tl!("AI Service"), Bind::bound(&mut consent.selected), &entries)
                    .sizing(Sizing::FillWidth)
                    .automation_key("vod.consent.service")
                    .show(ui);
            });
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if super::style::dialog_button(ui, "vod.consent.send", tl!("Send"), true) {
                    decision = Some(true);
                }
                if super::style::dialog_button(ui, "vod.consent.cancel", tl!("Cancel"), false) {
                    decision = Some(false);
                }
            });
        });
    });
    if crate::framework::escape_pressed(&ctx) {
        decision = Some(false);
    }
    match decision {
        Some(true) => {
            let destination = consent.destinations.swap_remove(consent.selected);
            if !consent.kind.is_group() {
                let activated = app.session.vod_db().and_then(|db| filmcraft_engine::vod_provider::set_active(&db, Some(destination.profile_id)));
                if let Err(e) = activated {
                    app.ui.status = crate::i18n::vod_text(&e).into_owned();
                    return;
                }
                state.work.confirmed.push(destination.clone());
            }
            send(app, &mut state.work, consent.item, consent.kind, consent.group, destination);
        }
        Some(false) => {}
        None => state.work.consent = Some(consent),
    }
}
