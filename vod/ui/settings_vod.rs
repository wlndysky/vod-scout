//! Settings ▸ Recording Review: AI services, subtitle recognition, group recognition and
//! environment checks, in the shared settings form layout.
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
//! `service.remove`, `service.details`, `service.error`, `name`, `protocol`, `baseUrl`, `auth`,
//! `region`, `accessKeyId`, `key`, `sessionToken`, `model`, `model.fetch`, `model.list` (items
//! `model.list.<n>`), `active`, `test`, `speech.download`, `speech.cancel`, `environment.<check>`,
//! `environment.<check>.copy`, `environment.<check>.create`, `environment.<check>.folders`, `environment.recheck`.

use egui::{Align, Layout, RichText, Sense, Ui, vec2};
use filmcraft_engine::environment::{Check, EnvironmentRequest, ROWS, Status};
use filmcraft_engine::vod_profiles::{ProviderAuth, ProviderFormat};
use filmcraft_engine::vod_provider::{self as provider, Connection, DiscoveredModel, ModelDiscoveryTask, ProbeTask, ProviderCredential};

use super::{SettingsDraft, get, put};
use crate::FilmcraftApp;
use crate::i18n::vod_text;
use crate::panels::vod::style::{self as icons, Icon, Palette};
use craft::host::PickRequest;
use craft::ui::buttons::Button;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, Sizing};
use craft::ui::pickers::Select;
use std::borrow::Cow;
use std::time::{Duration, Instant};

#[path = "settings_group.rs"]
mod settings_group;

const FORM_ROW_HEIGHT: f32 = 24.6;
const LABEL_W: f32 = 250.0;
const FIELD_W: f32 = 300.0;

fn form_font() -> egui::FontId {
    Palette::ui(12.5)
}

fn label_width(width: f32) -> f32 {
    LABEL_W.min(width * 0.45)
}

fn field_label(ui: &mut Ui, label: &str) {
    ui.allocate_ui_with_layout(vec2(label_width(ui.available_width()), FORM_ROW_HEIGHT), Layout::right_to_left(Align::Center), |ui| {
        if !label.is_empty() {
            ui.add(egui::Label::new(RichText::new(format!("{label}:")).font(form_font())).wrap());
        }
    });
}

fn group_box(ui: &mut Ui, palette: &Palette, title: &str, body: impl FnOnce(&mut Ui)) {
    ui.add_space(10.0);
    let response = egui::Frame::new()
        .stroke(egui::Stroke::new(1.0, palette.separator))
        .corner_radius(4)
        .inner_margin(egui::Margin { left: 14, right: 14, top: 16, bottom: 10 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 5.0;
            body(ui);
        })
        .response;
    let title = ui.painter().layout_no_wrap(title.to_owned(), Palette::ui(12.0), palette.text_dim);
    let pos = response.rect.left_top() + vec2(12.0, -title.size().y / 2.0);
    ui.painter().rect_filled(egui::Rect::from_min_size(pos - vec2(4.0, 0.0), title.size() + vec2(8.0, 0.0)), 0.0, palette.panel_bg);
    ui.painter().galley(pos, title, palette.text_dim);
}

fn combo(_app: &mut FilmcraftApp, ui: &mut Ui, key: &str, label: &str, current: &str, options: &[(String, String)], width: f32) -> Option<String> {
    let entries: Vec<_> = options.iter().map(|(value, text)| Entry::new(value.clone(), text.clone()).full_key(format!("settings.{key}.{value}"))).collect();
    let shown = ui.allocate_ui(vec2(width.min(ui.available_width()), FORM_ROW_HEIGHT), |ui| {
        Select::new(label.to_owned(), Bind::given(current.to_owned()), &entries).sizing(Sizing::FillWidth).automation_key(format!("settings.{key}")).show(ui)
    });
    shown.inner.value().cloned()
}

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
    details_open: bool,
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

    /// A new service with no entered text can be dismissed without reporting missing fields.
    fn is_blank(&self) -> bool {
        self.id.is_none()
            && self.name.trim().is_empty()
            && self.model.trim().is_empty()
            && self.base_url.trim().is_empty()
            && self.region.is_empty()
            && self.credential().is_none()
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
    initial_active: Option<usize>,
    auto_activate: bool,
    save_error: Option<(usize, String)>,
    reveal_save_error: bool,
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
    speech_folder_pick: Option<std::sync::mpsc::Receiver<filmcraft_engine::Result<serde_json::Value>>>,
    refresh_speech: bool,
    speech_status_error: String,
    speech_open: bool,
    services_open: bool,
    group: settings_group::GroupDraft,
    folders_open: bool,
    first_folder_result: bool,
    folder_open: [bool; 3],
    folder_errors: [String; 3],
    folder_pick: Option<(usize, std::sync::mpsc::Receiver<String>)>,
    environment_paths: Option<[String; 3]>,
    environment: Option<std::sync::mpsc::Receiver<Vec<Check>>>,
    checks: Vec<Check>,
    environment_error: String,
}

impl VodDraft {
    fn load(&mut self, app: &FilmcraftApp) {
        self.connection_changed();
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
        self.initial_active = self.active;
        self.auto_activate = saved.is_empty();
        self.selected = self.active.or((!self.services.is_empty()).then_some(0));
        self.loaded = true;
    }

    /// Forget what was learned about the previous connection; a reply still on its way is dropped
    /// with its task.
    fn connection_changed(&mut self) {
        self.discovery = None;
        self.models.clear();
        self.models_error.clear();
        self.model_changed();
    }

    fn model_changed(&mut self) {
        self.test_by_list = false;
        self.probe = None;
        self.probe_result = None;
    }

