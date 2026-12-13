//! Recording review panel ("录播选段").
//!
//! One recording at a time: an overview strip, the candidate list (each candidate is a native source
//! range marker), the selected candidate's properties and a footer with the analysis and export
//! actions. Selecting a candidate puts its range on the Source monitor's In/Out; dragging those
//! marks refines the candidate. Every component copies a native panel's precedent.

mod analysis;
pub(crate) mod caption_order;
pub(crate) mod caption_position;
mod corrections;
mod details;
pub(crate) mod fonts;
pub(crate) mod group;
mod list;
mod overview;
pub(crate) mod style;
mod suggestions;

use self::style::Palette;
use self::style::{self as icons, Icon};
use crate::FilmcraftApp;
use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{self, Candidate, Cue, Origin, Review, Status};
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
    group: bool,
    expected_speakers: i64,
    group_status: GroupStatus,
    rate: FrameRate,
    duration: Tick,
    /// Subtitle coverage per overview bucket, 0–1.
    density: Vec<f32>,
    /// Danmaku events per overview bucket, normalised 0–1; empty without danmaku.
    heat: Vec<f32>,
}

#[derive(Default, serde::Deserialize)]
struct GroupStatus {
    cues: usize,
    assigned: usize,
    speakers: usize,
    version_id: Option<i64>,
    #[serde(default, rename = "cachedWindows")]
    cached_windows: usize,
}

#[derive(serde::Deserialize)]
struct GroupCue {
    id: u64,
    start_ms: i64,
    end_ms: i64,
    text: String,
    speaker: Option<u8>,
}

#[derive(serde::Deserialize)]
struct GroupSubtitles {
    cues: Vec<GroupCue>,
}

fn group_cues(app: &mut FilmcraftApp, item: ItemId, version: i64, range: Option<(i64, i64)>) -> Option<Vec<Cue>> {
    let mut params = json!({"item": item.0, "version_id": version});
    if let Some((start, end)) = range {
        params["start_ms"] = json!(start);
        params["end_ms"] = json!(end);
    }
    run(app, "vod.group.subtitles", params).and_then(|v| serde_json::from_value::<GroupSubtitles>(v).ok()).map(|r| {
        r.cues
            .into_iter()
            .map(|q| Cue { id: q.id, start_ms: q.start_ms, end_ms: q.end_ms, text: q.text, speaker: q.speaker.map(|n| format!("S{n}")) })
            .collect()
    })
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
    checked_source: Option<(std::time::Instant, Option<i64>)>,
    project: Option<Arc<()>>,
    work: analysis::Work,
    suggestions: suggestions::Cache,
    historical_cues: Option<HistoricalCues>,
    corrections: Option<corrections::Draft>,
    export_confirmation: Option<Value>,
}

#[derive(Clone)]
struct HistoricalCues {
    key: (bool, i64, (i64, i64), u64),
    cues: Option<Vec<Cue>>,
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

fn build_view(app: &mut FilmcraftApp, item: ItemId, expected_speakers: i64) -> Option<View> {
    let group = expected_speakers > 0;
    let entry = app.session.project.item(item)?;
    let media = entry.as_media()?;
    let (name, duration, rate) = (entry.name.clone(), media.duration(), media.frame_rate());
    let mut review = vod::read(&app.session, item).ok()?;
    review.candidates.retain(|c| c.group_version_id.is_some() == group);
    let group_status: GroupStatus = if group {
        let status: GroupStatus = run(app, "vod.group.status", json!({"item": item.0})).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        review.cues = status.version_id.and_then(|version| group_cues(app, item, version, None)).unwrap_or_default();
        status
    } else {
        GroupStatus::default()
    };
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
        name,
        review: Arc::new(review),
        group,
        expected_speakers,
        group_status,
        rate,
        duration,
        density,
        heat,
    })
}

pub(crate) fn prepare_file_request(app: &FilmcraftApp, request: &mut craft::host::PickRequest) -> Result<(), String> {
    use filmcraft_engine::desktop_folders::{Folder, require_dir};
    let Some(exe_dir) = app.session.desktop_exe_dir.as_deref() else {
        return Ok(());
    };
    if let Some(dir) = &request.directory {
        if request.purpose == "export" {
            require_dir(dir)?;
        }
        return Ok(());
    }
    let folder = match request.purpose.as_str() {
        "project" => Folder::Projects,
        "import" | "relink" | "vod-material" | "captions" => Folder::Materials,
        "export" => Folder::Exports,
        _ => return Ok(()),
    };
    let dir = folder.resolve(&app.session.prefs.folders, exe_dir);
    require_dir(&dir).map_err(|error| crate::i18n::vod_text(&error).into_owned())?;
    request.directory = Some(dir);
    Ok(())
}

