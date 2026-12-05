//! "Analyze This Recording": subtitles (imported, or transcribed locally after the speech model is
//! downloaded when it is missing), then the highlights found on this computer, then AI picks when
//! a service is set up. The pill runs the steps still needed; its menu offers each step on its
//! own. Jobs show as Progress-panel rows at the top of the list.

use super::{State, View, run};
use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::native_dialogs::FileDialog;
use crate::theme::Tokens;
use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use filmcraft_engine::vod;
use filmcraft_engine::vod_profiles::ProviderDestination;
use filmcraft_project::ItemId;
use serde_json::json;
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Default)]
pub(super) struct Work {
    /// The recording the job fields below belong to; switching recordings starts them afresh, so
    /// a step started on one recording never lands on another.
    for_item: Option<ItemId>,
    transcript_job: Option<u64>,
    transcript_applied: Option<u64>,
    analysis_job: Option<u64>,
    /// Continue to finding highlights once the transcription it started has been applied.
    then_analyze: bool,
    /// A speech model download to follow with transcription: (job, recording, then analyze).
    download: Option<(u64, ItemId, bool)>,
    /// Transcription waiting for the user to agree to download the speech model.
    ask_download: Option<AskDownload>,
    /// Destination waiting for the user's confirmation.
    /// The send dialog is open for this recording, with the service chosen in it.
    consent: Option<(ItemId, i64)>,
    /// The confirmation is for proofreading rather than finding highlights.
    consent_proofread: bool,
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
}

impl Work {
    /// Another recording is shown. The engine keeps running the other one's jobs, so their rows and
    /// next steps stay with it; a send or download question asked about it is not this one's to answer.
    fn switch_to(&mut self, item: ItemId) {
        (self.transcript_job, self.analysis_job, self.proofread_job, self.then_analyze) = (None, None, None, false);
        self.consent = self.consent.filter(|(i, _)| *i == item);
        self.ask_download = self.ask_download.take().filter(|a| a.item == item);
        self.for_item = Some(item);
    }
}

#[derive(Clone)]
struct AskDownload {
    item: ItemId,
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
    fraction: f32,
    status: String,
}

fn job(app: &FilmcraftApp, id: Option<u64>) -> Option<JobView> {
    let job = app.session.jobs.iter().find(|j| Some(j.id) == id)?;
    let result = job.result.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (done, total) = (job.progress.done.load(Relaxed), job.progress.total.load(Relaxed));
    let status = job.progress.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Some(JobView {
        id: job.id,
        running: result.is_none(),
        made: result.as_ref().and_then(|r| r.as_ref().ok()).map_or(0, |r| r.frames),
        failed: result.and_then(|r| r.err()),
        fraction: if total > 0 { (done as f64 / total as f64).clamp(0.0, 1.0) as f32 } else { 0.0 },
        status,
    })
}

