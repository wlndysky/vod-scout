//! The selected candidate's properties, as compact Effect Controls property rows: title (its
//! alternatives behind a ▾), range with duration, reason, then the clip's subtitles, one line each,
//! that jump there. Status lives in the footer, beside Next.

use super::style::Palette;
use super::style::row_label;
use super::style::{self as icons, Icon};
use super::{State, View, origin_label, run, tc};
use crate::FilmcraftApp;
use egui::{Align2, Rect, Sense, pos2, vec2};
use filmcraft_engine::vod::{self, Origin};
use filmcraft_time::Tick;
use serde_json::json;

const ROW_H: f32 = 24.0;
const LINE_H: f32 = 20.0;
/// The properties' default height: the three rows and three subtitle lines.
pub(super) const DEFAULT_H: f32 = 3.0 * ROW_H + 3.0 * LINE_H + 12.0;
pub(super) const PLACEHOLDER_H: f32 = ROW_H + 3.0;

/// Where values start: the labels' column, as wide as Effect Controls would make it.
fn value_x(r: Rect) -> f32 {
    r.min.x + (r.width() * 0.22).clamp(52.0, 84.0)
}

/// A row with its label; returns the value rect.
fn row(ui: &mut egui::Ui, label: &str, t: &Palette) -> Rect {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    ui.painter().hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, t.separator));
    let vx = value_x(r);
    row_label(ui, pos2(r.min.x + 12.0, r.center().y), label, vx - r.min.x - 18.0, Palette::ui(13.5), t.text_dim);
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
            .rev()
            .chain(&q.audio_tracks)
            .flat_map(|t| &t.items)
            .filter(|clip| clip.item == view.item)
            .find_map(|clip| filmcraft_engine::sequence_tools::timeline_time_of(clip, time))
    });
    if let Some(at) = at {
        run(app, "playhead.set", json!({"time": at.0}));
    }
}

pub(super) fn show(app: &mut FilmcraftApp, ui: &mut egui::Ui, rect: Rect, state: &mut State, view: &View) {
    let t = Palette::of(ui);
    let Some(c) = state.selected.and_then(|id| view.review.candidates.iter().find(|c| c.id == id)) else {
        super::style::placeholder(ui, rect, &t, tl!("Select a candidate to see its properties"));
        return;
    };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(0.0, 2.0))).id_salt("vod-details"));
    let ui = &mut child;
    ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
    ui.spacing_mut().scroll = egui::style::ScrollStyle::floating();
    egui::ScrollArea::vertical().id_salt("vod-details-scroll").auto_shrink([false, false]).show(ui, |ui| {
        title_row(app, ui, state, view, c);
        range_row(app, ui, view, c);
        reason_row(app, ui, view, c);
        subtitle_lines(app, ui, state, view, c);
    });
}

pub(super) fn title_id(item: filmcraft_project::ItemId, id: u64) -> egui::Id {
    egui::Id::unique(("vod-title", item.0, id))
}

pub(super) fn finish_title(app: &mut FilmcraftApp, ui: &egui::Ui, state: &mut State, view: &View) {
    let Some((id, text)) = state.title.take() else { return };
    ui.memory_mut(|m| m.surrender_focus(title_id(view.item, id)));
    let title = text.trim();
    if !title.is_empty() && view.review.candidates.iter().any(|c| c.id == id && c.title != title) {
        run(app, "vod.candidate.set", json!({"item": view.item.0, "id": id, "title": title}));
    }
}

