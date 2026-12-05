//! Recording review panel ("录播选段").
//!
//! One recording at a time: an overview strip, the candidate list (each candidate is a native source
//! range marker), the selected candidate's properties and a footer with the analysis and export
//! actions. Selecting a candidate puts its range on the Source monitor's In/Out; dragging those
//! marks refines the candidate. Every component copies a native panel's precedent.

mod analysis;
mod details;
pub(crate) mod fonts;
mod list;
mod overview;
mod suggestions;

use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{self, Candidate, Origin, Review, Status};
use filmcraft_project::ItemId;
use filmcraft_time::{FrameRate, Tick, TimeDisplay, format_time};
use serde_json::{Value, json};
use std::sync::Arc;

const HEADER_H: f32 = 26.0;
const OVERVIEW_H: f32 = 44.0;
const TOOLBAR_H: f32 = 26.0;
const FOOTER_H: f32 = 32.0;
const DETAILS_MIN: f32 = 96.0;

/// Which candidates the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Pending,
    Keep,
    Skip,
}

impl Filter {
    const ALL: [Self; 4] = [Self::All, Self::Pending, Self::Keep, Self::Skip];
    fn label(self) -> &'static str {
        match self {
            Self::All => tl!("All statuses"),
            Self::Pending => tl!("Pending"),
            Self::Keep => tl!("Kept"),
            Self::Skip => tl!("Skipped"),
        }
    }
    fn admits(self, status: Status) -> bool {
        match self {
            Self::All => true,
            Self::Pending => status == Status::Pending,
            Self::Keep => status == Status::Keep,
            Self::Skip => status == Status::Skip,
        }
    }
}

/// Where the candidates the list shows came from: the AI, this computer (Super Chat thanks,
/// laughter, chat peaks) or the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceFilter {
    #[default]
    All,
    Ai,
    Local,
    Manual,
}

impl SourceFilter {
    const ALL: [Self; 4] = [Self::All, Self::Ai, Self::Local, Self::Manual];
    fn label(self) -> &'static str {
        match self {
            Self::All => tl!("All sources"),
            Self::Ai => tl!("AI"),
            Self::Local => tl!("Local signals"),
            Self::Manual => tl!("Manual"),
        }
    }
    fn admits(self, origin: Origin) -> bool {
        match self {
            Self::All => true,
            Self::Ai => origin == Origin::Ai,
            Self::Local => matches!(origin, Origin::Thanks | Origin::Danmaku | Origin::Reaction),
            Self::Manual => origin == Origin::Manual,
        }
    }
}

/// What the panel draws, rebuilt only when the project or the recording changes.
pub(super) struct View {
    /// Project revision and VOD data epoch it was built at.
    revision: (u64, u64),
    item: ItemId,
    name: String,
    review: Arc<Review>,
    rate: FrameRate,
    duration: Tick,
    /// Subtitle coverage per overview bucket, 0–1.
    density: Vec<f32>,
    /// Danmaku events per overview bucket, normalised 0–1; empty without danmaku.
    heat: Vec<f32>,
}

/// Panel state (UI only; candidates themselves live in the project).
#[derive(Clone, Default)]
pub struct State {
    recording: Option<ItemId>,
    selected: Option<u64>,
    search: String,
    filter: Filter,
    source: SourceFilter,
    details_h: Option<f32>,
    /// Title being typed for a candidate; written on Enter or when the field loses focus.
    title: Option<(u64, String)>,
    /// The candidate range last put on the Source marks, and the marks seen last frame.
    applied: Option<(u64, Tick, Tick)>,
    last_marks: Option<(Option<Tick>, Option<Tick>)>,
    reveal: bool,
    /// A job of the panel was running last frame: when it ends, one more frame shows its result.
    busy: bool,
    /// Next, Keep and Skip moved the selection: its row goes to the top of the list.
    reveal_top: bool,
    view: Option<Arc<View>>,
    project: Option<Arc<()>>,
    work: analysis::Work,
    suggestions: suggestions::Cache,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("vod::State").field("recording", &self.recording).field("selected", &self.selected).finish_non_exhaustive()
    }
}

