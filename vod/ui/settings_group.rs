//! Installation and device selection for the group recognition model.

use super::{
    Align, FilmcraftApp, Icon, Palette, PickRequest, RichText, Ui, auto_button, combo, fold_row, form_font, mb, row, settings_note, status_line, vod_text,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::Ordering::{Acquire, Relaxed},
};
use std::time::{Duration, Instant};

const STATUS: &str = "vod.group.model.status";
const RECHECK: &str = "vod.group.model.recheck";
const DEVICE: &str = "vod.group.model.device";
const RUNTIME: &str = "vod.group.model.runtime";
const INSTALL_RUNTIME: &str = "vod.group.model.runtime.install";
const INTERVAL: Duration = Duration::from_millis(450);

#[derive(Clone, Copy)]
enum Lane {
    Weights,
    Runtime,
    Probe,
}

impl Lane {
    const ALL: [Self; 3] = [Self::Weights, Self::Runtime, Self::Probe];

    fn job(self, status: &Value) -> Option<u64> {
        match self {
            Self::Weights => status["weights"]["job"].as_u64(),
            Self::Runtime if status["probeJob"].is_null() => status["runtime"]["job"].as_u64(),
            Self::Runtime => None,
            Self::Probe => status["probeJob"].as_u64(),
        }
    }
}

#[derive(Default)]
struct Activity {
    pending: Option<u64>,
    error: String,
}

type PickResult = (Lane, filmcraft_engine::Result<Value>);

#[derive(Default)]
pub(super) struct GroupDraft {
    status: Value,
    checked: Option<Instant>,
    picked: Arc<Mutex<Option<PickResult>>>,
    activity: [Activity; 3],
    status_error: String,
    choices: Vec<(String, String)>,
    device: Option<String>,
    device_probe: Option<(String, u64)>,
    show_runtime_license: bool,
    open: bool,
}

impl GroupDraft {
    pub(super) fn reveal(&mut self) {
        self.open = true;
    }

    pub(super) fn changed(&self) -> bool {
        self.device.is_some() || self.device_probe.is_some()
    }

    pub(super) fn device_to_save(&self, app: &mut FilmcraftApp) -> Result<Option<Option<&str>>, String> {
        if self.device_probe.is_some() {
            return Err(tl!("Wait for the recognition GPU test to finish before saving.").into());
        }
        let Some(key) = &self.device else { return Ok(None) };
        app.session.execute(DEVICE, json!({"key": key, "validate": true})).map_err(|error| vod_text(&error.to_string()).into_owned())?;
        Ok(Some((!key.is_empty()).then_some(key.as_str())))
    }

    pub(super) fn device_saved(&mut self) {
        if self.device.take().is_some() {
            self.checked = None;
        }
    }

    fn test_device(&mut self, app: &mut FilmcraftApp, key: String) {
        self.device = None;
        let result = app.session.execute(DEVICE, json!({"key": &key}));
        self.device_probe = result.as_ref().ok().and_then(|result| result["job"].as_u64()).map(|job| (key, job));
        self.started(Lane::Probe, result);
    }

    fn started(&mut self, lane: Lane, result: filmcraft_engine::Result<Value>) {
        let activity = &mut self.activity[lane as usize];
        match result {
            Ok(result) => {
                activity.error.clear();
                activity.pending = result["job"].as_u64();
            }
            Err(error) => activity.error = vod_text(&error.to_string()).into_owned(),
        }
        self.checked = None;
    }

    fn command(&mut self, app: &mut FilmcraftApp, lane: Lane, command: &str, p: Value) {
        self.started(lane, app.session.execute(command, p));
    }

    fn cancel(&mut self, app: &mut FilmcraftApp, lane: Lane, id: u64) {
        if let Err(error) = app.session.execute("jobs.cancel", json!({"job": id})) {
            self.activity[lane as usize].error = vod_text(&error.to_string()).into_owned();
        }
        self.checked = None;
    }

