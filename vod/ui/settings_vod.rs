//! Settings ▸ Recording Review (the `vod` category): the AI service that analyses recordings, the
//! subtitle recognition language and model, and the environment check, as three group boxes of
//! ordinary settings rows.
//!
//! Services are edited as drafts and saved on OK, like every other preference in this dialog:
//! Cancel drops new services, edits and removals. Services live in the work database; a typed key
//! goes from its field to the database (sealed) through `vod_provider`; it never enters `prefs.set`,
//! the draft preferences or the automation tree. Test Connection and Get List work on the unsaved draft and send only a short synthetic
//! message or a model-list request. Downloading a model and checking the environment act at once.
//!
//! Each service is one saved configuration (name, API format, key, base URL, model); several can be
//! kept and one is in use.
//!
//! Automation ids (all `settings.vod.…`): `service` (dropdown; items `service.<n>`), `service.add`,
//! `service.remove`, `name`, `protocol`, `baseUrl`, `auth`,
//! `region`, `accessKeyId`, `key`, `sessionToken`, `model`, `model.fetch`, `model.list` (items
//! `model.list.<n>`), `active`, `test`, `speech.download`, `speech.cancel`, `environment.<check>`,
//! `environment.<check>.copy`, `environment.<check>.folders`, `environment.recheck`.

use egui::{Align, Layout, RichText, Sense, Ui, vec2};
use filmcraft_engine::environment::{Check, EnvironmentRequest, ROWS, Status};
use filmcraft_engine::settings;
use filmcraft_engine::vod_profiles::{ProviderAuth, ProviderFormat};
use filmcraft_engine::vod_provider::{self as provider, Connection, DiscoveredModel, ModelDiscoveryTask, ProbeTask, ProviderCredential};

use super::{FORM_ROW_HEIGHT, SettingsDraft, combo, field_label, form_font, group};
use crate::FilmcraftApp;
use crate::i18n::vod_text;
use crate::icons::{self, Icon};
use crate::native_dialogs::FileDialog;

const FIELD_W: f32 = 300.0;

const PROTOCOLS: [(ProviderFormat, &str); 5] = [
    (ProviderFormat::OpenAiChatCompletions, "chat"),
    (ProviderFormat::OpenAiResponses, "responses"),
    (ProviderFormat::AnthropicMessages, "anthropic"),
    (ProviderFormat::GoogleGenerativeAi, "google"),
    (ProviderFormat::AmazonBedrock, "bedrock"),
];

/// One service as edited on the page.
#[derive(Default)]
struct Service {
    /// The saved service; `None` until OK saves a new one.
    id: Option<i64>,
    name: String,
    base_url: String,
    model: String,
    format: ProviderFormat,
    auth: ProviderAuth,
    region: String,
    /// Typed credentials; empty keeps the saved one.
    key: String,
    access_key_id: String,
    session_token: String,
    /// A key is saved for this service.
    has_key: bool,
    changed: bool,
    removed: bool,
}

impl Service {
    fn credential(&self) -> Option<ProviderCredential<'_>> {
        if self.auth == ProviderAuth::AwsSigV4 {
            (!(self.key.is_empty() && self.access_key_id.is_empty() && self.session_token.is_empty())).then_some(ProviderCredential::AwsSigV4 {
                access_key_id: &self.access_key_id,
                secret_access_key: &self.key,
                session_token: (!self.session_token.is_empty()).then_some(self.session_token.as_str()),
            })
        } else {
            (!self.key.is_empty()).then_some(ProviderCredential::ApiKey(&self.key))
        }
    }

    fn connection(&self) -> Connection<'_> {
        Connection { base_url: &self.base_url, format: self.format, auth: self.auth, region: &self.region, credential: self.credential() }
    }

    /// A service added and left untouched: OK skips it instead of reporting missing fields.
    fn is_blank(&self) -> bool {
        self.id.is_none() && self.model.trim().is_empty() && self.base_url.trim().is_empty() && self.key.is_empty() && self.access_key_id.is_empty()
    }

    fn title(&self) -> String {
        if self.name.trim().is_empty() { tl!("New Service").into() } else { self.name.trim().into() }
    }

    fn clear_credentials(&mut self) {
        self.key.clear();
        self.access_key_id.clear();
        self.session_token.clear();
        self.has_key = false;
    }
}