    fn update_folder_paths(&mut self, app: &FilmcraftApp, d: &mut SettingsDraft) {
        if let Some((index, receiver)) = &self.folder_pick {
            match receiver.try_recv() {
                Ok(path) => {
                    d.values["folders"][ROWS[*index].0] = path.into();
                    self.folder_pick = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.folder_pick = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let paths = std::array::from_fn(|i| d.values["folders"][ROWS[i].0].as_str().unwrap_or_default().trim());
        if self.environment_paths.as_ref().is_none_or(|previous| previous.each_ref().map(String::as_str) != paths) {
            for (index, path) in paths.iter().enumerate() {
                if self.environment_paths.as_ref().is_none_or(|previous| previous[index] != *path) {
                    self.folder_errors[index].clear();
                }
            }
            // A response for a previous path must never be shown against an edited path.
            self.checks.clear();
            self.environment_paths = Some(paths.map(str::to_owned));
            self.check_environment(app);
        }
    }

    fn check_environment(&mut self, app: &FilmcraftApp) {
        self.environment_error.clear();
        let Some(paths) = self.environment_paths.as_ref() else {
            self.environment_error = tl!("Cannot start the folder check.").into();
            return;
        };
        let request = EnvironmentRequest::from_draft(&app.session, paths.each_ref().map(String::as_str));
        let (sender, receiver) = std::sync::mpsc::channel();
        self.environment = match std::thread::Builder::new().name("vod-environment-check".into()).spawn(move || {
            let _ = sender.send(request.inspect());
        }) {
            Ok(_) => Some(receiver),
            Err(_) => {
                self.environment_error = tl!("Cannot start the folder check.").into();
                None
            }
        };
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
                    if !self.first_folder_result {
                        self.first_folder_result = true;
                        if let Some(index) = checks.iter().position(|c| c.required && c.status != Status::Ready) {
                            self.folders_open = true;
                            self.folder_open[index] = true;
                        }
                    }
                    for (check, error) in checks.iter().zip(&mut self.folder_errors) {
                        if check.status == Status::Ready {
                            error.clear();
                        }
                    }
                    self.checks = checks;
                    self.environment = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.environment_error = tl!("The folder check stopped unexpectedly. Check Folders to try again.").into();
                    self.environment = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.probe.is_some() || self.discovery.is_some() || self.environment.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn select(&mut self, selected: Option<usize>) {
        if self.selected != selected {
            self.selected = selected;
            self.connection_changed();
        }
    }

    fn add(&mut self) {
        self.services.push(Service { changed: true, details_open: true, ..Default::default() });
        let i = self.services.len() - 1;
        self.select(Some(i));
    }

    fn active_index(&self) -> Option<usize> {
        if self.auto_activate { self.services.iter().position(|service| !service.removed && !service.is_blank()) } else { self.active }
    }

    fn remove(&mut self, i: usize) {
        self.services[i].removed = true;
        if self.active == Some(i) {
            self.active = None;
        }
        if self.save_error.as_ref().is_some_and(|(index, _)| *index == i) {
            self.save_error = None;
            self.reveal_save_error = false;
        }
        let next = (i + 1..self.services.len()).chain((0..i).rev()).find(|&j| !self.services[j].removed);
        self.select(next);
    }
}

/// The page state kept in [`SettingsDraft`]: shared (not copied) by the draft's clones, so a
/// cancelled drag restoring an earlier draft keeps running tests and downloads.
#[derive(Clone, Default)]
pub struct VodSlot(std::sync::Arc<std::sync::Mutex<VodDraft>>);

impl VodSlot {
    pub(super) fn changed(&self) -> bool {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).changed()
    }
}

impl VodDraft {
    fn changed(&self) -> bool {
        self.group.changed()
            || self.loaded
                && (self.active_index() != self.initial_active
                    || self.services.iter().any(|s| if s.removed { s.id.is_some() } else { s.changed && !s.is_blank() }))
    }
}

impl std::fmt::Debug for VodSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VodSlot")
    }
}

/// The Environment Check menu opens this page at the first group.
pub(super) fn draw(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    use craft::ui::contract::ShowContainer as _;
    use craft::ui::layout_components::Row;
    // Let Craft propose the full column width even before the first real layout. HostStyle
    // measures the egui form by its real extent without replaying input or shrinking centred rows.
    let id = ui.make_persistent_id("vod-environment-form");
    // HostStyle has no size on first use. Include the actual height in the row's measure
    // key so a cached zero-height first pass cannot leave the page invisible until a click.
    let height = ui.data(|data| data.get_temp::<f32>(id)).unwrap_or_default();
    Row::new().id_salt("vod-environment").sizing(Sizing::FillWidth).least_height(craft::ui::contract::LeastHeight::Points(height)).show(ui, |ui, _| {
        craft::ui::primitives::HostStyle::of(ui).show(ui, id, |ui| {
            let form = ui.vertical(|ui| environment_form(app, ui, d));
            let actual = form.response.rect.height();
            if (actual - height).abs() > 0.5 / ui.ctx().pixels_per_point() {
                ui.data_mut(|data| data.insert_temp(id, actual));
                ui.ctx().request_discard("VOD preferences content height changed");
            }
        });
    });
}

fn environment_form(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    let slot = d.vod.0.clone();
    let mut v = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !v.loaded {
        v.load(app);
    }
    v.update_folder_paths(app, d);
    v.poll(ui.ctx());
    update_speech(app, ui, &mut v);
    v.group.update(app, ui.ctx());
    let reveal_group = crate::panels::vod::group::take_reveal();
    let reveal_speech = crate::panels::vod::group::take_speech_reveal();
    if reveal_group && reveal_speech {
        v.group.reveal();
    }
    v.speech_open |= reveal_speech;
    if v.reveal_save_error {
        v.services_open = true;
    }
    let speech = v.speech.take();
    let status = speech.as_ref().map_or(&serde_json::Value::Null, |(_, status)| status);
    let t = Palette::of(ui);
    group_box(ui, &t, tl!("Environment Check"), |ui| {
        ui.push_id("speech", |ui| speech_section(app, ui, d, &mut v, status, reveal_speech));
        ui.separator();
        ui.push_id("speakers", |ui| settings_group::show(app, ui, &mut v.group, speech_ready(status), reveal_group && !reveal_speech));
        ui.separator();
        ui.push_id("services", |ui| service_section(app, ui, &mut v));
        ui.separator();
        ui.push_id("folders", |ui| folders_section(app, ui, &mut v));
    });
    v.speech = speech;
}

/// Validate the whole VOD draft, then commit it to the work database in one transaction.
pub(super) fn apply(app: &mut FilmcraftApp, d: &SettingsDraft) -> Result<bool, String> {
    let mut v = d.vod.0.lock().unwrap_or_else(|e| e.into_inner());
    if !v.changed() {
        return Ok(false);
    }
    let store_error =
        |error: String| tlf!("Could not save recording preferences. Changes from this attempt were not applied: {detail}", detail = vod_text(&error));
    let db = app.session.vod_db().map_err(store_error)?;
    v.save_error = None;
    v.reveal_save_error = false;
    let active = v.active_index();
    let activate = active != v.initial_active;
    let mut edits = Vec::new();
    let mut removals = Vec::new();
    let mut edited_active = None;
    for i in 0..v.services.len() {
        let s = &v.services[i];
        if s.removed {
            removals.extend(s.id);
            continue;
        }
        let selected = active == Some(i);
        if s.is_blank() {
            if selected {
                let error = tl!("Complete this service before using it to analyse recordings.");
                return Err(service_save_error(&mut v, i, error));
            }
            continue;
        }
        if s.changed || selected && activate {
            let edit = match provider::prepare_profile(&db, s.id, &s.name, &s.model, s.connection()) {
                Ok(edit) => edit,
                Err(error) => return Err(service_save_error(&mut v, i, &vod_text(&error))),
            };
            if s.changed {
                if selected {
                    edited_active = Some(edits.len());
                }
                edits.push(edit);
            }
        }
    }
    let saved_active = active.and_then(|i| v.services[i].id);
    let activation = |ids: &[i64]| activate.then(|| edited_active.map(|index| ids[index]).or(saved_active));
    let device = v.group.device_to_save(app)?;
    provider::save_preferences(&db, &edits, &removals, activation, device).map_err(store_error)?;
    v.group.device_saved();
    // A native preferences write can still fail. Reload the committed rows before another OK.
    v.loaded = false;
    Ok(true)
}

fn service_save_error(v: &mut VodDraft, i: usize, error: &str) -> String {
    let message = tlf!("{service}: {error}", service = v.services[i].title(), error);
    v.select(Some(i));
    v.services[i].details_open = true;
    v.save_error = Some((i, message.clone()));
    v.reveal_save_error = true;
    message
}

fn auto_button(_app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str, enabled: bool) -> bool {
    Button::new(label.to_owned()).enabled(enabled).automation_key(format!("settings.vod.{id}")).show(ui).response.clicked()
}

fn icon_button(_app: &mut FilmcraftApp, ui: &mut Ui, id: &str, icon: Icon, tip: &str) -> bool {
    icons::icon_button(ui, icon, false, tip, format!("settings.vod.{id}")).clicked()
}

/// What a text field holds.
#[derive(Clone, Copy, PartialEq)]
enum Field {
    /// Free text, spaces allowed.
    Text,
    /// A URL, region or ID: never contains whitespace.
    Token,
    /// A key or token: never contains whitespace, shown masked.
    Secret,
}

/// Pasting into a single-line field turns line breaks into spaces; keys, URLs and model ids
/// never contain whitespace, so it all goes.
fn drop_whitespace(value: &mut String) {
    value.retain(|c| !c.is_whitespace());
}

/// A named click activates the editor, just as a pointer click inside the field does.
fn register_text_field(app: &mut FilmcraftApp, id: &str, label: &str, response: &egui::Response) {
    app.auto.add_response(&format!("settings.vod.{id}"), response, label);
    if response.clicked() {
        response.request_focus();
    }
}

/// A single-line field; returns whether it changed.
fn text_field(app: &mut FilmcraftApp, ui: &mut Ui, id: &str, label: &str, value: &mut String, hint: &str, field: Field) -> bool {
    let edit = egui::TextEdit::singleline(value).password(field == Field::Secret).hint_text(hint).font(form_font()).desired_width(FIELD_W);
    let r = ui.add_sized(vec2(FIELD_W.min(ui.available_width()), FORM_ROW_HEIGHT), edit);
    register_text_field(app, id, label, &r);
    if r.changed() && field != Field::Text {
        drop_whitespace(value);
    }
    r.changed()
}

/// A labelled row in the dialog's label column.
fn row<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.horizontal(|ui| {
        field_label(ui, label);
        ui.horizontal_wrapped(add).inner
    })
    .inner
}