    fn refresh(&mut self, app: &mut FilmcraftApp) {
        self.checked = Some(Instant::now());
        match app.session.execute(STATUS, json!({})) {
            Ok(status) => {
                self.status_error.clear();
                for lane in Lane::ALL {
                    let activity = &mut self.activity[lane as usize];
                    if activity.pending.is_none()
                        && let Some(id) = lane.job(&status)
                    {
                        activity.pending = Some(id);
                        activity.error.clear();
                    }
                }
                self.choices.clear();
                self.choices.push((String::new(), tl!("Automatic GPU Selection").into()));
                self.choices.extend(status["devices"].as_array().into_iter().flatten().filter_map(|device| {
                    let key = device["key"].as_str()?;
                    if status["configuredDevice"].as_str() != Some(key) && device["error"].is_string() {
                        return None;
                    }
                    let name = device["name"].as_str()?;
                    let backend = device["backend"].as_str()?;
                    Some((key.into(), format!("{name} · {backend}")))
                }));
                if let Some(key) = status["configuredDevice"].as_str()
                    && !self.choices.iter().any(|(known, _)| known == key)
                {
                    self.choices.push((key.into(), tlf!("Unavailable GPU ({key})", key)));
                }
                let needs_probe = ["weights", "runtime"].into_iter().any(|part| {
                    status[part]["status"] == "unchecked"
                        && (self.status.is_null() || self.status[part]["path"] != status[part]["path"] || self.status[part]["status"] == "missing")
                }) && !self.working(&status)
                    && !app.pending_pick();
                self.status = status;
                if needs_probe {
                    self.command(app, Lane::Probe, RECHECK, json!({}));
                }
            }
            Err(e) => self.status_error = vod_text(&e.to_string()).into_owned(),
        }
    }

    fn pick(&mut self, app: &mut FilmcraftApp, ui: &Ui, lane: Lane, request: PickRequest, command: &'static str) {
        let result = self.picked.clone();
        let ctx = ui.ctx().clone();
        if let Err(error) = app.pick(request, move |app, picked| {
            if let Some(path) = picked.first_path() {
                let outcome = app.session.execute(command, json!({"path": path}));
                *result.lock().unwrap_or_else(|e| e.into_inner()) = Some((lane, outcome));
                ctx.request_repaint();
            }
        }) {
            self.activity[lane as usize].error = vod_text(&error).into_owned();
        }
    }

    pub(super) fn update(&mut self, app: &mut FilmcraftApp, ctx: &egui::Context) {
        let picked = self.picked.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((lane, result)) = picked {
            self.started(lane, result);
        }
        for activity in &mut self.activity {
            let Some(id) = activity.pending else { continue };
            if let Some(job) = app.session.jobs.iter().find(|job| job.id == id) {
                if !job.progress.finished.load(Acquire) {
                    continue;
                }
                let result = job.result.lock().unwrap_or_else(|e| e.into_inner());
                let Some(result) = result.as_ref() else { continue };
                if let Err(error) = result
                    && !error.eq_ignore_ascii_case("cancelled")
                {
                    activity.error = vod_text(error).into_owned();
                }
            }
            activity.pending = None;
            self.checked = None;
        }
        if let Some((_, id)) = self.device_probe.as_ref() {
            let job = app.session.jobs.iter().find(|job| job.id == *id);
            if job.is_none_or(|job| job.progress.finished.load(Acquire)) {
                let selected = self.device_probe.take().map(|(key, _)| key);
                if job.is_some_and(|job| {
                    !job.progress.cancel.load(Relaxed) && job.result.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(Result::is_ok)
                }) {
                    self.device = selected;
                }
            }
        }
        let interval = if self.working(&self.status) { INTERVAL } else { Duration::from_secs(3) };
        if self.checked.is_none_or(|at| at.elapsed() >= interval) {
            self.refresh(app);
        }
        let interval = if self.working(&self.status) { INTERVAL } else { Duration::from_secs(3) };
        ctx.request_repaint_after(interval.saturating_sub(self.checked.map_or(Duration::ZERO, |at| at.elapsed())));
    }