/// The page's state besides the preference values: service drafts and the work they started.
#[derive(Default)]
pub(super) struct VodDraft {
    loaded: bool,
    services: Vec<Service>,
    selected: Option<usize>,
    active: Option<usize>,
    probe: Option<ProbeTask>,
    probe_result: Option<Result<(), String>>,
    discovery: Option<ModelDiscoveryTask>,
    /// Test Connection without a model asks for the model list instead; its answer is the result.
    test_by_list: bool,
    models: Vec<DiscoveredModel>,
    models_error: String,
    /// `vod.asr.status` and when it was read.
    speech: Option<(std::time::Instant, serde_json::Value)>,
    speech_error: String,
    environment: Option<std::sync::mpsc::Receiver<Vec<Check>>>,
    checks: Vec<Check>,
    environment_error: String,
    expanded: Option<&'static str>,
}

impl VodDraft {
    fn load(&mut self, app: &FilmcraftApp) {
        let db = app.session.vod_db();
        let saved = match db.as_deref().map_err(String::clone).and_then(provider::profiles) {
            Ok(saved) => saved,
            Err(e) => {
                self.models_error = vod_text(&e).into_owned();
                Vec::new()
            }
        };
        self.services = saved
            .iter()
            .map(|p| Service {
                id: Some(p.id),
                name: p.name.clone(),
                base_url: p.base_url.clone(),
                model: p.model.clone(),
                format: p.format,
                auth: p.auth,
                region: p.region.clone(),
                has_key: db.as_deref().is_ok_and(|db| provider::has_key(db, p.id).unwrap_or(false)),
                ..Default::default()
            })
            .collect();
        self.active = saved.iter().position(|p| p.active);
        self.selected = self.active.or((!self.services.is_empty()).then_some(0));
        self.loaded = true;
        self.check_environment(app);
    }

    /// Forget what was learned about the previous connection; a reply still on its way is dropped
    /// with its task.
    fn connection_changed(&mut self) {
        self.discovery = None;
        self.test_by_list = false;
        self.models.clear();
        self.models_error.clear();
        self.probe = None;
        self.probe_result = None;
    }