fn status_line(ui: &mut Ui, icon: Icon, color: egui::Color32, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    icons::paint(ui, rect, icon, color);
    ui.add(egui::Label::new(RichText::new(text).font(form_font()).color(color)).wrap());
}

/// Draw the shared summary row. The disclosure target excludes the action column.
fn fold_row(
    app: &mut FilmcraftApp,
    ui: &mut Ui,
    key: &str,
    title: &str,
    (icon, status, color): (Option<Icon>, &str, egui::Color32),
    open: &mut bool,
    actions: impl FnOnce(&mut FilmcraftApp, &mut Ui) -> bool,
) -> egui::Response {
    let t = Palette::of(ui);
    let wide = ui.available_width() >= 455.0;
    let body = |app: &mut FilmcraftApp, ui: &mut Ui, open: &mut bool| {
        let fill = ui.painter().add(egui::Shape::Noop);
        let response = ui
            .scope(|ui| {
                let heading = |ui: &mut Ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(12.0, 14.0), Sense::hover());
                        icons::paint(ui, rect, if *open { Icon::ChevronDown } else { Icon::ChevronRight }, t.text_dim);
                        ui.add(egui::Label::new(RichText::new(title).font(form_font()).color(t.text)).wrap());
                    });
                };
                let summary = |ui: &mut Ui| {
                    ui.horizontal(|ui| {
                        if let Some(icon) = icon {
                            status_line(ui, icon, color, status);
                        } else {
                            ui.add(egui::Label::new(RichText::new(status).font(form_font()).color(color)).wrap());
                        }
                    });
                };
                if wide {
                    ui.horizontal(|ui| {
                        let status_width = ui.available_width() - 135.0 - ui.spacing().item_spacing.x;
                        ui.allocate_ui(vec2(135.0, FORM_ROW_HEIGHT), |ui| {
                            ui.set_width(135.0);
                            heading(ui);
                        });
                        ui.allocate_ui(vec2(status_width, FORM_ROW_HEIGHT), |ui| {
                            ui.set_width(status_width);
                            summary(ui);
                        });
                    });
                } else {
                    heading(ui);
                    ui.indent((key, "summary"), summary);
                }
            })
            .response;
        let response = ui.interact(response.rect, ui.make_persistent_id((key, "disclosure")), Sense::click());
        let label = format!("{title} · {status}");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        if response.ctx.has_accesskit_node(response.id) {
            response.ctx.accesskit_node_builder(response.id, |node| node.set_expanded(*open));
        }
        app.auto.add_response(&format!("settings.vod.{key}"), &response, &label);
        if response.hovered() {
            ui.painter().set(fill, egui::Shape::rect_filled(response.rect, 3.0, t.hover));
        }
        if response.has_focus() {
            ui.painter().rect_stroke(response.rect, 3.0, egui::Stroke::new(1.0, t.focus), egui::StrokeKind::Inside);
        }
        *open ^= response.clicked();
        response
    };
    if wide {
        ui.horizontal_top(|ui| {
            let width = ui.available_width() - 138.0 - ui.spacing().item_spacing.x;
            let response = ui.allocate_ui(vec2(width, FORM_ROW_HEIGHT), |ui| body(app, ui, open)).inner;
            *open |= ui.horizontal_wrapped(|ui| actions(app, ui)).inner;
            response
        })
        .inner
    } else {
        let response = body(app, ui, open);
        *open |= ui.indent((key, "actions"), |ui| ui.horizontal_wrapped(|ui| actions(app, ui)).inner).inner;
        response
    }
}

