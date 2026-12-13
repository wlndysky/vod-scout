//! The proofreading suggestions window: each line the AI would correct, side by side with the
//! line as it is, to accept or ignore; the accepted ones become a new subtitle version.

use super::style::Palette;
use super::style::{self as icons, Icon};
use super::{State, run};
use crate::FilmcraftApp;
use egui::{Color32, CornerRadius, Margin, RichText};
use filmcraft_project::ItemId;
use serde_json::{Value, json};

/// The list as last read, the (item, work-database epoch) it was read at, and the rows ticked for
/// a batch answer.
#[derive(Clone, Default)]
pub(super) struct Cache {
    at: Option<(ItemId, u64, Option<i64>)>,
    rows: Vec<Value>,
    picked: std::collections::BTreeSet<i64>,
}

fn refresh(app: &mut FilmcraftApp, cache: &mut Cache, item: ItemId, version: Option<i64>) {
    let at = (item, app.session.vod_epoch, version);
    if cache.at != Some(at) {
        if cache.at.is_some_and(|(_, _, last_version)| last_version != version) {
            cache.picked.clear();
        }
        let (command, params) = if let Some(version) = version {
            ("vod.group.suggestions", json!({"item":item.0,"version":version}))
        } else {
            ("vod.suggestions", json!({"item":item.0}))
        };
        cache.rows = match app.session.execute(command, params) {
            Ok(mut data) => match data["suggestions"].take() {
                Value::Array(rows) => rows,
                _ => Vec::new(),
            },
            Err(_) => Vec::new(),
        };
        if !cache.picked.is_empty() {
            cache.picked = cache.rows.iter().filter_map(|row| row["id"].as_i64()).filter(|id| cache.picked.contains(id)).collect();
        }
        cache.at = Some(at);
    }
}

fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// A small rounded label beside the time: why the line was flagged.
fn chip(ui: &mut egui::Ui, text: &str, t: &Palette) {
    egui::Frame::new().fill(t.row_alt).corner_radius(CornerRadius::same(3)).inner_margin(Margin::symmetric(6, 1)).show(ui, |ui| {
        ui.label(RichText::new(text).size(11.0).color(t.text_dim));
    });
}

/// The colour of the piece of state, as the candidate list's status bar carries it: settled lines
/// step back, the ones still to answer stand out.
fn state_color(st: &str, t: &Palette) -> Color32 {
    match st {
        "accepted" => t.accent,
        "ignored" => t.text_faint,
        _ => t.text_dim,
    }
}