/// Title, typed into a draft and written on Enter / focus loss (as Metadata fields are); the ▾
/// offers the alternative titles.
fn title_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, view: &View, c: &vod::Candidate) {
    let t = Palette::of(ui);
    let value = row(ui, tl!("Title"), &t);
    let alts = !c.alt_titles.is_empty();
    let field = if alts { Rect::from_min_max(value.min, pos2(value.max.x - 22.0, value.max.y)) } else { value };
    if state.title.as_ref().is_some_and(|(id, _)| *id != c.id) {
        finish_title(app, ui, state, view);
    }
    let key = title_id(view.item, c.id);
    if (state.title.is_some() || ui.memory(|m| m.has_focus(key))) && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        state.title = None;
        ui.memory_mut(|m| m.surrender_focus(key));
    }
    let draft = state.title.take();
    let editing = draft.is_some();
    let mut text = draft.map_or_else(|| c.title.clone(), |(_, text)| text);
    let edit = egui::TextEdit::singleline(&mut text).id(key).font(Palette::ui(13.5)).frame(egui::Frame::NONE).desired_width(field.width());
    let resp = ui.put(field, edit);
    app.auto.add_response("vod.title", &resp, tl!("Title"));
    if text != c.title && (editing || resp.changed()) {
        state.title = Some((c.id, text));
        if !resp.has_focus() {
            finish_title(app, ui, state, view);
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
    icons::paint(ui, r.shrink(5.0), Icon::ChevronDown, t.icon);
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

/// Keep each timecode intact even when the inspector is narrower than the full range.
fn range_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &View, c: &vod::Candidate) {
    let t = Palette::of(ui);
    let mut value = row(ui, tl!("Range"), &t);
    let mono = Palette::mono(12.5);
    let mut x = value.min.x;
    let start = Tick(c.start);
    let out = vod::candidate_out(view.rate, start, Tick(c.end));
    for (time, id, label) in [(start, "vod.range.in", tl!("Go to In")), (out, "vod.range.out", tl!("Go to Out"))] {
        let text = tc(time, view.rate);
        let w = ui.painter().layout_no_wrap(text.clone(), mono.clone(), t.text).size().x;
        if id == "vod.range.out" {
            if x + 18.0 + w > value.right() {
                value = row(ui, tl!("Out"), &t);
                x = value.left();
            } else {
                ui.painter().text(pos2(x, value.center().y), Align2::LEFT_CENTER, "→", Palette::ui(11.0), t.text_faint);
                x += 18.0;
            }
        }
        let r = Rect::from_min_size(pos2(x, value.min.y), vec2(w, value.height()));
        let resp = ui.interact(r, egui::Id::unique(("vod-range", id, c.id)), Sense::click()).on_hover_text(label);
        ui.painter().text(r.left_center(), Align2::LEFT_CENTER, &text, mono.clone(), if resp.hovered() { t.accent_hover } else { t.hot_text });
        app.auto.add_response(id, &resp, &format!("{label} {text}"));
        if resp.clicked() {
            seek(app, view, c, time);
        }
        x = r.max.x + 6.0;
    }
    let time = tc(Tick(c.end - c.start), view.rate);
    let duration = tlf!("· {duration}", duration = &time);
    let width = ui.painter().layout_no_wrap(duration.clone(), mono.clone(), t.text_dim).size().x;
    let (at, label) =
        if x + 2.0 + width <= value.right() { (pos2(x + 2.0, value.center().y), duration) } else { (row(ui, tl!("Clip length"), &t).left_center(), time) };
    let bounds = ui.painter().text(at, Align2::LEFT_CENTER, &label, mono.clone(), t.text_dim);
    let duration = ui.interact(bounds, ui.scope_id().with(("vod-duration", c.id)), Sense::hover()).on_hover_text(tl!("Clip length"));
    app.auto.add_response("vod.range.duration", &duration, &label);
    if let Some(ms) = c.highlight_ms {
        let peak = Tick::from_units(ms, 1000);
        if (start..Tick(c.end)).contains(&peak) {
            let r = row(ui, tl!("Highlight"), &t);
            let text = tc(peak, view.rate);
            let response = ui.interact(r, ui.scope_id().with(("vod-highlight", c.id)), Sense::click()).on_hover_text(tl!("Preview highlight"));
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, &text, mono, if response.hovered() { t.accent_hover } else { t.hot_text });
            app.auto.add_response("vod.range.highlight", &response, &text);
            if response.clicked() {
                let from = Tick::from_units(ms.saturating_sub(3000), 1000).max(start);
                if let Err(e) = app.play_source_explicit_range(view.item, from, Tick(c.end)) {
                    app.ui.status = crate::i18n::vod_text(&e).into_owned();
                }
            }
        }
    }
}

