//! AI highlights. Every request reads the whole recording's transcript (numbered lines, no times)
//! and finds highlights in one part of it: the AI sees running jokes and callbacks across the
//! stream, each answer stays short, and the repeated transcript is what the provider's prompt cache
//! serves. What comes back is checked here, on this computer: the lines exist and lie in the part
//! asked about, at least one quote is really in the subtitles around the clip, the clip is neither
//! a blink nor too long.
use super::{Candidate, Cue};
use crate::vod_provider;
use filmcraft_time::Tick;
use serde_json::Value;

const MAX_CANDIDATE_MS: i64 = 10 * 60 * 1000;
const MIN_CANDIDATE_MS: i64 = 5 * 1000;
/// The reason codes the prompt allows. The code is stored; the panel shows it in the user's language.
fn reason(code: &str) -> Option<&str> {
    matches!(
        code,
        "punchline" | "turning_point" | "conflict" | "emotional_peak" | "reveal" | "q_and_a" | "demonstration" | "interaction" | "sc_interaction" | "other"
    )
    .then_some(code)
}
fn score(v: &Value) -> Option<u8> {
    v.as_u64().filter(|n| *n <= 100).map(|n| n as u8)
}
fn normalized(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '\u{200B}' | '\u{FEFF}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
/// A title or reason the AI wrote, when it is one printable line of at most `max` characters.
fn line(v: &Value, max: usize) -> Option<String> {
    let text = normalized(v.as_str()?);
    (!text.is_empty() && text.chars().count() <= max).then_some(text)
}
/// Titles are short enough for a video platform's title field.
const TITLE_CHARS: usize = 30;
/// A one-sentence reason.
const REASON_CHARS: usize = 60;

/// Quotes are searched this many lines either side of the clip the AI named.
const NEAR: usize = 3;

/// The characters a quote is matched on: no spaces, no punctuation (recognition puts commas and
/// line breaks where the speaker breathed, the AI where the sentence ends).
fn bare(text: &str) -> Vec<char> {
    text.chars().filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation() && !"，。！？、；：“”‘’…—～·《》（）【】「」『』".contains(*c)).collect()
}

/// Where `text` is said, word for word, in the lines around `a..=b`, even across a line break:
/// the first and last line it covers.
fn find_quote(cues: &[Cue], a: usize, b: usize, text: &str) -> Option<(usize, usize)> {
    let needle = bare(text);
    if needle.len() < 2 || cues.is_empty() {
        return None;
    }
    let (lo, hi) = (a.saturating_sub(NEAR), (b + NEAR).min(cues.len() - 1));
    let mut hay = Vec::new();
    let mut owner = Vec::new();
    for (i, c) in cues.iter().enumerate().take(hi + 1).skip(lo) {
        for ch in bare(&c.text) {
            hay.push(ch);
            owner.push(i);
        }
    }
    let at = hay.windows(needle.len()).position(|w| w == needle.as_slice())?;
    Some((owner[at], owner[at + needle.len() - 1]))
}

/// Legacy overlap rule: half of the shorter candidate's duration is a duplicate.
pub(super) fn overlaps(a: &Candidate, b: &Candidate) -> bool {
    let overlap = a.end.min(b.end).saturating_sub(a.start.max(b.start));
    overlap > 0 && overlap.saturating_mul(2) >= a.end.saturating_sub(a.start).min(b.end.saturating_sub(b.start))
}
/// One request finds highlights in about this much of the recording.
/// Measured on a four-hour stream: 40-minute parts asked for 12 clips each filled five of seven
/// parts to the cap and left good clips out; 20-minute parts with room for 25 found about a third
/// more for the same cached transcript.
const PART_MS: i64 = 20 * 60 * 1000;
/// Clips one answer may hold (the prompt asks for at most this many).
pub(crate) const MAX_PER_PART: usize = 25;
/// Parts asked at once after the first; providers rate-limit harder than this.
const PARALLEL: usize = 4;
/// At most this many local hints go with each part, so a long recording's later parts keep theirs.
const MAX_HINTS: usize = 200;

