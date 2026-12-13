//! Caption layout and burn-in.
//!
//! [`overlay`] lays out the caption showing on a track at a time with the track's
//! [`CaptionStyle`] (font style, size relative to a 1080-line frame, colour, background box, outline,
//! alignment, anchor and margin; WebVTT `line:N%` and `align:` cue settings override the style)
//! and rasterises it into a small premultiplied linear-light RGBA [`Overlay`] positioned in the
//! frame. Renderers composite overlays over the finished picture.

use super::{speaker_track, vod_display_text, vod_track};
use filmcraft_color::srgb_to_linear;
use filmcraft_project::{Caption, CaptionAlign, CaptionAnchor, CaptionStyle, CaptionTrack, Sequence};
use filmcraft_time::Tick;

use filmcraft_text::{Align, ParagraphStyle, TextStyle, layout, render};

/// Caption overlays are transient render resources, not source images. Keep one cue from
/// materialising an unbounded mask or RGBA buffer.
const MAX_OVERLAY_PIXELS: usize = 16 << 20;
const MAX_CAPTION_SIZE_1080: f32 = 256.0;
const MAX_OUTLINE_RADIUS: f32 = 64.0;

/// A rendered caption: premultiplied linear-light RGBA f32 pixels at `(x, y)` in the frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

impl Overlay {
    /// Composite over a premultiplied RGBA f32 canvas of `cw`×`ch` pixels.
    pub fn composite_onto(&self, canvas: &mut [f32], cw: usize, ch: usize) {
        for y in 0..self.h {
            let cy = self.y + y as i32;
            if cy < 0 || cy >= ch as i32 {
                continue;
            }
            for x in 0..self.w {
                let cx = self.x + x as i32;
                if cx < 0 || cx >= cw as i32 {
                    continue;
                }
                let s = &self.px[(y * self.w + x) * 4..(y * self.w + x) * 4 + 4];
                if s[3] <= 0.0 {
                    continue;
                }
                let i = (cy as usize * cw + cx as usize) * 4;
                let k = 1.0 - s[3];
                for c in 0..4 {
                    canvas[i + c] = s[c] + canvas[i + c] * k;
                }
            }
        }
    }
}

/// The caption face: the track's font family (Inter when empty or not installed) in the track's
/// font style (SemiBold when empty) at `px`.
fn caption_style(font: &str, font_style: &str, px: f32) -> TextStyle {
    let family = if font.trim().is_empty() { filmcraft_text::fonts::DEFAULT_FAMILY } else { font.trim() };
    let style = if font_style.trim().is_empty() { "SemiBold" } else { font_style.trim() };
    TextStyle { family: family.into(), style: style.into(), size: px, ..Default::default() }
}

fn lin(c: [u8; 4]) -> [f32; 4] {
    let a = c[3] as f32 / 255.0;
    [srgb_to_linear(c[0] as f32 / 255.0) * a, srgb_to_linear(c[1] as f32 / 255.0) * a, srgb_to_linear(c[2] as f32 / 255.0) * a, a]
}

/// Placement overrides from WebVTT cue settings.
fn vtt_overrides(settings: &str) -> (Option<f32>, Option<CaptionAlign>) {
    let mut line = None;
    let mut align = None;
    for kv in settings.split_whitespace() {
        let Some((k, v)) = kv.split_once(':') else { continue };
        match k {
            "line" => {
                let v = v.split(',').next().unwrap_or("");
                if let Some(p) = v.strip_suffix('%').and_then(|p| p.parse::<f32>().ok()) {
                    line = Some((p / 100.0).clamp(0.0, 1.0));
                }
            }
            "align" => {
                align = match v {
                    "start" | "left" => Some(CaptionAlign::Left),
                    "end" | "right" => Some(CaptionAlign::Right),
                    "center" | "middle" => Some(CaptionAlign::Center),
                    _ => None,
                }
            }
            _ => {}
        }
    }
    (line, align)
}