pub(crate) fn default_workspaces() -> crate::dock::WorkspacePrefs {
    crate::dock::WorkspacePrefs { current: "Recording Review".into(), ..Default::default() }
}

pub(crate) fn load_workspaces(dir: &std::path::Path) -> crate::dock::WorkspacePrefs {
    // Bump when either VOD default layout or workspace restoration changes.
    const VOD_LAYOUT: &str = "4";
    let path = dir.join(crate::dock::WORKSPACES_FILE);
    let mut prefs = crate::dock::WorkspacePrefs::load(&path);
    let marker = dir.join("vod-layout-version");
    if std::fs::read_to_string(&marker).ok().as_deref().map(str::trim) != Some(VOD_LAYOUT) {
        // Saved overrides are matched by exact name when building the workspace set.
        let is_vod_builtin = |name: &str| matches!(name, "Editing" | "Recording Review");
        prefs.saved.retain(|entry| !is_vod_builtin(&entry.name));
        if prefs.last.as_ref().is_some_and(|entry| is_vod_builtin(&entry.name)) {
            prefs.last = None;
        }
        if prefs.current.is_empty() || is_vod_builtin(&prefs.current) {
            prefs.current = "Recording Review".into();
        }
        if let Err(error) = prefs.save(&path).and_then(|()| std::fs::write(&marker, VOD_LAYOUT)) {
            log::warn!("restoring VOD workspaces: {error}");
        }
    } else if prefs.current.is_empty() {
        prefs.current = "Recording Review".into();
    }
    prefs
}

pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect) {
    let mut state = std::mem::take(&mut app.ui.vod_panel);
    if state.project.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &app.session.project_instance)) {
        if let (Some((id, _)), Some(view)) = (&state.title, &state.view) {
            ui.memory_mut(|m| m.surrender_focus(details::title_id(view.item, *id)));
        }
        state = State {
            project: Some(app.session.project_instance.clone()),
            corrections: state.corrections.take(),
            details_h: state.details_h,
            ..Default::default()
        };
    }
    body(app, ui, rect, &mut state);
    app.ui.vod_panel = state;
}

