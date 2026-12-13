//! Local group recognition and the handoff to the separate AI send confirmation.

use super::{FilmcraftApp, ItemId, PickRequest, SendKind, View, ask, json, open_group_settings, report_highlights, run, usable_services};
use crate::i18n::vod_text;
use crate::panels::vod::style::{self, Palette};
use egui::{Button, RichText, Ui};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const STATUS: &str = "vod.group.transcribe.status";
const START: &str = "vod.group.transcribe";
const MODEL_STATUS: &str = "vod.group.model.status";
const POLL_DELAY: Duration = Duration::from_millis(350);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Auto,
    Group(i64),
    Ordinary(i64),
    SenseVoice { restart: bool },
    Resume(u64),
}

impl Source {
    fn params(self, item: ItemId) -> Value {
        match self {
            Self::Auto => json!({"item": item.0}),
            Self::Group(version) => json!({"item": item.0, "source": "group", "version": version}),
            Self::Ordinary(version) => json!({"item": item.0, "source": "ordinary", "version": version}),
            Self::SenseVoice { restart } => json!({"item": item.0, "source": "sensevoice", "restart": restart}),
            Self::Resume(run) => json!({"item": item.0, "resume": run}),
        }
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum TaskState {
    Running,
    Cancelled,
    Failed,
    Complete,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Audio,
    Text,
    Diarization,
    Alignment,
    Publish,
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::Audio => tl!("Preparing recording audio"),
            Self::Text => tl!("Transcribing subtitles"),
            Self::Diarization => tl!("Separating speakers"),
            Self::Alignment => tl!("Matching dialogue"),
            Self::Publish => tl!("Saving subtitles"),
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Task {
    run: Option<u64>,
    job: Option<u64>,
    stage: Option<Stage>,
    state: Option<TaskState>,
    resumable: bool,
    error: Option<String>,
    version: Option<i64>,
    in_use: bool,
    needs_sense_voice: bool,
    sense_voice_installed: bool,
    speakers_ready: bool,
    assigned: usize,
    skipped_audio_ms: u64,
}

#[derive(Clone, Deserialize)]
struct OrdinaryVersion {
    id: i64,
    label: String,
    current: bool,
    complete: bool,
    #[serde(rename = "hasCues")]
    has_cues: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Analysis {
    Highlights,
    AiOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Launch {
    source: Source,
    next: Option<Analysis>,
}

#[derive(Clone, Copy)]
struct PendingLaunch {
    launch: Launch,
    failed: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Notice {
    Failed,
    StartFailed,
    Version,
    SkippedAudio,
    ReadyToRetry,
}

#[derive(Clone)]
struct MissingResources {
    item: ItemId,
    launch: Launch,
    missing_speech: bool,
    missing_group: bool,
    dialogue: Option<Source>,
}

#[derive(Clone, Default)]
pub(super) struct Work {
    task: Task,
    checked: Option<(Instant, u64)>,
    model: Option<(Instant, bool)>,
    followups: BTreeMap<ItemId, (u64, Analysis)>,
    launch: BTreeMap<ItemId, PendingLaunch>,
    dismissed_version: BTreeMap<ItemId, i64>,
    prompt: Option<MissingResources>,
    imported: BTreeMap<ItemId, i64>,
}

impl Work {
    pub(super) fn source_changed(&mut self, item: ItemId) {
        self.followups.remove(&item);
        self.launch.remove(&item);
        self.dismissed_version.remove(&item);
        self.imported.remove(&item);
    }

    pub(super) fn leave_mode(&mut self) {
        self.task = Task::default();
        self.checked = None;
        self.prompt = None;
    }

    pub(super) fn running(&self) -> bool {
        self.task.state == Some(TaskState::Running)
    }

    pub(super) fn progress(&self) -> Option<(u64, &'static str)> {
        let id = self.task.job.filter(|_| self.running())?;
        Some((id, self.task.stage.map_or(tl!("Preparing recording audio"), Stage::label)))
    }

    pub(super) fn cancel_followup(&mut self, item: ItemId) {
        self.followups.remove(&item);
    }

    pub(super) fn attention(&self, item: ItemId) -> bool {
        self.failures(item).into_iter().chain(self.notices(item)).any(|notice| notice.is_some())
    }

    pub(super) fn failures(&self, item: ItemId) -> [Option<Notice>; 2] {
        [
            (self.task.state == Some(TaskState::Failed)).then_some(Notice::Failed),
            self.launch.get(&item).is_some_and(|pending| pending.failed).then_some(Notice::StartFailed),
        ]
    }

    pub(super) fn notices(&self, item: ItemId) -> [Option<Notice>; 3] {
        let complete = self.task.state == Some(TaskState::Complete);
        let new_version = complete && !self.task.in_use && self.task.version.is_some_and(|version| self.dismissed_version.get(&item) != Some(&version));
        [
            new_version.then_some(Notice::Version),
            (complete && !new_version && self.task.skipped_audio_ms > 0).then_some(Notice::SkippedAudio),
            self.launch.get(&item).is_some_and(|pending| !pending.failed).then_some(Notice::ReadyToRetry),
        ]
    }

    pub(super) fn dismiss_ready_version(&mut self, item: ItemId) {
        if self.task.state == Some(TaskState::Complete)
            && let Some(version) = self.task.version
        {
            self.dismissed_version.insert(item, version);
        }
    }

    pub(super) fn model_ready(&mut self, app: &mut FilmcraftApp) -> bool {
        if self.model.is_none_or(|(checked, _)| checked.elapsed() >= Duration::from_secs(2)) {
            self.refresh_model(app);
        }
        self.model.is_some_and(|(_, ready)| ready)
    }

    fn refresh_model(&mut self, app: &mut FilmcraftApp) -> bool {
        let ready = app.session.execute(MODEL_STATUS, json!({})).is_ok_and(|status| status["ready"] == true);
        self.model = Some((Instant::now(), ready));
        ready
    }
}

fn query(app: &mut FilmcraftApp, item: ItemId, source: Source) -> Option<Task> {
    run(app, STATUS, source.params(item)).and_then(|status| serde_json::from_value(status).ok())
}

pub(super) fn import(app: &mut FilmcraftApp, dialog: PickRequest, item: ItemId) {
    let document = app.session.document_epoch;
    app.pick_ui(dialog, move |app, picked| {
        if app.session.document_epoch == document
            && let Some(path) = picked.first_path()
            && let Some(result) = run(app, "vod.group.importSubtitles", json!({"item": item.0, "path": path}))
            && result["assigned"] == 0
            && let Some(version) = result["version"].as_i64()
        {
            app.ui.vod_panel.work.group.imported.insert(item, version);
        }
    });
}

pub(super) fn poll(app: &mut FilmcraftApp, work: &mut super::Work, item: ItemId) {
    let group = &mut work.group;
    let epoch = app.session.vod_epoch;
    let imported = group.imported.contains_key(&item);
    if group.checked.is_some_and(|(at, checked_epoch)| checked_epoch == epoch && if group.running() { at.elapsed() < POLL_DELAY } else { !imported }) {
        return;
    }
    group.checked = Some((Instant::now(), epoch));
    let followup = group.followups.get(&item).copied();
    let Some(mut task) = query(app, item, Source::Auto) else { return };
    if task.state != Some(TaskState::Running)
        && let Some((run, _)) = followup.filter(|&(run, _)| task.run != Some(run))
        && let Some(tracked) = query(app, item, Source::Resume(run)).filter(|tracked| tracked.run == Some(run))
    {
        task = tracked;
    }
    group.task = task;
    if group.task.in_use {
        group.dismiss_ready_version(item);
    }
    if group.running() {
        return;
    }
    if let Some((_, next)) = followup.filter(|&(run, _)| group.task.run == Some(run))
        && group.task.state == Some(TaskState::Complete)
        && let Some(version) = group.task.version
    {
        let assigned = group.task.assigned;
        group.followups.remove(&item);
        finish_analysis(app, work, item, version, assigned, next);
    } else if let Some(version) = group.imported.remove(&item) {
        prepare(app, work, item, Source::Group(version), None);
    }
}

pub(super) fn highlights(app: &mut FilmcraftApp, item: ItemId, version: i64) {
    if let Some(result) = run(app, "vod.group.highlights", json!({"item": item.0, "version": version})) {
        report_highlights(app, &result);
    }
}

fn finish_analysis(app: &mut FilmcraftApp, work: &mut super::Work, item: ItemId, version: i64, assigned: usize, next: Analysis) {
    if matches!(next, Analysis::Highlights) {
        highlights(app, item, version);
        if usable_services(app).is_empty() {
            return;
        }
    }
    ask(app, work, item, SendKind::Group { version, dialogue_only: assigned == 0 });
}

fn ordinary_versions(app: &mut FilmcraftApp, item: ItemId) -> Option<Vec<OrdinaryVersion>> {
    let mut response = run(app, "vod.transcripts", json!({"item": item.0}))?;
    let mut versions: Vec<OrdinaryVersion> = serde_json::from_value(response["versions"].take()).ok()?;
    versions.retain(|version| version.complete && version.has_cues);
    Some(versions)
}

pub(super) fn start(app: &mut FilmcraftApp, work: &mut super::Work, view: &View, local_highlights: bool) {
    let item = view.item;
    let next = if local_highlights { Analysis::Highlights } else { Analysis::AiOnly };
    if work.group.task.state == Some(TaskState::Cancelled)
        && let Some(run) = work.group.task.run.filter(|_| work.group.task.resumable)
    {
        prepare(app, work, item, Source::Resume(run), Some(next));
        return;
    }
    let source = if let Some(version) = view.group_status.version_id {
        if view.group_status.assigned > 0 {
            work.group.launch.remove(&item);
            work.group.followups.remove(&item);
            finish_analysis(app, work, item, version, view.group_status.assigned, next);
            return;
        }
        Source::Group(version)
    } else {
        let Some(versions) = ordinary_versions(app, item) else { return };
        match versions.iter().find(|v| v.current).or_else(|| versions.first()) {
            Some(version) => Source::Ordinary(version.id),
            None => Source::SenseVoice { restart: false },
        }
    };
    prepare(app, work, item, source, Some(next));
}

pub(super) fn transcribe(app: &mut FilmcraftApp, work: &mut super::Work, item: ItemId) {
    prepare(app, work, item, Source::SenseVoice { restart: true }, None);
}

fn prepare(app: &mut FilmcraftApp, work: &mut super::Work, item: ItemId, source: Source, next: Option<Analysis>) {
    let launch = Launch { source, next };
    let Some(status) = query(app, item, source) else {
        work.group.launch.insert(item, PendingLaunch { launch, failed: true });
        return;
    };
    if status.state == Some(TaskState::Running) {
        work.group.task = status;
        if work.group.launch.get(&item).is_some_and(|pending| pending.launch == launch) {
            work.group.launch.remove(&item);
        }
        return;
    }
    let missing_speech = status.needs_sense_voice && !status.sense_voice_installed;
    let missing_group = !(matches!(source, Source::Resume(_)) && status.speakers_ready) && !work.group.refresh_model(app);
    if missing_speech || missing_group {
        work.group.prompt = Some(MissingResources {
            item,
            launch,
            missing_speech,
            missing_group,
            dialogue: next.and_then(|_| matches!(source, Source::Group(_) | Source::Ordinary(_)).then_some(source)),
        });
        return;
    }
    let Some(result) = run(app, START, source.params(item)) else {
        work.group.checked = None;
        work.group.launch.insert(item, PendingLaunch { launch, failed: true });
        return;
    };
    work.group.launch.remove(&item);
    work.group.followups.remove(&item);
    if let Some(id) = result["job"].as_u64() {
        let group = &mut work.group;
        group.checked = None;
        group.task = Task { job: Some(id), run: result["run"].as_u64(), state: Some(TaskState::Running), ..Task::default() };
        if let Some((id, next)) = group.task.run.zip(next) {
            group.followups.insert(item, (id, next));
        }
    } else if let Some(version) = result["version"].as_i64() {
        work.group.checked = None;
        if let Some(next) = next {
            finish_analysis(app, work, item, version, result["assigned"].as_u64().unwrap_or_default() as usize, next);
        } else {
            app.ui.status = tl!("Group subtitles are ready").into();
        }
    }
}

fn button(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str) -> bool {
    let response = ui.add(Button::new(label));
    app.auto.add_response(id, &response, label);
    response.clicked()
}

fn skipped_duration(ms: u64) -> String {
    let seconds = ms / 1_000;
    match seconds {
        0 => tl!("Less than 1 second").into(),
        1..60 => tlf!("{seconds} s", seconds),
        _ => tlf!("{minutes} min {seconds} s", minutes = seconds / 60, seconds = seconds % 60),
    }
}

fn details(ui: &mut Ui, task: &Task) {
    ui.menu_button(tl!("View Details"), |ui| {
        if let Some(error) = &task.error {
            ui.label(vod_text(error));
        }
        if task.skipped_audio_ms > 0 {
            ui.label(tlf!("Audio skipped: {duration}", duration = skipped_duration(task.skipped_audio_ms)));
        }
    });
}

pub(super) fn notice_row(app: &mut FilmcraftApp, ui: &mut Ui, work: &mut super::Work, item: ItemId, notice: Notice) {
    let t = Palette::of(ui);
    match notice {
        Notice::Failed => {
            ui.label(RichText::new(tl!("Group recognition stopped")).strong().color(t.danger));
            if work.group.task.error.is_some() || work.group.task.skipped_audio_ms > 0 {
                details(ui, &work.group.task);
            }
            if let Some(run_id) = work.group.task.run.filter(|_| work.group.task.resumable && !work.group.running())
                && button(app, ui, "vod.group.task.retry", tl!("Retry"))
            {
                let next = work.group.followups.get(&item).filter(|&&(run, _)| run == run_id).map(|&(_, next)| next);
                prepare(app, work, item, Source::Resume(run_id), next);
            }
        }
        Notice::StartFailed | Notice::ReadyToRetry => {
            let failed = matches!(notice, Notice::StartFailed);
            let label = tl!("Group recognition has not started");
            ui.label(RichText::new(label).color(if failed { t.danger } else { t.text }));
            if !work.group.running()
                && let Some(pending) = work.group.launch.get(&item).copied()
                && button(
                    app,
                    ui,
                    if work.group.task.state == Some(TaskState::Failed) && work.group.task.resumable {
                        "vod.group.task.retryStart"
                    } else {
                        "vod.group.task.retry"
                    },
                    tl!("Retry"),
                )
            {
                prepare(app, work, item, pending.launch.source, pending.launch.next);
            }
        }
        Notice::Version => {
            ui.label(tl!("New subtitles are ready"));
            if let Some(version) = work.group.task.version
                && button(app, ui, "vod.group.task.use", tl!("Use New Subtitles"))
                && run(app, "vod.group.switch", json!({"item": item.0, "version": version})).is_some()
            {
                work.group.task.in_use = true;
                work.group.dismiss_ready_version(item);
            }
            if work.group.task.skipped_audio_ms > 0 {
                details(ui, &work.group.task);
            }
        }
        Notice::SkippedAudio => {
            ui.label(tl!("Some audio was not recognized"));
            details(ui, &work.group.task);
        }
    }
}

pub(super) fn source_menu(app: &mut FilmcraftApp, ui: &mut Ui, work: &mut super::Work, view: &View, running: bool) {
    let item = view.item;
    let label = tl!("Choose Dialogue for Group Recognition");
    let ordinary = ordinary_versions(app, item).unwrap_or_default();
    let available = view.group_status.version_id.is_some() || !ordinary.is_empty();
    let response = ui.add_enabled_ui(!running && available, |ui| {
        ui.menu_button(label, |ui| {
            if let Some(version) = view.group_status.version_id {
                if view.group_status.assigned < view.group_status.cues && button(app, ui, "vod.group.source.detect", tl!("Detect Speakers in This Version")) {
                    prepare(app, work, item, Source::Group(version), Some(Analysis::Highlights));
                    ui.close();
                }
                if button(app, ui, "vod.group.source.dialogueOnly", tl!("Analyze Dialogue Only")) {
                    dialogue_only(app, work, item, Source::Group(version));
                    ui.close();
                }
                if !ordinary.is_empty() {
                    ui.separator();
                }
            }
            for version in ordinary {
                let label = if version.label.is_empty() { tl!("Ordinary dialogue") } else { &version.label };
                let source = Source::Ordinary(version.id);
                let response = ui.menu_button(label, |ui| {
                    if button(app, ui, &format!("vod.group.source.use.{}", version.id), tl!("Use Selected Dialogue")) {
                        prepare(app, work, item, source, Some(Analysis::Highlights));
                        ui.close();
                    }
                    if button(app, ui, &format!("vod.group.source.dialogueOnly.{}", version.id), tl!("Analyze Dialogue Only")) {
                        dialogue_only(app, work, item, source);
                        ui.close();
                    }
                });
                app.auto.add_response(&format!("vod.group.source.version.{}", version.id), &response.response, label);
            }
        })
    });
    let tip = if running { tl!("Analyzing…") } else { tl!("Needs subtitles first") };
    let menu = response.inner.response.on_disabled_hover_text(tip);
    app.auto.add_response("vod.step.groupDialogue", &menu, label);
}

fn dialogue_only(app: &mut FilmcraftApp, work: &mut super::Work, item: ItemId, source: Source) {
    let version = match source {
        Source::Group(version) => Some(version),
        Source::Ordinary(version) => {
            run(app, "vod.group.dialogue.freeze", json!({"item": item.0, "version": version})).and_then(|result| result["version_id"].as_i64())
        }
        _ => None,
    };
    if let Some(version) = version {
        work.group.launch.remove(&item);
        work.group.followups.remove(&item);
        ask(app, work, item, SendKind::Group { version, dialogue_only: true });
    }
}

pub(super) fn dialog(app: &mut FilmcraftApp, ui: &mut Ui, work: &mut super::Work) {
    let Some(prompt) = work.group.prompt.take() else { return };
    let ctx = ui.ctx().clone();
    let t = Palette::of(ui);
    enum Action {
        Close,
        Settings,
        Dialogue(Source),
    }
    let mut action = None;
    egui::Modal::new(egui::Id::unique("vod-group-recognition")).frame(style::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(440.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            ui.label(RichText::new(tl!("Group Recognition Needs Setup")).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            if prompt.missing_speech {
                ui.label(tl!("Install SenseVoice under Subtitle Recognition to transcribe the audio."));
            }
            if prompt.missing_group {
                ui.label(tl!("Install the model and check the runtime and GPU under Group Recognition."));
            }
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if style::dialog_button(ui, "vod.group.setup.open", tl!("Open VOD Settings"), true) {
                    action = Some(Action::Settings);
                }
                if style::dialog_button(ui, "vod.group.dialog.cancel", tl!("Cancel"), false) {
                    action = Some(Action::Close);
                }
                if let Some(source) = prompt.dialogue
                    && style::dialog_button(ui, "vod.group.setup.dialogueOnly", tl!("Analyze Dialogue Only"), false)
                {
                    action = Some(Action::Dialogue(source));
                }
            });
        });
    });
    if crate::framework::escape_pressed(&ctx) {
        action = Some(Action::Close);
    }
    match action {
        Some(Action::Close) => {
            if work.group.launch.get(&prompt.item).is_some_and(|pending| pending.launch == prompt.launch) {
                work.group.launch.remove(&prompt.item);
            }
        }
        Some(Action::Settings) => {
            work.group.launch.insert(prompt.item, PendingLaunch { launch: prompt.launch, failed: false });
            if prompt.missing_speech {
                crate::panels::vod::group::reveal_speech_in_settings();
            }
            if prompt.missing_group {
                open_group_settings(app);
            } else if let Err(e) = crate::panels::settings::open(app, "vod") {
                app.ui.status = e;
            }
        }
        Some(Action::Dialogue(source)) => dialogue_only(app, work, prompt.item, source),
        None => work.group.prompt = Some(prompt),
    }
}