pub(super) fn busy(app: &FilmcraftApp, state: &State) -> bool {
    let download = state.work.download.map(|(id, _, _)| id);
    [download, state.work.transcript_job, state.work.analysis_job, state.work.proofread_job].into_iter().any(|id| job(app, id).is_some_and(|j| j.running))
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
pub(super) fn poll(app: &mut FilmcraftApp, state: &mut State, item: ItemId) {
    let w = &mut state.work;
    if w.for_item != Some(item) {
        w.switch_to(item);
    }
    if let Some((id, for_item, then_analyze)) = w.download
        && for_item == item
        && job(app, Some(id)).is_none_or(|j| !j.running)
    {
        w.download = None;
        w.model = None;
        match job(app, Some(id)).and_then(|j| j.failed) {
            Some(e) if e != "cancelled" => app.ui.status = crate::i18n::vod_text(&e).into_owned(),
            Some(_) => {}
            None => transcribe(app, w, item, then_analyze),
        }
    }
    if let Some(id) = vod::analysis_job(&app.session, item) {
        w.analysis_job = Some(id);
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
    let Some(j) = job(app, w.transcript_job) else { return };
    if j.running || w.transcript_applied == Some(j.id) {
        return;
    }
    w.transcript_applied = Some(j.id);
    if let Some(e) = j.failed {
        w.then_analyze = false;
        app.ui.status = crate::i18n::vod_text(&e).into_owned();
        return;
    }
    // the engine put the new subtitle version in use
    state.view = None;
    if j.made == 0 {
        state.work.then_analyze = false;
        app.ui.status = tl!("No speech was recognized in this recording").into();
    } else if state.work.then_analyze {
        state.work.then_analyze = false;
        // the engine already looked for local highlights in the new subtitles
        find(app, &mut state.work, item, false);
    }
}

/// The main action: subtitles when the recording has none, then highlights.
pub(super) fn start(app: &mut FilmcraftApp, state: &mut State, view: &View) {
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
        transcribe(app, work, item, then_analyze);
        return;
    }
    let status = app.session.execute("vod.asr.status", json!({})).unwrap_or_default();
    let id = status["selected"].as_str().unwrap_or_default().to_string();
    let running = status["downloading"].as_array().and_then(|l| l.iter().find(|d| d["model"] == id.as_str())?["job"].as_u64());
    if let Some(job) = running {
        work.download = Some((job, item, then_analyze));
        app.ui.status = tl!("Downloading the speech model; transcription starts when it finishes.").into();
        return;
    }
    let model = status["models"].as_array().and_then(|l| l.iter().find(|m| m["id"] == id.as_str())).cloned().unwrap_or_default();
    let size = format!("{:.0} MB", model["size"].as_u64().unwrap_or(0) as f64 / (1u64 << 20) as f64);
    let name = format!("{} ({size})", model["name"].as_str().unwrap_or(&id));
    work.ask_download = Some(AskDownload { item, then_analyze, model: id, name });
}

/// Start the confirmed download; with no folder for models, the speech settings open to choose one.
fn download(app: &mut FilmcraftApp, work: &mut Work, ask: AskDownload) {
    match run(app, "vod.asr.download", json!({"model": ask.model, "mirror": true})).and_then(|r| r["job"].as_u64()) {
        Some(job) => {
            work.download = Some((job, ask.item, ask.then_analyze));
            app.ui.status = tl!("Downloading the speech model; transcription starts when it finishes.").into();
        }
        None => work.open_services = true,
    }
}

fn transcribe(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, then_analyze: bool) {
    if let Some(r) = run(app, "vod.transcribe", json!({"item": item.0})) {
        work.transcript_job = r["job"].as_u64();
        work.then_analyze = then_analyze;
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
    ask(app, work, item, false);
}

/// The services that can be sent to now (a model and address set), as (id, "name · model").
fn usable_services(app: &FilmcraftApp) -> Vec<(i64, String)> {
    let Ok(db) = app.session.vod_db() else { return Vec::new() };
    let profiles = filmcraft_engine::vod_provider::profiles(&db).unwrap_or_default();
    profiles
        .iter()
        .filter_map(|p| filmcraft_engine::vod_provider::destination(&db, p.id).ok().map(|d| (p.id, format!("{} · {}", d.profile_name, d.model))))
        .collect()
}

/// Send the subtitles to the AI service. The dialog opens to choose the service when there is more
/// than one, or when this one was not confirmed yet.
fn ask(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, proofread: bool) {
    work.consent_proofread = proofread;
    #[cfg(not(target_arch = "wasm32"))]
    let db = app.session.vod_db();
    let several = usable_services(app).len() > 1;
    match db.as_deref().map_err(String::clone).and_then(filmcraft_engine::vod_provider::active_destination) {
        // one service, confirmed in this session or saved as confirmed as it is now
        Ok(d) if !several && (work.confirmed.contains(&d) || db.as_deref().is_ok_and(|db| filmcraft_engine::vod_provider::is_confirmed(db, &d))) => {
            send(app, work, item, d)
        }
        Ok(d) => work.consent = Some((item, d.profile_id)),
        Err(_) if several => work.consent = usable_services(app).first().map(|(id, _)| (item, *id)),
        Err(_) => {
            app.ui.status = tl!("Set up an AI service first.").into();
            work.model = None;
            work.open_services = true;
        }
    }
}

fn send(app: &mut FilmcraftApp, work: &mut Work, item: ItemId, destination: ProviderDestination) {
    let command = if work.consent_proofread { "vod.proofread" } else { "vod.analyze" };
    if let Some(r) = run(app, command, json!({"item": item.0, "consent": true, "destination": destination})) {
        if work.consent_proofread {
            work.proofread_job = r["job"].as_u64();
        } else {
            work.analysis_job = r["job"].as_u64();
        }
    }
}

/// Thanks, laughter and chat peaks as pending candidates, found on this computer.
fn highlights(app: &mut FilmcraftApp, work: &mut Work, item: ItemId) {
    if let Some(r) = run(app, "vod.highlights", json!({"item": item.0})) {
        work.calibration = r["calibration"]["offsetMs"].as_i64().map(|ms| (item, ms));
        let found = r["added"].as_u64().unwrap_or(0).to_string();
        app.ui.status =
            if found == "0" { tl!("No new highlights found").into() } else { tlf!("Found {found} highlights; they are waiting in the candidates", found) };
    }
}

/// The subtitle versions, the one in use checked; choosing one puts it in use.
fn versions(app: &mut FilmcraftApp, ui: &mut egui::Ui, item: ItemId, has_cues: bool) {
    if !has_cues {
        return;
    }
    let menu = ui.menu_button(tl!("Subtitle Version"), |ui| {
        let list = app.session.execute("vod.transcripts", json!({"item": item.0})).ok().and_then(|v| v["versions"].as_array().cloned()).unwrap_or_default();
        for v in list.iter().rev() {
            let source = match v["source"].as_str() {
                Some("imported") => tl!("Imported"),
                Some("proofread") => tl!("AI proofread"),
                _ => tl!("Recognized"),
            };
            let label = v["label"].as_str().unwrap_or_default();
            let text = if label.is_empty() || label == source { source.to_string() } else { format!("{source} · {label}") };
            let current = v["current"].as_bool() == Some(true);
            let id = v["id"].as_i64().unwrap_or_default();
            let r = ui.add(egui::Button::selectable(current, &text));
            app.auto.add_response(&format!("vod.version.{id}"), &r, &text);
            if r.clicked() {
                if !current && run(app, "vod.transcript.use", json!({"item": item.0, "id": id})).is_some() {
                    app.ui.status = tlf!("Using subtitles: {name}", name = text);
                }
                ui.close();
            }
        }
    });
    app.auto.add_response("vod.step.versions", &menu.response, tl!("Subtitle Version"));
}

fn import_subtitles(app: &mut FilmcraftApp, ctx: &egui::Context, item: ItemId) {
    pick(app, ctx, FileDialog::open_file(tl!("Subtitle files"), &["srt", "vtt"]), item, "vod.subtitles");
}

fn pick(app: &mut FilmcraftApp, _ctx: &egui::Context, dialog: FileDialog, item: ItemId, command: &'static str) {
    if !dialog.available(&app.hooks) {
        return;
    }
    let epoch = app.session.document_epoch;
    app.pick_ui(dialog, move |app, paths| {
        if app.session.document_epoch == epoch
            && let Some(path) = paths.into_iter().next()
        {
            run(app, command, json!({"item": item.0, "path": path}));
        }
    });
}

/// The pill's width with only its icon and chevron.
pub(super) const COMPACT_W: f32 = 52.0;

pub(super) fn pill_width(app: &FilmcraftApp, ui: &egui::Ui) -> f32 {
    ui.painter().layout_no_wrap(tl!("Analyze This Recording").to_owned(), Tokens::semibold(12.0), app.tokens.text).size().x + 34.0 + 24.0
}

/// The split pill: main action on the left, the step menu behind the chevron on the right.
pub(super) fn pill(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    let running = busy(app, state);
    let main = Rect::from_min_max(r.min, pos2(r.max.x - 24.0, r.max.y));
    let more = Rect::from_min_max(pos2(main.max.x, r.min.y), r.max);
    let resp = ui.interact(main, egui::Id::unique("vod-analyze"), if running { Sense::hover() } else { Sense::click() });
    let menu = ui.interact(more, egui::Id::unique("vod-analyze-more"), Sense::click()).on_hover_text(tl!("Analysis steps"));
    let fill = if running {
        t.separator
    } else if resp.hovered() || menu.hovered() {
        t.accent_hover
    } else {
        t.accent
    };
    ui.painter().rect_filled(r, r.height() / 2.0, fill);
    ui.painter().line_segment([pos2(more.min.x, r.min.y + 5.0), pos2(more.min.x, r.max.y - 5.0)], Stroke::new(1.0, egui::Color32::from_white_alpha(90)));
    let text = if running { tl!("Analyzing…") } else { tl!("Analyze This Recording") };
    let fg = if running { t.text_dim } else { egui::Color32::WHITE };
    if r.width() > COMPACT_W {
        icons::paint(ui.painter(), Rect::from_center_size(pos2(main.min.x + 16.0, main.center().y), vec2(12.0, 12.0)), Icon::Sparkle, fg);
        ui.painter().text(pos2(main.min.x + 28.0, main.center().y), Align2::LEFT_CENTER, text, Tokens::semibold(12.0), fg);
    } else {
        icons::paint(ui.painter(), Rect::from_center_size(main.center() + vec2(2.0, 0.0), vec2(12.0, 12.0)), Icon::Sparkle, fg);
    }
    let resp = resp.on_hover_text(text);
    icons::paint(ui.painter(), Rect::from_center_size(more.center() - vec2(2.0, 0.0), vec2(10.0, 10.0)), Icon::ChevronDown, egui::Color32::WHITE);
    app.auto.add_response("vod.analyze", &resp, text);
    app.auto.add_response("vod.analyze.menu", &menu, tl!("Analysis steps"));
    let ctx = ui.ctx().clone();
    if resp.clicked() {
        start(app, state, view);
    }
    let item = view.item;
    let has_cues = !view.review.cues.is_empty();
    let has_chat = !view.review.chat.is_empty();
    egui::Popup::menu(&menu).show(|ui| {
        let entry = |ui: &mut egui::Ui, app: &mut FilmcraftApp, id: &str, label: &str, enabled: bool, tip: &str| {
            let r = ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(tip);
            app.auto.add_response(id, &r, label);
            r.clicked()
        };
        if entry(ui, app, "vod.step.subtitles", tl!("Import Subtitles…"), !running, "") {
            import_subtitles(app, &ctx, item);
            ui.close();
        }
        if entry(ui, app, "vod.step.transcribe", tl!("Transcribe Locally"), !running, "") {
            transcribe_with_model(app, &mut state.work, item, false);
            ui.close();
        }
        if entry(ui, app, "vod.step.ai", tl!("Find Highlights with AI"), !running && has_cues, tl!("Needs subtitles first")) {
            analyze(app, &mut state.work, item);
            ui.close();
        }
        if entry(ui, app, "vod.step.proofread", tl!("Proofread Subtitles with AI"), !running && has_cues, tl!("Needs subtitles first")) {
            ask(app, &mut state.work, item, true);
            ui.close();
        }
        if entry(ui, app, "vod.step.suggestions", tl!("Proofreading Suggestions…"), has_cues, tl!("Needs subtitles first")) {
            state.work.suggestions = true;
            ui.close();
        }
        if entry(ui, app, "vod.step.highlights", tl!("Find Highlights Without AI"), !running && (has_cues || has_chat), tl!("Needs subtitles or danmaku first"))
        {
            highlights(app, &mut state.work, item);
            ui.close();
        }
        if let Some(ms) = state.work.calibration.filter(|(i, _)| *i == item).map(|(_, ms)| ms) {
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
                        .filter(|c| c.status == vod::Status::Pending && matches!(c.source, vod::Origin::Danmaku | vod::Origin::Thanks))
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
        versions(app, ui, item, has_cues);
        if entry(ui, app, "vod.step.whole", tl!("Open Whole Recording with Subtitles"), !running, "") {
            if let Some(r) = run(app, "vod.openWhole", json!({"item": item.0})) {
                let lines = r["captions"].as_u64().unwrap_or(0).to_string();
                app.ui.status = tlf!("Opened the whole recording as a sequence with {lines} subtitle lines", lines);
                app.show_panel(crate::dock::PanelKind::Timeline);
            }
            ui.close();
        }
        ui.separator();
        if entry(ui, app, "vod.step.danmaku", tl!("Import Danmaku XML…"), true, "") {
            pick(app, &ctx, FileDialog::open_file(tl!("Danmaku XML"), &["xml"]), item, "vod.danmaku");
            ui.close();
        }
        ui.separator();
        if entry(ui, app, "vod.step.services", tl!("AI Services…"), true, "") {
            state.work.open_services = true;
            ui.close();
        }
        if entry(ui, app, "vod.step.speech", tl!("Speech Model…"), true, "") {
            state.work.model = None;
            if let Err(e) = crate::panels::settings::open(app, "vod") {
                app.ui.status = e;
            }
            ui.close();
        }
    });
}

/// Running (and just failed) jobs, drawn like Progress panel rows.
pub(super) fn progress_rows(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, _view: &View) {
    let t = app.tokens;
    for (id, label) in [
        (state.work.download.map(|(id, _, _)| id), tl!("Downloading the speech model")),
        (state.work.transcript_job, tl!("Transcribing subtitles")),
        (state.work.analysis_job, tl!("AI finding highlights")),
        (state.work.proofread_job, tl!("AI proofreading")),
    ] {
        let Some(j) = job(app, id) else { continue };
        if !j.running {
            continue;
        }
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        ui.painter().rect_filled(r.shrink(1.0), 3.0, t.row_alt);
        ui.painter().text(r.min + vec2(8.0, 6.0), Align2::LEFT_TOP, label, Tokens::semibold(12.0), t.text);
        let bar = Rect::from_min_max(pos2(r.min.x + 8.0, r.min.y + 24.0), pos2(r.max.x - 36.0, r.min.y + 30.0));
        ui.painter().rect_filled(bar, 3.0, t.field_bg);
        ui.painter().rect_filled(Rect::from_min_max(bar.min, pos2(bar.min.x + bar.width() * j.fraction, bar.max.y)), 3.0, t.accent);
        let status = format!("{:.0} %  {}", j.fraction * 100.0, crate::i18n::vod_text(&j.status));
        ui.painter().text(pos2(r.min.x + 8.0, r.max.y - 4.0), Align2::LEFT_BOTTOM, &status, Tokens::ui(10.5), t.text_dim);
        let cr = Rect::from_center_size(pos2(r.max.x - 18.0, bar.center().y), vec2(20.0, 20.0));
        let resp = ui.interact(cr, egui::Id::unique(("vod-cancel", j.id)), Sense::click()).on_hover_text(tl!("Cancel"));
        icons::paint(ui.painter(), cr.shrink(4.0), Icon::Close, if resp.hovered() { t.danger } else { t.icon });
        app.auto.add_response(&format!("vod.job.{}.cancel", j.id), &resp, tl!("Cancel"));
        app.auto.add(&format!("vod.job.{}", j.id), r, &format!("{label}: {status}"));
        if resp.clicked() {
            state.work.then_analyze = false;
            if state.work.download.is_some_and(|(d, _, _)| d == j.id) {
                state.work.download = None;
            }
            run(app, "jobs.cancel", json!({"job": j.id}));
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }
}

/// Asks before downloading the speech model transcription needs (a native modal, like Revert).
fn download_dialog(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State) {
    let Some(ask) = state.work.ask_download.clone() else { return };
    let ctx = ui.ctx().clone();
    let t = app.tokens;
    let mut decision = None;
    egui::Modal::new(egui::Id::unique("vod-download-model")).frame(crate::panels::file_dialogs::modal_frame(&t)).show(&ctx, |ui| {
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
                if crate::panels::file_dialogs::button(app, ui, "vod.download.confirm", tl!("Download"), true) {
                    decision = Some(true);
                }
                if crate::panels::file_dialogs::button(app, ui, "vod.download.cancel", tl!("Cancel"), false) {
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

/// The send dialog, a native modal: which AI service gets the subtitles.
pub(super) fn dialogs(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, _item: ItemId) {
    if std::mem::take(&mut state.work.open_services)
        && let Err(e) = crate::panels::settings::open(app, "vod")
    {
        app.ui.status = e;
    }
    download_dialog(app, ui, state);
    let Some((item, mut chosen)) = state.work.consent else { return };
    let services = usable_services(app);
    if !services.iter().any(|(id, _)| *id == chosen) {
        chosen = services.first().map_or(chosen, |(id, _)| *id);
    }
    let ctx = ui.ctx().clone();
    let t = app.tokens;
    let mut decision = None;
    egui::Modal::new(egui::Id::unique("vod-consent")).frame(crate::panels::file_dialogs::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(440.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            let title = if state.work.consent_proofread { tl!("Proofread with AI") } else { tl!("Analyze with AI") };
            ui.label(egui::RichText::new(title).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tl!("AI Service")).size(13.0).color(t.text));
                let shown = services.iter().find(|(id, _)| *id == chosen).map(|(_, l)| l.clone()).unwrap_or_default();
                let mut items = Vec::new();
                let r = crate::legacy_dropdown::Dropdown::from_id_salt("vod-consent-service")
                    .selected_text(egui::RichText::new(&shown).size(12.5))
                    .width(ui.available_width())
                    .truncate()
                    .show_ui(ui, |ui| {
                        for (id, label) in &services {
                            let r = ui.selectable_label(*id == chosen, label);
                            items.push((format!("vod.consent.service.{id}"), r.rect, label.clone()));
                            if r.clicked() {
                                chosen = *id;
                            }
                        }
                    });
                let r = crate::widgets::accessible_name(r.response, tl!("AI Service"));
                app.auto.add("vod.consent.service", r.rect, &shown);
                for (id, rect, label) in items {
                    app.auto.add(&id, rect, &label);
                }
            });
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if crate::panels::file_dialogs::button(app, ui, "vod.consent.send", tl!("Send"), true) {
                    decision = Some(true);
                }
                if crate::panels::file_dialogs::button(app, ui, "vod.consent.cancel", tl!("Cancel"), false) {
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
            state.work.consent = None;
            // the chosen service becomes the one in use, so the engine sends to it and the next
            // analysis starts from it
            let destination = app.session.vod_db().and_then(|db| {
                filmcraft_engine::vod_provider::set_active(&db, Some(chosen))?;
                filmcraft_engine::vod_provider::active_destination(&db)
            });
            match destination {
                Ok(d) => {
                    state.work.confirmed.push(d.clone());
                    send(app, &mut state.work, item, d);
                }
                Err(e) => app.ui.status = crate::i18n::vod_text(&e).into_owned(),
            }
        }
        Some(false) => state.work.consent = None,
        None => state.work.consent = Some((item, chosen)),
    }
}