/// Something found on this computer near a line: thanks for a Super Chat, laughter, a chat peak.
pub(super) struct Hint {
    pub at_ms: i64,
    pub kind: String,
}

/// The recording cut into parts of about [`PART_MS`] each (index ranges into `cues`).
pub(super) fn parts(cues: &[Cue]) -> Vec<std::ops::Range<usize>> {
    let (Some(first), Some(last)) = (cues.first(), cues.last()) else { return Vec::new() };
    let span = (last.end_ms - first.start_ms).max(1);
    let count = usize::try_from((span + PART_MS - 1) / PART_MS).unwrap_or(1).clamp(1, cues.len());
    let mut out = Vec::with_capacity(count);
    let mut start = 0;
    for k in 1..=count {
        let until = first.start_ms + span * k as i64 / count as i64;
        let end = if k == count { cues.len() } else { cues.partition_point(|c| c.start_ms < until).max(start + 1).min(cues.len()) };
        if end > start {
            out.push(start..end);
            start = end;
        }
    }
    out
}

fn hint_label(kind: &str) -> &'static str {
    match kind {
        "thanks" => "致谢 / 念 SC",
        "laughter" => "笑声",
        "applause" => "掌声",
        "chat_peak" => "弹幕高峰",
        _ => "其他",
    }
}

/// The lines in `range` as "n|text" (n counted over the whole recording), then the hints that
/// fall on them.
pub(super) fn transcript(cues: &[Cue], range: std::ops::Range<usize>, hints: &[Hint]) -> String {
    use std::fmt::Write;
    let mut out = String::from("字幕：\n");
    for (n, c) in cues.iter().enumerate().take(range.end).skip(range.start) {
        let _ = writeln!(out, "{n}|{}", normalized(&c.text));
    }
    let mut listed = 0;
    for h in hints {
        let n = cues.partition_point(|c| c.end_ms <= h.at_ms);
        if !range.contains(&n) {
            continue;
        }
        if listed == 0 {
            out.push_str("\n本机线索（句号: 类型）：\n");
        }
        let _ = writeln!(out, "{n}: {}", hint_label(&h.kind));
        listed += 1;
    }
    out
}