fn settings_note(ui: &mut Ui, t: &Palette, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(form_font()).color(t.text_dim)).wrap());
}

fn service_section(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft) {
    let t = Palette::of(ui);
    let selected = v.selected.map(|i| v.services[i].title());
    let status = selected.as_deref().unwrap_or(tl!("Not configured"));
    let mut add = false;
    fold_row(app, ui, "services", tl!("AI Services (Optional)"), (None, status, t.text_dim), &mut v.services_open, |app, ui| {
        if selected.is_none() {
            add = auto_button(app, ui, "service.add", tl!("Add Service"), true);
            add
        } else {
            auto_button(app, ui, "services.settings", tl!("Settings"), true)
        }
    });
    if add {
        v.add();
    }
    if v.services_open {
        ui.indent("service-settings", |ui| services(app, ui, v, selected.is_some() && !add));
    }
}

fn services(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, show_add: bool) {
    let t = Palette::of(ui);
    if v.selected.is_none() {
        if !v.models_error.is_empty() {
            row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, &v.models_error));
        }
        return;
    }
    {
        let (mut add, mut remove) = (false, false);
        row(ui, tl!("Service"), |ui| {
            let current = v.selected.map(|i| i.to_string()).unwrap_or_default();
            let active = v.active_index();
            let opts: Vec<(String, String)> = v
                .services
                .iter()
                .enumerate()
                .filter(|(_, s)| !s.removed)
                .map(|(i, s)| {
                    let label = if active == Some(i) { tlf!("{name} (in use)", name = s.title()) } else { s.title() };
                    (i.to_string(), label)
                })
                .collect();
            if let Some(i) = combo(app, ui, "vod.service", tl!("Service"), &current, &opts, FIELD_W - 60.0).and_then(|x| x.parse().ok()) {
                v.select(Some(i));
            }
            add = show_add && icon_button(app, ui, "service.add", Icon::Plus, tl!("Add Service"));
            remove = icon_button(app, ui, "service.remove", Icon::Trash, tl!("Remove Service"));
        });
        if add {
            v.add();
        } else if remove && let Some(i) = v.selected {
            v.remove(i);
        }
        if let Some(i) = v.selected {
            let s = &mut v.services[i];
            row(ui, "", |ui| {
                let label = if s.details_open { tl!("Hide Service Details") } else { tl!("Edit Service") };
                if auto_button(app, ui, "service.details", label, true) {
                    s.details_open = !s.details_open;
                }
                if !s.details_open {
                    let model = if s.model.is_empty() { tl!("No model selected") } else { &s.model };
                    ui.add(egui::Label::new(RichText::new(model).font(form_font()).color(t.text_dim)).truncate()).on_hover_text(model);
                }
            });
            if let Some((_, error)) = v.save_error.as_ref().filter(|(index, _)| *index == i) {
                let response = row(ui, "", |ui| ui.scope(|ui| status_line(ui, Icon::Info, t.danger, error)).response);
                app.auto.add_response("settings.vod.service.error", &response, error);
                if std::mem::take(&mut v.reveal_save_error) {
                    response.scroll_to_me(Some(Align::Center));
                }
            }
            if v.services[i].details_open {
                ui.push_id(i, |ui| service_rows(app, ui, v, i));
            }
        }
    }
}

