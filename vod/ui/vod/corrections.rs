use super::{FilmcraftApp, GroupCue, GroupSubtitles, State, View, json, run, style, tc};
use egui::{Button, DragValue, Label, ScrollArea, Ui};
use filmcraft_project::ItemId;
use filmcraft_time::Tick;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Editor {
    Editing,
    ConfirmClose,
    Suspended,
}

#[derive(Clone)]
pub(super) struct Draft {
    project: Arc<()>,
    item: ItemId,
    version: i64,
    editor: Editor,
    cues: Arc<Vec<GroupCue>>,
    edits: BTreeMap<u64, Option<u8>>,
    selected: Option<usize>,
    start: i64,
    end: i64,
    from: Option<u8>,
    to: Option<u8>,
    swap: bool,
}

pub(super) fn open(app: &mut FilmcraftApp, state: &mut State, view: &View) {
    if let Some(draft) = &mut state.corrections {
        draft.editor = Editor::Editing;
        return;
    }
    let Some(version) = view.group_status.version_id else { return };
    let Some(value) = run(app, "vod.group.subtitles", json!({"item":view.item.0,"version_id":version})) else { return };
    let Ok(subtitles) = serde_json::from_value::<GroupSubtitles>(value) else { return };
    state.corrections = Some(Draft {
        project: app.session.project_instance.clone(),
        item: view.item,
        version,
        editor: Editor::Editing,
        cues: Arc::new(subtitles.cues),
        edits: BTreeMap::new(),
        selected: None,
        start: 0,
        end: view.duration.to_units_floor(1000),
        from: Some(1),
        to: Some(2),
        swap: false,
    });
}

const LABELS: [&str; 8] = ["S1", "S2", "S3", "S4", "S5", "S6", "S7", "S8"];

fn speaker_label(speaker: Option<u8>) -> &'static str {
    speaker.map_or_else(|| tl!("Unknown speaker"), |n| LABELS[usize::from(n - 1)])
}

fn speaker_picker(ui: &mut Ui, id: &'static str, label: &'static str, speaker: &mut Option<u8>) {
    use craft::ui::contract::{Bind, Entry, Props as _, Show as _};
    use craft::ui::pickers::Select;
    let choices: [_; LABELS.len() + 1] = std::array::from_fn(|i| {
        let value = (i != 0).then_some(i as u8);
        Entry::new(value, speaker_label(value))
    });
    Select::new(label, Bind::bound(speaker), &choices).automation_key(id).show(ui);
}

fn button(app: &mut FilmcraftApp, ui: &mut Ui, id: &'static str, label: &'static str, enabled: bool) -> bool {
    let response = ui.push_id(id, |ui| ui.add_enabled(enabled, Button::new(label))).inner;
    app.auto.add_response(id, &response, label);
    response.clicked()
}

fn assign(edits: &mut BTreeMap<u64, Option<u8>>, cue: &GroupCue, speaker: Option<u8>) {
    if cue.speaker == speaker {
        edits.remove(&cue.id);
    } else {
        edits.insert(cue.id, speaker);
    }
}

fn current(cue: &GroupCue, edits: &BTreeMap<u64, Option<u8>>) -> Option<u8> {
    edits.get(&cue.id).copied().unwrap_or(cue.speaker)
}

fn stage_range(draft: &mut Draft) {
    let start = draft.cues.partition_point(|cue| cue.start_ms < draft.start);
    let end = draft.cues.partition_point(|cue| cue.start_ms < draft.end);
    for cue in &draft.cues[start..end] {
        let speaker = current(cue, &draft.edits);
        if speaker == draft.from {
            assign(&mut draft.edits, cue, draft.to);
        } else if draft.swap && speaker == draft.to {
            assign(&mut draft.edits, cue, draft.from);
        }
    }
}

