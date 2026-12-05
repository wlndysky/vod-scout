//! The proofreading suggestions window: each line the AI would correct, side by side with the
//! line as it is, to accept or ignore; the accepted ones become a new subtitle version.

use super::{State, run};
use crate::FilmcraftApp;
use filmcraft_project::ItemId;
use serde_json::{Value, json};

/// The list as last read, the (item, work-database epoch) it was read at, and the rows ticked for
/// a batch answer.
#[derive(Clone, Default)]
pub(super) struct Cache {
    at: Option<(ItemId, u64)>,
    rows: Vec<Value>,
    picked: std::collections::BTreeSet<i64>,
}

fn rows<'a>(app: &mut FilmcraftApp, cache: &'a mut Cache, item: ItemId) -> &'a [Value] {
    let at = (item, app.session.vod_epoch);
    if cache.at != Some(at) {
        cache.rows =
            app.session.execute("vod.suggestions", json!({"item": item.0})).ok().and_then(|v| v["suggestions"].as_array().cloned()).unwrap_or_default();
        cache.at = Some(at);
    }
    &cache.rows
}

fn clock(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub(super) fn window(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, item: ItemId) {
    if !state.work.suggestions {
        return;
    }
    let ctx = ui.ctx().clone();
    let t = app.tokens;
    let list: Vec<Value> = rows(app, &mut state.suggestions, item).to_vec();
    let mut open = true;
    let mut answer: Option<(i64, &'static str)> = None;
    let mut batch: Option<&'static str> = None;
    let mut listen: Option<(i64, i64)> = None;
    let mut apply = false;
    let accepted = list.iter().filter(|s| s["state"] == "accepted").count();
    let mut picked = std::mem::take(&mut state.suggestions.picked);
    picked.retain(|id| list.iter().any(|s| s["id"].as_i64() == Some(*id)));
    // a native modal, as Recover Unsaved Changes is
    egui::Modal::new(egui::Id::unique("vod-suggestions")).frame(crate::panels::file_dialogs::modal_frame(&t)).show(&ctx, |ui| {
        ui.set_width(560.0);
        egui::Frame::new().inner_margin(egui::Margin { left: 28, right: 28, top: 24, bottom: 20 }).show(ui, |ui| {
            ui.label(egui::RichText::new(tl!("Proofreading Suggestions")).size(18.0).strong().color(t.text));
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            if list.is_empty() {
                ui.label(egui::RichText::new(tl!("No suggestions")).size(13.5).color(t.text_dim));
            } else {
                // tick all, then answer the ticked ones at once
                ui.horizontal(|ui| {
                    let mut all = picked.len() == list.len();
                    let r = ui.checkbox(&mut all, tlf!("{count} selected", count = picked.len().to_string()));
                    app.auto.add_response("vod.suggestions.all", &r, tl!("Select All"));
                    if r.changed() {
                        picked = if all { list.iter().filter_map(|s| s["id"].as_i64()).collect() } else { Default::default() };
                    }
                    ui.add_enabled_ui(!picked.is_empty(), |ui| {
                        let a = ui.button(tl!("Accept Selected"));
                        app.auto.add_response("vod.suggestions.acceptPicked", &a, tl!("Accept Selected"));
                        let i = ui.button(tl!("Ignore Selected"));
                        app.auto.add_response("vod.suggestions.ignorePicked", &i, tl!("Ignore Selected"));
                        if a.clicked() {
                            batch = Some("accepted");
                        }
                        if i.clicked() {
                            batch = Some("ignored");
                        }
                    });
                });
                ui.add_space(4.0);
            }
            egui::ScrollArea::vertical().max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
                for s in &list {
                    let id = s["id"].as_i64().unwrap_or_default();
                    let st = s["state"].as_str().unwrap_or("pending");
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
                        // hear the line as it was said
                        let play = crate::icons::button(ui, crate::icons::Icon::Play, 22.0, false, &t, tl!("Listen"));
                        app.auto.add_response(&format!("vod.suggestion.{id}.listen"), &play, tl!("Listen"));
                        if play.clicked() {
                            listen = Some((s["startMs"].as_i64().unwrap_or_default(), s["endMs"].as_i64().unwrap_or_default()));
                        }
                        ui.label(egui::RichText::new(clock(s["startMs"].as_i64().unwrap_or_default())).weak().monospace());
                        let why = if s["reason"] == "typo" { tl!("Wrong words") } else { tl!("Not smooth") };
                        ui.label(egui::RichText::new(why).weak());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let ignore = ui.add(egui::Button::new(tl!("Ignore")).selected(st == "ignored"));
                            app.auto.add_response(&format!("vod.suggestion.{id}.ignore"), &ignore, tl!("Ignore"));
                            let accept = ui.add(egui::Button::new(tl!("Accept")).selected(st == "accepted"));
                            app.auto.add_response(&format!("vod.suggestion.{id}.accept"), &accept, tl!("Accept"));
                            if accept.clicked() {
                                answer = Some((id, if st == "accepted" { "pending" } else { "accepted" }));
                            }
                            if ignore.clicked() {
                                answer = Some((id, if st == "ignored" { "pending" } else { "ignored" }));
                            }
                        });
                    });
                    ui.label(egui::RichText::new(s["original"].as_str().unwrap_or_default()).strikethrough().weak());
                    ui.label(s["text"].as_str().unwrap_or_default());
                    ui.separator();
                }
            });
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = tlf!("Apply {count} Accepted", count = accepted.to_string());
                if accepted > 0 && crate::panels::file_dialogs::button(app, ui, "vod.suggestions.apply", &label, true) {
                    apply = true;
                }
                if crate::panels::file_dialogs::button(app, ui, "vod.suggestions.close", tl!("Close"), accepted == 0) {
                    open = false;
                }
            });
        });
    });
    if !open || crate::framework::escape_pressed(&ctx) {
        state.work.suggestions = false;
    }
    if let Some((id, to)) = answer {
        run(app, "vod.suggestion.set", json!({"item": item.0, "id": id, "state": to}));
    }
    if let Some(to) = batch {
        for id in std::mem::take(&mut picked) {
            run(app, "vod.suggestion.set", json!({"item": item.0, "id": id, "state": to}));
        }
    }
    state.suggestions.picked = picked;
    if let Some((a, b)) = listen {
        let (from, to) = (filmcraft_time::Tick::from_units(a, 1000), filmcraft_time::Tick::from_units(b.max(a + 500), 1000));
        if let Err(e) = app.play_source_explicit_range(item, from, to) {
            app.ui.status = crate::i18n::vod_text(&e).into_owned();
        }
    }
    if apply && let Some(r) = run(app, "vod.suggestions.apply", json!({"item": item.0})) {
        let changed = r["changed"].as_u64().unwrap_or_default().to_string();
        app.ui.status = tlf!("Corrected {changed} lines in a new subtitle version", changed);
        state.work.suggestions = false;
        state.view = None;
    }
}
