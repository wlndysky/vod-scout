//! Greedy CTC decoding and subtitle lines.

/// One recognised token and when it was heard (milliseconds from the start of the audio passed in).
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub text: String,
    pub ms: i64,
}

/// What a model heard in one stretch of audio.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Utterance {
    pub pieces: Vec<Piece>,
    /// `zh`, `en`… when the model says.
    pub language: Option<String>,
    /// `happy`, `angry`, `sad`… (SenseVoice); `None` when neutral or unknown.
    pub emotion: Option<String>,
    /// `laughter`, `applause`, `bgm`, `cry`… (SenseVoice); `None` for plain speech.
    pub event: Option<String>,
}

/// A subtitle line.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// Token ids and frame indices of the best path: repeats merged, blanks dropped.
pub(crate) fn greedy(logits: &[f32], frames: usize, vocab: usize, blank: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut prev = blank;
    for f in 0..frames {
        let Some(row) = logits.get(f * vocab..(f + 1) * vocab) else { break };
        let best = row.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).map_or(blank, |(i, _)| i);
        if best != blank && best != prev {
            out.push((best, f));
        }
        prev = best;
    }
    out
}

/// A token as text: `▁` marks a word start; control tokens (`<unk>`, `<|zh|>`) are dropped.
pub(crate) fn token_text(token: &str) -> Option<String> {
    if token.starts_with('<') && token.ends_with('>') {
        return None;
    }
    Some(token.replace('\u{2581}', " "))
}

/// The tag inside `<|tag|>`, lower-cased.
pub(crate) fn tag(token: &str) -> Option<String> {
    token.strip_prefix("<|").and_then(|t| t.strip_suffix("|>")).map(str::to_lowercase)
}

const STRONG: &[char] = &['。', '！', '？', '!', '?', '…', '.'];
const WEAK: &[char] = &['，', ',', '、', '；', ';', '：', ':'];
/// Characters a line may hold before a comma ends it.
const SOFT_CHARS: usize = 14;
/// Characters a line never exceeds.
const HARD_CHARS: usize = 30;
/// A pause this long starts a new line.
const PAUSE_MS: i64 = 700;
/// A one-character line shorter than this is noise.
const BLIP_MS: i64 = 500;
/// How long the last token of a line stays on screen.
const TAIL_MS: i64 = 300;

/// Subtitle lines of an utterance whose audio started at `offset_ms` and ended at `end_ms`.
pub fn lines(u: &Utterance, offset_ms: i64, end_ms: i64) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut text = String::new();
    let mut start = None;
    let mut last = 0;
    let close = |text: &mut String, start: &mut Option<i64>, end: i64, out: &mut Vec<Line>| {
        let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // punctuation alone, or one character heard for a moment (music read as speech), is no line
        let content = t.chars().filter(|c| c.is_alphanumeric()).count();
        if let Some(s) = start.take()
            && (content > 1 || (content == 1 && end - s >= BLIP_MS))
        {
            out.push(Line { start_ms: s, end_ms: end.max(s + 1), text: t });
        }
        text.clear();
    };
    for (i, p) in u.pieces.iter().enumerate() {
        let at = offset_ms + p.ms;
        if start.is_some() && at - last > PAUSE_MS {
            close(&mut text, &mut start, (last + TAIL_MS).min(at), &mut out);
        }
        start.get_or_insert(at);
        text.push_str(&p.text);
        last = at;
        let next = u.pieces.get(i + 1).map_or(end_ms, |n| offset_ms + n.ms);
        let chars = text.trim().chars().count();
        let ends = text.trim_end().chars().last();
        let strong = ends.is_some_and(|c| STRONG.contains(&c));
        let weak = ends.is_some_and(|c| WEAK.contains(&c)) && chars >= SOFT_CHARS;
        if strong || weak || chars >= HARD_CHARS {
            close(&mut text, &mut start, (at + TAIL_MS).min(next.max(at + 1)), &mut out);
        }
    }
    close(&mut text, &mut start, (last + TAIL_MS).min(end_ms.max(last + 1)), &mut out);
    out
}
