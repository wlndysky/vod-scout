//! Ordinary analysis reads each bounded transcript part once and checks candidates against the source.
use super::{Candidate, Cue, EventEvidence};
use crate::vod_provider;
use filmcraft_time::Tick;
use serde_json::Value;
use std::fmt::Write;
use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const PART_MS: i64 = 10 * 60 * 1000;
const PART_ROWS: usize = 450;
const PART_PAD_MS: i64 = 90_000;
const PART_PAD_ROWS: usize = 128;
const MAX_CLIP_ROWS: usize = 240;
const MIN_CLIP_MS: i64 = 3_000;
const MAX_CLIP_MS: i64 = 180_000;
const MAX_HINTS: usize = 200;
const TITLE_CHARS: usize = 30;
const REASON_CHARS: usize = 60;
const PARALLEL: usize = 4;
const UNVERIFIED_CANDIDATES: &str = "AI returned candidates, but none passed local validation";
const MAX_PER_PART: usize = 25;

pub(super) fn reason(code: &str) -> Option<&'static str> {
    ["punchline", "turning_point", "conflict", "emotional_peak", "reveal", "q_and_a", "demonstration", "interaction", "sc_interaction", "other"]
        .into_iter()
        .find(|&allowed| allowed == code)
}

/// Legacy overlap rule for clips without event evidence.
pub(super) fn overlaps(a: &Candidate, b: &Candidate) -> bool {
    let overlap = a.end.min(b.end).saturating_sub(a.start.max(b.start));
    overlap > 0 && overlap.saturating_mul(2) >= a.end.saturating_sub(a.start).min(b.end.saturating_sub(b.start))
}

fn separator(c: char) -> bool {
    c.is_whitespace() || c.is_control() || matches!(c, '\u{200B}' | '\u{FEFF}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}')
}

fn push_normalized(out: &mut String, text: &str) {
    let mut words = text.split(separator).filter(|s| !s.is_empty());
    out.push_str(words.next().unwrap_or_default());
    for word in words {
        out.push(' ');
        out.push_str(word);
    }
}

fn normalized(text: &str) -> String {
    let mut out = String::new();
    push_normalized(&mut out, text);
    out
}

fn line(v: &Value, max: usize) -> Option<String> {
    let text = normalized(v.as_str()?);
    (!text.is_empty() && text.chars().count() <= max).then_some(text)
}

fn bare(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|&c| !separator(c) && !c.is_ascii_punctuation() && !"，。！？、；：“”‘’…—～·《》（）【】「」『』".contains(c))
}

/// A verbatim excerpt must begin on its cited row, but can finish on a following subtitle.
fn quote_end(cues: &[Cue], n: usize, limit: usize, quote: &str) -> Option<usize> {
    if quote.chars().take(81).count() > 80 {
        return None;
    }
    let needle: Vec<_> = bare(quote).collect();
    if needle.len() < 2 {
        return None;
    }
    let mut hay: Vec<_> = bare(&cues[n].text).collect();
    let first_len = hay.len();
    let max = first_len + needle.len() - 1;
    let mut ends = Vec::new();
    for i in n + 1..limit.min(n + 5) {
        if hay.len() >= max || cues[i].start_ms.saturating_sub(cues[i - 1].end_ms) > 6_000 {
            break;
        }
        hay.extend(bare(&cues[i].text).take(max - hay.len()));
        ends.push((hay.len(), i));
    }
    let end = hay.windows(needle.len()).take(first_len).position(|w| w == needle.as_slice())? + needle.len();
    if end <= first_len { Some(n) } else { ends.into_iter().find(|&(len, _)| end <= len).map(|(_, i)| i) }
}