    fn check_environment(&mut self, app: &FilmcraftApp) {
        self.environment_error.clear();
        let request = EnvironmentRequest::from_session(&app.session);
        let (sender, receiver) = std::sync::mpsc::channel();
        match std::thread::Builder::new().name("vod-environment-check".into()).spawn(move || {
            let _ = sender.send(request.inspect());
        }) {
            Ok(_) => self.environment = Some(receiver),
            Err(_) => self.environment_error = tl!("Cannot start the environment check.").into(),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(result) = self.probe.as_mut().and_then(ProbeTask::poll) {
            self.probe = None;
            self.probe_result = Some(result);
        }
        if let Some(result) = self.discovery.as_mut().and_then(ModelDiscoveryTask::poll) {
            self.discovery = None;
            if std::mem::take(&mut self.test_by_list) {
                self.probe_result = Some(result.as_ref().map(|_| ()).map_err(String::clone));
            }
            match result {
                Ok(models) if models.is_empty() => self.models_error = tl!("The service listed no models. Type the model name instead.").into(),
                Ok(models) => self.models = models,
                Err(e) => self.models_error = vod_text(&e).into_owned(),
            }
        }
        if let Some(receiver) = &self.environment {
            match receiver.try_recv() {
                Ok(checks) => {
                    self.checks = checks;
                    self.environment = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.environment_error = tl!("The environment check stopped unexpectedly. Check again.").into();
                    self.environment = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.probe.is_some() || self.discovery.is_some() || self.environment.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn add(&mut self) {
        self.services.push(Service { changed: true, ..Default::default() });
        let i = self.services.len() - 1;
        self.selected = Some(i);
        // The first service is the one analysis uses (the checkbox shows it and can turn it off).
        self.active = self.active.or(Some(i));
        self.connection_changed();
    }

    fn remove(&mut self, i: usize) {
        self.services[i].removed = true;
        if self.active == Some(i) {
            self.active = None;
        }
        self.selected = (0..self.services.len()).find(|&j| !self.services[j].removed);
        self.connection_changed();
    }
}

/// The page state kept in [`SettingsDraft`]: shared (not copied) by the draft's clones, so a
/// cancelled drag restoring an earlier draft keeps running tests and downloads.
#[derive(Clone, Default)]
pub struct VodSlot(std::sync::Arc<std::sync::Mutex<VodDraft>>);

impl std::fmt::Debug for VodSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VodSlot")
    }
}

/// Draw one of the page's group boxes (`Row::Custom` `vodServices`, `vodSpeech`, `vodEnvironment`).
pub(super) fn draw(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, name: &str) {
    let slot = d.vod.0.clone();
    let mut v = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !v.loaded {
        v.load(app);
    }
    v.poll(ui.ctx());
    match name {
        "vodServices" => services(app, ui, &mut v),
        "vodSpeech" => speech(app, ui, d, &mut v),
        "vodEnvironment" => environment(app, ui, d, &mut v),
        _ => {}
    }
}

/// Save the service drafts (OK). A service that cannot be saved is selected and reported; the
/// services before it in the list are saved already, the rest (and removals) are not.
pub(super) fn apply(app: &mut FilmcraftApp, d: &mut SettingsDraft) -> Result<(), String> {
    let slot = d.vod.0.clone();
    let mut v = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !v.loaded {
        return Ok(());
    }
    let db = app.session.vod_db()?;
    let mut ids = vec![None; v.services.len()];
    for i in 0..v.services.len() {
        let s = &v.services[i];
        if s.removed || s.is_blank() {
            continue;
        }
        ids[i] = if s.changed {
            match provider::save_profile(&db, s.id, &s.name, &s.model, s.connection()) {
                Ok(id) => Some(id),
                Err(e) => {
                    let message = tlf!("{service}: {error}", service = s.title(), error = vod_text(&e));
                    v.selected = Some(i);
                    return Err(message);
                }
            }
        } else {
            s.id
        };
    }
    for id in v.services.iter().filter(|s| s.removed).filter_map(|s| s.id) {
        provider::delete_profile(&db, id).map_err(|e| vod_text(&e).into_owned())?;
    }
    let active = v.active.and_then(|i| ids.get(i).copied().flatten());
    provider::set_active(&db, active).map_err(|e| vod_text(&e).into_owned())?;
    // If the dialog stays open (another page's value was refused), show what is saved now.
    v.loaded = false;
    Ok(())
}

fn auto_button(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str, enabled: bool) -> bool {
    let r = ui.add_enabled(enabled, egui::Button::new(RichText::new(label).font(form_font())));
    app.auto.add_response(&format!("settings.vod.{id}"), &r, label);
    r.clicked()
}

fn icon_button(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, icon: Icon, tip: &str) -> bool {
    let t = app.tokens;
    let r = icons::button(ui, icon, 24.0, false, &t, tip);
    app.auto.add_response(&format!("settings.vod.{id}"), &r, tip);
    r.clicked()
}

/// A single-line field; returns whether it changed. Only the label reaches the automation tree.
fn text_field(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str, value: &mut String, hint: &str, password: bool) -> bool {
    let edit = egui::TextEdit::singleline(value).password(password).hint_text(hint).font(form_font()).desired_width(FIELD_W);
    let r = crate::widgets::accessible_name(ui.add(edit), label);
    app.auto.add_response(&format!("settings.vod.{id}"), &r, label);
    r.changed()
}

/// A labelled row in the dialog's label column.
fn row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        field_label(ui, label);
        add(ui)
    })
    .inner
}

