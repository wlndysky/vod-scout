//! Cuts long audio into stretches a model takes in one pass. Every stretch is cut in the quietest
//! moment (a pause between sentences) between [`MIN_SECONDS`] and [`MAX_SECONDS`]; nothing is
//! dropped by loudness except digital near-silence, because streams talk over music and an energy
//! detector would lose speech there. The models themselves return nothing for non-speech.

use craft_asr::transcribe::vad::frame_db;

/// 10 ms at 16 kHz.
const FRAME: usize = crate::SAMPLE_RATE / 100;
/// A stretch is cut no earlier than this.
pub const MIN_SECONDS: usize = 12;
/// The longest stretch passed to a model at once.
pub const MAX_SECONDS: usize = 25;
/// Frames averaged when looking for a pause (300 ms).
const PAUSE_FRAMES: usize = 30;
/// Stretches whose loud frames stay below this are skipped.
const SILENT_DB: f32 = -55.0;

/// A stretch of audio, in samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub start: usize,
    pub end: usize,
    /// Near-silent: not worth recognising.
    pub silent: bool,
}

/// Stretches of `audio` that are worth recognising, as sample ranges in order.
pub fn regions(audio: &[f32]) -> Vec<(usize, usize)> {
    chunks(audio).into_iter().filter(|c| !c.silent).map(|c| (c.start, c.end)).collect()
}

/// All of `audio` cut into consecutive stretches.
pub fn chunks(audio: &[f32]) -> Vec<Chunk> {
    let db = frame_db(audio);
    let n = db.len();
    // mean level of the PAUSE_FRAMES frames starting at each frame
    let mut sums = vec![0.0f64; n + 1];
    for (i, d) in db.iter().enumerate() {
        sums[i + 1] = sums[i] + f64::from(*d);
    }
    let level = |i: usize| {
        let j = (i + PAUSE_FRAMES).min(n);
        if j > i { (sums[j] - sums[i]) / (j - i) as f64 } else { 0.0 }
    };
    let mut out = Vec::new();
    let mut a = 0;
    while a < n {
        let b = if n - a <= MAX_SECONDS * 100 {
            n
        } else {
            let (lo, hi) = (a + MIN_SECONDS * 100, a + MAX_SECONDS * 100);
            (lo..hi).min_by(|x, y| level(*x).total_cmp(&level(*y))).map_or(hi, |i| (i + PAUSE_FRAMES / 2).min(hi))
        };
        let end = if b == n { audio.len() } else { (b * FRAME).min(audio.len()) };
        out.push(Chunk { start: a * FRAME, end, silent: silent(&db[a..b]) });
        a = b;
    }
    out
}

fn silent(db: &[f32]) -> bool {
    let mut s: Vec<f32> = db.to_vec();
    s.sort_by(f32::total_cmp);
    s.get(s.len() * 95 / 100).is_none_or(|loud| *loud < SILENT_DB)
}