fn service_rows(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, i: usize) {
    let t = Palette::of(ui);
    let mut changed_connection = false;
    let s = &mut v.services[i];
    s.changed |= row(ui, tl!("Name"), |ui| text_field(app, ui, "name", tl!("Name"), &mut s.name, tl!("e.g. DeepSeek"), Field::Text));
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
        changed_connection |= row(ui, tl!("AWS Region"), |ui| text_field(app, ui, "region", tl!("AWS Region"), &mut s.region, "us-east-1", Field::Token));
        changed_connection |=
            row(ui, tl!("Access Key ID"), |ui| text_field(app, ui, "accessKeyId", tl!("Access Key ID"), &mut s.access_key_id, "", Field::Secret));
    }
    let key_label = match s.auth {
        ProviderAuth::AwsSigV4 => tl!("Secret Access Key"),
        ProviderAuth::BearerToken => tl!("Bearer Token"),
        ProviderAuth::ApiKey => tl!("API Key"),
    };
    let hint = if s.has_key { tl!("Saved · leave empty to keep it") } else { "" };
    changed_connection |= row(ui, key_label, |ui| text_field(app, ui, "key", key_label, &mut s.key, hint, Field::Secret));
    if s.auth == ProviderAuth::AwsSigV4 {
        changed_connection |=
            row(ui, tl!("Session Token"), |ui| text_field(app, ui, "sessionToken", tl!("Session Token"), &mut s.session_token, tl!("Optional"), Field::Secret));
    }
    let url_hint = if s.format == ProviderFormat::AmazonBedrock { "https://bedrock-runtime.us-east-1.amazonaws.com" } else { "https://api.example.com/v1" };
    changed_connection |= row(ui, tl!("Base URL"), |ui| text_field(app, ui, "baseUrl", tl!("Base URL"), &mut s.base_url, url_hint, Field::Token));
    s.changed |= changed_connection;
    if changed_connection {
        v.connection_changed();
    }
    let s = &mut v.services[i];
    // Model: typed, or chosen from what the service lists
    let fetching = v.discovery.is_some();
    let mut fetch = false;
    let mut model_changed = row(ui, tl!("Model"), |ui| {
        let edit = egui::TextEdit::singleline(&mut s.model).font(form_font()).desired_width(FIELD_W - 90.0);
        let r = ui.add(edit);
        register_text_field(app, "model", tl!("Model"), &r);
        if r.changed() {
            drop_whitespace(&mut s.model);
            s.changed = true;
        }
        fetch = auto_button(app, ui, "model.fetch", if fetching { tl!("Getting List…") } else { tl!("Get List") }, !fetching);
        r.changed()
    });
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
            && s.model != m.id
        {
            s.model.clone_from(&m.id);
            s.changed = true;
            model_changed = true;
        }
    }
    if model_changed {
        v.model_changed();
    }
    if !v.models_error.is_empty() {
        row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, &v.models_error));
    }
    let mut active = v.active_index() == Some(i);
    let can_activate = active || !v.services[i].is_blank();
    let label = tl!("Use this service to analyse recordings");
    let r = row(ui, "", |ui| {
        ui.add_enabled(can_activate, egui::Checkbox::new(&mut active, RichText::new(label).font(form_font())))
            .on_disabled_hover_text(tl!("Complete this service before using it to analyse recordings."))
    });
    app.auto.add_response("settings.vod.active", &r, label);
    if r.changed() {
        v.auto_activate = false;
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
        if v.discovery.is_some() {
            v.test_by_list = true;
            return;
        }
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
    v.refresh_speech = true;
    match app.session.execute(command, params) {
        Ok(_) => v.speech_error.clear(),
        Err(e) => v.speech_error = vod_text(&e.to_string()).into_owned(),
    }
}

fn speech_language(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft) {
    use filmcraft_engine::settings::{Kind, Row, VOD_SPEECH};
    // Both pages edit the same preference fields, with the same option list and automation keys.
    for field in VOD_SPEECH.iter().rev().filter_map(|row| match row {
        Row::Field(field) => Some(field),
        _ => None,
    }) {
        let label = crate::i18n::t(field.label);
        let current = get(&d.values, field.key);
        match field.kind {
            Kind::Choice(options) => {
                let entries = options.iter().map(|&(id, text)| (id.to_owned(), crate::i18n::tr_ctx("speech-language", text).to_owned())).collect::<Vec<_>>();
                if let Some(value) = row(ui, label, |ui| combo(app, ui, field.key, label, current.as_str().unwrap_or_default(), &entries, FIELD_W)) {
                    put(&mut d.values, field.key, value.into());
                }
            }
            Kind::Bool => {
                let mut value = current.as_bool().unwrap_or(true);
                let response = row(ui, "", |ui| ui.checkbox(&mut value, RichText::new(label).font(form_font())));
                app.auto.add_response(&format!("settings.{}", field.key), &response, label);
                if response.changed() {
                    put(&mut d.values, field.key, value.into());
                }
            }
            _ => {}
        }
    }
}

