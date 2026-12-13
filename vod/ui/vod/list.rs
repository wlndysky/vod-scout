//! The candidate list: the Text panel's list well with Markers panel rows.

use super::style::Palette;
use super::style::{self as icons, Icon};
use super::{State, View, analysis, audition, origin_label, review_and_advance, select, status_color, status_icon, status_label, tc, visible};
use crate::FilmcraftApp;
use egui::{Align2, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{Origin, Status};
use filmcraft_time::Tick;
use serde_json::json;

const ROW_H: f32 = 42.0;

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = Palette::of(ui);
    ui.painter().rect_filled(rect, 3.0, t.app_bg);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(4.0)).id_salt("vod-list"));
    let ui = &mut child;
    ui.set_clip_rect(ui.clip_rect().intersect(rect));
    ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
    let top = ui.next_widget_position().y;
    analysis::progress_rows(app, ui, state, view);
    if view.review.candidates.is_empty() {
        if ui.next_widget_position().y == top && !analysis::busy(app, state, view.group) && !analysis::group_job_visible(state, view) {
            empty(app, ui, rect, view);
        }
        return;
    }
    let shown = visible(state, view);
    // the scroll bar floats over the rows, so they line up with the overview above
    ui.spacing_mut().scroll = egui::style::ScrollStyle::floating();
    egui::ScrollArea::vertical().id_salt("vod-list-scroll").auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(rect.width() - 8.0);
        if shown.is_empty() && !view.review.candidates.is_empty() {
            ui.label(egui::RichText::new(tl!("No matching candidates")).color(t.text_faint));
        }
        let reveal = std::mem::take(&mut state.reveal);
        let reveal_top = std::mem::take(&mut state.reveal_top);
        for (index, &c) in shown.iter().enumerate() {
            let s = c.status;
            let selected = state.selected == Some(c.id);
            let (_, r) = ui.allocate_space(vec2(ui.available_width(), ROW_H));
            let resp = ui.interact(r, ui.scope_id().with((view.item.0, c.id)), Sense::click());
            // Next / Keep / Skip bring the selected row to the top. An explicit selection only
            // scrolls far enough to keep the row visible as properties open.
            if selected && (reveal_top || (reveal && !ui.clip_rect().contains_rect(r))) {
                ui.scroll_to_rect(r, reveal_top.then_some(egui::Align::TOP));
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
            icons::paint(ui, icon_r, status_icon(s), if s == Status::Keep { t.text } else { t.text_dim });
            let title_color = if s == Status::Skip { t.text_dim } else { t.text };
            super::style::row_label(ui, pos2(r.min.x + 16.0, r.min.y + 13.0), &c.title, r.width() - 46.0, Palette::ui(13.5), title_color);
            let line = format!("{}  ({})", tc(Tick(c.start), view.rate), tc(Tick(c.end - c.start), view.rate));
            let g = ui.painter().layout_no_wrap(line.clone(), Palette::mono(12.5), t.hot_text);
            let lw = g.size().x;
            // Guard against the timecode being wider than the row (very narrow panel).
            if r.width() > lw + 30.0 {
                ui.painter().galley(pos2(r.min.x + 16.0, r.min.y + 29.0 - g.size().y / 2.0), g, t.hot_text);
                let mut origin = format!("· {}", origin_label(c.source));
                if selected && c.source == Origin::Ai && c.score > 0 {
                    origin.push_str(&format!(" {}", c.score));
                }
                if c.group_dialogue_only {
                    origin.push_str(" · ");
                    origin.push_str(tl!("Speakers Not Assigned"));
                }
                let origin_x = r.min.x + 22.0 + lw;
                let origin_w = (r.max.x - 8.0 - origin_x).max(0.0);
                if origin_w > 0.0 {
                    super::style::row_label(ui, pos2(origin_x, r.min.y + 29.0), &origin, origin_w, Palette::ui(12.5), t.text_dim);
                }
            }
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
                let next = shown.get(index + 1).copied();
                let why = next.and_then(|next| filmcraft_engine::vod::merge_blocker(&app.session.project, c, next));
                let label = tl!("Merge with Next");
                let merge = ui.add_enabled(next.is_some() && why.is_none(), egui::Button::new(label));
                let name = next.map_or_else(
                    || label.to_owned(),
                    |next| {
                        let start = view.rate.snap_nearest(Tick(c.start.min(next.start)));
                        let end = view.rate.snap_nearest(Tick(c.end.max(next.end))).min(view.duration);
                        let from = tc(start, view.rate);
                        let to = tc(filmcraft_engine::vod::candidate_out(view.rate, start, end), view.rate);
                        tlf!("Merge with {title} · {from} → {to}", title = next.title.as_str(), from = from, to = to)
                    },
                );
                let merge = if let Some(why) = why {
                    merge.on_disabled_hover_text(format!("{name}\n{}", crate::i18n::vod_text(why)))
                } else if next.is_none() {
                    merge.on_disabled_hover_text(tl!("No next visible candidate"))
                } else {
                    merge.on_hover_text(&name)
                };
                if next.is_some() && merge.ctx.has_accesskit_node(merge.id) {
                    merge.ctx.accesskit_node_builder(merge.id, |node| node.set_label(name.as_str()));
                }
                app.auto.add_response(&format!("vod.row.{}.merge", c.id), &merge, &name);
                if merge.clicked()
                    && let Some(next) = next
                {
                    app.stop_source();
                    if let Some(result) = super::run(app, "vod.candidate.merge", json!({"item": view.item.0, "id": c.id, "next": next.id})) {
                        super::show_selection(app, state, c.id, &result);
                    }
                    ui.close();
                }
                ui.separator();
                let refine = ui.button(tl!("Refine in Timeline"));
                app.auto.add_response(&format!("vod.row.{}.refine", c.id), &refine, tl!("Refine in Timeline"));
                if refine.clicked() {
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

/// No candidates yet: a simple hint; the footer's "Analyze" button is the primary action.
fn empty(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, view: &View) {
    let t = Palette::of(ui);
    let c = rect.center();
    icons::paint(ui, Rect::from_center_size(c - vec2(0.0, 20.0), vec2(28.0, 28.0)), Icon::Sparkle, t.text_dim);
    let ready = !view.review.cues.is_empty();
    let title = if ready { tl!("Subtitles ready") } else { tl!("No candidates yet") };
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.text(c + vec2(0.0, 12.0), Align2::CENTER_CENTER, title, Palette::semibold(13.0), t.text);
    let text = if view.group && ready && view.group_status.assigned == 0 {
        tl!("You can analyze the dialogue without speaker labels.")
    } else if ready {
        tl!("Analyze or mark a clip to get started")
    } else if view.group {
        tl!("Import subtitles or transcribe this group stream locally")
    } else {
        return;
    };
    let line = painter.text(c + vec2(0.0, 30.0), Align2::CENTER_CENTER, text, Palette::ui(11.0), t.text_dim);
    if view.group {
        app.auto.add("vod.group.readiness", line.intersect(rect), text);
    }
}