pub(super) fn window(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, item: ItemId, version: Option<i64>) {
    if !state.work.suggestions {
        return;
    }
    let ctx = ui.ctx().clone();
    let t = Palette::of(ui);
    refresh(app, &mut state.suggestions, item, version);
    let Cache { at, rows: list, picked } = &mut state.suggestions;
    let mut open = true;
    let mut answer: Option<(usize, i64, &'static str)> = None;
    let mut batch: Option<&'static str> = None;
    let mut listen: Option<(i64, i64)> = None;
    let mut apply = false;
    let accepted = list.iter().filter(|s| s["state"] == "accepted").count();
    // a native modal, as Recover Unsaved Changes is
    egui::Modal::new(egui::Id::unique("vod-suggestions")).frame(super::style::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(620.0);
        egui::Frame::new().inner_margin(Margin { left: 24, right: 24, top: 22, bottom: 20 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(tl!("Proofreading Suggestions")).size(18.0).strong().color(t.text));
                if !list.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let line = tlf!("{total} suggestions · {accepted} accepted", total = list.len().to_string(), accepted = accepted.to_string());
                        ui.label(RichText::new(line).size(12.0).color(t.text_dim));
                    });
                }
            });
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(2.0);
            if list.is_empty() {
                empty(ui, &t);
            } else {
                // tick all, then answer the ticked ones at once
                ui.horizontal(|ui| {
                    let mut all = picked.len() == list.len();
                    let r = ui.checkbox(&mut all, RichText::new(tlf!("{count} selected", count = picked.len().to_string())).size(12.0));
                    app.auto.add_response("vod.suggestions.all", &r, tl!("Select All"));
                    if r.changed() {
                        *picked = if all { list.iter().filter_map(|s| s["id"].as_i64()).collect() } else { Default::default() };
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let enabled = !picked.is_empty();
                        let a = ui.add_enabled(enabled, egui::Button::new(RichText::new(tl!("Accept Selected")).size(12.0)));
                        app.auto.add_response("vod.suggestions.acceptPicked", &a, tl!("Accept Selected"));
                        if a.clicked() {
                            batch = Some("accepted");
                        }
                        let i = ui.add_enabled(enabled, egui::Button::new(RichText::new(tl!("Ignore Selected")).size(12.0)));
                        app.auto.add_response("vod.suggestions.ignorePicked", &i, tl!("Ignore Selected"));
                        if i.clicked() {
                            batch = Some("ignored");
                        }
                    });
                });
                ui.add_space(6.0);
                // the rows sit in their own well, as the candidate and caption lists do; the scroll
                // bar floats over the well's right margin, so it never crowds the text
                egui::Frame::new().fill(t.app_bg).corner_radius(CornerRadius::same(6)).inner_margin(Margin { left: 6, right: 12, top: 6, bottom: 6 }).show(
                    ui,
                    |ui| {
                        ui.spacing_mut().scroll = egui::style::ScrollStyle::floating();
                        egui::ScrollArea::vertical().id_salt("vod-suggestions-scroll").max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 2.0);
                            for (index, s) in list.iter().enumerate() {
                                match row(app, ui, &t, s, picked) {
                                    Some(Act::Answer(id, to)) => answer = Some((index, id, to)),
                                    Some(Act::Listen(a, b)) => listen = Some((a, b)),
                                    None => {}
                                }
                            }
                        });
                    },
                );
            }
            ui.add_space(16.0);
            ui.separator();
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = tlf!("Apply {count} Accepted", count = accepted.to_string());
                if accepted > 0 && super::style::dialog_button(ui, "vod.suggestions.apply", &label, true) {
                    apply = true;
                }
                if super::style::dialog_button(ui, "vod.suggestions.close", tl!("Close"), accepted == 0) {
                    open = false;
                }
            });
        });
    });
    if !open || crate::framework::escape_pressed(&ctx) {
        state.work.suggestions = false;
    }
    let set = |app: &mut FilmcraftApp, ids: &[i64], state: &str| {
        if let Some(version) = version {
            run(app, "vod.group.suggestions.set", json!({"item":item.0,"version":version,"ids":ids,"state":state}))
        } else if let [id] = ids {
            run(app, "vod.suggestion.set", json!({"item":item.0,"id":id,"state":state}))
        } else {
            run(app, "vod.suggestions.set", json!({"item":item.0,"ids":ids,"state":state}))
        }
    };
    if let Some((index, id, to)) = answer
        && set(app, &[id], to).is_some()
    {
        list[index]["state"] = json!(to);
        *at = Some((item, app.session.vod_epoch, version));
    }
    if let Some(to) = batch
        && set(app, &picked.iter().copied().collect::<Vec<_>>(), to).is_some()
    {
        for row in list.iter_mut().filter(|row| row["id"].as_i64().is_some_and(|id| picked.contains(&id))) {
            row["state"] = json!(to);
        }
        picked.clear();
        *at = Some((item, app.session.vod_epoch, version));
    }
    if let Some((a, b)) = listen {
        let (from, to) = (filmcraft_time::Tick::from_units(a, 1000), filmcraft_time::Tick::from_units(b.max(a + 500), 1000));
        if let Err(e) = app.play_source_explicit_range(item, from, to) {
            app.ui.status = crate::i18n::vod_text(&e).into_owned();
        }
    }
    if apply
        && let Some(r) = if let Some(version) = version {
            run(app, "vod.group.suggestions.apply", json!({"item":item.0,"version":version}))
        } else {
            run(app, "vod.suggestions.apply", json!({"item":item.0}))
        }
    {
        let changed = r["changed"].as_u64().unwrap_or_default().to_string();
        app.ui.status = tlf!("Corrected {changed} lines in a new subtitle version", changed);
        state.work.suggestions = false;
        state.view = None;
    }
}