/// One AI answer, checked: what passes, best first (clips beyond the part asked about count too). A candidate needs at least
/// one quote that is really in the subtitles around it (a quote the AI got wrong is dropped, not the
/// candidate); a quoted line just outside the clip is taken into it. Back-to-back clips on one
/// topic are merged, so a story the AI cut up comes back whole.
fn checked(cues: &[Cue], answer: &Value) -> Vec<Candidate> {
    let index = |v: &Value| v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n < cues.len());
    let mut out: Vec<Candidate> = Vec::new();
    let mut topics: Vec<String> = Vec::new();
    for c in answer["candidates"].as_array().into_iter().flatten().take(MAX_PER_PART) {
        let (Some(mut a), Some(mut b)) = (index(&c["start"]), index(&c["end"])) else { continue };
        // a clip the AI found beyond the part it was asked about is still a clip: kept, and a part
        // that finds it too is told apart by the overlap check
        if a > b {
            continue;
        }
        let mut quotes: Vec<String> = Vec::new();
        let mut refs: Vec<u64> = Vec::new();
        for q in c["quotes"].as_array().into_iter().flatten().take(2) {
            let Some(text) = q["text"].as_str() else { continue };
            let Some((first, last)) = find_quote(cues, a, b, text) else { continue };
            (a, b) = (a.min(first), b.max(last));
            refs.extend(cues[first..=last].iter().map(|q| q.id).filter(|id| !refs.contains(id)).collect::<Vec<_>>());
            quotes.push(normalized(text).chars().take(24).collect());
        }
        let Some(first) = quotes.first() else { continue };
        if !(MIN_CANDIDATE_MS..=MAX_CANDIDATE_MS).contains(&cues[b].end_ms.saturating_sub(cues[a].start_ms)) {
            continue;
        }
        let Some(code) = c["reason_code"].as_str().and_then(reason) else { continue };
        // the AI's own title, else the quote; its alternatives, else the quotes not used as the title
        let title = line(&c["title"], TITLE_CHARS).unwrap_or_else(|| format!("「{first}」"));
        let mut alt_titles: Vec<String> = Vec::new();
        let written = c["alt_titles"].as_array().into_iter().flatten().filter_map(|v| line(v, TITLE_CHARS));
        let quoted = quotes.iter().map(|q| format!("「{q}」"));
        for t in written.chain(quoted) {
            if alt_titles.len() < 2 && t != title && !alt_titles.contains(&t) {
                alt_titles.push(t);
            }
        }
        let found = Candidate {
            id: 0,
            start: Tick::from_units(cues[a].start_ms, 1000).0,
            end: Tick::from_units(cues[b].end_ms, 1000).0,
            title,
            alt_titles,
            reason: code.into(),
            why: line(&c["reason"], REASON_CHARS).unwrap_or_default(),
            status: super::Status::Pending,
            source: super::Origin::Ai,
            edited: false,
            start_id: Some(cues[a].id),
            end_id: Some(cues[b].id),
            reference_ids: refs,
            score: score(&c["score"]).unwrap_or_default(),
            edit_sequence: None,
        };
        if !out.iter().any(|old| overlaps(&found, old)) {
            out.push(found);
            topics.push(line(&c["topic"], TITLE_CHARS).unwrap_or_default());
        }
    }
    let mut out = merge_stories(cues, out, topics);
    out.sort_by_key(|c| (std::cmp::Reverse(c.score), c.start));
    out
}

/// Clips the AI put back to back on the same topic are one story: this close, they are merged.
const SAME_STORY_GAP_MS: i64 = 30 * 1000;

/// Merge clips that follow each other within [`SAME_STORY_GAP_MS`] on the same (named) topic, as
/// long as the whole stays within [`MAX_CANDIDATE_MS`]. The better-scored clip gives the title.
fn merge_stories(cues: &[Cue], found: Vec<Candidate>, topics: Vec<String>) -> Vec<Candidate> {
    let ms = |t: i64| filmcraft_time::Tick(t).to_units_floor(1000);
    let mut order: Vec<(Candidate, String)> = found.into_iter().zip(topics).collect();
    order.sort_by_key(|(c, _)| c.start);
    let mut out: Vec<(Candidate, String)> = Vec::new();
    for (c, topic) in order {
        if let Some((last, last_topic)) = out.last_mut()
            && !topic.is_empty()
            && topic == *last_topic
            && ms(c.start) - ms(last.end) <= SAME_STORY_GAP_MS
            && ms(c.end.max(last.end)) - ms(last.start) <= MAX_CANDIDATE_MS
        {
            let better = c.score > last.score;
            last.end = last.end.max(c.end);
            for id in c.reference_ids {
                if !last.reference_ids.contains(&id) {
                    last.reference_ids.push(id);
                }
            }
            if better {
                let old_title = std::mem::replace(&mut last.title, c.title);
                last.alt_titles = std::iter::once(old_title).chain(c.alt_titles).filter(|t| *t != last.title).take(2).collect();
                last.why = c.why;
                last.reason = c.reason;
                last.score = c.score;
            }
            continue;
        }
        out.push((c, topic));
    }
    // the end line follows the merged end
    for (c, _) in &mut out {
        if let Some(q) = cues.iter().rev().find(|q| Tick::from_units(q.end_ms, 1000).0 <= c.end) {
            c.end_id = Some(q.id);
        }
    }
    out.into_iter().map(|(c, _)| c).collect()
}