/// Lay out and rasterise one caption for a `w`×`h` frame.
pub fn render_caption(c: &Caption, style: &CaptionStyle, w: usize, h: usize) -> Option<Overlay> {
    render_track_caption(c, style, false, w, h)
}

fn render_track_caption(c: &Caption, style: &CaptionStyle, vod_endings: bool, w: usize, h: usize) -> Option<Overlay> {
    if w == 0 || h == 0 {
        return None;
    }
    let (frame_w, frame_h) = (w as f32, h as f32);
    let scale = frame_h / 1080.0;
    let px = (style.size.clamp(4.0, MAX_CAPTION_SIZE_1080) * scale).clamp(4.0f32.min(frame_h), frame_h);
    let ts = caption_style(&style.font, &style.font_style, px);
    // (speaker names are metadata; like Premiere, they are not burned in)
    let plain = if vod_endings { vod_display_text(&c.text) } else { std::borrow::Cow::Owned(filmcraft_project::plain_text(&c.text)) };
    let plain = plain.trim();
    if plain.is_empty() {
        return None;
    }
    let vm = filmcraft_text::fonts::face(filmcraft_text::resolve(&ts.family, &ts.style).face).metrics(px);
    let lh = px * style.line_spacing.clamp(0.8, 4.0);
    let pad_x = (px * 0.3).round();
    let outline = (style.outline * scale).clamp(0.0, MAX_OUTLINE_RADIUS);
    let grow = outline.ceil() + 1.0;
    let (line_override, align_override) = vtt_overrides(&c.settings);
    let align = match align_override.unwrap_or(style.align) {
        CaptionAlign::Left => Align::Left,
        CaptionAlign::Right => Align::Right,
        CaptionAlign::Center => Align::Center,
    };
    let width = (frame_w * 0.9 - 2.0 * (pad_x + grow)).max(1.0);
    let max_rows = ((frame_h - 2.0 * grow) / lh).floor().max(1.0);
    let nominal_lh = (vm.ascent + vm.descent + vm.line_gap).max(px * 0.5);
    let para = ParagraphStyle {
        align,
        leading: lh - nominal_lh,
        width: Some(width),
        // The text box keeps the first row and omits trailing rows below the available height.
        height: Some((max_rows - 1.0) * lh + vm.ascent + vm.descent),
        break_long_words: true,
        ..Default::default()
    };
    let shaped = layout(plain, &ts, &para);
    let leftmost = shaped.lines.iter().map(|line| line.x).fold(f32::INFINITY, f32::min);
    let rightmost = shaped.lines.iter().map(|line| line.x + line.width).fold(f32::NEG_INFINITY, f32::max);
    let horizontal_pad = pad_x + grow;
    let dx = style.offset[0].clamp(-1.0, 1.0) * frame_w;
    let x = ((frame_w - width) / 2.0 + dx).clamp(horizontal_pad - leftmost, (frame_w - horizontal_pad - rightmost).max(horizontal_pad - leftmost));
    let block_h = lh * shaped.lines.len() as f32;
    let margin = style.margin.clamp(0.0, 0.45) * frame_h;
    let dy = style.offset[1].clamp(-1.0, 1.0) * frame_h;
    let top = match (line_override, style.anchor) {
        (Some(f), _) => f * frame_h,
        (None, CaptionAnchor::Top) => margin,
        (None, CaptionAnchor::Middle) => (frame_h - block_h) / 2.0,
        (None, CaptionAnchor::Bottom) => frame_h - margin - block_h,
    };
    let top = (top + dy).clamp(grow, (frame_h - block_h - grow).max(grow)).round();
    let bx0 = (x + leftmost - horizontal_pad).floor();
    let bx1 = (x + rightmost + horizontal_pad).ceil();
    let by0 = (top - grow).floor();
    let by1 = (top + block_h + grow).ceil();
    let (left, upper) = (bx0.clamp(0.0, frame_w), by0.clamp(0.0, frame_h));
    let (right, bottom) = (bx1.clamp(0.0, frame_w), by1.clamp(0.0, frame_h));
    if right <= left || bottom <= upper {
        return None;
    }
    let (ox, oy) = (left as i32, upper as i32);
    let (ow, oh) = ((right - left) as usize, (bottom - upper) as usize);
    if ow.checked_mul(oh).is_none_or(|pixels| pixels > MAX_OVERLAY_PIXELS) {
        return None;
    }
    let mut bg = if style.background && style.background_color[3] > 0 { vec![0.0f32; ow * oh] } else { Vec::new() };
    if !bg.is_empty() {
        for (i, line) in shaped.lines.iter().enumerate().filter(|(_, line)| line.width > 0.0) {
            let lt = top + lh * i as f32;
            let (x0, x1) = (x + line.x - pad_x, x + line.x + line.width + pad_x);
            let (y0, y1) = (lt, lt + lh);
            for y in (y0.floor() as i32).max(oy)..(y1.ceil() as i32).min(oy + oh as i32) {
                let fy = ((y as f32 + 1.0).min(y1) - (y as f32).max(y0)).clamp(0.0, 1.0);
                for x in (x0.floor() as i32).max(ox)..(x1.ceil() as i32).min(ox + ow as i32) {
                    let fx = ((x as f32 + 1.0).min(x1) - (x as f32).max(x0)).clamp(0.0, 1.0);
                    let j = (y - oy) as usize * ow + (x - ox) as usize;
                    bg[j] = (bg[j] + fx * fy).min(1.0);
                }
            }
        }
    }
    let mut cover = filmcraft_text::Mask { w: ow, h: oh, a: vec![0.0; ow * oh] };
    let dy = top + (lh - (vm.ascent + vm.descent)) / 2.0;
    render::draw(&shaped, &render::at(x, dy), &mut cover, (ox, oy));
    let stroke = if outline > 0.0 { dilate(&cover.a, ow, oh, outline) } else { Vec::new() };
    let (tc, bc, oc) = (lin(style.color), lin(style.background_color), lin(style.outline_color));
    let mut out = vec![0.0f32; ow * oh * 4];
    for j in 0..ow * oh {
        let mut p = [0.0f32; 4];
        let over = |p: &mut [f32; 4], c: [f32; 4], a: f32| {
            if a > 0.0 {
                for k in 0..4 {
                    p[k] = c[k] * a + p[k] * (1.0 - c[3] * a);
                }
            }
        };
        if !bg.is_empty() {
            over(&mut p, bc, bg[j]);
        }
        if !stroke.is_empty() {
            over(&mut p, oc, stroke[j]);
        }
        over(&mut p, tc, cover.a[j]);
        out[j * 4..j * 4 + 4].copy_from_slice(&p);
    }
    Some(Overlay { x: ox, y: oy, w: ow, h: oh, px: out })
}

