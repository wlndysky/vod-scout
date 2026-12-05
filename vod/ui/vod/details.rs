//! The selected candidate's properties, as compact Effect Controls property rows: title (its
//! alternatives behind a ▾), range with duration, reason, then the clip's subtitles, one line each,
//! that jump there. Status lives in the footer, beside Next.

use super::{State, View, origin_label, run, tc};
use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::panels::effect_controls::{row_label, row_line};
use crate::theme::Tokens;
use egui::{Align2, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{self, Origin};
use filmcraft_time::Tick;
use serde_json::json;

const ROW_H: f32 = 24.0;
const LINE_H: f32 = 20.0;
/// The properties' default height: the three rows and three subtitle lines.
pub(super) const DEFAULT_H: f32 = 3.0 * ROW_H + 3.0 * LINE_H + 12.0;

/// Where values start: the labels' column, as wide as Effect Controls would make it.
fn value_x(r: Rect) -> f32 {
    r.min.x + (r.width() * 0.22).clamp(52.0, 84.0)
}

/// A row with its label; returns the value rect.
fn row(ui: &mut egui::Ui, label: &str, t: &Tokens) -> Rect {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    row_line(ui, r, &r, t);
    let vx = value_x(r);
    row_label(ui, pos2(r.min.x + 12.0, r.center().y), label, vx - r.min.x - 18.0, Tokens::ui(12.0), t.text_dim);
    Rect::from_min_max(pos2(vx, r.min.y + 1.0), pos2(r.max.x - 8.0, r.max.y - 1.0))
}

/// Jump the Source monitor to `time` in this recording; when the candidate's edit sequence is the
/// one open, its playhead (Program monitor and timeline) goes to the same moment too.
fn seek(app: &mut FilmcraftApp, view: &View, c: &vod::Candidate, time: Tick) {
    if app.session.state.source_item != Some(view.item) {
        run(app, "source.open", json!({"item": view.item.0}));
    }
    run(app, "source.setPlayhead", json!({"time": time.0}));
    let Some(sequence) = c.edit_sequence.filter(|s| app.session.state.active_sequence == Some(*s)) else { return };
    let at = app.session.project.sequence(sequence).and_then(|q| {
        q.video_tracks
            .iter()
            .chain(q.audio_tracks.iter())
            .flat_map(|t| &t.items)
            .find(|clip| clip.item == view.item && clip.source_in <= time && time < clip.source_in + clip.duration)
            .map(|clip| clip.start + (time - clip.source_in))
    });
    if let Some(at) = at {
        run(app, "playhead.set", json!({"time": at.0}));
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    let Some(c) = state.selected.and_then(|id| view.review.candidates.iter().find(|c| c.id == id)).cloned() else {
        crate::dock::placeholder(ui, rect, &t, tl!("Select a candidate to see its properties"));
        return;
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(0.0, 2.0))).id_salt("vod-details"));
    let ui = &mut child;
    ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
    ui.spacing_mut().scroll = egui::style::ScrollStyle::floating();
    egui::ScrollArea::vertical().id_salt("vod-details-scroll").auto_shrink([false, false]).show(ui, |ui| {
        title_row(app, ui, state, view, &c);
        range_row(app, ui, view, &c);
        reason_row(app, ui, view, &c);
        subtitle_lines(app, ui, view, &c);
    });
}

