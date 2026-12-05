//! The candidate list: the Text panel's list well with Markers panel rows.

use super::{State, View, analysis, audition, origin_label, review_and_advance, select, status_color, status_icon, status_label, tc, visible};
use crate::FilmcraftApp;
use crate::icons::{self, Icon};
use crate::theme::Tokens;
use egui::{Align2, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{Origin, Status};
use filmcraft_time::Tick;
use serde_json::json;

const ROW_H: f32 = 42.0;

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    ui.painter().rect_filled(rect, 3.0, t.app_bg);
    if view.review.candidates.is_empty() && !analysis::busy(app, state) {
        empty(app, ui, rect, state, view);
        return;
    }
    let shown: Vec<_> = visible(state, view).into_iter().cloned().collect();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(4.0)).id_salt("vod-list"));
    let ui = &mut child;
    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
    // the scroll bar floats over the rows, so they line up with the overview above
    ui.spacing_mut().scroll = egui::style::ScrollStyle::floating();
    egui::ScrollArea::vertical().id_salt("vod-list-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(rect.width() - 8.0);
        analysis::progress_rows(app, ui, state, view);
        if shown.is_empty() && !view.review.candidates.is_empty() {
            ui.label(egui::RichText::new(tl!("No matching candidates")).color(t.text_faint));
        }
        let reveal = std::mem::take(&mut state.reveal);
        let reveal_top = std::mem::take(&mut state.reveal_top);
        for c in &shown {
            let s = c.status;
            let selected = state.selected == Some(c.id);
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
            // scrolled to before the visibility check (a newly selected row is often off screen), and
            // to the top of the list, where the eye goes. Next / Keep / Skip always bring it there; a
            // row clicked in full view stays under the pointer.
            if selected && (reveal_top || (reveal && !ui.clip_rect().contains_rect(r))) {
                ui.scroll_to_rect(r, Some(egui::Align::TOP));
                // the scroll happens on the next frame: draw it now, not at the next mouse move
                ui.ctx().request_repaint();
            }
            if !ui.is_rect_visible(r) {
                continue;
            }
            if selected {
                ui.painter().rect_filled(r, 3.0, t.row_selected);
                ui.painter().rect_stroke(r, 3.0, egui::Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
            } else if resp.hovered() {
                ui.painter().rect_filled(r, 3.0, t.hover);
            }
            ui.painter().rect_filled(Rect::from_min_size(r.min + vec2(4.0, 6.0), vec2(4.0, 30.0)), 2.0, status_color(app, s));
            let icon_r = Rect::from_center_size(pos2(r.max.x - 14.0, r.min.y + 13.0), vec2(12.0, 12.0));
            // The colour bar carries the status colour; the icon carries its shape at text contrast.
            icons::paint(ui.painter(), icon_r, status_icon(s), if s == Status::Keep { t.text } else { t.text_dim });
            let title_color = if s == Status::Skip { t.text_dim } else { t.text };
            super::super::effect_controls::row_label(ui, pos2(r.min.x + 16.0, r.min.y + 13.0), &c.title, r.width() - 46.0, Tokens::ui(12.0), title_color);
            let line = format!("{}  ({})", tc(Tick(c.start), view.rate), tc(Tick(c.end - c.start), view.rate));
            let g = ui.painter().layout_no_wrap(line.clone(), Tokens::mono(11.0), t.hot_text);
            let lw = g.size().x;
            ui.painter().galley(pos2(r.min.x + 16.0, r.min.y + 29.0 - g.size().y / 2.0), g, t.hot_text);
            let mut origin = format!("· {}", origin_label(c.source));
            if c.source == Origin::Ai && c.score > 0 {
                origin.push_str(&format!(" {}", c.score));
            }
            super::super::effect_controls::row_label(
                ui,
                pos2(r.min.x + 22.0 + lw, r.min.y + 29.0),
                &origin,
                r.width() - lw - 30.0,
                Tokens::ui(11.0),
                t.text_dim,
            );
            let name = format!("{}: {}, {}", status_label(s), c.title, line);
            app.auto.add_response(&format!("vod.row.{}", c.id), &resp, &name);
            let resp = resp.on_hover_text(if c.reason.is_empty() { c.title.clone() } else { format!("{}\n{}", c.title, crate::i18n::vod_text(&c.reason)) });
            if resp.clicked() && !selected {
                select(app, state, view, c.id);
            }
            if resp.double_clicked() {
                audition(app, view, c);
            }
            resp.context_menu(|ui| {
                if ui.button(tl!("Play range")).clicked() {
                    audition(app, view, c);
                    ui.close();
                }
                ui.separator();
                for (label, st) in [(tl!("Keep"), Status::Keep), (tl!("Skip"), Status::Skip), (tl!("Mark pending"), Status::Pending)] {
                    if ui.add_enabled(s != st, egui::Button::new(label)).clicked() {
                        if state.selected != Some(c.id) {
                            select(app, state, view, c.id);
                        }
                        review_and_advance(app, state, view, st);
                        ui.close();
                    }
                }
                // one story the analysis cut in two: the next candidate in time joins this one
                let next = view.review.candidates.iter().filter(|o| o.id != c.id && o.start >= c.start).min_by_key(|o| o.start);
                let merge = ui.add_enabled(next.is_some(), egui::Button::new(tl!("Merge with Next")));
                app.auto.add_response(&format!("vod.row.{}.merge", c.id), &merge, tl!("Merge with Next"));
                if merge.clicked()
                    && let Some(n) = next
                {
                    let (start, end, gone) = (c.start.min(n.start), c.end.max(n.end), n.id);
                    if super::run(app, "vod.candidate.set", json!({"item": view.item.0, "id": c.id, "start": start, "end": end})).is_some() {
                        super::run(app, "vod.candidate.delete", json!({"item": view.item.0, "ids": [gone]}));
                        select(app, state, view, c.id);
                    }
                    ui.close();
                }
                ui.separator();
                if ui.button(tl!("Refine in Timeline")).clicked() {
                    super::run(app, "vod.openEdit", json!({"item": view.item.0, "id": c.id}));
                    app.show_panel(crate::dock::PanelKind::Timeline);
                    ui.close();
                }
                if ui.button(tl!("Delete")).clicked() {
                    super::run(app, "vod.candidate.delete", json!({"item": view.item.0, "ids": [c.id]}));
                    ui.close();
                }
            });
        }
    });
}