/// Upper bound on outline work for one caption: covered source pixels times disc offsets.
/// Typical captions stay far below it (1080p text with a 3 px outline is a few million); a
/// huge outline over a frame-sized block of text gets a thinner outline instead of stalling.
const MAX_OUTLINE_WORK: usize = 1 << 28;

/// The disc of radius `r`: `(dx, dy, weight)` with anti-aliased weights at the rim.
fn disc(r: f32) -> Vec<(i32, i32, f32)> {
    let ri = r.ceil() as i32;
    let mut offs = Vec::new();
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            if d <= r + 0.5 {
                offs.push((dx, dy, (r + 0.5 - d).clamp(0.0, 1.0)));
            }
        }
    }
    offs
}

/// Max-filter a coverage mask with a disc of radius `r`.
///
/// Only covered pixels contribute (the disc is symmetric, so spreading each covered pixel over
/// it gives the same maximum as gathering it at every output pixel), and the radius shrinks
/// until covered pixels times disc offsets fit [`MAX_OUTLINE_WORK`].
fn dilate(m: &[f32], w: usize, h: usize, r: f32) -> Vec<f32> {
    let covered = m.iter().filter(|&&v| v > 0.0).count();
    let mut r = r;
    let mut offs = disc(r);
    while r > 0.0 && covered.saturating_mul(offs.len()) > MAX_OUTLINE_WORK {
        r = (r - 1.0).max(0.0);
        offs = disc(r);
    }
    let mut out = vec![0.0f32; w * h];
    for sy in 0..h as i32 {
        for sx in 0..w as i32 {
            let v = m[sy as usize * w + sx as usize];
            if v <= 0.0 {
                continue;
            }
            for &(dx, dy, wgt) in &offs {
                let (x, y) = (sx + dx, sy + dy);
                if x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                    let o = &mut out[y as usize * w + x as usize];
                    *o = o.max(v * wgt);
                }
            }
        }
    }
    out
}