fn body(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State) {
    let t = Palette::of(ui);
    ui.painter().rect_filled(rect, 0.0, t.panel_bg);
    let Some(item) = pick_recording(app, state.recording) else {
        empty_project(app, ui, rect);
        corrections::window(app, ui, state, None);
        return;
    };
    if state.recording != Some(item) || state.view.as_ref().is_some_and(|view| view.item != item) {
        if let Some(view) = state.view.clone() {
            details::finish_title(app, ui, state, &view);
        }
        *state = State {
            recording: Some(item),
            project: state.project.take(),
            work: std::mem::take(&mut state.work),
            corrections: state.corrections.take(),
            details_h: state.details_h,
            ..Default::default()
        };
        attachments(app, item);
    }
    // The source can change on disk without a project edit. Poll metadata on the visible review
    // only and rebuild subtitle data when the work-library recording changes.
    const SOURCE_POLL: std::time::Duration = std::time::Duration::from_millis(500);
    if state.checked_source.is_none_or(|(at, _)| at.elapsed() >= SOURCE_POLL) {
        let recording = vod::review_recording_id(&app.session, item);
        if state.checked_source.is_some_and(|(_, prev)| prev != recording) {
            state.view = None;
            state.historical_cues = None;
            state.work.source_changed(item);
            app.ui.status = tl!("Recording changed; confirm the group dialogue again").into();
        }
        state.checked_source = Some((std::time::Instant::now(), recording));
    }
    ui.ctx().request_repaint_after(SOURCE_POLL);
    if state.view.as_ref().is_none_or(|v| v.revision != (app.session.revision, app.session.vod_epoch) || v.item != item) {
        let expected_speakers = analysis::speakers(app, &mut state.work, item);
        state.view = build_view(app, item, expected_speakers).map(Arc::new);
    }
    let Some(view) = state.view.clone() else {
        style::placeholder(ui, rect, &t, tl!("This recording's review data could not be read"));
        corrections::window(app, ui, state, None);
        return;
    };
    clear_hidden_selection(state, &view);
    analysis::poll(app, state, item, view.group);
    let busy = analysis::busy(app, state, view.group);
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

    if view.review.candidates.is_empty() {
        list::show(app, ui, content, state, &view);
    } else {
        let expanded = state.selected.is_some();
        let details_h = if expanded {
            state.details_h.unwrap_or(details::DEFAULT_H).clamp(DETAILS_MIN, (content.height() - 80.0).max(DETAILS_MIN))
        } else {
            details::PLACEHOLDER_H
        };
        let split = (content.max.y - details_h).max(content.min.y + 60.0);
        let list_rect = Rect::from_min_max(content.min, pos2(content.max.x, split - 3.0));
        let details_rect = Rect::from_min_max(pos2(rect.min.x, split + 3.0), pos2(rect.max.x, content.max.y));
        if expanded {
            divider(app, ui, state, Rect::from_min_max(pos2(rect.min.x, split - 3.0), pos2(rect.max.x, split + 3.0)), content);
        }
        list::show(app, ui, list_rect, state, &view);
        if !expanded && state.selected.is_some() {
            // Measure the expanded list before revealing the new selection.
            ui.ctx().request_repaint();
        } else {
            details::show(app, ui, details_rect, state, &view);
        }
    }
    footer_row(app, ui, footer, state, &view);
    if state.title.as_ref().is_some_and(|(id, _)| state.selected != Some(*id) || state.recording != Some(view.item)) {
        details::finish_title(app, ui, state, &view);
    }
    analysis::dialogs(app, ui, state, view.group);
    export_dialog(app, ui.ctx(), state, &view, &t);
    corrections::window(app, ui, state, Some(&view));
    suggestions::window(app, ui, state, item, view.group_status.version_id);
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
    let t = Palette::of(ui);
    let c = rect.center();
    icons::paint(ui, Rect::from_center_size(c - vec2(0.0, 62.0), vec2(40.0, 40.0)), Icon::Film, t.text_dim);
    ui.painter().text(c - vec2(0.0, 22.0), Align2::CENTER_CENTER, tl!("From a Recording to Clips"), Palette::semibold(16.0), t.text);
    if pill(app, ui, Rect::from_center_size(c + vec2(0.0, 28.0), vec2(216.0, 34.0)), "vod.import", (tl!("Import Recording"), 14.0), true, None) {
        let ctx = ui.ctx().clone();
        // Ensure default folders exist before FilmCraft tries to save a project there.
        let _ = app.session.execute("vod.folders.ensure", json!({}));
        if let Err(e) = crate::menus::invoke(app, &ctx, "file.import", json!({})) {
            app.ui.status = e;
        }
    }
}

/// A Text-panel style pill button (primary: accent; secondary: field background). `blocked`
/// disables it and says on hover why.
pub(super) fn pill(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, id: &str, (label, font): (&str, f32), primary: bool, blocked: Option<&str>) -> bool {
    let t = Palette::of(ui);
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
        t.on_accent
    } else {
        t.text
    };
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, Palette::semibold(font), color);
    if resp.has_focus() {
        ui.painter().rect_stroke(resp.rect.shrink(2.0), 2.0, egui::Stroke::new(1.5, t.focus), egui::StrokeKind::Inside);
    }
    app.auto.add_response(id, &resp, label);
    resp.clicked() && enabled
}