fn status_line(ui: &mut Ui, icon: Icon, color: egui::Color32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    icons::paint(ui.painter(), rect, icon, color);
    ui.add(egui::Label::new(RichText::new(text).font(form_font()).color(color)).wrap());
}

fn services(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft) {
    let t = app.tokens;
    group(ui, &t, tl!("AI Service"), |ui| {
        let shown: Vec<usize> = (0..v.services.len()).filter(|&i| !v.services[i].removed).collect();
        if shown.is_empty() {
            if row(ui, "", |ui| auto_button(app, ui, "service.add", tl!("Add Service"), true)) {
                v.add();
            }
            return;
        }
        let (mut add, mut remove) = (false, false);
        row(ui, tl!("Service"), |ui| {
            let current = v.selected.map(|i| i.to_string()).unwrap_or_default();
            let opts: Vec<(String, String)> = shown
                .iter()
                .map(|&i| {
                    let s = &v.services[i];
                    let label = if v.active == Some(i) { tlf!("{name} (in use)", name = s.title()) } else { s.title() };
                    (i.to_string(), label)
                })
                .collect();
            if let Some(i) = combo(app, ui, "vod.service", tl!("Service"), &current, &opts, FIELD_W - 60.0).and_then(|x| x.parse().ok()) {
                v.selected = Some(i);
                v.connection_changed();
            }
            add = icon_button(app, ui, "service.add", Icon::Plus, tl!("Add Service"));
            remove = icon_button(app, ui, "service.remove", Icon::Trash, tl!("Remove Service"));
        });
        if add {
            v.add();
        } else if remove && let Some(i) = v.selected {
            v.remove(i);
        }
        if let Some(i) = v.selected {
            service_rows(app, ui, v, i);
        }
    });
}