/// No candidates yet: the Text panel's call-to-action, pointing at the main feature.
fn empty(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = app.tokens;
    let c = rect.center();
    icons::paint(ui.painter(), Rect::from_center_size(c - vec2(0.0, 74.0), vec2(36.0, 36.0)), Icon::Sparkle, t.text_dim);
    ui.painter().text(c - vec2(0.0, 36.0), Align2::CENTER_CENTER, tl!("No candidates yet"), Tokens::semibold(16.0), t.text);
    let hint = tl!("Transcribe the recording, find superchat thanks and let AI pick highlights.");
    let mut job = egui::text::LayoutJob::single_section(hint.to_owned(), egui::TextFormat::simple(Tokens::ui(12.0), t.text_dim));
    job.wrap.max_width = (rect.width() - 32.0).max(80.0);
    job.halign = egui::Align::Center;
    let g = ui.fonts_mut(|f| f.layout_job(job));
    let gh = g.size().y;
    ui.painter().galley(pos2(c.x, c.y - 18.0), g, t.text_dim);
    let y = c.y - 4.0 + gh;
    if super::pill(app, ui, Rect::from_center_size(pos2(c.x, y + 14.0), vec2(200.0, 26.0)), "vod.empty.analyze", tl!("Analyze This Recording"), true, None) {
        analysis::start(app, state, view);
    }
    if super::pill(app, ui, Rect::from_center_size(pos2(c.x, y + 48.0), vec2(200.0, 26.0)), "vod.empty.add", tl!("Add Manually"), false, None)
        && super::add_from_marks(app, state, view)
    {
        app.ui.status = tl!("Candidate added; adjust its In and Out in the Source monitor.").into();
    }
}