/// A 24×22 footer / toolbar icon button, as in the Project panel.
/// An icon tool; `blocked` disables it and says on hover why.
pub(super) fn tool(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, icon: Icon, id: &str, tip: &str, blocked: Option<&str>) -> bool {
    let t = Palette::of(ui);
    let enabled = blocked.is_none();
    let resp = ui.add_enabled_ui(enabled, |ui| ui.interact(r, egui::Id::unique(("vod-tool", id)), Sense::click())).inner;
    let resp = resp.on_hover_text(tip).on_disabled_hover_text(format!("{tip}: {}", blocked.unwrap_or_default()));
    if resp.hovered() && enabled {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    icons::paint(ui, r.shrink(5.0), icon, if enabled { t.icon } else { t.text_faint });
    app.auto.add_response(id, &resp, tip);
    resp.clicked() && enabled
}

/// Recording chooser (Effect Controls context pill) and the candidate count.
fn header_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    let t = Palette::of(ui);
    let candidates = &view.review.candidates;
    let kept = candidates.iter().filter(|c| c.status == Status::Keep).count();
    let group = &view.group_status;
    let count = if view.group && group.cues > 0 {
        tlf!("{assigned}/{cues} lines with speaker labels", assigned = group.assigned, cues = group.cues)
    } else {
        tlf!("{count} candidates · {kept} kept", count = candidates.len(), kept = kept)
    };
    let show_group_details = view.group && group.cues > 0;
    let arrow_w = if show_group_details { 16.0 } else { 0.0 };
    let count_w = ui.painter().layout_no_wrap(count.clone(), Palette::ui(11.0), t.text_dim).size().x + arrow_w;
    let pill_r = Rect::from_min_max(r.min + vec2(0.0, 1.0), pos2((r.max.x - count_w - 12.0).max(r.min.x + 80.0), r.max.y - 1.0));
    let count_r = Rect::from_min_max(pos2(pill_r.max.x + 8.0, r.min.y), r.max);
    let label = tlf!("Recording · {name}", name = view.name.as_str());
    let resp = ui.interact(pill_r, egui::Id::unique("vod-recording"), Sense::click()).on_hover_text(&view.name);
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
    ui.painter().rect_filled(pill_r, 4.0, if resp.hovered() || open { t.hover } else { t.field_bg });
    style::row_label(ui, pos2(pill_r.min.x + 8.0, pill_r.center().y), &label, pill_r.width() - 30.0, Palette::ui(11.5), t.text);
    icons::paint(ui, Rect::from_center_size(pos2(pill_r.max.x - 12.0, pill_r.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, t.text_dim);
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
    let x = (r.max.x - count_w).max(count_r.min.x);
    style::row_label(ui, pos2(x, r.center().y), &count, (r.max.x - arrow_w - x).max(0.0), Palette::ui(11.0), t.text_dim);
    let summary = ui.interact(count_r, ui.scope_id().with("vod-count"), if show_group_details { Sense::click() } else { Sense::hover() });
    if show_group_details {
        let details = tlf!("Expected {expected} people · {labels} speaker labels found", expected = view.expected_speakers, labels = group.speakers);
        let summary = summary.on_hover_text(&details);
        icons::paint(ui, Rect::from_center_size(pos2(r.max.x - 5.0, r.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, t.text_dim);
        if summary.has_focus() {
            ui.painter().rect_stroke(count_r, 3.0, egui::Stroke::new(1.0, t.focus), egui::StrokeKind::Inside);
        }
        app.auto.add_response("vod.count", &summary, &count);
        egui::Popup::menu(&summary).show(|ui| {
            ui.label(details);
            ui.label(tlf!("{count} candidates · {kept} kept", count = candidates.len(), kept = kept));
            if group.assigned == 0 {
                ui.label(tl!("You can analyze the dialogue without speaker labels."));
            }
            let label = tl!("Correct Speakers…");
            let correct = ui.button(label);
            app.auto.add_response("vod.count.correctSpeakers", &correct, label);
            if correct.clicked() {
                corrections::open(app, state, view);
                ui.close();
            }
        });
    } else {
        let summary = summary.on_hover_text(&count);
        app.auto.add_response("vod.count", &summary, &count);
    }
}

/// Search, the source filter and the status filter (the Text panel toolbar's search field and
/// dropdowns). A filter that hides the selected candidate clears the selection, so Next and the
/// properties only ever deal with candidates in the list.
fn toolbar_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, r: Rect, state: &mut State, view: &View) {
    use craft::ui::contract::{Bind, Entry, Props as _, Show as _, Sizing};
    use craft::ui::pickers::Select;
    use craft::ui::text::TextField;
    if r.width() < 310.0 {
        let n = usize::from(state.source != SourceFilter::All) + usize::from(state.filter != Filter::All) + usize::from(!state.search.is_empty());
        let caption = if n == 0 { tl!("Filters").to_owned() } else { tlf!("Filters · {n}", n) };
        let response = ui.push_id("vod-compact-filters", |ui| ui.put(r, egui::Button::new(&caption))).inner;
        app.auto.add_response("vod.filters", &response, &caption);
        egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            TextField::search(tl!("Search titles"), Bind::bound(&mut state.search)).placeholder(tl!("Search titles")).automation_key("vod.search").show(ui);
            ui.separator();
            ui.label(tl!("Source"));
            for (source, id) in SourceFilter::ALL.into_iter().zip(["all", "ai", "local", "manual"]) {
                let response = ui.selectable_value(&mut state.source, source, source.label());
                app.auto.add_response(&format!("vod.source.{id}"), &response, source.label());
            }
            ui.separator();
            ui.label(tl!("Filter"));
            for (filter, id) in Filter::ALL.into_iter().zip(["all", "pending", "kept", "skipped"]) {
                let response = ui.selectable_value(&mut state.filter, filter, filter.label());
                app.auto.add_response(&format!("vod.filter.{id}"), &response, filter.label());
            }
            let clear = ui.button(tl!("Clear filters"));
            app.auto.add_response("vod.filters.clear", &clear, tl!("Clear filters"));
            if clear.clicked() {
                state.source = SourceFilter::All;
                state.filter = Filter::All;
                state.search.clear();
                ui.close();
            }
        });
        clear_hidden_selection(state, view);
        return;
    }
    let filter_w = (r.width() * 0.275).floor().min(120.0);
    let search_w = (r.width() - 2.0 * filter_w - 12.0).clamp(0.0, 220.0);
    if search_w >= 40.0 {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(r.min + vec2(0.0, 2.0), vec2(search_w, 22.0))).id_salt("vod-search"));
        TextField::search(tl!("Search titles"), Bind::bound(&mut state.search))
            .placeholder(tl!("Search titles"))
            .width_chars((search_w / 8.0) as u16)
            .sizing(Sizing::FillWidth)
            .automation_key("vod.search")
            .show(&mut child);
    }
    if filter_w >= 60.0 {
        let slot = |x| Rect::from_min_size(pos2(x, r.min.y + 2.0), vec2(filter_w, 22.0));
        let mut source = ui.new_child(egui::UiBuilder::new().max_rect(slot(r.max.x - 2.0 * filter_w - 6.0)).id_salt("vod-source-filter"));
        let mut filter = ui.new_child(egui::UiBuilder::new().max_rect(slot(r.max.x - filter_w)).id_salt("vod-status-filter"));
        let sources = SourceFilter::ALL.map(|f| Entry::new(f, f.label()));
        let filters = Filter::ALL.map(|f| Entry::new(f, f.label()));
        Select::new(tl!("Source"), Bind::bound(&mut state.source), &sources).sizing(Sizing::FillWidth).automation_key("vod.source").show(&mut source);
        Select::new(tl!("Filter"), Bind::bound(&mut state.filter), &filters).sizing(Sizing::FillWidth).automation_key("vod.filter").show(&mut filter);
    }
    clear_hidden_selection(state, view);
}