pub(super) fn tc(time: Tick, rate: FrameRate) -> String {
    format_time(time, rate, false, TimeDisplay::Timecode, 48_000)
}
pub(super) fn status_label(s: Status) -> &'static str {
    match s {
        Status::Pending => tl!("Pending"),
        Status::Keep => tl!("Kept"),
        Status::Skip => tl!("Skipped"),
    }
}
pub(super) fn status_icon(s: Status) -> Icon {
    match s {
        Status::Pending => Icon::CircleOutline,
        Status::Keep => Icon::Check,
        Status::Skip => Icon::Close,
    }
}
/// The status colour is the marker's label colour, so a row matches its flag on the Source ruler.
pub(super) fn status_color(app: &FilmcraftApp, s: Status) -> Color32 {
    let [r, g, b] = app.session.prefs.labels.rgb(s.label());
    Color32::from_rgb(r, g, b)
}
pub(super) fn origin_label(source: Origin) -> &'static str {
    match source {
        Origin::Ai => tl!("AI"),
        Origin::Thanks => tl!("Thanks"),
        Origin::Danmaku => tl!("Danmaku peak"),
        Origin::Reaction => tl!("Laughter or applause"),
        Origin::Manual => tl!("Manual"),
    }
}

/// Runs a command; failures go to the status bar in the user's language.
pub(super) fn run(app: &mut FilmcraftApp, id: &str, params: Value) -> Option<Value> {
    match app.session.execute(id, params) {
        Ok(v) => Some(v),
        Err(e) => {
            app.ui.status = crate::i18n::vod_text(&e.to_string()).into_owned();
            None
        }
    }
}

fn pick_recording(app: &FilmcraftApp, current: Option<ItemId>) -> Option<ItemId> {
    let valid = |id: ItemId| app.session.project.item(id).and_then(|i| i.as_media()).is_some_and(|m| m.info.video.is_some() || m.info.has_audio());
    current
        .filter(|&id| valid(id))
        .or_else(|| app.session.state.source_item.and_then(|id| vod::root(&app.session, id).ok()).filter(|&id| valid(id)))
        .or_else(|| app.session.project.items.values().filter(|i| i.as_media().is_some()).map(|i| i.id).find(|&id| valid(id)))
}

fn build_view(app: &FilmcraftApp, item: ItemId) -> Option<View> {
    let entry = app.session.project.item(item)?;
    let media = entry.as_media()?;
    let review = vod::read(&app.session, item).ok()?;
    let duration = media.duration();
    const BUCKETS: usize = 240;
    let span = duration.to_units_floor(1000).max(1);
    let bucket = |ms: i64| ((ms.clamp(0, span - 1) as i128 * BUCKETS as i128) / span as i128) as usize;
    let mut density = vec![0.0f32; BUCKETS];
    let width_ms = span as f32 / BUCKETS as f32;
    for q in &review.cues {
        for (b, d) in density.iter_mut().enumerate().take(bucket(q.end_ms) + 1).skip(bucket(q.start_ms)) {
            let lo = (b as f32 * width_ms).max(q.start_ms as f32);
            let hi = ((b + 1) as f32 * width_ms).min(q.end_ms as f32);
            *d += ((hi - lo) / width_ms).max(0.0);
        }
    }
    density.iter_mut().for_each(|d| *d = d.min(1.0));
    let mut heat = Vec::new();
    if !review.chat.is_empty() {
        let mut counts = vec![0u32; BUCKETS];
        for c in &review.chat {
            let ms = c.raw_ms;
            if (0..span).contains(&ms) {
                counts[bucket(ms)] += 1;
            }
        }
        let peak = counts.iter().copied().max().unwrap_or(1).max(1) as f32;
        heat = counts.into_iter().map(|c| c as f32 / peak).collect();
    }
    Some(View {
        revision: (app.session.revision, app.session.vod_epoch),
        item,
        name: entry.name.clone(),
        review: Arc::new(review),
        rate: media.frame_rate(),
        duration,
        density,
        heat,
    })
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut state = std::mem::take(&mut app.ui.vod_panel);
    if state.project.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &app.session.project_instance)) {
        state = State { project: Some(app.session.project_instance.clone()), ..Default::default() };
    }
    body(app, ui, rect, &mut state);
    app.ui.vod_panel = state;
}