/// One suggestion: its time and reason on the first line with the answer buttons, then the line as
/// it is (struck through) above the line the AI would put there.
fn row(app: &mut FilmcraftApp, ui: &mut egui::Ui, t: &Palette, s: &Value, picked: &mut std::collections::BTreeSet<i64>) -> Option<Act> {
    let id = s["id"].as_i64().unwrap_or_default();
    let st = s["state"].as_str().unwrap_or("pending");
    let mut act = None;
    let fill = if picked.contains(&id) {
        t.row_selected
    } else if st != "pending" {
        t.row_alt
    } else {
        Color32::TRANSPARENT
    };
    let card =
        egui::Frame::new().fill(fill).corner_radius(CornerRadius::same(4)).inner_margin(Margin { left: 10, right: 8, top: 7, bottom: 8 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let mut on = picked.contains(&id);
                let r = ui.checkbox(&mut on, "");
                app.auto.add_response(&format!("vod.suggestion.{id}.pick"), &r, tl!("Select"));
                if r.changed() {
                    if on {
                        picked.insert(id);
                    } else {
                        picked.remove(&id);
                    }
                }
                ui.label(RichText::new(clock(s["startMs"].as_i64().unwrap_or_default())).monospace().size(11.0).color(t.text_faint));
                let why = match s["reason"].as_str() {
                    Some("typo") => tl!("Wrong words"),
                    Some("homophone") => tl!("Misheard word"),
                    Some("duplicate") => tl!("Repeated words"),
                    _ => tl!("Not smooth"),
                };
                chip(ui, why, t);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let accept = icons::icon_button(ui, Icon::Check, st == "accepted", tl!("Accept"), format!("vod.suggestion.{id}.accept"));
                    let ignore = icons::icon_button(ui, Icon::Close, st == "ignored", tl!("Ignore"), format!("vod.suggestion.{id}.ignore"));
                    // hear the line as it was said
                    let play = icons::icon_button(ui, Icon::Play, false, tl!("Listen"), format!("vod.suggestion.{id}.listen"));
                    if play.clicked() {
                        act = Some(Act::Listen(s["startMs"].as_i64().unwrap_or_default(), s["endMs"].as_i64().unwrap_or_default()));
                    }
                    if accept.clicked() {
                        act = Some(Act::Answer(id, if st == "accepted" { "pending" } else { "accepted" }));
                    }
                    if ignore.clicked() {
                        act = Some(Act::Answer(id, if st == "ignored" { "pending" } else { "ignored" }));
                    }
                });
            });
            // the line as it is, then the line the AI would put there, indented under the time
            let indent = 26.0;
            let original = s["original"].as_str().unwrap_or_default();
            let text = s["text"].as_str().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.add_space(indent);
                let l = ui.add(egui::Label::new(RichText::new(original).strikethrough().size(12.5).color(t.text_faint)).truncate());
                l.on_hover_text(original);
            });
            ui.horizontal(|ui| {
                ui.add_space(indent);
                let l = ui.add(egui::Label::new(RichText::new(text).size(13.5).color(t.text)).truncate());
                l.on_hover_text(text);
            });
        });
    // the settled state as a bar down the card's left edge, with the icon buttons carrying it too
    let rect = card.response.rect;
    if rect.height() > 12.0 {
        ui.painter().rect_filled(egui::Rect::from_min_size(rect.min + egui::vec2(0.0, 7.0), egui::vec2(3.0, rect.height() - 14.0)), 1.5, state_color(st, t));
    }
    act
}

/// What a row's buttons ask for: answer the suggestion, or hear its line.
enum Act {
    Answer(i64, &'static str),
    Listen(i64, i64),
}

/// Nothing to answer: the hint sits alone, as the candidate list's empty state does.
fn empty(ui: &mut egui::Ui, t: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 120.0), egui::Sense::hover());
    let c = rect.center();
    icons::paint(ui, egui::Rect::from_center_size(c - egui::vec2(0.0, 12.0), egui::vec2(26.0, 26.0)), Icon::Sparkle, t.text_dim);
    ui.painter().text(c + egui::vec2(0.0, 18.0), egui::Align2::CENTER_CENTER, tl!("No suggestions"), Palette::ui(13.0), t.text_dim);
}