/// Draggable split between the list and the properties (Effect Controls divider).
fn divider(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, r: Rect, content: Rect) {
    let t = Palette::of(ui);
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

const REVIEW_COMPACT: f32 = 28.0;
const REVIEW_ICON: f32 = 12.0;
const REVIEW_LABEL_GAP: f32 = 5.0;
const REVIEW_PADDING: f32 = 10.0;
const REVIEW_GAP: f32 = 7.0;
const NEXT_GAP: f32 = 12.0;
const REVIEW_GAPS: f32 = 2.0 * REVIEW_GAP + NEXT_GAP;

/// Pending / Keep / Skip and Next, from the start of `room`; with words while they fit in it, as
/// icons when narrower. Keep and Skip move on to the next pending candidate, as reviewing does.
/// Returns where the group ends.
fn review_group(
    app: &mut FilmcraftApp,
    ui: &mut egui::Ui,
    state: &mut State,
    view: &View,
    selected: Option<&Candidate>,
    room: Rect,
    widths: [f32; 4],
) -> (f32, usize) {
    let t = Palette::of(ui);
    let items = review_items();
    let font = Palette::ui(11.5);
    let icons_w = REVIEW_COMPACT * items.len() as f32 + REVIEW_GAPS;
    let full_w = widths.iter().sum::<f32>() + REVIEW_GAPS;
    let expansion = ((room.width() - icons_w) / (full_w - icons_w)).clamp(0.0, 1.0);
    let mut end = room.left() - 10.0;
    let mut fit = 0;
    let mut clicked = None;
    for ((status, id, label), w) in items.into_iter().zip(widths) {
        let x = if fit == 0 {
            room.left()
        } else if status.is_none() {
            end + NEXT_GAP
        } else {
            end + REVIEW_GAP
        };
        let width = REVIEW_COMPACT + (w - REVIEW_COMPACT) * expansion;
        if x + width > room.right() + 0.01 {
            break;
        }
        let r = Rect::from_min_size(pos2(x, room.top() + 4.0), vec2(width, 24.0));
        let enabled = review_enabled(status, selected, state, view);
        let resp = ui.add_enabled_ui(enabled, |ui| ui.interact(r, egui::Id::unique(("vod-review", id)), Sense::click())).inner;
        let resp = if enabled { resp.on_hover_text(label) } else { resp.on_disabled_hover_text(format!("{label}: {}", review_disabled_reason(status, view))) };
        let on = status.is_some_and(|s| selected.is_some_and(|c| c.status == s));
        let color = status.map_or(t.icon, |s| status_color(app, s));
        let fill = if on {
            color.gamma_multiply(0.35)
        } else if resp.hovered() && enabled {
            t.hover
        } else {
            t.field_bg
        };
        ui.painter().rect_filled(r, 12.0, fill);
        if on {
            ui.painter().rect_stroke(r, 12.0, egui::Stroke::new(1.0, color), egui::StrokeKind::Inside);
        }
        let ink = if !enabled {
            t.text_faint
        } else if on {
            color
        } else {
            t.icon
        };
        // Center the icon on its own until there is room for the whole label and both insets.
        let content = w - 2.0 * REVIEW_PADDING;
        let pad = (width - content) * 0.5;
        let slide = ((pad - 2.0) / 5.0).clamp(0.0, 1.0);
        let icon_x = r.center().x - (content - REVIEW_ICON) * 0.5 * slide;
        let icon_box = Rect::from_center_size(pos2(icon_x, r.center().y), vec2(REVIEW_ICON, REVIEW_ICON));
        match status {
            Some(s) => icons::paint(ui, icon_box, status_icon(s), ink),
            None => next_icon(ui.painter(), icon_box, ink),
        }
        if pad > 7.0 {
            let ink = if enabled { t.text } else { t.text_faint };
            let opacity = (pad - 7.0) / (REVIEW_PADDING - 7.0);
            ui.painter().text(pos2(icon_box.right() + REVIEW_LABEL_GAP, r.center().y), Align2::LEFT_CENTER, label, font.clone(), ink.gamma_multiply(opacity));
        }
        app.auto.add_response(id, &resp, label);
        if resp.clicked() && enabled && !on {
            clicked = Some(status);
        }
        end = r.right();
        fit += 1;
    }
    if let Some(status) = clicked {
        review_click(app, state, view, status);
    }
    (end, fit)
}

/// A review button's width with its words.
fn review_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), Palette::ui(11.5), Color32::WHITE).size().x + REVIEW_ICON + REVIEW_LABEL_GAP + 2.0 * REVIEW_PADDING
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