fn service_rows(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, i: usize) {
    let t = app.tokens;
    let mut changed_connection = false;
    let s = &mut v.services[i];
    s.changed |= row(ui, tl!("Name"), |ui| text_field(app, ui, "name", tl!("Name"), &mut s.name, tl!("e.g. DeepSeek"), false));
    let protocols: Vec<(String, String)> = PROTOCOLS.iter().map(|(f, id)| (id.to_string(), crate::i18n::vod_format(f).to_string())).collect();
    let current = PROTOCOLS.iter().find(|(f, _)| *f == s.format).map_or("chat", |(_, id)| id);
    if let Some(id) = row(ui, tl!("API Format"), |ui| combo(app, ui, "vod.protocol", tl!("API Format"), current, &protocols, FIELD_W))
        && let Some((format, _)) = PROTOCOLS.iter().find(|(_, x)| *x == id)
    {
        s.format = *format;
        if s.auth != ProviderAuth::ApiKey {
            s.auth = ProviderAuth::ApiKey;
            s.region.clear();
            s.clear_credentials();
        }
        changed_connection = true;
    }
    if matches!(s.format, ProviderFormat::AnthropicMessages | ProviderFormat::GoogleGenerativeAi | ProviderFormat::AmazonBedrock) {
        let other = if s.format == ProviderFormat::AmazonBedrock { ProviderAuth::AwsSigV4 } else { ProviderAuth::BearerToken };
        let auths: Vec<(String, String)> = [ProviderAuth::ApiKey, other].iter().map(|a| (format!("{a:?}"), crate::i18n::vod_auth(a).to_string())).collect();
        if let Some(x) = row(ui, tl!("Authentication"), |ui| combo(app, ui, "vod.auth", tl!("Authentication"), &format!("{:?}", s.auth), &auths, FIELD_W)) {
            s.auth = if x == format!("{other:?}") { other } else { ProviderAuth::ApiKey };
            if s.auth != ProviderAuth::AwsSigV4 {
                s.region.clear();
            }
            s.clear_credentials();
            changed_connection = true;
        }
    }
    if s.auth == ProviderAuth::AwsSigV4 {
        changed_connection |= row(ui, tl!("AWS Region"), |ui| text_field(app, ui, "region", tl!("AWS Region"), &mut s.region, "us-east-1", false));
        changed_connection |= row(ui, tl!("Access Key ID"), |ui| text_field(app, ui, "accessKeyId", tl!("Access Key ID"), &mut s.access_key_id, "", true));
    }
    let key_label = match s.auth {
        ProviderAuth::AwsSigV4 => tl!("Secret Access Key"),
        ProviderAuth::BearerToken => tl!("Bearer Token"),
        ProviderAuth::ApiKey => tl!("API Key"),
    };
    let hint = if s.has_key { tl!("Saved · leave empty to keep it") } else { "" };
    changed_connection |= row(ui, key_label, |ui| text_field(app, ui, "key", key_label, &mut s.key, hint, true));
    if s.auth == ProviderAuth::AwsSigV4 {
        changed_connection |=
            row(ui, tl!("Session Token"), |ui| text_field(app, ui, "sessionToken", tl!("Session Token"), &mut s.session_token, tl!("Optional"), true));
    }
    let url_hint = if s.format == ProviderFormat::AmazonBedrock { "https://bedrock-runtime.us-east-1.amazonaws.com" } else { "https://api.example.com/v1" };
    changed_connection |= row(ui, tl!("Base URL"), |ui| text_field(app, ui, "baseUrl", tl!("Base URL"), &mut s.base_url, url_hint, false));
    // Model: typed, or chosen from what the service lists
    let fetching = v.discovery.is_some();
    let mut fetch = false;
    row(ui, tl!("Model"), |ui| {
        let edit = egui::TextEdit::singleline(&mut s.model).font(form_font()).desired_width(FIELD_W - 90.0);
        let r = crate::widgets::accessible_name(ui.add(edit), tl!("Model"));
        app.auto.add_response("settings.vod.model", &r, tl!("Model"));
        s.changed |= r.changed();
        fetch = auto_button(app, ui, "model.fetch", if fetching { tl!("Getting List…") } else { tl!("Get List") }, !fetching);
    });
    s.changed |= changed_connection;
    if !v.models.is_empty() {
        let models: Vec<(String, String)> = v
            .models
            .iter()
            .enumerate()
            .map(|(n, m)| (n.to_string(), if m.name.is_empty() || m.name == m.id { m.id.clone() } else { format!("{} · {}", m.name, m.id) }))
            .collect();
        let current = v.models.iter().position(|m| m.id == s.model).map(|n| n.to_string()).unwrap_or_default();
        if let Some(m) = row(ui, tl!("Available Models"), |ui| combo(app, ui, "vod.model.list", tl!("Available Models"), &current, &models, FIELD_W))
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| v.models.get(n))
        {
            s.model.clone_from(&m.id);
            s.changed = true;
        }
    }
    if !v.models_error.is_empty() {
        row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, &v.models_error));
    }
    let mut active = v.active == Some(i);
    let r = row(ui, "", |ui| ui.checkbox(&mut active, RichText::new(tl!("Use this service to analyse recordings")).font(form_font())));
    app.auto.add_response("settings.vod.active", &r, tl!("Use this service to analyse recordings"));
    if r.changed() {
        v.active = active.then_some(i);
    }
    let testing = v.probe.is_some() || v.test_by_list;
    let test = row(ui, "", |ui| {
        let clicked = auto_button(app, ui, "test", tl!("Test Connection"), !testing);
        match (&v.probe_result, testing) {
            (_, true) => status_line(ui, Icon::Clock, t.text_dim, tl!("Testing…")),
            (Some(Ok(())), _) => status_line(ui, Icon::Check, t.text, tl!("Connected")),
            (Some(Err(e)), _) => status_line(ui, Icon::Info, t.danger, &vod_text(e)),
            (None, _) => {}
        }
        clicked
    });
    if changed_connection {
        v.connection_changed();
    }
    let s = &v.services[i];
    if fetch {
        v.models.clear();
        v.models_error.clear();
        match app.session.vod_db().and_then(|db| provider::start_model_discovery(&db, s.id, s.connection())) {
            Ok(task) => v.discovery = Some(task),
            Err(e) => v.models_error = vod_text(&e).into_owned(),
        }
    }
    if test && s.model.trim().is_empty() {
        // no model yet: the model list proves the address and key, and offers the models to pick
        v.probe_result = None;
        v.models.clear();
        v.models_error.clear();
        match app.session.vod_db().and_then(|db| provider::start_model_discovery(&db, s.id, s.connection())) {
            Ok(task) => {
                v.discovery = Some(task);
                v.test_by_list = true;
            }
            Err(e) => v.probe_result = Some(Err(e)),
        }
    } else if test {
        v.probe_result = None;
        match app.session.vod_db().and_then(|db| provider::start_draft_probe(&db, s.id, &s.model, s.connection())) {
            Ok(task) => v.probe = Some(task),
            Err(e) => v.probe_result = Some(Err(e)),
        }
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.0} MB", bytes as f64 / (1u64 << 20) as f64)
}