    fn busy(&self, status: &Value, lane: Lane) -> bool {
        self.activity[lane as usize].pending.is_some() || lane.job(status).is_some()
    }

    fn working(&self, status: &Value) -> bool {
        Lane::ALL.into_iter().any(|lane| self.busy(status, lane))
    }
}

fn error_line(ui: &mut Ui, t: &Palette, error: &str) {
    if !error.is_empty() {
        row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, error));
    }
}

fn state_line(ui: &mut Ui, t: &Palette, data: &Value, invalid: &str) {
    let (icon, label, colour) = match data["status"].as_str() {
        Some("ready") => (Icon::Check, tl!("Ready"), t.text),
        Some("checking") => (Icon::Clock, tl!("Checking…"), t.text_dim),
        Some("unchecked") => (Icon::CircleOutline, tl!("Not checked"), t.text_dim),
        Some("invalid") => (Icon::Info, invalid, t.danger),
        Some("unavailable") => (Icon::Info, tl!("Runtime unavailable"), t.danger),
        Some("missing") => (Icon::CircleOutline, tl!("Not installed"), t.text_dim),
        _ => return,
    };
    status_line(ui, icon, colour, label);
}

fn runtime_license(app: &mut FilmcraftApp, ui: &mut Ui, draft: &mut GroupDraft, t: &Palette, opened: bool) {
    let panel = egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(tl!("Microsoft Visual C++ Runtime License")).font(form_font()).strong().color(t.text));
        ui.separator();
        egui::ScrollArea::vertical().id_salt("vod-runtime-license").max_height(150.0).show(ui, |ui| {
            ui.add(egui::Label::new(include_str!("../Microsoft-Visual-Cpp-Runtime-LICENSE.txt")).wrap());
        });
        ui.separator();
        settings_note(ui, t, tl!("Installation starts immediately. Closing Preferences does not undo it."));
        ui.horizontal_wrapped(|ui| {
            if auto_button(app, ui, "groupModel.runtime.agree", tl!("Agree and Install"), true) {
                draft.show_runtime_license = false;
                draft.command(app, Lane::Runtime, INSTALL_RUNTIME, json!({"acceptMicrosoftLicense": true}));
            }
            if auto_button(app, ui, "groupModel.runtime.licenseCancel", tl!("Skip Installation"), true) {
                draft.show_runtime_license = false;
            }
        });
    });
    if opened {
        panel.response.scroll_to_me(Some(Align::Center));
    }
}