fn body(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let Some(item) = pick_recording(app, state.recording) else {
        empty_project(app, ui, rect);
        return;
    };
    if state.recording != Some(item) {
        *state = State { recording: Some(item), project: state.project.take(), work: std::mem::take(&mut state.work), ..Default::default() };
        attachments(app, item);
    }
    if state.view.as_ref().is_none_or(|v| v.revision != (app.session.revision, app.session.vod_epoch) || v.item != item) {
        state.view = build_view(app, item).map(Arc::new);
    }
    let Some(view) = state.view.clone() else {
        crate::dock::placeholder(ui, rect, &t, tl!("This recording's review data could not be read"));
        return;
    };
    if state.selected.is_some_and(|id| !view.review.candidates.iter().any(|c| c.id == id)) {
        state.selected = None;
        state.applied = None;
    }
    analysis::poll(app, state, item);
    let busy = analysis::busy(app, state);
    if state.busy && !busy {
        ui.ctx().request_repaint();
    }
    state.busy = busy;
    sync_marks(app, state, &view);

    let inner = rect.shrink2(vec2(6.0, 4.0));
    let header = Rect::from_min_size(inner.min, vec2(inner.width(), HEADER_H));
    let overview = Rect::from_min_size(pos2(inner.min.x, header.max.y + 2.0), vec2(inner.width(), OVERVIEW_H));
    let toolbar = Rect::from_min_size(pos2(inner.min.x, overview.max.y + 6.0), vec2(inner.width(), TOOLBAR_H));
    let footer = Rect::from_min_max(pos2(rect.min.x, rect.max.y - FOOTER_H), rect.max);
    let content = Rect::from_min_max(pos2(inner.min.x, toolbar.max.y + 6.0), pos2(inner.max.x, footer.min.y - 4.0));

    header_row(app, ui, header, state, &view);
    overview::show(app, ui, overview, state, &view);
    toolbar_row(app, ui, toolbar, state, &view);

    let details_h = state.details_h.unwrap_or(details::DEFAULT_H).clamp(DETAILS_MIN, (content.height() - 80.0).max(DETAILS_MIN));
    let split = (content.max.y - details_h).max(content.min.y + 60.0);
    let list_rect = Rect::from_min_max(content.min, pos2(content.max.x, split - 3.0));
    let details_rect = Rect::from_min_max(pos2(rect.min.x, split + 3.0), pos2(rect.max.x, content.max.y));
    divider(app, ui, state, Rect::from_min_max(pos2(rect.min.x, split - 3.0), pos2(rect.max.x, split + 3.0)), content);
    list::show(app, ui, list_rect, state, &view);
    details::show(app, ui, details_rect, state, &view);
    footer_row(app, ui, footer, state, &view);
    analysis::dialogs(app, ui, state, item);
    suggestions::window(app, ui, state, item);
}

/// Subtitles and a danmaku log saved beside the recording come in by themselves.
fn attachments(app: &mut FilmcraftApp, item: ItemId) {
    let Ok(r) = app.session.execute("vod.attachments", json!({"item": item.0})) else { return };
    if let Some(skip) = r["skipped"].as_array().and_then(|s| s.first()) {
        let path = skip["path"].as_str().unwrap_or_default();
        let name = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        app.ui.status = tlf!("Could not import {name}: {error}", name, error = skip["error"].as_str().unwrap_or_default());
    } else if !r["subtitles"].is_null() || !r["danmaku"].is_null() {
        app.ui.status = tl!("Imported the subtitles and danmaku saved beside this recording").into();
    }
}

/// No media in the project: the Text panel's call-to-action empty state.
fn empty_project(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let t = app.tokens;
    let c = rect.center();
    icons::paint(ui.painter(), Rect::from_center_size(c - vec2(0.0, 70.0), vec2(40.0, 40.0)), Icon::Film, t.text_dim);
    ui.painter().text(c - vec2(0.0, 30.0), Align2::CENTER_CENTER, tl!("Import a recording"), Tokens::semibold(16.0), t.text);
    ui.painter().text(c - vec2(0.0, 8.0), Align2::CENTER_CENTER, tl!("Then let AI find its highlights."), Tokens::ui(12.0), t.text_dim);
    if pill(app, ui, Rect::from_center_size(c + vec2(0.0, 26.0), vec2(200.0, 26.0)), "vod.import", tl!("Import Recording…"), true, None) {
        let ctx = ui.ctx().clone();
        if let Err(e) = crate::menus::invoke(app, &ctx, "file.import", json!({})) {
            app.ui.status = e;
        }
    }
}

/// A Text-panel style pill button (primary: accent; secondary: field background). `blocked`
/// disables it and says on hover why.
pub(super) fn pill(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, id: &str, label: &str, primary: bool, blocked: Option<&str>) -> bool {
    let t = app.tokens;
    let enabled = blocked.is_none();
    let resp = ui.add_enabled_ui(enabled, |ui| ui.interact(r, egui::Id::unique(("vod-pill", id)), Sense::click())).inner;
    let resp = resp.on_disabled_hover_text(blocked.unwrap_or_default());
    let fill = match (enabled, primary) {
        (false, _) => t.separator,
        (true, true) if resp.hovered() => t.accent_hover,
        (true, true) => t.accent,
        (true, false) if resp.hovered() => t.hover,
        (true, false) => t.field_bg,
    };
    ui.painter().rect_filled(r, r.height() / 2.0, fill);
    let color = if !enabled {
        t.text_dim
    } else if primary {
        Color32::WHITE
    } else {
        t.text
    };
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Tokens::semibold(12.0), color);
    if resp.has_focus() {
        crate::dock::paint_widget_focus(ui.painter(), &resp, &t);
    }
    app.auto.add_response(id, &resp, label);
    resp.clicked() && enabled
}

