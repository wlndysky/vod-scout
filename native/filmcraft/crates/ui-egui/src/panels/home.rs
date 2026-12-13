//! Home page, behind the header's house: starting a project, opening one from a file, and recent
//! projects. With no project open it is the launch screen. The Import tab adds media to an open
//! project. The open project's row in Recent Projects returns to the editor on a click and closes
//! the project through its Close button or context menu.

mod recent;

use craft::behavior::{IconId, keyed};
use craft::theme::variant::{Emphasis, Tone};
use craft::theme::{ControlSize, Variant};
use craft::ui::buttons::IconButton;
use craft::ui::contract::{ActivateOn, Bind, CollectionEvent, Gap, Props as _, Show as _, ShowCollection as _, ShowContainer as _};
use craft::ui::display::Text;
use craft::ui::layout_components::Stack;
use craft::ui::list::{ThumbAspect, ThumbSize};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::env::Env;
use craft::ui::runtime::open::{OpenRequest, request_open};
use craft::ui::shell::{RecentRows, RecentSort, RecentView, StartLayout, StartPlace, StartScreen};
use craft::ui::style::{Ink, TypeRole, UiTokens};
use craft::ui::tile_grid::{CardText, GridZoom, Tile, TileGrid};
use serde_json::json;

use crate::FilmcraftApp;
use recent::RecentAction;

/// A source card's picture is this many glyphs (the large thumbnail step) wide: production's cards were about 260
/// points wide, the picture the card's roomy padding in from each side.
const SOURCE_CARD_GLYPHS: f32 = 4.75;

/// A source card's picture frame is 16:9.
const SOURCE_CARD_ASPECT: f32 = 16.0 / 9.0;

/// A glyph card's glyph is this share of its picture's height.
const SOURCE_GLYPH_SHARE: f32 = 0.7;

/// The card that opens a project file through the Open dialog.
const OPEN: &str = "file.open";

/// The Open Project… card's wait: the `document_epoch` at the card's click, and the pass Home last showed it.
const OPEN_WAIT: &str = "filmcraft.home.openProject";

/// After Open Project…, the editor shows the project the dialog opened. Kept from the card's click (holding the
/// `document_epoch` then) until a project opens or Home stops showing. The pick's answer alone doesn't end it: in the
/// browser the picked file is read after the dialog closes, and only then opens.
fn follow_open(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let id = egui::Id::unique(OPEN_WAIT);
    let Some((epoch, seen)) = ctx.data(|d| d.get_temp::<(u64, u64)>(id)) else { return };
    let pass = ctx.cumulative_pass_nr();
    // Home was away for a pass: a project opened since was not this card's.
    if seen + 1 < pass {
        ctx.data_mut(|d| d.remove::<(u64, u64)>(id));
        return;
    }
    if app.session.document_epoch != epoch && app.project_open() {
        app.ui.mode = crate::state::Mode::Edit;
        ctx.data_mut(|d| d.remove::<(u64, u64)>(id));
    } else {
        ctx.data_mut(|d| d.insert_temp(id, (epoch, pass)));
    }
}

/// Opens the Open dialog for the Open Project… card; [`follow_open`] shows the project it opens.
fn open_project(app: &mut FilmcraftApp, ctx: &egui::Context) {
    let epoch = app.session.document_epoch;
    match crate::menus::invoke(app, ctx, OPEN, json!({})) {
        Ok(_) => {
            let pass = ctx.cumulative_pass_nr();
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(OPEN_WAIT), (epoch, pass)));
        }
        Err(e) => app.status(e),
    }
}

/// Closes the open project as File ▸ Close Project does: the same command, so unsaved changes ask first, and Home
/// shows no project once it closes.
fn close(app: &mut FilmcraftApp, ctx: &egui::Context) {
    if let Err(e) = crate::menus::invoke(app, ctx, "file.closeProject", json!({})) {
        app.status(e);
    }
}

/// The red Close box at the end of the open project's row. It appears on pointer hover or while
/// the row or box has keyboard focus. Returns whether it was pressed.
pub(super) fn close_box(
    ui: &mut egui::Ui,
    (area, anchor): (egui::Rect, egui::Rect),
    item: egui::Id,
    (side, corner): (f32, f32),
    name: &str,
    key: &str,
) -> bool {
    let id = egui::Id::unique(("filmcraft.home.close", key));
    let ctx = ui.ctx().clone();
    let had_focus = ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    if !(ui.rect_contains_pointer(area) || ctx.memory(|m| m.has_focus(item)) || had_focus) {
        return false;
    }
    let at = egui::Rect::from_min_size(egui::pos2(anchor.right() - side, anchor.top()), egui::Vec2::splat(side));
    // The button gives the box its role, name, focus, key and automation id, drawn fully transparent: the face is
    // painted below, and the see-through tab must not show the button's own glyph or hover fill.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(at).id_salt(id));
    child.set_opacity(0.0);
    let button = IconButton::new(IconId::new("close"))
        .label(tlf!("Close {name}", name))
        .tooltip(tl!("Close").to_string())
        .variant(Variant::look(Emphasis::Ghost, Tone::Bad))
        .size(ControlSize::Sm)
        .automation_key(key)
        .show(&mut child);
    // Read before taking the context's data lock: `has_focus` reads the context too.
    let focused = button.response.has_focus();
    ctx.data_mut(|d| d.insert_temp(id, focused));
    let env = Env::of(ui);
    let sx = craft::ui::style::StyleCx::of_env(&ctx, &env);
    let tokens = sx.tokens;
    let color = |rgba| sx.color(rgba).egui();
    // The theme's two text inks, the darker and the lighter, so the tab reads the same in either appearance.
    let (normal, inverse) = (color(tokens.color.text.normal), color(tokens.color.text.on_inverse));
    let luma = |c: egui::Color32| u32::from(c.r()) * 3 + u32::from(c.g()) * 6 + u32::from(c.b());
    let (dark, light) = if luma(normal) < luma(inverse) { (normal, inverse) } else { (inverse, normal) };
    let hot = button.response.hovered() || focused;
    let (fill, ink) = if hot {
        (color(tokens.color.status.bad.solid), dark)
    } else {
        // A dark wash a little over half strength, and the light ink greyed a third of the way to the dark.
        (dark.gamma_multiply(0.55), light.lerp_to_gamma(dark, 0.3))
    };
    let rounding = egui::CornerRadius { ne: corner.round() as u8, sw: UiTokens::corner(tokens.shape.radius.control).sw, ..egui::CornerRadius::ZERO };
    let painter = ui.painter();
    painter.rect_filled(at, rounding, fill);
    let arm = at.shrink(side * 0.32);
    let stroke = egui::Stroke::new(tokens.stroke.thick, ink);
    painter.line_segment([arm.left_top(), arm.right_bottom()], stroke);
    painter.line_segment([arm.right_top(), arm.left_bottom()], stroke);
    if focused {
        painter.rect_stroke(at, rounding, egui::Stroke::new(tokens.stroke.focus, color(tokens.color.line.focus)), egui::StrokeKind::Inside);
    }
    craft::ui::contract::clicked(&button)
}