/// The overlay for a caption track at timeline time `t` (None when nothing shows).
pub fn track_overlay(track: &CaptionTrack, t: Tick, w: usize, h: usize) -> Option<Overlay> {
    if !track.enabled {
        return None;
    }
    let c = track.caption_at(t)?;
    render_track_caption(c, &track.style, vod_track(track), w, h)
}

// Stack bottom-anchored dialogue upwards, using space below only when needed. Leave
// the authored position intact if the available frame cannot fit another block.
fn free_y(current: &Overlay, placed: &[usize], overlays: &[Overlay], frame_height: i32) -> i32 {
    let neighbours = placed.iter().map(|&i| &overlays[i]).filter(|o| current.x < o.x + o.w as i32 && o.x < current.x + current.w as i32);
    let height = current.h as i32;
    let fits = |y: i32| y >= 0 && y + height <= frame_height && neighbours.clone().all(|o| y + height <= o.y || y >= o.y + o.h as i32);
    if fits(current.y) {
        return current.y;
    }
    neighbours
        .clone()
        .flat_map(|o| [o.y - height, o.y + o.h as i32])
        .filter(|&y| fits(y))
        .min_by_key(|&y| (y > current.y, y.abs_diff(current.y)))
        .unwrap_or(current.y)
}

/// Overlays of every visible caption track of a sequence at `t`, bottom track first.
pub fn sequence_overlays(seq: &Sequence, t: Tick, w: usize, h: usize) -> Vec<Overlay> {
    layout_overlays(seq, t, w, h, |_, _| {})
}

/// The track and original top edge for each displayed overlay, in compositor order.
pub fn positioned_tracks(seq: &Sequence, t: Tick, w: usize, h: usize) -> impl DoubleEndedIterator<Item = (&CaptionTrack, i32, Overlay)> {
    let mut tracks = Vec::new();
    let overlays = layout_overlays(seq, t, w, h, |track, y| tracks.push((track, y)));
    tracks.into_iter().zip(overlays).map(|((track, y), overlay)| (track, y, overlay))
}

fn layout_overlays<'a>(seq: &'a Sequence, t: Tick, w: usize, h: usize, mut visible: impl FnMut(&'a CaptionTrack, i32)) -> Vec<Overlay> {
    let mut overlays = Vec::new();
    let mut speakers = Vec::new();
    for track in seq.caption_tracks.iter().rev().filter(|tr| tr.enabled) {
        let Some(cue) = track.caption_at(t) else { continue };
        let Some(overlay) = render_track_caption(cue, &track.style, vod_track(track), w, h) else { continue };
        if speaker_track(track) {
            let style = &track.style;
            let auto = style.offset == [0.0; 2]
                && style.anchor == CaptionAnchor::Bottom
                && style.align == CaptionAlign::Center
                && vtt_overrides(&cue.settings) == (None, None);
            speakers.push((auto, cue.start, overlays.len()));
        }
        visible(track, overlay.y);
        overlays.push(overlay);
    }
    if speakers.len() > 1 {
        // Manual positions take priority, then earlier dialogue. Preserve the compositor's z-order.
        speakers.sort_unstable();
        let mut placed = Vec::with_capacity(speakers.len());
        for (auto, _, index) in speakers {
            if auto {
                overlays[index].y = free_y(&overlays[index], &placed, &overlays, h as i32);
            }
            placed.push(index);
        }
    }
    overlays
}