fn review_disabled_reason(status: Option<Status>, view: &View) -> &'static str {
    if view.review.candidates.is_empty() {
        tl!("No candidates yet")
    } else if status.is_none() {
        tl!("No matching candidates")
    } else {
        tl!("Select a candidate first")
    }
}

fn review_enabled(status: Option<Status>, selected: Option<&Candidate>, state: &State, view: &View) -> bool {
    if status.is_some() || selected.is_some() {
        return selected.is_some();
    }
    let query = state.search.to_lowercase();
    view.review.candidates.iter().any(|c| matches_candidate(state, c, &query))
}

/// A review button pressed: Pending just marks; Keep and Skip go on to the next pending; Next
/// selects the next candidate.
fn review_click(app: &mut FilmcraftApp, state: &mut State, view: &View, status: Option<Status>) {
    match status {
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
    let t = Palette::of(ui);
    ui.painter().line_segment([bar.left_top(), bar.right_top()], egui::Stroke::new(1.0, t.separator));
    let selected = state.selected.and_then(|id| view.review.candidates.iter().find(|c| c.id == id)).cloned();
    let kept = view.review.candidates.iter().filter(|c| c.status == Status::Keep).count();
    // right: export pill, then icon tools from right to left
    let export_label = tlf!("Export {count}", count = kept);
    let ew = (ui.painter().layout_no_wrap(export_label.clone(), Palette::semibold(12.0), t.text).size().x + 28.0).min(bar.width() * 0.35);
    let er = Rect::from_min_size(pos2((bar.max.x - 6.0 - ew).max(bar.min.x), bar.min.y + 4.0), vec2(ew, 24.0));
    if pill(app, ui, er, "vod.export", (&export_label, 12.0), false, (kept == 0).then_some(tl!("Keep at least one candidate first"))) {
        export(app, ui.ctx(), state, view);
    }
    let mut rx = er.min.x - 8.0;
    let tools = [
        (Icon::Camera, "vod.frame", tl!("Export Frame"), None),
        (Icon::Trash, "vod.delete", tl!("Delete candidate"), selected.is_none().then_some(tl!("Select a candidate first"))),
        (
            Icon::Plus,
            "vod.add",
            tl!("Add candidate from Source In/Out"),
            (view.group && view.group_status.version_id.is_none()).then_some(tl!("Import subtitles or transcribe this group stream locally")),
        ),
    ];
    // Reserve the full review group before expanding analysis. Secondary tools can share the overflow menu.
    let (want, least) = analysis::pill_target(app, ui, state, view.item);
    let widths = review_items().map(|(_, _, label)| review_width(ui, label));
    let review_full = widths.iter().sum::<f32>() + REVIEW_GAPS;
    let tools_width = tools.len() as f32 * 28.0 + 4.0;
    let room = rx - bar.min.x - 6.0 - 10.0 - tools_width;
    let target = if want == least {
        want.min((room + tools_width).max(analysis::COMPACT_W))
    } else {
        (room - review_full).min(want).max(least).min(room.max(analysis::COMPACT_W))
    };
    // a change of mode slides the pill for a moment; otherwise it follows the panel's edge closely
    let ease = if craft::ui::runtime::env::Env::of(ui).motion.mode == craft::behavior::MotionMode::Full {
        ui.style().animation_time * if analysis::sliding(state, ui.input(|i| i.time)) { 2.5 } else { 1.0 }
    } else {
        0.0
    };
    let analysis_w = ui.ctx().animate_value_with_time(egui::Id::unique("vod-analyze-width"), target, ease);
    // middle: the review chips and Next, so reviewing never needs the properties scrolled
    let mut review_room = bar;
    review_room.min.x += 6.0 + analysis_w + 10.0;
    review_room.max.x = rx - 32.0; // 24 for the overflow button and 8 for separation
    let (review_end, review_fit) = review_group(app, ui, state, view, selected.as_ref(), review_room, widths);
    let left_end = review_end + 8.0;
    let hidden_review = &review_items()[review_fit..];
    let slots = ((rx - left_end + 4.0) / 28.0).floor().max(0.0) as usize;
    let shown = if slots >= tools.len() + usize::from(!hidden_review.is_empty()) { tools.len() } else { slots.saturating_sub(1) };
    let mut clicked = None;
    for &(icon, id, tip, disabled) in &tools[..shown] {
        let r = Rect::from_min_size(pos2(rx - 24.0, bar.min.y + 5.0), vec2(24.0, 22.0));
        if tool(app, ui, r, icon, id, tip, disabled) {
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
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "»", Palette::semibold(14.0), t.icon);
        app.auto.add_response("vod.more", &resp, more);
        egui::Popup::menu(&resp).show(|ui| {
            for &(status, id, label) in hidden_review {
                let enabled = review_enabled(status, selected.as_ref(), state, view);
                let b = ui.add_enabled(enabled, egui::Button::new(label)).on_disabled_hover_text(review_disabled_reason(status, view));
                app.auto.add_response(&format!("{id}.menu"), &b, label);
                if b.clicked() {
                    review_choice = Some(status);
                    ui.close();
                }
            }
            for &(_, id, tip, disabled) in &tools[shown..] {
                let b = ui.add_enabled(disabled.is_none(), egui::Button::new(tip));
                let b = if let Some(reason) = disabled { b.on_disabled_hover_text(reason) } else { b };
                app.auto.add_response(&format!("{id}.menu"), &b, tip);
                if b.clicked() {
                    clicked = Some(id);
                    ui.close();
                }
            }
        });
    }
    if let Some(status) = review_choice {
        review_click(app, state, view, status);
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

fn export(app: &mut FilmcraftApp, ctx: &egui::Context, state: &mut State, view: &View) {
    let Some(folder) = filmcraft_engine::desktop_folders::exports(&app.session) else {
        app.ui.status = tl!("Choose an exports folder in Settings > Default Folders.").into();
        return;
    };
    queue_export(app, ctx, state, json!({"item": view.item.0, "path": folder.to_string_lossy(), "group": view.group}));
}

fn queue_export(app: &mut FilmcraftApp, ctx: &egui::Context, state: &mut State, params: Value) {
    let Some(mut result) = run(app, "vod.export", params) else { return };
    if let Some(confirmation) = result.get_mut("confirmation") {
        state.export_confirmation = Some(confirmation.take());
        return;
    }
    if run(app, "export.queue.start", json!({"ids": result["added"]})).is_some() {
        app.ui.status = tlf!("Exporting {count} clips…", count = result["added"].as_array().map_or(0, Vec::len));
    }
    // Keep the recording and selection visible while the status bar tracks the queue.
    ctx.request_repaint();
}

fn export_dialog(app: &mut FilmcraftApp, ctx: &egui::Context, state: &mut State, view: &View, t: &Palette) {
    let Some(confirmation) = &state.export_confirmation else { return };
    if confirmation["item"].as_u64() != Some(view.item.0) || confirmation["group"].as_bool() != Some(view.group) {
        state.export_confirmation = None;
        return;
    }
    let mut confirm = false;
    let mut cancel = false;
    let dialog = egui::Modal::new(egui::Id::unique("vod-export-confirmation")).frame(style::modal_frame(t)).show(ctx, |ui| {
        ui.set_width(440.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            ui.label(egui::RichText::new(tl!("Confirm Clip Export")).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(10.0);
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for (field, label) in [
                    ("sourceRanges", tl!("These clips have empty or deleted edits and will use the original recording ranges.")),
                    ("withoutSubtitles", tl!("These clips will export without subtitles because their saved subtitle versions are missing.")),
                ] {
                    if let Some(clips) = confirmation[field].as_array().filter(|clips| !clips.is_empty()) {
                        ui.label(label);
                        for clip in clips {
                            if let Some(title) = clip["title"].as_str() {
                                ui.label(title);
                            }
                        }
                    }
                }
            });
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                confirm = style::dialog_button(ui, "vod.export.confirm", tl!("Export Batch"), true);
                cancel = style::dialog_button(ui, "vod.export.cancel", tl!("Cancel"), false);
            });
        });
    });
    if cancel || dialog.should_close() {
        state.export_confirmation = None;
    } else if confirm && let Some(confirmation) = state.export_confirmation.take() {
        let mut params = json!({"item":view.item.0, "path":confirmation["path"], "group":view.group});
        params["confirm"] = confirmation;
        queue_export(app, ctx, state, params);
    }
}