/// Shows the Home page: its starting points and recent projects.
pub fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    follow_open(app, &ctx);
    // The recent list holds the open project's path as `Session::path` gives it.
    let open = app.project_open();
    let open_path = if open { app.session.path.clone() } else { None };
    let rows = recent::rows(&ctx, &app.session.prefs.general.recent_projects, &app.session.services);
    let cards = [("file.newProject", tl!("New Project"), "new_file"), (OPEN, tl!("Open Project…"), "folder")];
    let mut card_action = None;
    let mut recent_action = None;
    let _ = StartScreen::new(Bind::given(RecentView::List), Bind::given(RecentSort::Opened), &[])
        .layout(StartLayout::Greeting)
        .recent_rows(RecentRows::Inline)
        .offers_new(false)
        .offers_open(false)
        // The recent projects are the page's own table, with their details in columns.
        .max_recent(0)
        .section(StartPlace::BeforeRecent, |ui, _| {
            Stack::new().gap(Gap::PageSection).fill_width().show(ui, |ui, _| {
                Stack::new().gap(Gap::CardRow).fill_width().show(ui, |ui, _| {
                    Text::new(tl!("Home")).role(TypeRole::PageTitle).show(ui);
                    let source = keyed(&cards, |card| card.0);
                    let result = TileGrid::new(tl!("Start a project"))
                        .card()
                        .card_text(CardText::Source)
                        .thumb_size(ThumbSize::Large)
                        .zoom(GridZoom::Fixed(f64::from(SOURCE_CARD_GLYPHS)))
                        .aspect(SOURCE_CARD_ASPECT)
                        .activate(ActivateOn::Click)
                        .natural_height(true)
                        .show_items(ui, &source, &mut |key, _| {
                            let Some((cmd, title, icon)) = cards.iter().find(|card| card.0 == *key) else { return Tile::new("") };
                            let glyph = IconSpec::svg(IconId::new(icon)).ink(Ink::Accent);
                            Tile::new(*title).automation_key(format!("home.{cmd}")).thumb(ThumbAspect::new(16, 9), move |cx, rect| {
                                let side = rect.height() * SOURCE_GLYPH_SHARE;
                                cx.icon(egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(side)), &glyph);
                            })
                        });
                    for event in result.response.events {
                        if let CollectionEvent::Activate(key) = event {
                            card_action = Some(key);
                        }
                    }
                });
                if let Some(action) = recent::show(ui, &rows, open_path.as_deref()) {
                    recent_action = Some(action);
                }
            });
        })
        .show(ui);
    if card_action == Some(OPEN) {
        open_project(app, &ctx);
    } else if let Some(cmd) = card_action {
        match crate::menus::invoke(app, &ctx, cmd, json!({})) {
            // A prompt answers first; the page stays until a project opens.
            Ok(reply) if reply.get("dialog").is_some() => {}
            Ok(_) => app.ui.mode = crate::state::Mode::Edit,
            Err(e) => app.status(e),
        }
    }
    match recent_action {
        // The open project's row goes back into it, as it stands, not as its file last saved it.
        Some(RecentAction::Open(path)) if open_path.as_deref() == Some(path.as_str()) => app.ui.mode = crate::state::Mode::Edit,
        Some(RecentAction::Close) => close(app, &ctx),
        Some(RecentAction::Open(path)) => {
            if super::save_prompts::ask_before_open(app, &ctx, &path, true, Vec::new()).is_none() {
                match crate::menus::invoke(app, &ctx, "file.open", json!({"path": path})) {
                    Ok(_) => app.ui.mode = crate::state::Mode::Edit,
                    Err(e) => app.status(e),
                }
            }
        }
        Some(RecentAction::Remove(path)) => {
            if let Err(e) = crate::menus::invoke(app, &ctx, "file.removeRecent", json!({"path": path})) {
                app.status(e);
            }
        }
        Some(RecentAction::Clear) => {
            if let Err(e) = crate::menus::invoke(app, &ctx, "file.clearRecent", json!({})) {
                app.status(e);
            }
        }
        Some(RecentAction::Reveal(path)) => request_open(&ctx, OpenRequest::Reveal(path.into())),
        None => {}
    }
}