fn missing_components(status: &Value) -> bool {
    matches!(status["weights"]["status"].as_str(), Some("missing" | "invalid"))
        || matches!(status["runtime"]["status"].as_str(), Some("missing" | "invalid" | "unavailable"))
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut Ui, draft: &mut GroupDraft, speech_ready: bool, reveal: bool) {
    let t = Palette::of(ui);
    draft.open |= reveal;
    // Move the status out while the controls borrow the draft mutably. Restore it after drawing.
    let status = std::mem::take(&mut draft.status);
    let (icon, text, color) = if !draft.status_error.is_empty() {
        (Some(Icon::Info), tl!("Cannot check speaker recognition"), t.danger)
    } else if draft.working(&status) {
        let installing = matches!(status["weights"]["status"].as_str(), Some("downloading" | "importing")) || status["runtime"]["status"] == "installing";
        let text = if installing { tl!("Installing speaker components…") } else { tl!("Checking speaker components…") };
        (Some(Icon::Clock), text, t.text_dim)
    } else if draft.device.is_some() {
        (Some(Icon::Check), tl!("GPU tested. Click OK to save the selection."), t.text)
    } else if status["ready"] == true {
        let capability = if speech_ready { tl!("Can start from recordings without subtitles") } else { tl!("Can label speakers in existing dialogue") };
        (None, capability, t.text)
    } else {
        let weights = status["weights"]["status"].as_str();
        let runtime = status["runtime"]["status"].as_str();
        let gpu = &status["gpu"];
        let (text, attention) = match (weights, runtime) {
            (_, Some("unavailable")) => (tl!("Runtime unavailable"), true),
            (Some("missing"), _) | (_, Some("missing")) if weights != Some("invalid") && runtime != Some("invalid") => (tl!("Not installed"), false),
            (Some("missing" | "invalid"), Some("missing" | "invalid")) => (tl!("Speaker model and runtime need installation"), true),
            (Some("missing" | "invalid"), _) => (tl!("Speaker model needs installation"), true),
            (_, Some("missing" | "invalid")) => (tl!("Speaker runtime needs installation"), true),
            (Some("ready"), Some("ready")) if gpu["error"].is_string() => (tl!("No compatible GPU detected"), true),
            (Some("ready"), Some("ready")) => (tl!("GPU not yet checked"), false),
            _ => (tl!("Model and runtime verification required to check the GPU"), false),
        };
        if attention {
            (Some(Icon::Info), text, t.danger)
        } else if weights == Some("missing") || runtime == Some("missing") {
            (None, text, t.text_dim)
        } else {
            (Some(Icon::Clock), text, t.text_dim)
        }
    };
    let reason = status["gpu"]["error"].is_string() || !draft.status_error.is_empty() || status["runtime"]["status"] == "unavailable";
    let missing_model = matches!(status["weights"]["status"].as_str(), Some("missing" | "invalid"));
    let missing_runtime = matches!(status["runtime"]["status"].as_str(), Some("missing" | "invalid"));
    let idle = !draft.working(&status) && !app.pending_pick();
    let show_download = !draft.open && idle && missing_model && !missing_runtime && !reason;
    let show_install = !draft.open && idle && missing_runtime && !missing_model && !reason;
    let mut download = false;
    let mut install = false;
    let response = fold_row(app, ui, "groupModel", tl!("Speaker Recognition"), (icon, text, color), &mut draft.open, |app, ui| {
        if show_download {
            download = auto_button(app, ui, "groupModel.download", tl!("Download"), true);
            download
        } else if show_install {
            install = auto_button(app, ui, "groupModel.runtime.install", tl!("Install Runtime Offline…"), true);
            install
        } else {
            let label = if reason {
                tl!("View Reason")
            } else if missing_components(&status) {
                tl!("Installation Options")
            } else {
                tl!("Settings")
            };
            auto_button(app, ui, "groupModel.settings", label, true)
        }
    });
    if download {
        draft.command(app, Lane::Weights, "vod.group.model.download", json!({"mirror": true}));
    }
    draft.show_runtime_license |= install;
    if reveal {
        response.scroll_to_me(Some(Align::TOP));
    }
    if draft.open {
        // The disclosure can open the body in the same pass as its header shortcut.
        // Only one control may own each action, even when the shortcut was not clicked.
        ui.indent("group-settings", |ui| controls(app, ui, draft, &status, install, show_download, show_install));
    } else {
        // Folding a section dismisses any unaccepted permission prompt.
        draft.show_runtime_license = false;
    }
    draft.status = status;
    if draft.checked.is_none() {
        ui.ctx().request_repaint();
    }
}