/// Ask for every part, the first alone (so the transcript is in the provider's cache when the rest
/// go, [`PARALLEL`] at a time). Each part's candidates go into `found` as soon as they pass; a part
/// that fails costs only that part. When the whole transcript is too long for the service, each
/// part is sent with its own lines only. Only when every part fails is the run an error.
pub(super) fn analyze(
    cues: &[Cue],
    hints: &[Hint],
    progress: &filmcraft_export::Progress,
    provider: &vod_provider::ResolvedProvider,
    found: &std::sync::Mutex<Vec<Candidate>>,
) -> Result<(), String> {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let ranges = parts(cues);
    progress.total.store(ranges.len() as u64, Relaxed);
    // each part keeps at most MAX_HINTS of its own hints
    let mut kept: Vec<Hint> = Vec::with_capacity(hints.len());
    for r in &ranges {
        let (from, to) = (cues[r.start].start_ms, cues[r.end - 1].end_ms);
        kept.extend(hints.iter().filter(|h| (from..to).contains(&h.at_ms)).take(MAX_HINTS).map(|h| Hint { at_ms: h.at_ms, kind: h.kind.clone() }));
    }
    let hints = kept.as_slice();
    let whole = transcript(cues, 0..cues.len(), hints);
    // Skip the whole-transcript path immediately when it is likely to overflow a medium-context
    // model (~128 K tokens). Chinese subtitles run roughly 2–3 bytes per character and 1–2
    // tokens per character, so 300 KB ≈ 100–150 K tokens — a safe boundary that lets 1 M-token
    // models keep the shared-prefix cache while sparing Grok / Gemini-class models a wasted
    // request that would only come back as a 400 / 413.
    const MAX_WHOLE_BYTES: usize = 300 * 1024;
    let piecewise = AtomicBool::new(whole.len() > MAX_WHOLE_BYTES);
    let failed: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let halted = || progress.cancel.load(Relaxed);
    let ask = |k: usize| {
        let Some(r) = ranges.get(k) else { return };
        *progress.status.lock().unwrap_or_else(|e| e.into_inner()) =
            if ranges.len() == 1 { "AI is reading the whole recording".to_string() } else { format!("AI is reading part {} of {}", k + 1, ranges.len()) };
        let range = (r.start, r.end.saturating_sub(1));
        let send = || {
            if piecewise.load(Relaxed) {
                vod_provider::analyze(provider, &transcript(cues, r.clone(), hints), range, &halted)
            } else {
                vod_provider::analyze(provider, &whole, range, &halted)
            }
        };
        let mut answer = send();
        if let Err(e) = &answer
            && !piecewise.load(Relaxed)
            && vod_provider::too_long(e)
        {
            piecewise.store(true, Relaxed);
            answer = send();
        } else if let Err(e) = &answer
            && !halted()
            && vod_provider::retry_once(e)
        {
            // an answer that came back broken is asked for once more, so one bad reply does not cost
            // the whole part (a timeout or a refusal is not: it would only repeat)
            answer = send();
        }
        match answer {
            Ok(a) => found.lock().unwrap_or_else(|e| e.into_inner()).extend(checked(cues, &a)),
            Err(e) => failed.lock().unwrap_or_else(|e| e.into_inner()).push(e),
        }
        progress.done.fetch_add(1, Relaxed);
    };
    if !ranges.is_empty() {
        ask(0);
    }
    let next = AtomicUsize::new(1);
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(ranges.len().saturating_sub(1)) {
            scope.spawn(|| {
                while !halted() {
                    let k = next.fetch_add(1, Relaxed);
                    if k >= ranges.len() {
                        break;
                    }
                    ask(k);
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    if !ranges.is_empty()
        && failed.len() == ranges.len()
        && let Some(e) = failed.into_iter().next()
    {
        return Err(e);
    }
    Ok(())
}