#[cfg(test)]
mod tests {
    use super::*;
    use filmcraft_project::{CaptionFormat, ClipId, TrackId};

    fn cap(text: &str) -> Caption {
        Caption { id: ClipId(1), start: Tick(0), duration: Tick(100), text: text.into(), speaker: None, cue_id: None, settings: String::new() }
    }

    #[test]
    fn bottom_centre_with_box() {
        let st = CaptionStyle::default();
        let o = render_caption(&cap("Hello world"), &st, 1920, 1080).unwrap();
        // centred horizontally, in the lower part of the frame
        let cx = o.x as f32 + o.w as f32 / 2.0;
        assert!((cx - 960.0).abs() < 4.0, "centre {cx}");
        assert!(o.y > 800 && (o.y as usize + o.h) < 1080, "y {} h {}", o.y, o.h);
        // white text pixels exist and the box is dark translucent
        let mut white = 0;
        let mut boxy = 0;
        for p in o.px.chunks(4) {
            if p[3] > 0.99 && p[0] > 0.9 {
                white += 1;
            } else if p[3] > 0.7 && p[0] < 0.01 {
                boxy += 1;
            }
        }
        assert!(white > 500, "{white}");
        assert!(boxy > 1000, "{boxy}");
    }

    #[test]
    fn top_anchor_and_vtt_line() {
        let st = CaptionStyle { anchor: CaptionAnchor::Top, ..Default::default() };
        let o = render_caption(&cap("Top"), &st, 1280, 720).unwrap();
        assert!(o.y < 100);
        let mut c = cap("Line");
        c.settings = "line:50% align:start".into();
        let o = render_caption(&c, &CaptionStyle::default(), 1280, 720).unwrap();
        assert!((o.y - 360).abs() < 4, "{}", o.y);
        assert!(o.x < 120, "{}", o.x);
    }

    #[test]
    fn margin_is_a_fraction_of_frame_height() {
        // #1542: on a portrait sequence, a bottom-anchored caption with margin 0.31 sits with
        // its bottom edge 0.31 of the frame height above the bottom; the top anchor mirrors it.
        let st = CaptionStyle { anchor: CaptionAnchor::Bottom, margin: 0.31, size: 78.0, ..Default::default() };
        let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
        // the overlay pads the content by the outline grow (the default outline is 0, so by 1 px)
        let bottom = (o.y as usize + o.h) as f32;
        let expected = 1920.0 - 0.31 * 1920.0;
        assert!((bottom - expected).abs() <= 2.0, "bottom edge {bottom}, expected {expected}");
        let st = CaptionStyle { anchor: CaptionAnchor::Top, margin: 0.31, size: 78.0, ..Default::default() };
        let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
        assert!((o.y as f32 - 0.31 * 1920.0).abs() <= 2.0, "top edge {}, expected {}", o.y, 0.31 * 1920.0);
        // margin 0 and the 0.45 clamp stay inside the frame
        for margin in [0.0, 0.31, 0.45, 9.0] {
            let st = CaptionStyle { anchor: CaptionAnchor::Bottom, margin, size: 78.0, ..Default::default() };
            let o = render_caption(&cap("Hello world"), &st, 1080, 1920).unwrap();
            // the outline-grow padding plus ceil rounding may reach 2 px past the edge; the
            // composite clips it
            assert!(o.y >= 0 && o.y as usize + o.h <= 1922, "margin {margin}: y {} h {}", o.y, o.h);
        }
    }

