//! The recording overview strip: the whole recording at a glance — subtitle density or
//! danmaku heat on top, candidate ranges below, the Source playhead across. Click or drag to seek.

use super::style::Palette;
use super::{State, View, select, status_color, tc};
use crate::FilmcraftApp;
use egui::{Color32, Rect, Sense, Shape, Stroke, pos2, vec2};
use filmcraft_time::Tick;
use serde_json::json;

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = Palette::of(ui);
    ui.painter().rect_filled(rect, 3.0, t.app_bg);
    let inner = rect.shrink2(vec2(6.0, 4.0));
    let top = Rect::from_min_max(inner.min, pos2(inner.max.x, inner.max.y - 12.0));
    let lane = Rect::from_min_max(pos2(inner.min.x, inner.max.y - 9.0), inner.max);
    let duration = view.duration.0.max(1) as f64;
    let x_of = |time: Tick| inner.min.x + (time.0 as f64 / duration).clamp(0.0, 1.0) as f32 * inner.width();
    let painter = ui.painter_at(rect);

    // Top: danmaku heat when there is danmaku, else how much is spoken (subtitle coverage).
    let (values, fill, stroke) = if view.heat.is_empty() {
        (&view.density, t.text_faint.gamma_multiply(0.35), t.text_faint)
    } else {
        (&view.heat, t.accent.gamma_multiply(0.3), t.accent)
    };
    if values.iter().any(|v| *v > 0.0) {
        let n = values.len().max(1) as f32;
        let pts: Vec<_> = values.iter().enumerate().map(|(i, v)| pos2(top.min.x + (i as f32 + 0.5) / n * top.width(), top.max.y - v * top.height())).collect();
        for w in pts.windows(2) {
            painter.add(Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, top.max.y), pos2(w[0].x, top.max.y)], fill, Stroke::NONE));
        }
        painter.add(Shape::line(pts, Stroke::new(1.0, stroke)));
    } else {
        painter.text(top.center(), egui::Align2::CENTER_CENTER, tl!("No subtitles or danmaku yet"), super::style::Palette::ui(11.0), t.text_faint);
    }

    // Lane: the listed candidates (filters applied) in their status colours; the selected one outlined.
    painter.rect_filled(lane, 2.0, t.panel_bg);
    let mut hit = Vec::new();
    for c in super::visible(state, view) {
        let r = Rect::from_min_max(pos2(x_of(Tick(c.start)), lane.min.y), pos2(x_of(Tick(c.end)).max(x_of(Tick(c.start)) + 2.0), lane.max.y));
        painter.rect_filled(r, 1.0, status_color(app, c.status));
        if state.selected == Some(c.id) {
            painter.rect_stroke(r.expand(1.0), 1.0, Stroke::new(1.0, t.text), egui::StrokeKind::Outside);
        }
        hit.push((r.expand2(vec2(1.0, 3.0)), c.id));
    }

    // Playhead of the Source monitor, when it shows this recording.
    let on_source = app.session.state.source_item.and_then(|id| filmcraft_engine::vod::root(&app.session, id).ok()) == Some(view.item);
    if on_source {
        let x = x_of(app.session.state.source_playhead);
        painter.line_segment([pos2(x, rect.min.y + 2.0), pos2(x, rect.max.y - 2.0)], Stroke::new(1.0, t.playhead));
    }

    let resp = ui.interact(rect, egui::Id::unique("vod-overview"), Sense::click_and_drag());
    let time_at = |x: f32| Tick(((((x - inner.min.x) / inner.width().max(1.0)).clamp(0.0, 1.0) as f64) * duration) as i64);
    if let Some(p) = resp.hover_pos() {
        let time = time_at(p.x);
        let hovered = hit.iter().rev().find(|(r, _)| r.contains(p)).and_then(|(_, id)| view.review.candidates.iter().find(|c| c.id == *id));
        let tip = match hovered {
            Some(c) => format!("{}\n{}", c.title, tc(Tick(c.start), view.rate)),
            None => tc(time, view.rate),
        };
        resp.clone().on_hover_text_at_pointer(tip);
        painter.line_segment([pos2(p.x, inner.min.y), pos2(p.x, inner.max.y)], Stroke::new(1.0, Color32::from_white_alpha(60)));
    }
    let name = tl!("Recording overview");
    app.auto.add_response("vod.overview", &resp, name);
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.clicked() || resp.dragged()) {
        if resp.clicked()
            && let Some((_, id)) = hit.iter().rev().find(|(r, _)| r.contains(p))
        {
            select(app, state, view, *id);
            return;
        }
        if !on_source {
            super::run(app, "source.open", json!({"item": view.item.0}));
        }
        let time = view.rate.snap(time_at(p.x));
        super::run(app, "source.setPlayhead", json!({"time": time.0}));
    }
}
