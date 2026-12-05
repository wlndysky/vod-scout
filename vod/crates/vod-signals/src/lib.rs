//! Moments worth a look in a recording, found without an AI service:
//!
//! - [`thanks`]: the streamer thanking for a Super Chat, membership or gift, or reading a Super
//!   Chat aloud (subtitles matched against the chat log's paid events);
//! - [`reactions`]: laughter and applause (the speech model's event tags, and written laughter);
//! - [`peaks`]: stretches where the chat suddenly gets much busier than around it;
//! - [`calibrate`]: how far the chat log's clock is off the recording, from Super Chats read aloud;
//! - [`moments`]: signals of one kind close together, as a range worth reviewing.
//!
//! All times are milliseconds of media time unless a function says otherwise.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

mod calibrate;
mod peaks;
mod text;
mod thanks;

pub use calibrate::{Calibration, calibrate};
pub use peaks::{Bucket, peaks};
pub use thanks::{PAID_WORDS, THANKS_WORDS, thanks};

use serde::Serialize;

/// A subtitle line as the signals read it.
#[derive(Debug, Clone, Copy)]
pub struct Cue<'a> {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: &'a str,
    /// The speech model's sound event (`laughter`, `applause`…), when it gave one.
    pub event: Option<&'a str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaidKind {
    SuperChat,
    Membership,
    Gift,
}

/// A paid chat event.
#[derive(Debug, Clone, Copy)]
pub struct Paid<'a> {
    pub at_ms: i64,
    pub kind: PaidKind,
    pub user: &'a str,
    pub text: &'a str,
    /// Yuan.
    pub price: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Thanks,
    Laughter,
    Applause,
    ChatPeak,
}

impl Kind {
    pub fn code(self) -> &'static str {
        match self {
            Kind::Thanks => "thanks",
            Kind::Laughter => "laughter",
            Kind::Applause => "applause",
            Kind::ChatPeak => "chat_peak",
        }
    }

    pub fn parse(code: &str) -> Option<Kind> {
        [Kind::Thanks, Kind::Laughter, Kind::Applause, Kind::ChatPeak].into_iter().find(|k| k.code() == code)
    }

    /// How far apart two signals of this kind may be and still belong to one moment.
    fn gap_ms(self) -> i64 {
        match self {
            Kind::Thanks => 45_000,
            Kind::Laughter | Kind::Applause => 20_000,
            Kind::ChatPeak => 30_000,
        }
    }

    /// How much a moment reaches before its first signal and after its last: laughter and chat
    /// follow what caused them, so those moments start well before.
    fn lead_tail_ms(self) -> (i64, i64) {
        match self {
            Kind::Thanks => (3_000, 3_000),
            Kind::Laughter | Kind::Applause => (20_000, 5_000),
            Kind::ChatPeak => (30_000, 5_000),
        }
    }
}

/// One sign that something happened.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    pub kind: Kind,
    pub start_ms: i64,
    pub end_ms: i64,
    /// 0–1: how sure the signal is.
    pub strength: f32,
    /// Who was thanked, or the peak's messages per ten seconds.
    pub detail: String,
}

/// Signals of one kind close together, as a range worth reviewing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moment {
    pub kind: Kind,
    pub start_ms: i64,
    pub end_ms: i64,
    pub strength: f32,
    /// Names thanked (up to three), or the strongest signal's detail.
    pub detail: String,
    pub signals: usize,
}

/// A moment shorter than this is widened.
const MIN_MOMENT_MS: i64 = 8_000;
/// A moment never runs longer than this.
const MAX_MOMENT_MS: i64 = 5 * 60_000;
/// Weaker moments are not worth a candidate.
pub const MIN_STRENGTH: f32 = 0.5;

/// Laughter and applause: the speech model's event tags, and laughter written out (哈哈哈, www).
pub fn reactions(cues: &[Cue<'_>]) -> Vec<Signal> {
    let mut out = Vec::new();
    for c in cues {
        let (kind, strength) = match c.event {
            Some("laughter") => (Kind::Laughter, 0.8),
            Some("applause") => (Kind::Applause, 0.8),
            _ if text::laughs(c.text) => (Kind::Laughter, 0.5),
            _ => continue,
        };
        out.push(Signal { kind, start_ms: c.start_ms, end_ms: c.end_ms.max(c.start_ms + 1), strength, detail: String::new() });
    }
    out
}

/// Close signals of one kind as moments, strongest first never mixed across kinds; moments weaker
/// than [`MIN_STRENGTH`] are left out. `duration_ms` bounds the ranges.
pub fn moments(signals: &[Signal], duration_ms: i64) -> Vec<Moment> {
    let mut sorted: Vec<&Signal> = signals.iter().collect();
    sorted.sort_by_key(|s| (s.kind, s.start_ms, s.end_ms));
    let mut out: Vec<Moment> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut open: Option<(Moment, i64, i64)> = None;
    let close = |open: &mut Option<(Moment, i64, i64)>, names: &mut Vec<String>, out: &mut Vec<Moment>| {
        let Some((mut m, first, last)) = open.take() else { return };
        let (lead, tail) = m.kind.lead_tail_ms();
        let mut start = (first - lead).max(0);
        let mut end = (last + tail).min(duration_ms.max(0));
        if end - start < MIN_MOMENT_MS {
            let missing = MIN_MOMENT_MS - (end - start);
            start = (start - missing / 2).max(0);
            end = (start + MIN_MOMENT_MS).min(duration_ms.max(0));
        }
        end = end.min(start + MAX_MOMENT_MS);
        if m.kind == Kind::Thanks && !names.is_empty() {
            m.detail = names.join("、");
        }
        names.clear();
        if end > start && m.strength >= MIN_STRENGTH {
            m.start_ms = start;
            m.end_ms = end;
            out.push(m);
        }
    };
    for s in sorted {
        let joins = open.as_ref().is_some_and(|(m, _, last)| m.kind == s.kind && s.start_ms - last <= s.kind.gap_ms());
        if !joins {
            close(&mut open, &mut names, &mut out);
            open = Some((Moment { kind: s.kind, start_ms: 0, end_ms: 0, strength: 0.0, detail: String::new(), signals: 0 }, s.start_ms, s.end_ms));
        }
        if let Some((m, _, last)) = open.as_mut() {
            *last = (*last).max(s.end_ms);
            m.signals += 1;
            if s.strength > m.strength {
                m.strength = s.strength;
                m.detail.clone_from(&s.detail);
            }
            if s.kind == Kind::Thanks && !s.detail.is_empty() && !names.contains(&s.detail) && names.len() < 3 {
                names.push(s.detail.clone());
            }
        }
    }
    close(&mut open, &mut names, &mut out);
    out.sort_by_key(|m| (m.start_ms, m.kind));
    out
}
