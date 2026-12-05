//! How far the chat log's clock is off the recording, from Super Chats the streamer read aloud.
//!
//! Each Super Chat whose words are heard in the subtitles gives the time between the log and
//! the reading. Readings come a few seconds to a few minutes after the Super Chat, so the
//! offset is where most of those times bunch up, taken at their early edge.

use crate::text::{fold, heard, pairs};
use crate::{Cue, Paid, PaidKind};
use serde::Serialize;

/// A suggested calibration: media time = log time + `offset_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Calibration {
    pub offset_ms: i64,
    /// Super Chats read aloud that agree on it.
    pub matches: usize,
    /// Super Chats found read aloud at all.
    pub found: usize,
}

/// How much of a Super Chat has to be heard to count as read.
const READ_SHARE: f32 = 0.6;
const MIN_PAIRS: usize = 4;
/// Readings of one log clock fall within this long of each other.
const BUNCH_MS: i64 = 3 * 60_000;
/// The quickest a streamer reads a Super Chat out.
const QUICKEST_MS: i64 = 3_000;
/// Offsets this small are no offset.
const ALIGNED_MS: i64 = 15_000;
/// Agreeing readings needed for a suggestion.
const MIN_MATCHES: usize = 3;

/// The suggested offset, or `None` when too few Super Chats were heard read aloud, or they do
/// not agree. `paid` is in the log's own time. An offset of 0 means the log already fits.
pub fn calibrate(cues: &[Cue<'_>], paid: &[Paid<'_>]) -> Option<Calibration> {
    let folded: Vec<String> = cues.iter().map(|c| fold(c.text)).collect();
    let said: Vec<_> = (0..cues.len()).map(|i| pairs(&format!("{}{}", folded[i], folded.get(i + 1).map_or("", String::as_str)))).collect();
    let alone: Vec<_> = folded.iter().map(|f| pairs(f)).collect();
    let mut deltas: Vec<i64> = Vec::new();
    for p in paid.iter().filter(|p| p.kind == PaidKind::SuperChat) {
        let wanted = pairs(&fold(p.text));
        if wanted.len() < MIN_PAIRS {
            continue;
        }
        // the best reading of this Super Chat; a tie keeps the earliest. A line and the next one
        // are searched together, so a reading that the next line holds alone starts there.
        let best = said
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let share = heard(&wanted, s);
                let next_alone = alone.get(i + 1).is_some_and(|n| heard(&wanted, n) >= share);
                (share, if next_alone { i + 1 } else { i })
            })
            .filter(|(share, _)| *share >= READ_SHARE)
            .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)));
        if let Some((_, i)) = best {
            deltas.push(cues[i].start_ms - p.at_ms);
        }
    }
    deltas.sort_unstable();
    let found = deltas.len();
    // the bunch holding the most readings
    let mut best = (0, 0);
    for (i, d) in deltas.iter().enumerate() {
        let n = deltas[i..].partition_point(|x| *x <= d + BUNCH_MS);
        if n > best.1 {
            best = (i, n);
        }
    }
    let (start, matches) = best;
    if matches < MIN_MATCHES || matches * 2 < found {
        return None;
    }
    let offset = deltas[start] - QUICKEST_MS;
    Some(Calibration { offset_ms: if offset.abs() < ALIGNED_MS { 0 } else { offset }, matches, found })
}