/// A 24×22 footer / toolbar icon button, as in the Project panel.
/// An icon tool; `blocked` disables it and says on hover why.
pub(super) fn tool(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, icon: Icon, id: &str, tip: &str, blocked: Option<&str>) -> bool {
    let t = app.tokens;
    let enabled = blocked.is_none();
    let resp = ui.add_enabled_ui(enabled, |ui| ui.interact(r, egui::Id::unique(("vod-tool", id)), Sense::click())).inner;
    let resp = resp.on_hover_text(tip).on_disabled_hover_text(format!("{tip}: {}", blocked.unwrap_or_default()));
    if resp.hovered() && enabled {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    icons::paint(ui.painter(), r.shrink(5.0), icon, if enabled { t.icon } else { t.text_faint });
    app.auto.add_response(id, &resp, tip);
    resp.clicked() && enabled
}

/// Recording chooser (Effect Controls context pill) and the candidate count.
fn header_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    let candidates = &view.review.candidates;
    let kept = candidates.iter().filter(|c| c.status == Status::Keep).count();
    let count = tlf!("{count} candidates · {kept} kept", count = candidates.len(), kept = kept);
    let count_w = ui.painter().layout_no_wrap(count.clone(), Tokens::ui(11.0), t.text_dim).size().x;
    let pill_r = Rect::from_min_max(r.min + vec2(0.0, 1.0), pos2((r.max.x - count_w - 12.0).max(r.min.x + 80.0), r.max.y - 1.0));
    let label = tlf!("Recording · {name}", name = view.name.as_str());
    let resp = ui.interact(pill_r, egui::Id::unique("vod-recording"), Sense::click()).on_hover_text(&view.name);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    super::effect_controls::context_frame(ui, pill_r, resp.hovered() || open, &t);
    super::effect_controls::row_label(ui, pos2(pill_r.min.x + 8.0, pill_r.center().y), &label, pill_r.width() - 30.0, Tokens::ui(11.5), t.text);
    icons::paint(ui.painter(), Rect::from_center_size(pos2(pill_r.max.x - 12.0, pill_r.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, t.text_dim);
    app.auto.add_response("vod.recording", &resp, &label);
    let recordings: Vec<(ItemId, String)> = app
        .session
        .project
        .items
        .values()
        .filter(|i| i.as_media().is_some_and(|m| m.info.video.is_some() || m.info.has_audio()))
        .map(|i| (i.id, i.name.clone()))
        .collect();
    egui::Popup::menu(&resp).width(pill_r.width()).show(|ui| {
        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
            for (id, name) in &recordings {
                if ui.add(egui::Button::selectable(*id == view.item, name.as_str()).truncate()).on_hover_text(name).clicked() {
                    state.recording = Some(*id);
                    ui.close();
                }
            }
        });
    });
    ui.painter().text(pos2(r.max.x, r.center().y), Align2::RIGHT_CENTER, count, Tokens::ui(11.0), t.text_dim);
}

/// Search, the source filter and the status filter (the Text panel toolbar's search field and
/// dropdowns). A filter that hides the selected candidate clears the selection, so Next and the
/// properties only ever deal with candidates in the list.
fn toolbar_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    let w = (r.width() * 0.4).clamp(80.0, 220.0);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(r.min + vec2(0.0, 2.0), vec2(w, 22.0))).id_salt("vod-search"));
    let resp = crate::widgets::search_field(&mut child, &mut state.search, tl!("Search titles"), w, &t);
    app.auto.add_response("vod.search", &resp, tl!("Search titles"));
    let fw = ((r.width() - w - 16.0) / 2.0).clamp(0.0, 120.0);
    if fw < 60.0 {
        return;
    }
    let (before_source, before_filter) = (state.source, state.filter);
    let sr = Rect::from_min_size(pos2(r.max.x - 2.0 * fw - 6.0, r.min.y + 2.0), vec2(fw, 22.0));
    let resp = crate::widgets::dropdown_text(ui, sr, state.source.label(), &t, egui::Id::unique("vod-source-filter"));
    app.auto.add_response("vod.source", &resp, state.source.label());
    egui::Popup::menu(&resp).show(|ui| {
        for f in SourceFilter::ALL {
            if ui.add(egui::Button::selectable(state.source == f, f.label())).clicked() {
                state.source = f;
                ui.close();
            }
        }
    });
    let fr = Rect::from_min_size(pos2(r.max.x - fw, r.min.y + 2.0), vec2(fw, 22.0));
    let resp = crate::widgets::dropdown_text(ui, fr, state.filter.label(), &t, egui::Id::unique("vod-filter"));
    app.auto.add_response("vod.filter", &resp, state.filter.label());
    egui::Popup::menu(&resp).show(|ui| {
        for f in Filter::ALL {
            if ui.add(egui::Button::selectable(state.filter == f, f.label())).clicked() {
                state.filter = f;
                ui.close();
            }
        }
    });
    if (state.source, state.filter) != (before_source, before_filter)
        && let Some(id) = state.selected
        && !visible(state, view).iter().any(|c| c.id == id)
    {
        state.selected = None;
        state.applied = None;
    }
}