fn update_speech(app: &mut FilmcraftApp, ui: &Ui, v: &mut VodDraft) {
    if let Some(pick) = &v.speech_folder_pick {
        match pick.try_recv() {
            Ok(result) => {
                v.speech_folder_pick = None;
                v.refresh_speech = true;
                v.speech_error = result.err().map_or_else(String::new, |error| vod_text(&error.to_string()).into_owned());
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => v.speech_folder_pick = None,
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    let was_downloading = v.speech.as_ref().is_some_and(|(_, status)| speech_downloading(status));
    let stale = Duration::from_millis(if was_downloading { 500 } else { 5000 });
    if std::mem::take(&mut v.refresh_speech) || v.speech.as_ref().is_none_or(|(at, _)| at.elapsed() >= stale) {
        let status = match app.session.execute("vod.asr.status", serde_json::json!({})) {
            Ok(status) => {
                v.speech_status_error.clear();
                status
            }
            Err(e) => {
                v.speech_status_error = vod_text(&e.to_string()).into_owned();
                serde_json::Value::Null
            }
        };
        v.speech = Some((Instant::now(), status));
    }
    let interval = if v.speech.as_ref().is_some_and(|(_, status)| speech_downloading(status)) { Duration::from_millis(500) } else { Duration::from_secs(5) };
    if let Some((updated, _)) = &v.speech {
        ui.ctx().request_repaint_after(interval.saturating_sub(updated.elapsed()));
    }
}

fn selected_speech_model(status: &serde_json::Value) -> Option<&serde_json::Value> {
    status["models"].as_array()?.iter().find(|m| m["id"] == status["selected"])
}

fn speech_ready(status: &serde_json::Value) -> bool {
    selected_speech_model(status).is_some_and(|m| m["installed"] == true)
}

fn speech_job(status: &serde_json::Value, id: &str) -> Option<u64> {
    status["downloading"].as_array()?.iter().find(|d| d["model"].as_str() == Some(id))?["job"].as_u64()
}

fn speech_download_status(app: &FilmcraftApp, job: u64) -> (Cow<'static, str>, bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let (done, total, cancelling) = app
        .session
        .jobs
        .iter()
        .find(|j| j.id == job)
        .map_or((0, 0, false), |j| (j.progress.done.load(Relaxed), j.progress.total.load(Relaxed), j.progress.cancel.load(Relaxed)));
    let text = if cancelling {
        tl!("Cancelling…").into()
    } else if total > 0 {
        tlf!("Downloading… {done} of {total}", done = mb(done), total = mb(total)).into()
    } else {
        tl!("Downloading…").into()
    };
    (text, cancelling)
}

fn speech_model_action(
    app: &mut FilmcraftApp,
    ui: &mut Ui,
    status: &serde_json::Value,
    model: &serde_json::Value,
) -> Option<(&'static str, serde_json::Value)> {
    let id = model["id"].as_str().unwrap_or_default();
    if let Some(job) = speech_job(status, id) {
        let cancelling = app.session.jobs.iter().find(|j| j.id == job).is_some_and(|j| j.progress.cancel.load(std::sync::atomic::Ordering::Relaxed));
        if auto_button(app, ui, &format!("speech.{id}.cancel"), tl!("Cancel"), !cancelling) {
            return Some(("jobs.cancel", serde_json::json!({"job": job})));
        }
    } else if model["installed"] != true && status["modelsDir"].is_string() {
        let size = mb(model["size"].as_u64().unwrap_or_default());
        if auto_button(app, ui, &format!("speech.{id}.download"), &tlf!("Download ({size})", size = size), true) {
            return Some(("vod.asr.download", serde_json::json!({"model": id, "mirror": true})));
        }
    }
    None
}

fn speech_section(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, v: &mut VodDraft, status: &serde_json::Value, reveal: bool) {
    let t = Palette::of(ui);
    let model = selected_speech_model(status);
    let job = model.and_then(|m| m["id"].as_str()).and_then(|id| speech_job(status, id));
    let has_error = !v.speech_error.is_empty()
        || !v.speech_status_error.is_empty()
        || status["modelsDirError"].is_string()
        || model.and_then(|m| m["id"].as_str()).is_some_and(|id| status["downloadErrors"][id].is_string());
    let (icon, summary, color): (_, Cow<'_, str>, _) = if let Some(job) = job {
        (Some(Icon::Clock), speech_download_status(app, job).0, t.text_dim)
    } else if speech_ready(status) {
        (None, tl!("Can generate subtitles from audio").into(), t.text)
    } else if status.is_null() {
        (Some(Icon::Info), tl!("Cannot check local transcription").into(), t.danger)
    } else if status["modelsDir"].is_null() {
        (Some(Icon::Info), tl!("Choose a model folder first").into(), t.danger)
    } else {
        (None, tl!("Not installed").into(), t.text_dim)
    };
    let mut command = None;
    let response = fold_row(app, ui, "speech", tl!("Local Transcription"), (icon, &summary, color), &mut v.speech_open, |app, ui| {
        if let Some(model) = model {
            command = speech_model_action(app, ui, status, model);
        }
        if has_error || job.is_none() && (speech_ready(status) || status["modelsDir"].is_null()) {
            let label = if has_error { tl!("View Details") } else { tl!("Settings") };
            return auto_button(app, ui, "speech.settings", label, true);
        }
        false
    });
    if let Some((command, params)) = command {
        speech_command(app, v, command, params);
    }
    if reveal {
        response.scroll_to_me(Some(Align::TOP));
    }
    if v.speech_open {
        ui.indent("speech-settings", |ui| speech_controls(app, ui, d, v, status));
    }
    if v.refresh_speech {
        ui.ctx().request_repaint();
    }
}

fn speech_controls(app: &mut FilmcraftApp, ui: &mut Ui, d: &mut SettingsDraft, v: &mut VodDraft, status: &serde_json::Value) {
    let t = Palette::of(ui);
    let can_choose = !speech_downloading(status) && !app.pending_pick();
    speech_language(app, ui, d);
    for m in status["models"].as_array().into_iter().flatten() {
        let id = m["id"].as_str().unwrap_or_default();
        let size = mb(m["size"].as_u64().unwrap_or_default());
        row(ui, tl!("Speech Model"), |ui| {
            ui.add(egui::Label::new(RichText::new(format!("{} ({size})", m["name"].as_str().unwrap_or_default())).font(form_font()).color(t.text)).wrap());
            if m["id"] != status["selected"] {
                if let Some(job) = speech_job(status, id) {
                    status_line(ui, Icon::Clock, t.text_dim, &speech_download_status(app, job).0);
                } else {
                    let label = if m["installed"] == true { tl!("Installed") } else { tl!("Not installed") };
                    settings_note(ui, &t, label);
                }
                if let Some((command, params)) = speech_model_action(app, ui, status, m) {
                    speech_command(app, v, command, params);
                }
            }
        });
        if let Some(error) = status["downloadErrors"][id].as_str() {
            row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, &tlf!("Speech model download failed: {error}", error = vod_text(error))));
        }
    }
    row(ui, tl!("Model Folder"), |ui| {
        if let Some(dir) = status["modelsDir"].as_str() {
            let width = (ui.available_width() - 85.0).max(0.0);
            if width > 0.0 {
                ui.allocate_ui_with_layout(vec2(width, FORM_ROW_HEIGHT), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(dir).font(form_font()).color(t.text_dim)).truncate()).on_hover_text(dir);
                });
            }
        } else if let Some(error) = status["modelsDirError"].as_str() {
            status_line(ui, Icon::Info, t.danger, &vod_text(error));
            if let Some(default_path) = default_models_folder()
                && auto_button(app, ui, "speech.folder.default", tl!("Use Default Location"), can_choose)
            {
                speech_command(app, v, "vod.asr.folder", serde_json::json!({"path": default_path}));
            }
        }
        choose_models_folder(app, ui, v, can_choose);
    });
    for error in [&v.speech_status_error, &v.speech_error].into_iter().filter(|error| !error.is_empty()) {
        row(ui, "", |ui| status_line(ui, Icon::Info, t.danger, error));
    }
}