fn matches_candidate(state: &State, c: &Candidate, query: &str) -> bool {
    state.filter.admits(c.status) && state.source.admits(c.source) && (query.is_empty() || c.title.to_lowercase().contains(query))
}

fn clear_hidden_selection(state: &mut State, view: &View) {
    if let Some(id) = state.selected {
        let query = state.search.to_lowercase();
        if !view.review.candidates.iter().any(|c| c.id == id && matches_candidate(state, c, &query)) {
            state.selected = None;
            state.applied = None;
        }
    }
}

/// Visible candidates in list order (filter and search applied).
pub(super) fn visible<'a>(state: &State, view: &'a View) -> Vec<&'a Candidate> {
    let q = state.search.to_lowercase();
    view.review.candidates.iter().filter(|c| matches_candidate(state, c, &q)).collect()
}

pub(super) fn select(app: &mut FilmcraftApp, state: &mut State, view: &View, id: u64) {
    app.stop_source();
    if let Some(result) = run(app, "vod.review.select", json!({"item": view.item.0, "id": id})) {
        show_selection(app, state, id, &result);
    }
}

fn show_selection(app: &mut FilmcraftApp, state: &mut State, id: u64, result: &Value) {
    state.selected = Some(id);
    state.reveal = true;
    let (a, b) = (Tick(result["in"].as_i64().unwrap_or_default()), Tick(result["out"].as_i64().unwrap_or_default()));
    state.applied = Some((id, a, b));
    state.last_marks = Some((Some(a), Some(b)));
    // Keep keyboard focus here so the review shortcuts continue to work.
    let focused = app.ui.focused;
    app.show_panel(crate::dock::PanelKind::Source);
    app.ui.focused = focused;
}