/// Draggable split between the list and the properties (Effect Controls divider).
fn divider(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, r: Rect, content: Rect) {
    let t = app.tokens;
    let resp = ui.interact(r, egui::Id::unique("vod-divider"), Sense::drag()).on_hover_cursor(egui::CursorIcon::ResizeVertical);
    let y = r.center().y;
    let color = if resp.hovered() || resp.dragged() { t.accent } else { t.separator };
    ui.painter().line_segment([pos2(r.min.x, y), pos2(r.max.x, y)], egui::Stroke::new(1.0, color));
    if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
    {
        state.details_h = Some((content.max.y - p.y).clamp(DETAILS_MIN, (content.height() - 80.0).max(DETAILS_MIN)));
    }
    app.auto.add_response("vod.divider", &resp, tl!("Resize candidate properties"));
}

/// Pending / Keep / Skip and Next, from the start of `room`; with words while they fit in it, as
/// icons when narrower. Keep and Skip move on to the next pending candidate, as reviewing does.
/// Returns where the group ends.
fn review_group(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    state: &mut State,
    view: &View,
    selected: Option<&Candidate>,
    room: std::ops::Range<f32>,
    bar: Rect,
) -> (f32, usize) {
    let t = app.tokens;
    let items = review_items();
    let font = Tokens::ui(11.5);
    let widths: Vec<f32> = items.iter().map(|(_, _, l)| review_width(ui, l)).collect();
    let words = room.start + widths.iter().sum::<f32>() + 4.0 * 3.0 <= room.end;
    // too narrow even for icons: the ones that do not fit go into the » menu
    let fit = if words { items.len() } else { (((room.end - room.start + 4.0) / 30.0).floor().max(0.0) as usize).min(items.len()) };
    let why = tl!("Select a candidate first");
    let mut x = room.start;
    let mut clicked = None;
    for ((status, id, label), w) in items.into_iter().zip(widths).take(fit) {
        let r = Rect::from_min_size(pos2(x, bar.min.y + 5.0), vec2(if words { w } else { 26.0 }, 22.0));
        let enabled = review_enabled(status, selected, view);
        let resp = ui.add_enabled_ui(enabled, |ui| ui.interact(r, egui::Id::unique(("vod-review", id)), Sense::click())).inner;
        let resp = if enabled { resp.on_hover_text(label) } else { resp.on_disabled_hover_text(format!("{label}: {why}")) };
        let on = status.is_some_and(|s| selected.is_some_and(|c| c.status == s));
        let color = status.map_or(t.icon, |s| status_color(app, s));
        let fill = if on {
            color.gamma_multiply(0.35)
        } else if resp.hovered() && enabled {
            t.hover
        } else {
            t.field_bg
        };
        ui.painter().rect_filled(r, 11.0, fill);
        if on {
            ui.painter().rect_stroke(r, 11.0, egui::Stroke::new(1.0, color), egui::StrokeKind::Inside);
        }
        let ink = if !enabled {
            t.text_faint
        } else if on {
            color
        } else {
            t.icon
        };
        let icon_box = Rect::from_center_size(pos2(r.min.x + 13.0, r.center().y), vec2(12.0, 12.0));
        match status {
            Some(s) => icons::paint(ui.painter(), icon_box, status_icon(s), ink),
            None => next_icon(ui.painter(), icon_box, ink),
        }
        if words {
            ui.painter().text(pos2(r.min.x + 23.0, r.center().y), Align2::LEFT_CENTER, label, font.clone(), if enabled { t.text } else { t.text_faint });
        }
        app.auto.add_response(id, &resp, label);
        if resp.clicked() && enabled && !on {
            clicked = Some(status);
        }
        x = r.max.x + 4.0;
    }
    if let Some(status) = clicked {
        review_click(app, state, view, selected, status);
    }
    (if fit == 0 { room.start - 10.0 } else { x - 4.0 }, fit)
}