fn speech_downloading(status: &serde_json::Value) -> bool {
    status["downloading"].as_array().is_some_and(|jobs| !jobs.is_empty())
}

fn choose_models_folder(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, enabled: bool) {
    if auto_button(app, ui, "speech.folder", tl!("Choose…"), enabled) {
        let (send, receive) = std::sync::mpsc::channel();
        let ctx = ui.ctx().clone();
        let pick = app.pick(PickRequest::folder("vod-models"), move |app, picked| {
            if let Some(path) = picked.first_path() {
                let _ = send.send(app.session.execute("vod.asr.folder", serde_json::json!({"path": path})));
            }
            ctx.request_repaint();
        });
        match pick {
            Ok(_) => v.speech_folder_pick = Some(receive),
            Err(error) => v.speech_error = vod_text(&error).into_owned(),
        }
    }
}

fn folders_section(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft) {
    let t = Palette::of(ui);
    let checking = v.environment.is_some();
    let ready = v.checks.iter().filter(|check| check.status == Status::Ready).count();
    let pending = v.checks.len() - ready;
    let (icon, summary, color): (_, Cow<'_, str>, _) = if checking {
        (Some(Icon::Clock), tl!("Checking…").into(), t.text_dim)
    } else if !v.environment_error.is_empty() {
        (Some(Icon::Info), v.environment_error.as_str().into(), t.danger)
    } else if pending > 0 {
        (Some(Icon::Info), tlf!("{ready} available, {pending} need attention", ready, pending).into(), t.danger)
    } else if ready == ROWS.len() {
        (None, tl!("All 3 folders are readable and writable").into(), t.text)
    } else {
        (None, tl!("Not checked").into(), t.text_dim)
    };
    let mut refresh = false;
    fold_row(app, ui, "environment.folders", tl!("Default Folders"), (icon, &summary, color), &mut v.folders_open, |app, ui| {
        refresh = auto_button(app, ui, "environment.recheck", tl!("Check Folders"), !checking && !app.pending_pick());
        false
    });
    if v.folders_open {
        let checks = std::mem::take(&mut v.checks);
        ui.indent("folder-settings", |ui| {
            for (index, &(id, label)) in ROWS.iter().enumerate() {
                let check = checks.iter().find(|c| c.id == id);
                refresh |= ui.push_id(id, |ui| folder_row(app, ui, v, index, label, check)).inner;
            }
        });
        v.checks = checks;
    }
    if refresh {
        v.check_environment(app);
        ui.ctx().request_repaint();
    }
}

fn folder_status(check: &Check) -> &'static str {
    match check.status {
        Status::Ready => tl!("Readable and writable"),
        Status::Missing => tl!("Folder missing"),
        Status::Blocked if check.detail == "A file blocks this folder." => tl!("A file blocks this location"),
        Status::Blocked if check.detail.starts_with("Folder is not writable:") => tl!("Cannot write"),
        Status::Blocked if check.detail.starts_with("Folder cannot be read:") => tl!("Cannot read"),
        Status::Blocked => tl!("Needs attention"),
    }
}