fn controls(
    app: &mut FilmcraftApp,
    ui: &mut Ui,
    draft: &mut GroupDraft,
    status: &Value,
    mut opened_license: bool,
    header_download: bool,
    header_install: bool,
) {
    let t = Palette::of(ui);
    let weights = &status["weights"];
    let runtime = &status["runtime"];
    let gpu = &status["gpu"];
    let size = mb(weights["size"].as_u64().unwrap_or_default());
    let name = tlf!("Nemotron 3 Q8_0 ({size})", size = size);
    row(ui, &name, |ui| {
        if let Some(id) = weights["job"].as_u64() {
            let job = app.session.jobs.iter().find(|job| job.id == id);
            let cancelling = job.is_some_and(|job| job.progress.cancel.load(Relaxed));
            let text = if cancelling {
                tl!("Cancelling…").into()
            } else if weights["status"] == "checking" {
                tl!("Verifying recognition files…").into()
            } else if weights["status"] == "importing" {
                tl!("Verifying and importing the local model…").into()
            } else {
                let (done, total) = job.map_or((0, 0), |job| (job.progress.done.load(Relaxed), job.progress.total.load(Relaxed)));
                if total > 0 { tlf!("Downloading… {done} of {total}", done = mb(done), total = mb(total)) } else { tl!("Downloading…").into() }
            };
            status_line(ui, Icon::Clock, t.text_dim, &text);
            if auto_button(app, ui, "groupModel.cancel", tl!("Cancel"), !cancelling) {
                draft.cancel(app, Lane::Weights, id);
            }
        } else {
            state_line(ui, &t, weights, tl!("Model verification failed"));
            let weights_idle = !draft.busy(status, Lane::Weights) && !draft.busy(status, Lane::Probe) && !app.pending_pick();
            if !header_download && weights["status"] != "ready" && auto_button(app, ui, "groupModel.download", tl!("Download"), weights_idle) {
                draft.command(app, Lane::Weights, "vod.group.model.download", json!({"mirror": true}));
            }
            if auto_button(app, ui, "groupModel.import", tl!("Install from File…"), weights_idle) {
                draft.pick(app, ui, Lane::Weights, PickRequest::open("vod-group-model").filter(tl!("GGUF model"), &["gguf"]), "vod.group.model.import");
            }
        }
    });
    if let Some(error) = weights["error"].as_str() {
        error_line(ui, &t, &vod_text(error));
    }
    error_line(ui, &t, &draft.activity[Lane::Weights as usize].error);
    let can_install = matches!(runtime["status"].as_str(), Some("missing" | "invalid"))
        && !draft.busy(status, Lane::Runtime)
        && !draft.busy(status, Lane::Probe)
        && !app.pending_pick();
    draft.show_runtime_license &= can_install;
    row(ui, tl!("Recognition Runtime"), |ui| {
        if runtime["job"].is_null() {
            state_line(ui, &t, runtime, tl!("Runtime package verification failed"));
            if runtime["status"] == "ready"
                && let Some(version) = runtime["version"].as_str()
            {
                ui.label(RichText::new(version).font(form_font()).color(t.text_dim));
            }
        }
        if let Some(id) = runtime["job"].as_u64() {
            let job = app.session.jobs.iter().find(|job| job.id == id);
            let cancelling = job.is_some_and(|job| job.progress.cancel.load(Relaxed));
            if cancelling {
                status_line(ui, Icon::Clock, t.text_dim, tl!("Cancelling…"));
            } else if runtime["status"] == "installing" {
                status_line(ui, Icon::Clock, t.text_dim, tl!("Installing the runtime…"));
            } else if let Some(message) = runtime["phase"].as_str() {
                status_line(ui, Icon::Clock, t.text_dim, &vod_text(message));
            }
            if auto_button(app, ui, "groupModel.runtime.cancel", tl!("Cancel"), !cancelling) {
                let lane = if Lane::Probe.job(status).is_some() { Lane::Probe } else { Lane::Runtime };
                draft.cancel(app, lane, id);
            }
            return;
        }
        if !header_install && matches!(runtime["status"].as_str(), Some("missing" | "invalid")) {
            opened_license = auto_button(app, ui, "groupModel.runtime.install", tl!("Install Runtime Offline…"), can_install && !draft.show_runtime_license);
            draft.show_runtime_license |= opened_license;
        }
    });
    if draft.show_runtime_license {
        runtime_license(app, ui, draft, &t, opened_license);
    }
    if let Some(error) = runtime["error"].as_str() {
        error_line(ui, &t, &vod_text(error));
    }
    error_line(ui, &t, &draft.activity[Lane::Runtime as usize].error);
    ui.collapsing(tl!("Advanced options"), |ui| {
        let idle = !draft.working(status) && !app.pending_pick() && !draft.show_runtime_license;
        ui.horizontal_wrapped(|ui| {
            if auto_button(app, ui, "groupModel.runtime.choose", tl!("Choose Runtime Folder…"), idle) {
                draft.pick(app, ui, Lane::Probe, PickRequest::folder("vod-group-runtime"), RUNTIME);
            }
            if auto_button(app, ui, "groupModel.runtime.reset", tl!("Detect Automatically"), idle && !app.pending_pick()) {
                draft.command(app, Lane::Probe, RUNTIME, json!({}));
            }
        });
        row(ui, tl!("Recognition GPU"), |ui| {
            let configured = status["configuredDevice"].as_str().unwrap_or_default();
            let selected = draft.device_probe.as_ref().map(|(key, _)| key.as_str()).or(draft.device.as_deref()).unwrap_or(configured);
            let idle = !draft.working(status) && !app.pending_pick();
            let choice = ui.add_enabled_ui(idle && draft.choices.len() > 1, |ui| {
                combo(app, ui, "vod.groupModel.device", tl!("Recognition GPU"), selected, &draft.choices, super::FIELD_W)
            });
            if let Some(key) = choice.inner.filter(|key| key.as_str() != selected) {
                if key == configured {
                    draft.device = None;
                    draft.activity[Lane::Probe as usize].error.clear();
                } else {
                    draft.test_device(app, key);
                }
            }
        });
        row(ui, "", |ui| match gpu["status"].as_str() {
            _ if draft.device.is_some() => status_line(ui, Icon::Check, t.text, tl!("GPU tested. Click OK to save the selection.")),
            Some("checking") => match gpu["phase"].as_str() {
                Some(message) => status_line(ui, Icon::Clock, t.text_dim, &vod_text(message)),
                None => state_line(ui, &t, gpu, tl!("No compatible GPU detected")),
            },
            Some("unavailable") if gpu["error"].is_string() => status_line(ui, Icon::Info, t.danger, tl!("No compatible GPU detected")),
            Some("waitingForModel") => status_line(ui, Icon::Clock, t.text_dim, tl!("Install and verify the model to test the GPU")),
            Some("waitingForRuntime") if runtime["status"] == "installing" => status_line(ui, Icon::Clock, t.text_dim, tl!("Waiting for the runtime…")),
            Some("waitingForRuntime") => status_line(ui, Icon::Clock, t.text_dim, tl!("Install a verified runtime to test the GPU")),
            _ => state_line(ui, &t, gpu, tl!("No compatible GPU detected")),
        });
        for device in status["devices"].as_array().into_iter().flatten() {
            if let (Some(name), Some(backend), Some(error)) = (device["name"].as_str(), device["backend"].as_str(), device["error"].as_str()) {
                let description = format!("{name} · {backend}");
                error_line(ui, &t, &tlf!("{device} · {reason}", device = description, reason = vod_text(error)));
            }
        }
        if draft.device.is_none()
            && let Some(error) = gpu["error"].as_str()
        {
            error_line(ui, &t, &vod_text(error));
        }
        row(ui, "", |ui| {
            let idle = !draft.working(status) && !app.pending_pick();
            if auto_button(app, ui, "groupModel.recheck", tl!("Recheck Devices"), idle) {
                if let Some(key) = draft.device.take() {
                    draft.test_device(app, key);
                } else {
                    draft.command(app, Lane::Probe, RECHECK, json!({}));
                }
            }
        });
    });
    error_line(ui, &t, &draft.activity[Lane::Probe as usize].error);
    error_line(ui, &t, &draft.status_error);
}