/// The models folder beside the executable: what a new machine uses by default.
fn default_models_folder() -> Option<String> {
    std::env::current_exe().ok()?.parent().map(|p| p.join("models").display().to_string())
}

/// Run a speech-model command; its error shows under the group.
fn speech_command(app: &mut FilmcraftApp, v: &mut VodDraft, command: &str, params: serde_json::Value) {
    v.speech = None;
    match app.session.execute(command, params) {
        Ok(_) => v.speech_error.clear(),
        Err(e) => v.speech_error = vod_text(&e.to_string()).into_owned(),
    }
}

fn speech_model_rows(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, status: &serde_json::Value, m: &serde_json::Value) {
    let t = app.tokens;
    let id = m["id"].as_str().unwrap_or_default().to_string();
    let size = mb(m["size"].as_u64().unwrap_or(0));
    let job = status["downloading"].as_array().and_then(|l| l.iter().find(|d| d["model"].as_str() == Some(id.as_str()))).and_then(|d| d["job"].as_u64());
    row(ui, tl!("Speech Model"), |ui| {
        ui.label(RichText::new(format!("{} ({size})", m["name"].as_str().unwrap_or_default())).font(form_font()).color(t.text));
    });
    row(ui, "", |ui| {
        if let Some(job) = job {
            use std::sync::atomic::Ordering::Relaxed;
            let (done, total) =
                app.session.jobs.iter().find(|j| j.id == job).map_or((0, 0), |j| (j.progress.done.load(Relaxed), j.progress.total.load(Relaxed)));
            let text = if total > 0 { tlf!("Downloading… {done} of {total}", done = mb(done), total = mb(total)) } else { tl!("Downloading…").to_string() };
            status_line(ui, Icon::Clock, t.text_dim, &text);
            if auto_button(app, ui, &format!("speech.{id}.cancel"), tl!("Cancel"), true) {
                speech_command(app, v, "jobs.cancel", serde_json::json!({"job": job}));
            }
        } else if m["installed"] == true {
            status_line(ui, Icon::Check, t.text, tl!("Installed"));
        } else {
            status_line(ui, Icon::CircleOutline, t.text_dim, tl!("Not installed"));
            // Always clickable: a new machine has no models folder yet, so the first click sets the
            // default one beside the exe before downloading (the folder error stays visible if that
            // fails, e.g. when the exe sits on the system drive).
            if auto_button(app, ui, &format!("speech.{id}.download"), &tlf!("Download ({size})", size = size), true) {
                if status["modelsDir"].is_null()
                    && let Some(dir) = default_models_folder()
                    && let Err(e) = app.session.execute("vod.asr.folder", serde_json::json!({"path": dir}))
                {
                    v.speech_error = vod_text(&e.to_string()).into_owned();
                }
                speech_command(app, v, "vod.asr.download", serde_json::json!({"model": id, "mirror": true}));
            }
        }
    });
}