fn compact_path(path: &str, width: f32) -> Cow<'_, str> {
    let budget = (width / 8.0) as usize;
    let len = path.chars().count();
    if len <= budget || budget < 5 {
        return Cow::Borrowed(path);
    }
    let left = budget / 3;
    let right = budget - left - 1;
    let start_end = path.char_indices().nth(left).map_or(path.len(), |(i, _)| i);
    let end_start = path.char_indices().nth(len - right).map_or(path.len(), |(i, _)| i);
    Cow::Owned(format!("{}…{}", &path[..start_end], &path[end_start..]))
}

fn choose_default_folder(app: &mut FilmcraftApp, ui: &Ui, v: &mut VodDraft, index: usize) {
    let (send, receive) = std::sync::mpsc::channel();
    let ctx = ui.ctx().clone();
    match app.pick(PickRequest::folder("vod-default-folder"), move |_, picked| {
        if let Some(path) = picked.first_path() {
            let _ = send.send(path.to_string_lossy().into_owned());
        }
        ctx.request_repaint();
    }) {
        Ok(_) => v.folder_pick = Some((index, receive)),
        Err(error) => v.folder_errors[index] = vod_text(&error).into_owned(),
    }
}

fn folder_row(app: &mut FilmcraftApp, ui: &mut Ui, v: &mut VodDraft, index: usize, label: &str, check: Option<&Check>) -> bool {
    let t = Palette::of(ui);
    let id = ROWS[index].0;
    let label = vod_text(label);
    let checking = v.environment.is_some();
    let (icon, status, color) = match check {
        Some(check) if check.status == Status::Ready => (None, folder_status(check), t.text),
        Some(check) => (Some(Icon::Info), folder_status(check), t.danger),
        None if checking => (Some(Icon::Clock), tl!("Checking…"), t.text_dim),
        None => (None, tl!("Not checked"), t.text_dim),
    };
    let mut create = false;
    let mut choose = false;
    let busy = checking || app.pending_pick() || v.folder_pick.is_some();
    fold_row(app, ui, &format!("environment.{id}"), &label, (icon, status, color), &mut v.folder_open[index], |app, ui| {
        if let Some(check) = check {
            match check.status {
                Status::Missing => create = auto_button(app, ui, &format!("environment.{id}.create"), tl!("Create Folder"), !busy),
                Status::Blocked => choose = auto_button(app, ui, &format!("environment.{id}.folders"), tl!("Change Location…"), !busy),
                Status::Ready => {}
            }
        }
        false
    });
    let mut refresh = false;
    if create && let Some(path) = check.and_then(|check| check.path.as_deref()) {
        match std::fs::create_dir_all(path) {
            Ok(()) => {
                v.folder_errors[index].clear();
                refresh = true;
            }
            Err(error) => {
                v.folder_open[index] = true;
                v.folder_errors[index] = tlf!("Cannot create folder: {error}", error);
            }
        }
    }
    if v.folder_open[index] {
        ui.indent("folder-details", |ui| {
            if let Some(check) = check {
                let path = check.path.as_deref();
                if let Some(path) = path {
                    ui.add(egui::Label::new(RichText::new(path).font(form_font()).color(t.text_dim)).wrap().selectable(true));
                }
                let detail = vod_text(&check.detail);
                let repair = vod_text(&check.repair);
                if check.status != Status::Ready {
                    settings_note(ui, &t, &detail);
                    if !repair.is_empty() {
                        settings_note(ui, &t, &repair);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if auto_button(app, ui, &format!("environment.{id}.copy"), tl!("Copy Details"), true) {
                        let mut text = format!("{label} · {status}");
                        if let Some(path) = path {
                            text.push('\n');
                            text.push_str(&tlf!("Location: {path}", path));
                        }
                        if check.status != Status::Ready {
                            text.push('\n');
                            text.push_str(&detail);
                            if !repair.is_empty() {
                                text.push('\n');
                                text.push_str(&repair);
                            }
                        }
                        if !v.folder_errors[index].is_empty() {
                            text.push('\n');
                            text.push_str(&v.folder_errors[index]);
                        }
                        ui.ctx().copy_text(text);
                    }
                    if check.status != Status::Blocked {
                        choose |= auto_button(app, ui, &format!("environment.{id}.folders"), tl!("Change Location…"), !busy);
                    }
                });
                if check.status == Status::Missing {
                    settings_note(ui, &t, tl!("Creating a folder takes effect immediately. Closing Preferences does not undo it."));
                }
            }
            if !v.folder_errors[index].is_empty() {
                ui.horizontal(|ui| status_line(ui, Icon::Info, t.danger, &v.folder_errors[index]));
            }
        });
    } else if let Some(path) = check.filter(|c| c.status != Status::Ready).and_then(|c| c.path.as_deref()) {
        ui.indent("folder-path", |ui| {
            ui.add(egui::Label::new(RichText::new(compact_path(path, ui.available_width())).font(form_font()).color(t.text_dim)).truncate())
                .on_hover_text(path);
            if auto_button(app, ui, &format!("environment.{id}.details"), tl!("View Details"), true) {
                v.folder_open[index] = true;
            }
            if check.is_some_and(|check| check.status == Status::Missing) {
                settings_note(ui, &t, tl!("Creating a folder takes effect immediately. Closing Preferences does not undo it."));
            }
        });
    }
    if choose {
        choose_default_folder(app, ui, v, index);
        if !v.folder_errors[index].is_empty() {
            v.folder_open[index] = true;
        }
    }
    refresh
}