    #[test]
    fn a_frame_shorter_than_four_pixels_does_not_panic() {
        // The shared output-size contract allows heights from one pixel, but the font-size clamp
        // below used to take 4.0 and the frame height as its bounds and panic from one to three.
        for h in [1usize, 2, 3] {
            let o = render_caption(&cap("Short"), &CaptionStyle::default(), 1080, h);
            if let Some(o) = o {
                assert!(o.w <= 1080 && o.h <= h, "h {h}: {}x{}", o.w, o.h);
            }
        }
        // Four pixels is the shortest frame that keeps the four-pixel minimum, and it still renders.
        assert!(render_caption(&cap("Short"), &CaptionStyle::default(), 1080, 4).is_some());
    }

    #[test]
    fn wraps_and_composites() {
        let long = "word ".repeat(60);
        let o = render_caption(&cap(&long), &CaptionStyle::default(), 640, 360).unwrap();
        assert!(o.w <= 640 && o.h > 40, "{}x{}", o.w, o.h);
        let mut canvas = vec![0.0f32; 640 * 360 * 4];
        o.composite_onto(&mut canvas, 640, 360);
        assert!(canvas.chunks(4).any(|p| p[0] > 0.9));
    }

    #[test]
    fn narrow_frame_wraps_an_unbroken_word_and_bounds_overheight_cues() {
        let st = CaptionStyle { background: false, ..Default::default() };
        let single = render_caption(&cap("WWWW"), &st, 320, 180).unwrap();
        let wrapped = render_caption(&cap(&"W".repeat(80)), &st, 320, 180).unwrap();
        let very_long = render_caption(&cap(&"W".repeat(1000)), &st, 320, 180).unwrap();
        assert!(wrapped.h > single.h && wrapped.w <= 320 * 9 / 10);
        assert!(very_long.h > wrapped.h && very_long.y >= 0 && very_long.y as usize + very_long.h <= 180);
    }

    #[test]
    fn hostile_outline_is_bounded() {
        let st = CaptionStyle { outline: 1_000_000.0, ..Default::default() };
        let o = render_caption(&cap("Safe"), &st, 640, 360).unwrap();
        assert!(o.w <= 640 && o.h <= 360, "{}x{}", o.w, o.h);
    }

