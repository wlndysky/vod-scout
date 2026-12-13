//! Theme and drawing for the review panel's custom geometry.

use craft::behavior::cursor::IconId;
use craft::ui::buttons::IconButton;
use craft::ui::contract::{Props as _, Show as _};
use craft::ui::primitives::{IconSpec, paint_icon};
use craft::ui::runtime::env::Env;
use craft::ui::style::{StyleColor, rgba_color};
use egui::{Color32, FontId, Pos2, Rect, Response, Ui};

#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub app_bg: Color32,
    pub panel_bg: Color32,
    pub field_bg: Color32,
    pub hover: Color32,
    pub row_alt: Color32,
    pub row_selected: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub danger: Color32,
    pub focus: Color32,
    pub icon: Color32,
    pub on_accent: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub hot_text: Color32,
    pub playhead: Color32,
    pub separator: Color32,
}

impl Palette {
    pub fn of(ui: &Ui) -> Self {
        let env = Env::of(ui);
        let c = &env.tokens.color;
        let color = rgba_color;
        Self {
            app_bg: color(c.surface.background),
            panel_bg: color(c.surface.panel),
            field_bg: color(c.surface.control),
            hover: color(c.state.hover),
            row_alt: color(c.state.stripe),
            row_selected: color(c.state.selected),
            accent: color(c.accent.solid),
            accent_hover: color(c.accent.hover),
            danger: color(c.status.bad.on_neutral),
            focus: color(c.line.focus),
            icon: color(c.text.muted),
            on_accent: color(c.text.on_accent),
            text: color(c.text.normal),
            text_dim: color(c.text.muted),
            text_faint: color(c.text.faint),
            hot_text: color(c.accent.text),
            playhead: color(c.overlay.cursor),
            separator: color(c.line.divider),
        }
    }

    pub fn ui(size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn semibold(size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn mono(size: f32) -> FontId {
        FontId::monospace(size)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Camera,
    Check,
    ChevronDown,
    ChevronRight,
    CircleOutline,
    Clock,
    Close,
    Film,
    Info,
    Play,
    Plus,
    Sparkle,
    Trash,
}

impl Icon {
    fn id(self) -> IconId {
        IconId::new(match self {
            Self::Camera => "camera",
            Self::Check => "check",
            Self::ChevronDown => "chevron_down",
            Self::ChevronRight => "chevron_right",
            Self::CircleOutline => "circle",
            Self::Clock => "clock",
            Self::Close => "close",
            Self::Film => "film",
            Self::Info => "info",
            Self::Play => "play",
            Self::Plus => "plus",
            // Same single, filled four-point silhouette as the pre-Craft VOD icon.
            Self::Sparkle => "sparkle_filled",
            Self::Trash => "trash",
        })
    }
}

pub(crate) fn paint(ui: &Ui, rect: Rect, icon: Icon, color: Color32) {
    let env = Env::of(ui);
    paint_icon(ui.painter(), &env.tokens, env.direction, rect, &IconSpec::svg(icon.id()).color(StyleColor(color)));
}

pub(crate) fn icon_button(ui: &mut Ui, icon: Icon, active: bool, label: &str, key: String) -> Response {
    IconButton::new(icon.id()).label(label.to_owned()).tooltip(label.to_owned()).selected(active).automation_key(key).show(ui).response
}

pub(crate) fn placeholder(ui: &Ui, rect: Rect, palette: &Palette, text: &str) {
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, Palette::ui(12.0), palette.text_faint);
}

pub(crate) fn modal_frame(palette: &Palette) -> egui::Frame {
    egui::Frame::new().fill(palette.panel_bg).stroke(egui::Stroke::new(1.0, palette.separator)).corner_radius(10)
}

pub(crate) fn dialog_button(ui: &mut Ui, key: &'static str, label: &str, primary: bool) -> bool {
    use craft::theme::variant::Variant;
    let variant = if primary { Variant::PRIMARY } else { Variant::SECONDARY };
    craft::ui::contract::clicked(&craft::ui::buttons::Button::new(label.to_owned()).variant(variant).automation_key(key).show(ui))
}

pub(crate) fn row_label(ui: &Ui, at: Pos2, text: &str, width: f32, font: FontId, color: Color32) {
    if width <= 0.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    let galley = ui.painter().layout_job(job);
    let y = at.y - galley.size().y * 0.5;
    ui.painter().galley(egui::pos2(at.x, y), galley, color);
}