/// A review button's width with its words.
fn review_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), Tokens::ui(11.5), Color32::WHITE).size().x + 30.0
}

/// The footer's review buttons: status (or Next for `None`), automation id, label.
fn review_items() -> [(Option<Status>, &'static str, &'static str); 4] {
    [
        (Some(Status::Pending), "vod.status.U", status_label(Status::Pending)),
        (Some(Status::Keep), "vod.status.A", status_label(Status::Keep)),
        (Some(Status::Skip), "vod.status.X", status_label(Status::Skip)),
        (None, "vod.next", tl!("Next")),
    ]
}

fn review_enabled(status: Option<Status>, selected: Option<&Candidate>, view: &View) -> bool {
    if status.is_some() { selected.is_some() } else { !view.review.candidates.is_empty() }
}

/// A review button pressed: Pending just marks; Keep and Skip go on to the next pending; Next
/// selects the next candidate.
fn review_click(app: &mut FilmcraftApp, state: &mut State, view: &View, selected: Option<&Candidate>, status: Option<Status>) {
    match status {
        Some(Status::Pending) => {
            if let Some(c) = selected {
                run(app, "vod.candidate.set", json!({"item": view.item.0, "id": c.id, "status": Status::Pending}));
            }
        }
        Some(s) => review_and_advance(app, state, view, s),
        None => next(app, state, view),
    }
}

/// "Next": a chevron pointing down the list onto a bar, the next row.
fn next_icon(p: &egui::Painter, r: Rect, color: Color32) {
    let s = egui::Stroke::new(1.5, color);
    let at = |x: f32, y: f32| pos2(r.min.x + x * r.width(), r.min.y + y * r.height());
    p.line(vec![at(0.18, 0.18), at(0.5, 0.5), at(0.82, 0.18)], s);
    p.line(vec![at(0.18, 0.5), at(0.5, 0.82), at(0.82, 0.5)], s);
}

/// Select the candidate after the selected one in the list (the first when none is).
fn next(app: &mut FilmcraftApp, state: &mut State, view: &View) {
    let shown = visible(state, view);
    let at = state.selected.and_then(|id| shown.iter().position(|c| c.id == id));
    let pick = match at {
        Some(i) => shown.get(i + 1).or_else(|| shown.first()),
        None => shown.first(),
    };
    if let Some(id) = pick.map(|c| c.id) {
        select(app, state, view, id);
        state.reveal_top = true;
    }
}