/// Where the candidate came from and why, on one line (whole on hover); chat activity when the
/// recording has a chat log.
fn reason_row(app: &mut FilmcraftApp, ui: &mut egui::Ui, view: &View, c: &vod::Candidate) {
    let t = Palette::of(ui);
    let mut parts: Vec<String> = Vec::new();
    match c.source {
        Origin::Ai if c.score > 0 => parts.push(format!("{} {}", origin_label(c.source), c.score)),
        _ => parts.push(origin_label(c.source).to_string()),
    }
    if c.group_dialogue_only {
        parts.push(tl!("Speakers Not Assigned").into());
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
    let resp = ui.interact(value, egui::Id::unique(("vod-why", c.id)), Sense::hover()).on_hover_ui(|ui| {
        ui.label(&text);
        if let Some(s) = &c.scores {
            ui.label(tlf!("Impact {a}/25 · Story {b}/20 · Hook {c}/20", a = s.impact, b = s.story, c = s.hook));
            ui.label(tlf!("Standalone {a}/15 · Novelty {b}/10 · Editability {c}/10", a = s.standalone, b = s.novelty, c = s.editability));
        }
    });
    row_label(ui, value.left_center(), &text, value.width(), Palette::ui(13.5), t.text);
    app.auto.add_response("vod.reason", &resp, &text);
}

/// The subtitles inside the clip, one line each with its time; a click jumps there.
fn subtitle_lines(app: &mut FilmcraftApp, ui: &mut egui::Ui, state: &mut State, view: &View, c: &vod::Candidate) {
    let t = Palette::of(ui);
    let a = Tick(c.start).to_units_floor(1000);
    let b = Tick(c.end - 1).to_units_floor(1000) + 1;
    let group_version = c.group_version_id.filter(|&v| Some(v) != view.group_status.version_id);
    let cues = if let Some(version) = group_version.or(c.transcript_version_id) {
        let range = (a, b);
        let key = (view.group, version, range, view.revision.1);
        if state.historical_cues.as_ref().is_none_or(|cache| cache.key != key) {
            let cues = if view.group {
                super::group_cues(app, view.item, version, Some(range))
            } else {
                let params = json!({"item": view.item.0, "version": version, "start_ms": a, "end_ms": b});
                run(app, "vod.candidate.subtitles", params).and_then(|v| serde_json::from_value(v).ok())
            };
            state.historical_cues = Some(super::HistoricalCues { key, cues });
        }
        state.historical_cues.as_ref().and_then(|cache| cache.cues.as_deref()).unwrap_or_else(|| {
            if c.group_evidence.as_ref().is_none_or(|e| e.quotes.is_empty()) {
                ui.label(egui::RichText::new(tl!("The candidate's subtitle version is unavailable")).color(t.text_dim));
            }
            &[]
        })
    } else {
        &view.review.cues
    };
    let in_range = |q: &vod::Cue| q.end_ms > a && q.start_ms < b;
    let quotes = c.group_evidence.as_ref().map_or(&[][..], |e| e.quotes.as_slice());
    let label = if c.group_evidence.as_ref().is_some_and(|e| (e.start, e.end) != (c.start, c.end)) {
        tl!("Original Quotes (Range Changed)")
    } else {
        tl!("Quoted Dialogue")
    };
    let same_line = |q: &vod::Cue, quote: &vod::Cue| q.id == quote.id && q.start_ms == quote.start_ms;
    let lines = cues.iter().filter(|q| in_range(q));
    // Keep an original citation reachable even after a range edit or loss of the bound subtitle version.
    let originals = quotes.iter().filter(|quote| !lines.clone().any(|q| same_line(q, quote)));
    for (i, q) in lines.clone().chain(originals).enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), LINE_H), Sense::click());
        if !ui.is_rect_visible(r) {
            continue;
        }
        if resp.hovered() {
            ui.painter().rect_filled(r, 0.0, t.hover);
        }
        if quotes.iter().any(|quote| same_line(q, quote)) {
            ui.painter().vline(r.left() + 4.0, r.top() + 3.0..=r.bottom() - 3.0, egui::Stroke::new(2.0, t.accent_hover));
        }
        let at = Tick::from_units(q.start_ms, 1000);
        let time = tc(at, view.rate);
        let shown = ui.painter().text(pos2(r.min.x + 12.0, r.center().y), Align2::LEFT_CENTER, &time, Palette::mono(12.0), t.text_faint);
        // the line starts at the value column, and never closer than a gap after its time
        let x = value_x(r).max(shown.max.x + 10.0);
        let line = filmcraft_captions::vod_display_text(&q.text);
        let speaker = view.group.then(|| q.speaker.as_deref().unwrap_or(tl!("Speaker unknown")));
        let line = if let Some(speaker) = speaker { std::borrow::Cow::Owned(format!("{speaker} · {line}")) } else { line };
        row_label(ui, pos2(x, r.center().y), &line, r.max.x - 8.0 - x, Palette::ui(13.5), t.text);
        let resp = resp.on_hover_ui(|ui| {
            if let Some(speaker) = speaker {
                ui.label(format!("{speaker} · {}", q.text));
            } else {
                ui.label(&q.text);
            }
            for quote in quotes.iter().filter(|quote| same_line(q, quote)) {
                ui.label(format!("{label} · {}", quote.text));
            }
        });
        app.auto.add_response(&format!("vod.subtitle.{i}"), &resp, &line);
        if resp.clicked() {
            seek(app, view, c, at);
        }
    }
}