pub(super) fn window(app: &mut FilmcraftApp, ui: &Ui, state: &mut State, view: Option<&View>) {
    let Some(mut draft) = state.corrections.take() else { return };
    if draft.editor == Editor::Suspended {
        state.corrections = Some(draft);
        return;
    }
    let view = view.filter(|view| {
        Arc::ptr_eq(&draft.project, &app.session.project_instance) && draft.item == view.item && Some(draft.version) == view.group_status.version_id
    });
    let palette = style::Palette::of(ui);
    let modal = egui::Modal::new(egui::Id::unique("vod-speaker-correction")).frame(style::modal_frame(&palette).inner_margin(16));
    if view.is_none() || draft.editor == Editor::ConfirmClose {
        if draft.edits.is_empty() {
            return;
        }
        let conflict = view.is_none();
        let mut discard = false;
        let mut keep = false;
        let dialog = modal.show(ui.ctx(), |ui| {
            ui.set_width(ui.ctx().content_rect().width().min(440.0) - 32.0);
            ui.heading(tl!("Unsaved Speaker Corrections"));
            ui.label(tlf!("{count} speaker changes to save", count = draft.edits.len()));
            if conflict {
                ui.label(tl!("The recording or subtitle version changed. Return to the original version to finish these corrections."));
            }
            ui.horizontal_wrapped(|ui| {
                let label = if conflict { tl!("Keep Draft and Close") } else { tl!("Keep Editing") };
                keep = button(app, ui, "vod.group.correction.keep", label, true);
                discard = button(app, ui, "vod.group.correction.discard", tl!("Discard Changes"), true);
            });
        });
        if !discard {
            if keep || dialog.should_close() {
                draft.editor = if conflict { Editor::Suspended } else { Editor::Editing };
            }
            state.corrections = Some(draft);
        }
        return;
    }
    let Some(view) = view else { return };
    let mut close = false;
    let mut listen = None;
    let mut save = false;
    let dialog = modal.show(ui.ctx(), |ui| {
        ui.set_width(ui.ctx().content_rect().width().min(620.0) - 32.0);
        ui.heading(tl!("Correct Group Speakers"));
        ui.label(tl!("Select a line to listen and change its speaker. Review your changes before saving a new subtitle version."));
        let cue_height = (ui.ctx().content_rect().height() * 0.4).min(280.0);
        ScrollArea::vertical().max_height(cue_height).auto_shrink([false, true]).show_rows(ui, 22.0, draft.cues.len(), |ui, rows| {
            for i in rows {
                let cue = &draft.cues[i];
                ui.horizontal(|ui| {
                    let time = tc(Tick::from_units(cue.start_ms, 1000), view.rate);
                    let response = ui.selectable_label(draft.selected == Some(i), time);
                    let shown = filmcraft_captions::vod_display_text(&cue.text);
                    app.auto.add_response(&format!("vod.group.correction.cue.{}", cue.id), &response, shown.as_ref());
                    if response.clicked() {
                        draft.selected = Some(i);
                    }
                    ui.add_sized([92.0, 20.0], Label::new(speaker_label(current(cue, &draft.edits))).truncate());
                    if draft.edits.contains_key(&cue.id) {
                        ui.strong(tl!("Changed"));
                    }
                    ui.add(Label::new(shown.as_ref()).truncate()).on_hover_text(cue.text.as_str());
                });
            }
        });
        if let Some(i) = draft.selected {
            let cue = &draft.cues[i];
            let mut selected = current(cue, &draft.edits);
            ui.horizontal(|ui| {
                ui.label(tl!("Speaker"));
                speaker_picker(ui, "vod.group.correction.speaker", tl!("Speaker"), &mut selected);
                if selected != current(cue, &draft.edits) {
                    assign(&mut draft.edits, cue, selected);
                }
                if button(app, ui, "vod.group.correction.listen", tl!("Listen to Line"), true) {
                    listen = Some((cue.start_ms, cue.end_ms));
                }
            });
        }
        ui.separator();
        ui.label(tl!("Change speakers in a range (line start times)"));
        let duration = view.duration.to_units_floor(1000);
        ui.horizontal_wrapped(|ui| {
            let seconds = |ui: &mut Ui, ms: &mut i64| {
                ui.add(
                    DragValue::new(ms)
                        .range(0..=duration)
                        .speed(100.0)
                        .custom_formatter(|v, _| format!("{:.3}", v / 1000.0))
                        .custom_parser(|s| s.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| (v * 1000.0).round())),
                )
            };
            ui.label(tl!("Start (s)"));
            let start = seconds(ui, &mut draft.start);
            app.auto.add_response("vod.group.correction.start", &start, tl!("Start (s)"));
            ui.label(tl!("End (s)"));
            let end = seconds(ui, &mut draft.end);
            app.auto.add_response("vod.group.correction.end", &end, tl!("End (s)"));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tl!("From"));
            speaker_picker(ui, "vod.group.correction.from", tl!("From"), &mut draft.from);
            ui.label(tl!("To"));
            speaker_picker(ui, "vod.group.correction.to", tl!("To"), &mut draft.to);
            let swap = ui.checkbox(&mut draft.swap, tl!("Swap both speakers"));
            app.auto.add_response("vod.group.correction.swap", &swap, tl!("Swap both speakers"));
        });
        let valid_range = draft.end > draft.start && draft.from != draft.to;
        if button(app, ui, "vod.group.correction.preview", tl!("Preview Range Changes"), valid_range) {
            stage_range(&mut draft);
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(tlf!("{count} speaker changes to save", count = draft.edits.len()));
            close = button(app, ui, "vod.group.correction.close", tl!("Close"), true);
            save = button(app, ui, "vod.group.correction.save", tl!("Save New Subtitle Version"), !draft.edits.is_empty());
        });
    });
    if let Some((start, end)) = listen {
        let from = Tick::from_units(start, 1000);
        let to = Tick::from_units(end, 1000);
        if let Err(error) = app.play_source_explicit_range(view.item, from, to) {
            app.ui.status = crate::i18n::vod_text(&error).into_owned();
        }
    }
    if save && let Some(result) = run(app, "vod.group.correctSpeakers", json!({"item":view.item.0,"version":draft.version,"edits":draft.edits})) {
        let count = result["changed"].as_u64().unwrap_or_default();
        app.ui.status = tlf!("Saved {count} speaker changes in a new subtitle version", count = count);
        return;
    }
    if close || dialog.should_close() {
        if draft.edits.is_empty() {
            return;
        }
        draft.editor = Editor::ConfirmClose;
        ui.ctx().request_repaint();
    }
    state.corrections = Some(draft);
}
