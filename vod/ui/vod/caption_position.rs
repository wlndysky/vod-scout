//! Direct Program-monitor positioning for the subtitle track style.

use craft::behavior::{PointerButton, PressPhase, kurbo::Rect as DocRect};
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, Ui, Vec2, vec2};
use filmcraft_project::{ItemId, TrackId};
use serde_json::json;

use crate::FilmcraftApp;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Drag {
    seq: ItemId,
    track: TrackId,
    epoch: u64,
    original: [f32; 2],
    start: Pos2,
    bounds: Rect,
    picture_size: Vec2,
}

impl Drag {
    fn offset(self, pos: Pos2) -> [f32; 2] {
        let delta = pos - self.start;
        [(self.original[0] + delta.x / self.picture_size.x).clamp(-1.0, 1.0), (self.original[1] + delta.y / self.picture_size.y).clamp(-1.0, 1.0)]
    }
}

fn begin(app: &FilmcraftApp, picture: Rect, frame: (u32, u32), pos: Pos2) -> Option<Drag> {
    let seq_id = app.session.state.active_sequence?;
    let seq = app.session.active_sequence()?;
    let (w, h) = frame;
    let t = app.session.playhead();
    let scale = picture.size() / vec2(w as f32, h as f32);
    // Match the topmost visible caption, including collision avoidance applied by the compositor.
    filmcraft_captions::burn::positioned_tracks(seq, t, w as usize, h as usize).rev().find_map(|(track, before, overlay)| {
        let bounds = Rect::from_min_size(picture.min + vec2(overlay.x as f32, overlay.y as f32) * scale, vec2(overlay.w as f32, overlay.h as f32) * scale);
        if !bounds.contains(pos) {
            return None;
        }
        let mut original = track.style.offset;
        original[1] += (overlay.y - before) as f32 / h as f32;
        Some(Drag { seq: seq_id, track: track.id, epoch: app.session.document_epoch, original, start: pos, bounds, picture_size: picture.size() })
    })
}

/// Returns the prospective caption box during the drag. The actual caption and all other captions on
/// this track move together on release, as one undoable style edit.
pub(crate) fn interact(app: &mut FilmcraftApp, ui: &Ui, view: craft::behavior::CanvasView, doc: DocRect, frame: (u32, u32), phase: PressPhase) -> Option<Rect> {
    if app.program_playing() || crate::framework::escape_pressed(ui.ctx()) {
        app.ui.vod_caption_drag = None;
        return None;
    }
    let drag = match phase {
        PressPhase::DragStart { start, .. } if start.button == PointerButton::Primary => {
            let picture = Rect::from_points(&view.quad(doc));
            app.ui.vod_caption_drag = begin(app, picture, frame, start.origin);
            app.ui.vod_caption_drag
        }
        PressPhase::Drag { .. } => app.ui.vod_caption_drag,
        PressPhase::Release { pos, click: false, .. } => {
            if let Some(drag) = app.ui.vod_caption_drag.take()
                && app.session.document_epoch == drag.epoch
                && app.session.state.active_sequence == Some(drag.seq)
            {
                let offset = drag.offset(pos);
                if offset != drag.original
                    && let Err(error) = app.session.execute("captions.setStyle", json!({"track": drag.track.0, "offset": offset}))
                {
                    app.status(crate::i18n::vod_text(&error.to_string()).into_owned());
                }
            }
            None
        }
        PressPhase::Cancel { .. } => {
            app.ui.vod_caption_drag = None;
            None
        }
        _ => None,
    }?;
    let pos = match phase {
        PressPhase::DragStart { pos, .. } | PressPhase::Drag { pos, .. } => pos,
        _ => return None,
    };
    let [x, y] = drag.offset(pos);
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    Some(drag.bounds.translate(vec2(x - drag.original[0], y - drag.original[1]) * drag.picture_size))
}

pub(crate) fn paint(painter: &egui::Painter, rect: Rect) {
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Outside);
}