fn footer_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, bar: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    ui.painter().line_segment([bar.left_top(), bar.right_top()], egui::Stroke::new(1.0, t.separator));
    let selected = state.selected.and_then(|id| view.review.candidates.iter().find(|c| c.id == id)).cloned();
    let kept = view.review.candidates.iter().filter(|c| c.status == Status::Keep).count();
    // right: export pill, then icon tools from right to left
    let export_label = tlf!("Export {count}", count = kept);
    let ew = ui.painter().layout_no_wrap(export_label.clone(), Tokens::semibold(12.0), t.text).size().x + 28.0;
    let er = Rect::from_min_size(pos2(bar.max.x - 6.0 - ew, bar.min.y + 4.0), vec2(ew, 24.0));
    if pill(app, ui, er, "vod.export", &export_label, false, (kept == 0).then_some(tl!("Keep at least one candidate first"))) {
        export(app, ui.ctx(), view);
    }
    let mut rx = er.min.x - 8.0;
    let tools: [(Icon, &str, &str, bool); 3] = [
        (Icon::Camera, "vod.frame", tl!("Export Frame"), true),
        (Icon::Trash, "vod.delete", tl!("Delete candidate"), selected.is_some()),
        (Icon::Plus, "vod.add", tl!("Add candidate from Source In/Out"), true),
    ];
    // The analysis pill keeps its words while the review buttons and tools still fit; narrower, it
    // shows just its icon and menu chevron. Review buttons and icon tools fill what is left; the
    // ones that do not fit move into a » menu.
    let full = analysis::pill_width(app, ui);
    // the review buttons' words and the tools come before the analysis pill's words
    let needed = review_items().iter().map(|(_, _, l)| review_width(ui, l)).sum::<f32>() + 3.0 * 4.0 + 3.0 * 28.0 + 18.0;
    let analysis_w = if rx - bar.min.x - 6.0 - full >= needed { full } else { analysis::COMPACT_W };
    // middle: the review chips and Next, so reviewing never needs the properties scrolled
    let (review_end, review_fit) = review_group(app, ui, state, view, selected.as_ref(), bar.min.x + 6.0 + analysis_w + 10.0..rx - 3.0 * 28.0, bar);
    let left_end = review_end + 8.0;
    let hidden_review = &review_items()[review_fit..];
    let slots = ((rx - left_end + 4.0) / 28.0).floor().max(0.0) as usize;
    let shown = if slots >= tools.len() + usize::from(!hidden_review.is_empty()) { tools.len() } else { slots.saturating_sub(1) };
    let why = tl!("Select a candidate first");
    let mut clicked = None;
    for &(icon, id, tip, enabled) in &tools[..shown] {
        let r = Rect::from_min_size(pos2(rx - 24.0, bar.min.y + 5.0), vec2(24.0, 22.0));
        if tool(app, ui, r, icon, id, tip, (!enabled).then_some(why)) {
            clicked = Some(id);
        }
        rx -= 28.0;
    }
    let mut review_choice = None;
    if (shown < tools.len() || !hidden_review.is_empty()) && slots > 0 {
        let r = Rect::from_min_size(pos2(rx - 24.0, bar.min.y + 5.0), vec2(24.0, 22.0));
        let more = tl!("More tools");
        let resp = ui.interact(r, egui::Id::unique("vod-tools-more"), Sense::click()).on_hover_text(more);
        if resp.hovered() {
            ui.painter().rect_filled(r, 3.0, t.hover);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "»", Tokens::semibold(14.0), t.icon);
        app.auto.add_response("vod.more", &resp, more);
        egui::Popup::menu(&resp).show(|ui| {
            for &(status, id, label) in hidden_review {
                let enabled = review_enabled(status, selected.as_ref(), view);
                let b = ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(why);
                app.auto.add_response(&format!("{id}.menu"), &b, label);
                if b.clicked() {
                    review_choice = Some(status);
                    ui.close();
                }
            }
            for &(_, id, tip, enabled) in &tools[shown..] {
                let b = ui.add_enabled(enabled, egui::Button::new(tip)).on_disabled_hover_text(why);
                app.auto.add_response(&format!("{id}.menu"), &b, tip);
                if b.clicked() {
                    clicked = Some(id);
                    ui.close();
                }
            }
        });
    }
    if let Some(status) = review_choice {
        review_click(app, state, view, selected.as_ref(), status);
    }
    match clicked {
        Some("vod.delete") => delete_selected(app, state, view),
        Some("vod.frame") => {
            // the native Export Frame dialog, on the frame the Source monitor shows
            if let Err(e) = crate::menus::invoke(app, &ui.ctx().clone(), "file.exportFrame", json!({"monitor": "source"})) {
                app.ui.status = e;
            }
        }
        Some(_) => {
            add_from_marks(app, state, view);
        }
        None => {}
    }
    analysis::pill(app, ui, Rect::from_min_size(pos2(bar.min.x + 6.0, bar.min.y + 4.0), vec2(analysis_w, 24.0)), state, view);
}

fn export(app: &mut FilmcraftApp, ctx: &egui::Context, view: &View) {
    let Some(folder) = filmcraft_engine::desktop_folders::exports(&app.session) else {
        app.ui.status = tl!("Choose an exports folder in Settings > Default Folders.").into();
        return;
    };
    if let Some(r) = run(app, "vod.export", json!({"item": view.item.0, "path": folder.to_string_lossy()})) {
        // the button says Export: the queue starts right away, its progress in the native places
        if run(app, "export.queue.start", json!({})).is_some() {
            app.ui.status = tlf!("Exporting {count} clips…", count = r["added"].as_array().map_or(0, Vec::len));
        }
        if let Err(e) = crate::menus::invoke(app, ctx, "mode.export", json!({})) {
            app.ui.status = e;
        }
    }
}

/// Visible candidates in list order (filter and search applied).
pub(super) fn visible<'a>(state: &State, view: &'a View) -> Vec<&'a Candidate> {
    let q = state.search.to_lowercase();
    view.review
        .candidates
        .iter()
        .filter(|c| state.filter.admits(c.status) && state.source.admits(c.source) && (q.is_empty() || c.title.to_lowercase().contains(&q)))
        .collect()
}

