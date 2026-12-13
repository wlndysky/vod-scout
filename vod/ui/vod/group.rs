//! The rainbow used by the group stream analysis pill and its menu entry.

use egui::epaint::Mesh;
use egui::{Color32, Rect, Shape, pos2};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Red, orange, yellow, green, cyan, blue, violet, deep enough that white text on every band
/// keeps at least 4.5:1: the pill's fill in both themes.
const BANDS: [Color32; 7] = [
    Color32::from_rgb(0xC6, 0x28, 0x28),
    Color32::from_rgb(0xBF, 0x36, 0x0C),
    Color32::from_rgb(0x8D, 0x6E, 0x00),
    Color32::from_rgb(0x2E, 0x7D, 0x32),
    Color32::from_rgb(0x00, 0x83, 0x8F),
    Color32::from_rgb(0x15, 0x65, 0xC0),
    Color32::from_rgb(0x6A, 0x1B, 0x9A),
];

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// The rainbow at `f` (0 is the red end, 1 the violet end).
fn band(bands: &[Color32; 7], f: f32) -> Color32 {
    let x = f.clamp(0.0, 1.0) * 6.0;
    let i = (x.floor() as usize).min(5);
    mix(bands[i], bands[i + 1], x - i as f32)
}

/// A capsule from `base` (rainbow 0) to the rainbow running left to right (rainbow 1); `lift`
/// brightens it toward white (hover).
pub(crate) fn capsule(painter: &egui::Painter, r: Rect, rainbow: f32, base: Color32, lift: f32) {
    let lighten = |c: Color32| if lift > 0.0 { mix(c, Color32::WHITE, lift) } else { c };
    if rainbow <= 0.001 {
        painter.rect_filled(r, r.height() / 2.0, lighten(base));
        return;
    }
    let rad = (r.height() / 2.0).min(r.width() / 2.0);
    let cy = r.center().y;
    let steps = (r.width().ceil() as u32).max(2);
    let mut mesh = Mesh::default();
    for i in 0..=steps {
        let x = r.min.x + r.width() * i as f32 / steps as f32;
        // the rounded ends: half the height at this x
        let d = (r.min.x + rad - x).max(x - (r.max.x - rad)).max(0.0);
        let h = (rad * rad - d * d).max(0.0).sqrt();
        let c = lighten(mix(base, band(&BANDS, (x - r.min.x) / r.width()), rainbow));
        mesh.colored_vertex(pos2(x, cy - h), c);
        mesh.colored_vertex(pos2(x, cy + h), c);
        if i > 0 {
            let k = 2 * i;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k, k + 1);
        }
    }
    painter.add(Shape::mesh(mesh));
}

/// The settings page should scroll to the group stream model the next time it draws.
static REVEAL: AtomicBool = AtomicBool::new(false);
static REVEAL_SPEECH: AtomicBool = AtomicBool::new(false);

pub(super) fn reveal_speech_in_settings() {
    REVEAL_SPEECH.store(true, Relaxed);
}

pub(crate) fn take_speech_reveal() -> bool {
    REVEAL_SPEECH.swap(false, Relaxed)
}

pub(crate) fn reveal_in_settings() {
    REVEAL.store(true, Relaxed);
}

/// Whether the settings page was asked to scroll to the group stream model (asks once).
pub(crate) fn take_reveal() -> bool {
    REVEAL.swap(false, Relaxed)
}