pub(super) fn audition(app: &mut FilmcraftApp, view: &View, c: &Candidate) {
    if let Err(e) = app.play_source_explicit_range(view.item, Tick(c.start), Tick(c.end)) {
        app.ui.status = crate::i18n::vod_text(&e).into_owned();
    }
}

/// Mark the selected candidate and move on to the next pending one.
pub(super) fn review_and_advance(app: &mut FilmcraftApp, state: &mut State, view: &View, s: Status) {
    let Some(id) = state.selected else { return };
    let shown = visible(state, view);
    let Some(at) = shown.iter().position(|c| c.id == id) else { return };
    if run(app, "vod.candidate.set", json!({"item": view.item.0, "id": id, "status": s})).is_none() {
        return;
    }
    let successors = || shown.iter().skip(at + 1).chain(shown.iter().take(at));
    let next = if s == Status::Pending { None } else { successors().find(|c| c.status == Status::Pending) };
    let next = if next.is_none() && !state.filter.admits(s) { successors().next() } else { next };
    if let Some(next) = next.map(|c| c.id) {
        select(app, state, view, next);
        state.reveal_top = true;
    } else if !state.filter.admits(s) {
        state.selected = None;
        state.applied = None;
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
    let mut params = json!({"item": view.item.0, "start": start.0, "end": end.0});
    if view.group {
        let Some(version) = view.group_status.version_id else { return false };
        params["group_version_id"] = json!(version);
    }
    let Some(id) = run(app, "vod.candidate", params).and_then(|r| r["newest"].as_u64()) else {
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