/// Title, typed into a draft and written on Enter / focus loss (as Metadata fields are); the ▾
/// offers the alternative titles.
fn title_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, view: &View, c: &vod::Candidate) {
    let t = app.tokens;
    let value = row(ui, tl!("Title"), &t);
    let alts = !c.alt_titles.is_empty();
    let field = if alts { Rect::from_min_max(value.min, pos2(value.max.x - 22.0, value.max.y)) } else { value };
    let key = egui::Id::unique(("vod-title", c.id));
    let mut text = state.title.as_ref().filter(|(id, _)| *id == c.id).map_or_else(|| c.title.clone(), |(_, s)| s.clone());
    let edit = egui::TextEdit::singleline(&mut text).id(key).font(Tokens::ui(12.0)).frame(egui::Frame::NONE).desired_width(field.width());
    let resp = crate::widgets::accessible_name(ui.put(field, edit), tl!("Title"));
    app.auto.add_response("vod.title", &resp, tl!("Title"));
    if resp.has_focus() {
        state.title = Some((c.id, text.clone()));
    }
    if resp.lost_focus() {
        state.title = None;
        if text.trim() != c.title && !text.trim().is_empty() {
            run(app, "vod.candidate.set", json!({"item": view.item.0, "id": c.id, "title": text}));
        }
    }
    if !alts {
        return;
    }
    let r = Rect::from_center_size(pos2(value.max.x - 10.0, value.center().y), vec2(20.0, 20.0));
    let tip = tl!("Alternative titles");
    let menu = ui.interact(r, egui::Id::unique(("vod-alts", c.id)), Sense::click()).on_hover_text(tip);
    if menu.hovered() {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    icons::paint(ui.painter(), r.shrink(5.0), Icon::ChevronDown, t.icon);
    app.auto.add_response("vod.altTitles", &menu, tip);
    let mut chosen = None;
    egui::Popup::menu(&menu).show(|ui| {
        for (i, alt) in c.alt_titles.iter().enumerate() {
            let b = ui.button(alt);
            app.auto.add_response(&format!("vod.altTitle.{i}"), &b, alt);
            if b.clicked() {
                chosen = Some(alt.clone());
                ui.close();
            }
        }
    });
    if let Some(alt) = chosen {
        run(app, "vod.candidate.set", json!({"item": view.item.0, "id": c.id, "title": alt}));
    }
}

/// In → Out · duration on one line; In and Out jump the Source monitor there (the range itself is
/// refined with the Source monitor's In/Out marks).
fn range_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &View, c: &vod::Candidate) {
    let t = app.tokens;
    let value = row(ui, tl!("Range"), &t);
    let mono = Tokens::mono(11.0);
    let mut x = value.min.x;
    for (time, id, label) in [(Tick(c.start), "vod.range.in", tl!("Go to In")), (Tick(c.end), "vod.range.out", tl!("Go to Out"))] {
        let text = tc(time, view.rate);
        let w = ui.painter().layout_no_wrap(text.clone(), mono.clone(), t.text).size().x;
        let r = Rect::from_min_size(pos2(x, value.min.y), vec2(w, value.height()));
        let resp = ui.interact(r, egui::Id::unique(("vod-range", id, c.id)), Sense::click()).on_hover_text(label);
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, &text, mono.clone(), if resp.hovered() { t.accent_hover } else { t.hot_text });
        app.auto.add_response(id, &resp, &format!("{label} {text}"));
        if resp.clicked() {
            seek(app, view, c, time);
        }
        x = r.max.x + 6.0;
        if id == "vod.range.in" {
            ui.painter().text(pos2(x, value.center().y), Align2::LEFT_CENTER, "→", Tokens::ui(11.0), t.text_faint);
            x += 18.0;
        }
    }
    let duration = tlf!("· {duration}", duration = tc(Tick(c.end - c.start), view.rate));
    ui.painter().text(pos2(x + 2.0, value.center().y), Align2::LEFT_CENTER, duration, mono, t.text_dim);
}

/// Where the candidate came from and why, on one line (whole on hover); chat activity when the
/// recording has a chat log.
fn reason_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &View, c: &vod::Candidate) {
    let t = app.tokens;
    let mut parts: Vec<String> = Vec::new();
    match c.source {
        Origin::Ai if c.score > 0 => parts.push(format!("{} {}", origin_label(c.source), c.score)),
        _ => parts.push(origin_label(c.source).to_string()),
    }
    if c.source == Origin::Ai && !c.reason.is_empty() {
        parts.push(crate::i18n::vod_text(&c.reason).into_owned());
    }
    if !c.why.is_empty() {
        parts.push(c.why.clone());
    }
    if !view.review.chat.is_empty() {
        let (events, users) = vod::heat(&view.review, Tick(c.start).to_units_floor(1000), Tick(c.end).to_units_floor(1000));
        // Recorders now get masked senders (uid 0), so a sender count is shown only when known.
        parts.push(if users > 0 {
            tlf!("{events} events · {users} senders", events = events, users = users)
        } else {
            tlf!("{events} events", events = events)
        });
    }
    let text = parts.join(" · ");
    let value = row(ui, tl!("Reason"), &t);
    let resp = ui.interact(value, egui::Id::unique(("vod-why", c.id)), Sense::hover()).on_hover_text(&text);
    row_label(ui, value.left_center(), &text, value.width(), Tokens::ui(12.0), t.text);
    app.auto.add_response("vod.reason", &resp, &text);
}

/// The subtitles inside the clip, one line each with its time; a click jumps there.
fn subtitle_lines(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &View, c: &vod::Candidate) {
    let t = app.tokens;
    let (a, b) = (Tick(c.start).to_units_floor(1000), Tick(c.end).to_units_floor(1000));
    for (i, q) in view.review.cues.iter().filter(|q| q.end_ms > a && q.start_ms < b).enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_H), Sense::click());
        if !ui.is_rect_visible(r) {
            continue;
        }
        if resp.hovered() {
            ui.painter().rect_filled(r, 0.0, t.hover);
        }
        let at = Tick::from_units(q.start_ms, 1000);
        let time = tc(at, view.rate);
        let shown = ui.painter().text(pos2(r.min.x + 12.0, r.center().y), Align2::LEFT_CENTER, &time, Tokens::mono(10.5), t.text_faint);
        // the line starts at the value column, and never closer than a gap after its time
        let x = value_x(r).max(shown.max.x + 10.0);
        let line = vod::shown_text(&q.text);
        row_label(ui, pos2(x, r.center().y), line, r.max.x - 8.0 - x, Tokens::ui(12.0), t.text);
        let resp = resp.on_hover_text(line);
        app.auto.add_response(&format!("vod.subtitle.{i}"), &resp, line);
        if resp.clicked() {
            seek(app, view, c, at);
        }
    }
}