fn speech(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, v: &mut VodDraft) {
    let t = app.tokens;
    let downloading = v.speech.as_ref().is_some_and(|(_, s)| s["downloading"].as_array().is_some_and(|l| !l.is_empty()));
    let stale = std::time::Duration::from_millis(if downloading { 500 } else { 5000 });
    if v.speech.as_ref().is_none_or(|(at, _)| at.elapsed() > stale) {
        match app.session.execute("vod.asr.status", serde_json::json!({})) {
            Ok(status) => v.speech = Some((std::time::Instant::now(), status)),
            Err(e) => v.speech_error = vod_text(&e.to_string()).into_owned(),
        }
    }
    if downloading {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
    }
    let status = v.speech.as_ref().map(|(_, s)| s.clone()).unwrap_or_default();
    group(ui, &t, tl!("Subtitle Recognition"), |ui| {
        for key in ["mediaAnalysis.defaultLanguage", "mediaAnalysis.languageAutoDetect"] {
            if let Some(f) = settings::field(key) {
                super::draw_field(app, ui, d, &f, None);
            }
        }
        for m in status["models"].as_array().cloned().unwrap_or_default() {
            let id = m["id"].as_str().unwrap_or_default().to_string();
            ui.push_id(id, |ui| speech_model_rows(app, ui, v, &status, &m));
        }
        row(ui, tl!("Model Folder"), |ui| {
            match (status["modelsDir"].as_str(), status["modelsDirError"].as_str()) {
                (Some(dir), _) => {
                    // leave room for the Choose button: a truncated label takes the whole row,
                    // pushing the button past the page and widening every group below
                    let room = (ui.available_width() - 80.0).max(60.0);
                    ui.scope(|ui| {
                        ui.set_max_width(room);
                        ui.add(egui::Label::new(RichText::new(dir).font(form_font()).color(t.text_dim)).truncate().selectable(true));
                    });
                }
                (None, Some(e)) => status_line(ui, Icon::Info, t.danger, &vod_text(e)),
                _ => {}
            }
            // when no folder is set yet, offer a button to use the default location (exe/../models)
            if status["modelsDir"].is_null()
                && status["modelsDirError"].is_string()
                && let Some(default_path) = default_models_folder()
                && auto_button(app, ui, "speech.folder.default", tl!("Use Default Location"), true)
            {
                speech_command(app, v, "vod.asr.folder", serde_json::json!({"path": default_path}));
            }
            if auto_button(app, ui, "speech.folder", tl!("Choose…"), true) {
                app.pick_ui(FileDialog::Folder { at: None }, move |app, paths| {
                    if let Some(path) = paths.into_iter().next()
                        && let Err(e) = app.session.execute("vod.asr.folder", serde_json::json!({"path": path}))
                    {
                        app.ui.status = vod_text(&e.to_string()).into_owned();
                    }
                });
                v.speech = None;
            }
        });
        if !v.speech_error.is_empty() {
            row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, &v.speech_error));
        }
    });
}

fn check_status(check: &Check) -> (Icon, &'static str) {
    match (check.id, check.status) {
        // the folder check reads the folder; it does not try writing to it
        ("projects" | "materials" | "exports", Status::Ready) => (Icon::Check, tl!("Found")),
        (_, Status::Ready) => (Icon::Check, tl!("Ready")),
        (_, Status::Optional) => (Icon::CircleOutline, tl!("Not installed (optional)")),
        (_, Status::Missing) => (Icon::Info, tl!("Needs attention")),
    }
}