pub(super) fn select(app: &mut FilmcraftApp, state: &mut State, view: &View, id: u64) {
    state.selected = Some(id);
    state.reveal = true;
    app.stop_source();
    if let Some(r) = run(app, "vod.review.select", json!({"item": view.item.0, "id": id})) {
        let (a, b) = (Tick(r["in"].as_i64().unwrap_or_default()), Tick(r["out"].as_i64().unwrap_or_default()));
        state.applied = Some((id, a, b));
        state.last_marks = Some((Some(a), Some(b)));
        // Bring the Source monitor forward, but keep the keyboard here so A / X / ↑ / ↓ keep
        // reviewing (show_panel also moves panel focus).
        let focused = app.ui.focused;
        app.show_panel(crate::dock::PanelKind::Source);
        app.ui.focused = focused;
    }
}

pub(super) fn audition(app: &mut FilmcraftApp, view: &View, c: &Candidate) {
    if let Err(e) = app.play_source_explicit_range(view.item, Tick(c.start), Tick(c.end)) {
        app.ui.status = crate::i18n::vod_text(&e).into_owned();
    }
}

/// Mark the selected candidate and move on to the next pending one.
pub(super) fn review_and_advance(app: &mut FilmcraftApp, state: &mut State, view: &View, s: Status) {
    let Some(id) = state.selected else { return };
    if run(app, "vod.candidate.set", json!({"item": view.item.0, "id": id, "status": s})).is_none() || s == Status::Pending {
        return;
    }
    let shown = visible(state, view);
    let at = shown.iter().position(|c| c.id == id).unwrap_or(0);
    let next = shown.iter().skip(at + 1).chain(shown.iter().take(at)).find(|c| c.id != id && c.status == Status::Pending).map(|c| c.id);
    if let Some(next) = next {
        select(app, state, view, next);
        state.reveal_top = true;
    }
}

fn delete_selected(app: &mut FilmcraftApp, state: &mut State, view: &View) {
    if let Some(id) = state.selected.take() {
        state.applied = None;
        run(app, "vod.candidate.delete", json!({"item": view.item.0, "ids": [id]}));
    }
}

/// A new candidate from the Source In/Out (or 30 s from the Source playhead when no marks are
/// set), selected so the marks keep refining it. When the Source monitor shows something else, the
/// recording opens there first and nothing is added: no range is made up. Returns whether one was
/// added.
pub(super) fn add_from_marks(app: &mut FilmcraftApp, state: &mut State, view: &View) -> bool {
    let on_source = app.session.state.source_item.and_then(|id| vod::root(&app.session, id).ok()) == Some(view.item);
    if !on_source {
        let focused = app.ui.focused;
        app.show_panel(crate::dock::PanelKind::Source);
        app.ui.focused = focused;
        run(app, "source.open", json!({"item": view.item.0}));
        app.ui.status = tl!("Set In and Out in the Source monitor first").into();
        return false;
    }
    let media = app.session.project.item(view.item).and_then(|i| i.as_media());
    let frame = view.rate.frame_duration();
    let start = media.and_then(|m| m.mark_in).unwrap_or(app.session.state.source_playhead);
    let end = media.and_then(|m| m.mark_out).map(|o| o + frame).unwrap_or(start + Tick::from_seconds_f64(30.0)).min(view.duration);
    let Some(id) = run(app, "vod.candidate", json!({"item": view.item.0, "start": start.0, "end": end.0})).and_then(|r| r["newest"].as_u64()) else {
        return false;
    };
    select(app, state, view, id);
    true
}

/// While a candidate is selected, the Source In/Out the user drags become its range.
fn sync_marks(app: &mut FilmcraftApp, state: &mut State, view: &View) {
    let marks = app.session.project.item(view.item).and_then(|i| i.as_media()).map(|m| (m.mark_in, m.mark_out));
    let changed = marks != state.last_marks;
    state.last_marks = marks;
    let (Some((id, ..)), Some((Some(a), Some(b)))) = (state.applied, marks) else { return };
    // Only a mark the user just set counts: undoing a candidate edit must not re-apply it.
    let by_user = app.session.history.undo.last().is_some_and(|u| u.0 == "Mark");
    if !changed || !by_user || state.selected != Some(id) || state.applied.is_some_and(|(_, x, y)| (x, y) == (a, b)) {
        return;
    }
    let end = (b + view.rate.frame_duration()).min(view.duration);
    // marks that no longer touch the candidate are a new range being set (for +), not a refinement
    let (x, y) = state.applied.map_or((a, b), |(_, x, y)| (x, y));
    if a > y || b < x {
        return;
    }
    if run(app, "vod.candidate.set", json!({"item": view.item.0, "id": id, "start": a.0, "end": end.0})).is_some() {
        state.applied = Some((id, a, b));
    }
}