    /// The disc max-filter `dilate` used to be: every output pixel gathers every disc offset.
    fn reference_dilate(m: &[f32], w: usize, h: usize, r: f32) -> Vec<f32> {
        let offs = disc(r);
        let mut out = vec![0.0f32; w * h];
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let mut v = 0.0f32;
                for &(dx, dy, wgt) in &offs {
                    let (sx, sy) = (x + dx, y + dy);
                    if sx >= 0 && sy >= 0 && sx < w as i32 && sy < h as i32 {
                        v = v.max(m[sy as usize * w + sx as usize] * wgt);
                    }
                }
                out[y as usize * w + x as usize] = v;
            }
        }
        out
    }

    #[test]
    fn dilate_matches_the_gathering_max_filter() {
        let (w, h) = (37, 23);
        let m: Vec<f32> = (0..w * h).map(|i| if (i * 7919) % 11 < 3 { ((i % 5) as f32 + 1.0) / 5.0 } else { 0.0 }).collect();
        for r in [0.5, 1.0, 2.3, 4.0, 9.7] {
            assert_eq!(dilate(&m, w, h, r), reference_dilate(&m, w, h, r), "radius {r}");
        }
    }

    #[test]
    fn outline_work_is_bounded() {
        // A fully covered 4K-sized mask with the largest radius would be ~10^11 disc visits.
        let (w, h) = (3840, 2160);
        let m = vec![1.0f32; w * h];
        let started = std::time::Instant::now();
        let out = dilate(&m, w, h, MAX_OUTLINE_RADIUS);
        assert!(out.iter().all(|&v| v == 1.0));
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "{:?}", started.elapsed());
    }

    #[test]
    fn outline_work_reduces_radius_for_a_mixed_mask() {
        // 55,536 covered pixels times the r=64 disc exceeds the work cap, so the radius shrinks
        // to roughly 39: the hole's center (50 px from its edge) stays clear, its rim does not.
        let (w, h) = (256, 256);
        let mut m = vec![1.0f32; w * h];
        for y in 78..178 {
            for x in 78..178 {
                m[y * w + x] = 0.0;
            }
        }
        let out = dilate(&m, w, h, MAX_OUTLINE_RADIUS);
        assert_eq!(out[128 * w + 128], 0.0);
        assert!(out[128 * w + 108] > 0.0);
    }

    #[test]
    fn outline_draws_around_text() {
        let st = CaptionStyle { background: false, outline: 4.0, outline_color: [255, 0, 0, 255], ..Default::default() };
        let o = render_caption(&cap("O"), &st, 1920, 1080).unwrap();
        assert!(o.px.chunks(4).any(|p| p[0] > 0.9 && p[1] < 0.05 && p[3] > 0.9), "red outline pixels");
    }

    #[test]
    fn track_font_is_used() {
        // the style's font used to be ignored (always Inter)
        let inter = render_caption(&cap("Hello world"), &CaptionStyle::default(), 1920, 1080).unwrap();
        let serif = CaptionStyle { font: "Noto Serif".into(), ..Default::default() };
        let serif = render_caption(&cap("Hello world"), &serif, 1920, 1080).unwrap();
        assert_ne!((inter.w, &inter.px), (serif.w, &serif.px), "Noto Serif renders like Inter");
        let mono = CaptionStyle { font: "jetbrains mono".into(), ..Default::default() };
        let mono = render_caption(&cap("Hello world"), &mono, 1920, 1080).unwrap();
        assert_ne!((inter.w, &inter.px), (mono.w, &mono.px), "JetBrains Mono renders like Inter");
    }

    #[test]
    fn unknown_or_empty_font_falls_back_to_inter() {
        let inter = render_caption(&cap("Hello"), &CaptionStyle::default(), 1280, 720).unwrap();
        for font in ["", "  ", "No Such Font 123"] {
            let st = CaptionStyle { font: font.into(), ..Default::default() };
            assert_eq!(render_caption(&cap("Hello"), &st, 1280, 720), Some(inter.clone()), "font {font:?}");
        }
    }

    #[test]
    fn font_style_is_used() {
        // two styles of one family differ; an empty style is the default SemiBold
        let semi = render_caption(&cap("Hello world"), &CaptionStyle::default(), 1920, 1080).unwrap();
        for style in ["Regular", "Bold"] {
            let st = CaptionStyle { font_style: style.into(), ..Default::default() };
            let o = render_caption(&cap("Hello world"), &st, 1920, 1080).unwrap();
            assert_ne!((o.w, &o.px), (semi.w, &semi.px), "{style} renders like SemiBold");
        }
        let empty = CaptionStyle { font_style: " ".into(), ..Default::default() };
        assert_eq!(render_caption(&cap("Hello world"), &empty, 1920, 1080), Some(semi.clone()));
        // a style the family lacks falls back to the nearest weight, like graphic text
        let missing = CaptionStyle { font_style: "No Such Style".into(), ..Default::default() };
        assert!(render_caption(&cap("Hello world"), &missing, 1920, 1080).is_some());
    }

    #[test]
    fn hidden_track_draws_nothing() {
        let mut t = CaptionTrack::new(TrackId(1), "S".into(), CaptionFormat::Subtitle);
        t.captions.push(cap("x"));
        assert!(track_overlay(&t, Tick(5), 100, 100).is_some());
        t.enabled = false;
        assert!(track_overlay(&t, Tick(5), 100, 100).is_none());
    }
}