fn environment(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, v: &mut VodDraft) {
    let t = app.tokens;
    group(ui, &t, tl!("Environment"), |ui| {
        let checking = v.environment.is_some();
        let mut recheck = false;
        ui.horizontal(|ui| {
            let (text, color) = if checking {
                (tl!("Checking…"), t.text_dim)
            } else if !v.environment_error.is_empty() {
                (v.environment_error.as_str(), t.danger)
            } else if v.checks.iter().any(|c| c.required && c.status != Status::Ready) {
                (tl!("Some items need attention."), t.danger)
            } else {
                (tl!("Everything required is ready."), t.text)
            };
            ui.label(RichText::new(text).font(form_font()).color(color));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                recheck = auto_button(app, ui, "environment.recheck", tl!("Check Again"), !checking);
            });
        });
        // the speech model is under Subtitle Recognition above
        for &(id, label) in ROWS {
            let check = v.checks.iter().find(|c| c.id == id).cloned();
            ui.push_id(id, |ui| check_row(app, ui, d, v, id, label, check.as_ref()));
        }
        if recheck {
            v.checks.clear();
            v.expanded = None;
            v.check_environment(app);
        }
    });
}

fn check_row(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, v: &mut VodDraft, id: &'static str, label: &str, check: Option<&Check>) {
    let t = app.tokens;
    let open = v.expanded == Some(id) && check.is_some();
    let label = vod_text(label);
    let (icon, status) = check.map_or((Icon::Clock, tl!("Checking…")), check_status);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), FORM_ROW_HEIGHT), if check.is_some() { Sense::click() } else { Sense::hover() });
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, check.is_some(), format!("{label} · {status}")));
    if r.ctx.has_accesskit_node(r.id) {
        r.ctx.accesskit_node_builder(r.id, |node| node.set_expanded(open));
    }
    app.auto.add_response(&format!("settings.vod.environment.{id}"), &r, &format!("{label} · {status}"));
    if r.clicked() {
        v.expanded = if open { None } else { Some(id) };
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        if r.hovered() && check.is_some() {
            p.rect_filled(rect, t.radius_sm, t.hover);
        }
        if r.has_focus() {
            p.rect_stroke(rect, t.radius_sm, egui::Stroke::new(1.0, t.focus), egui::StrokeKind::Inside);
        }
        let y = rect.center().y;
        let chevron = egui::Rect::from_center_size(egui::pos2(rect.left() + 10.0, y), vec2(10.0, 10.0));
        if check.is_some() {
            icons::paint(p, chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.text_dim);
        }
        p.text(egui::pos2(rect.left() + 22.0, y), egui::Align2::LEFT_CENTER, label.as_ref(), form_font(), t.text);
        let attention = check.is_some_and(|c| c.status == Status::Missing);
        let color = if attention { t.danger } else { t.text_dim };
        let shown = p.text(egui::pos2(rect.right() - 8.0, y), egui::Align2::RIGHT_CENTER, status, form_font(), color);
        icons::paint(p, egui::Rect::from_center_size(egui::pos2(shown.left() - 12.0, y), vec2(12.0, 12.0)), icon, color);
    }
    let Some(check) = check.filter(|_| open) else { return };
    let mut lines = Vec::new();
    if let Some(path) = &check.path {
        lines.push(tlf!("Location: {path}", path));
    }
    lines.push(vod_text(&check.detail).into_owned());
    if check.status != Status::Ready && !check.repair.is_empty() {
        lines.push(vod_text(&check.repair).into_owned());
    }
    ui.indent(id, |ui| {
        for line in &lines {
            ui.add(egui::Label::new(RichText::new(line).font(form_font()).color(t.text_dim)).wrap().selectable(true));
        }
        ui.horizontal(|ui| {
            if auto_button(app, ui, &format!("environment.{id}.copy"), tl!("Copy Details"), true) {
                ui.ctx().copy_text(format!("{label} · {status}\n{}", lines.join("\n")));
            }
            if check.status == Status::Missing
                && auto_button(app, ui, &format!("environment.{id}.create"), tl!("Create Folder"), true)
                && let Some(path) = &check.path
            {
                let _ = std::fs::create_dir_all(path);
                v.checks.clear();
                v.expanded = None;
                v.check_environment(app);
            }
            if matches!(id, "projects" | "materials" | "exports") && auto_button(app, ui, &format!("environment.{id}.folders"), tl!("Default Folders…"), true)
            {
                d.page = "folders".into();
            }
        });
    });
}