pub(super) struct Hint {
    pub at_ms: i64,
    pub kind: String,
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

fn hint_rows<'a>(cues: &[Cue], hints: &'a [Hint]) -> Vec<(usize, &'a str)> {
    let mut out: Vec<_> = hints
        .iter()
        .filter_map(|h| {
            let next = cues.partition_point(|c| c.start_ms <= h.at_ms);
            let row = next.checked_sub(1).filter(|&n| cues[n].end_ms > h.at_ms).unwrap_or(next);
            (row < cues.len()).then_some((row, hint_label(&h.kind)))
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Each row belongs to one part. Padding provides context without claiming adjacent pivots.
fn parts(cues: &[Cue]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < cues.len() {
        let max_end = (start + PART_ROWS).min(cues.len());
        let until = cues[start].start_ms.saturating_add(PART_MS);
        let end = start + cues[start..max_end].partition_point(|c| c.start_ms < until).max(1);
        out.push(start..end);
        start = end;
    }
    out
}

fn padded(cues: &[Cue], rows: &Range<usize>) -> Range<usize> {
    let first = rows.start.saturating_sub(PART_PAD_ROWS);
    let last = (rows.end + PART_PAD_ROWS).min(cues.len());
    let from = cues[rows.start].start_ms.saturating_sub(PART_PAD_MS);
    let to = cues[rows.end - 1].start_ms.saturating_add(PART_PAD_MS);
    let start = first + cues[first..rows.start].partition_point(|c| c.start_ms < from);
    let end = rows.end + cues[rows.end..last].partition_point(|c| c.start_ms <= to);
    start..end
}

fn part_prompt(cues: &[Cue], primary: &Range<usize>, visible: &Range<usize>, hints: &[(usize, &str)]) -> String {
    let mut out = format!("highlight 主范围：{} 至 {}（含首尾）。\n字幕：\n", primary.start, primary.end - 1);
    for n in visible.clone() {
        let cue = &cues[n];
        let _ = write!(out, "{n}|{:.1}-{:.1}|", cue.start_ms as f64 / 1000.0, cue.end_ms as f64 / 1000.0);
        push_normalized(&mut out, &cue.text);
        out.push('\n');
    }
    let from = hints.partition_point(|(n, _)| *n < visible.start);
    let to = hints.partition_point(|(n, _)| *n < visible.end);
    if from < to {
        out.push_str("\n本机线索（行号: 类型）：\n");
        for (n, kind) in hints[from..to].iter().take(MAX_HINTS) {
            let _ = writeln!(out, "{n}: {kind}");
        }
    }
    out
}

fn row(value: &Value, allowed: &Range<usize>) -> Option<usize> {
    value.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| allowed.contains(n))
}

fn checked_candidates(cues: &[Cue], primary: &Range<usize>, visible: &Range<usize>, answer: &Value) -> Result<Vec<Candidate>, String> {
    let clips = answer["candidates"].as_array().filter(|v| v.len() <= MAX_PER_PART).ok_or(vod_provider::INVALID_CANDIDATES)?;
    let mut out = Vec::new();
    for v in clips {
        if let Some(clip) = checked_clip(cues, primary, visible, v)
            && !out.iter().any(|old: &Candidate| old.highlight_id == clip.highlight_id)
        {
            out.push(clip);
        }
    }
    if !clips.is_empty() && out.is_empty() {
        return Err(UNVERIFIED_CANDIDATES.into());
    }
    out.sort_unstable_by_key(|c| (c.start, c.end, c.highlight_id));
    Ok(out)
}

const NUMERALS: &str = "零一二两三四五六七八九十百千万亿壹贰叁肆伍陆柒捌玖拾";

fn numeral(c: char) -> bool {
    c.is_numeric() || NUMERALS.contains(c)
}

fn numeric_title(text: &str) -> bool {
    let mut previous = '\0';
    for c in text.chars() {
        if c.is_numeric() || (NUMERALS.contains(previous) && (NUMERALS.contains(c) || "杀人名次分秒局场个队打比连杯条折级成倍%％".contains(c)))
        {
            return true;
        }
        previous = c;
    }
    false
}

fn grounded_title(text: &str, evidence: &[&[Cue]; 2]) -> bool {
    let excerpt = text.trim_matches(['「', '」', '“', '”', '！', '!', '。']);
    // Use source text here. The punctuation-insensitive quotation matcher can accept an excerpt
    // whose punctuation would change a statistic (for example 10.1 versus 101).
    if !numeric_title(text) {
        return true;
    }
    let starts_with_number = excerpt.chars().next().is_some_and(numeral);
    let ends_with_number = excerpt.chars().next_back().is_some_and(numeral);
    evidence.iter().flat_map(|rows| rows.iter()).any(|q| {
        q.text.match_indices(excerpt).any(|(at, matched)| {
            !(starts_with_number && q.text[..at].chars().next_back().is_some_and(numeral)
                || ends_with_number && q.text[at + matched.len()..].chars().next().is_some_and(numeral))
        })
    })
}

fn checked_clip(cues: &[Cue], primary: &Range<usize>, visible: &Range<usize>, v: &Value) -> Option<Candidate> {
    let setup = row(&v["setup"], visible)?;
    let highlight = row(&v["highlight"], primary)?;
    let reaction = row(&v["reaction_end"], visible)?;
    if setup > highlight || highlight > reaction {
        return None;
    }
    let quote = v["quote"].as_str()?;
    let peak_end = quote_end(cues, highlight, reaction + 1, quote)?;
    let callback = if v["callback"].is_null() {
        None
    } else {
        let n = row(&v["callback"]["n"], visible).filter(|&n| n > reaction)?;
        let text = v["callback"]["text"].as_str()?;
        Some((n, quote_end(cues, n, visible.end, text)?))
    };
    let last = callback.map_or(reaction, |(_, end)| end);
    let first = &cues[setup];
    let end = &cues[last];
    let peak = &cues[highlight];
    let duration = end.end_ms.saturating_sub(first.start_ms);
    if !(MIN_CLIP_MS..=MAX_CLIP_MS).contains(&duration) || last - setup >= MAX_CLIP_ROWS || peak.start_ms >= end.end_ms {
        return None;
    }
    let evidence = [&cues[highlight..=peak_end], callback.map_or(&[][..], |(n, end)| &cues[n..=end])];
    let event = EventEvidence {
        setup_id: first.id,
        reaction_end_id: cues[reaction].id,
        callback_id: callback.map(|(n, _)| cues[n].id),
        context_required: v["context_required"].as_bool()?,
        visual_dependency: v["visual_dependency"].as_bool()?,
    };
    let topic = line(&v["topic"], super::MAX_TOPIC_CHARS)?;
    let mut titles = v["alt_titles"].as_array().into_iter().flatten();
    let safe_title = |v| line(v, TITLE_CHARS).filter(|text| grounded_title(text, &evidence));
    let title = safe_title(&v["title"])
        .or_else(|| {
            let quote = normalized(quote);
            (quote.chars().count() + 2 <= TITLE_CHARS && grounded_title(&quote, &evidence)).then(|| format!("「{quote}」"))
        })
        .or_else(|| titles.find_map(safe_title))
        .or_else(|| (topic.chars().count() <= TITLE_CHARS && grounded_title(&topic, &evidence)).then(|| topic.clone()))?;
    let mut alt_titles = Vec::new();
    for t in titles.filter_map(safe_title) {
        if t != title && !alt_titles.contains(&t) {
            alt_titles.push(t);
            if alt_titles.len() == 2 {
                break;
            }
        }
    }
    Some(Candidate {
        start: Tick::from_units(first.start_ms, 1000).0,
        end: Tick::from_units(end.end_ms, 1000).0,
        reason: reason(v["reason_code"].as_str()?)?.into(),
        why: line(&v["reason"], REASON_CHARS)?,
        title,
        alt_titles,
        source: super::Origin::Ai,
        status: super::Status::Pending,
        start_id: Some(first.id),
        end_id: Some(end.id),
        highlight_id: Some(peak.id),
        highlight_ms: Some(peak.start_ms),
        reference_ids: evidence.iter().flat_map(|rows| rows.iter()).map(|q| q.id).collect(),
        event: Some(event),
        topic,
        ..Candidate::default()
    })
}

pub(super) struct Partial {
    pub(super) failed_parts: Vec<usize>,
    pub(super) total: usize,
    pub(super) first_error: String,
}

fn analyze_part(
    cues: &[Cue],
    hints: &[(usize, &str)],
    primary: &Range<usize>,
    ask: impl FnOnce(&str) -> Result<Value, String>,
) -> Result<Vec<Candidate>, String> {
    let visible = padded(cues, primary);
    let prompt = part_prompt(cues, primary, &visible, hints);
    checked_candidates(cues, primary, &visible, &ask(&prompt)?)
}

/// Process bounded transcript parts in parallel and publish verified candidates as they arrive.
pub(super) fn analyze(
    cues: &[Cue],
    hints: &[Hint],
    progress: &filmcraft_export::Progress,
    provider: &vod_provider::ResolvedProvider,
    found: &Mutex<Vec<Candidate>>,
) -> Result<Option<Partial>, String> {
    let ranges = parts(cues);
    let hints = hint_rows(cues, hints);
    progress.total.store(ranges.len() as u64, Relaxed);
    let failed = Mutex::new(Vec::new());
    let next = AtomicUsize::new(0);
    let halted = || progress.cancel.load(Relaxed);
    std::thread::scope(|scope| {
        for _ in 0..PARALLEL.min(ranges.len()) {
            scope.spawn(|| {
                while !halted() {
                    let k = next.fetch_add(1, Relaxed);
                    let Some(r) = ranges.get(k) else { break };
                    *progress.status.lock().unwrap_or_else(|e| e.into_inner()) = if ranges.len() == 1 {
                        "AI is reading the whole recording".into()
                    } else {
                        format!("AI is reading part {} of {}", k + 1, ranges.len())
                    };
                    match analyze_part(cues, &hints, r, |prompt| vod_provider::analyze_recording(provider, prompt, &halted)) {
                        Ok(clips) if !halted() && !clips.is_empty() => {
                            found.lock().unwrap_or_else(|e| e.into_inner()).extend(clips);
                        }
                        Err(error) => failed.lock().unwrap_or_else(|e| e.into_inner()).push((k + 1, error)),
                        _ => {}
                    }
                    progress.done.fetch_add(1, Relaxed);
                }
            });
        }
    });
    if halted() {
        return Ok(None);
    }
    let mut failed = failed.into_inner().unwrap_or_else(|e| e.into_inner());
    failed.sort_unstable_by_key(|(part, _)| *part);
    let mut errors = failed.into_iter();
    let Some((first_part, first_error)) = errors.next() else { return Ok(None) };
    if errors.len() + 1 == ranges.len() {
        return Err(first_error);
    }
    let failed_parts = std::iter::once(first_part).chain(errors.map(|(part, _)| part)).collect();
    Ok(Some(Partial { failed_parts, total: ranges.len(), first_error }))
}
