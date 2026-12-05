//! Chat peaks: stretches where the chat is much busier than in the minutes around them.

use crate::{Kind, Signal};

/// Chat activity in one stretch of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    /// Media time where the stretch starts.
    pub start_ms: i64,
    pub events: i64,
    /// Different senders.
    pub users: i64,
}

/// Buckets on each side that make up the usual activity around a bucket (five minutes of ten-second buckets).
const AROUND: usize = 30;
/// A peak is at least this many times the usual activity…
const RATIO: f32 = 3.0;
/// …with at least this many messages…
const MIN_EVENTS: i64 = 8;
/// …from at least this many people.
const MIN_USERS: i64 = 4;
/// The usual activity is never taken as quieter than this (a near-silent chat would peak on every
/// handful of messages).
const FLOOR: f32 = 2.0;

fn median(values: &mut [i64]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_unstable();
    values[values.len() / 2] as f32
}

/// Peaks in `buckets` (each `bucket_ms` long, in time order, gaps meaning silence).
pub fn peaks(buckets: &[Bucket], bucket_ms: i64) -> Vec<Signal> {
    let (Some(first), Some(last)) = (buckets.first(), buckets.last()) else { return Vec::new() };
    if bucket_ms <= 0 {
        return Vec::new();
    }
    let span = usize::try_from((last.start_ms - first.start_ms) / bucket_ms + 1).unwrap_or(0);
    let mut events = vec![0i64; span];
    let mut users = vec![0i64; span];
    for b in buckets {
        let Ok(i) = usize::try_from((b.start_ms - first.start_ms) / bucket_ms) else { continue };
        if let (Some(e), Some(u)) = (events.get_mut(i), users.get_mut(i)) {
            *e += b.events;
            *u += b.users;
        }
    }
    let mut out: Vec<Signal> = Vec::new();
    let mut window = Vec::with_capacity(2 * AROUND + 1);
    for i in 0..span {
        window.clear();
        window.extend_from_slice(&events[i.saturating_sub(AROUND)..(i + AROUND + 1).min(span)]);
        let usual = median(&mut window).max(FLOOR);
        let ratio = events[i] as f32 / usual;
        if ratio < RATIO || events[i] < MIN_EVENTS || users[i] < MIN_USERS {
            continue;
        }
        let start = first.start_ms + i as i64 * bucket_ms;
        let strength = (ratio / 10.0).clamp(0.5, 1.0);
        match out.last_mut() {
            // neighbouring hot buckets (one quiet bucket between allowed) are one peak
            Some(prev) if start - prev.end_ms <= bucket_ms => {
                prev.end_ms = start + bucket_ms;
                if strength > prev.strength {
                    prev.strength = strength;
                    prev.detail = events[i].to_string();
                }
            }
            _ => out.push(Signal { kind: Kind::ChatPeak, start_ms: start, end_ms: start + bucket_ms, strength, detail: events[i].to_string() }),
        }
    }
    out
}
