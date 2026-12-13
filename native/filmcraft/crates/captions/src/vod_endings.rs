use std::borrow::Cow;

/// Strip only the trailing visible commas and full stops of one VOD cue. Keep
/// authored ellipses and the markup around the visible text.
fn format_vod_ending(text: &str) -> Cow<'_, str> {
    if text.contains(['<', '&', '{']) {
        return format_marked_ending(text);
    }
    let end = text.trim_end();
    let mut body = end;
    while !body.ends_with("...") && !body.ends_with("。。。") {
        let Some(rest) = body.strip_suffix([',', '，', '.', '。']) else { break };
        body = rest;
    }
    if body.len() == end.len() {
        Cow::Borrowed(text)
    } else if end.len() == text.len() {
        Cow::Borrowed(body)
    } else {
        Cow::Owned([body, &text[end.len()..]].concat())
    }
}

/// Text for a read-only VOD caption surface, without source markup.
pub fn vod_display_text(text: &str) -> Cow<'_, str> {
    let formatted = format_vod_ending(text);
    if formatted.contains(['<', '&', '{']) { Cow::Owned(filmcraft_project::plain_text(&formatted)) } else { formatted }
}

/// VOD SubRip payload, retaining the tags and omitting cues with no visible text.
pub fn vod_srt_text(text: &str) -> Option<Cow<'_, str>> {
    let formatted = format_vod_ending(text);
    let empty = if formatted.contains(['<', '&', '{']) { filmcraft_project::plain_text(&formatted).trim().is_empty() } else { formatted.trim().is_empty() };
    (!empty).then_some(formatted)
}

fn format_marked_ending(text: &str) -> Cow<'_, str> {
    // Map the visible characters back to byte positions so SRT can retain the original tags.
    let mut visible = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let close = match ch {
            '<' => Some('>'),
            '{' if chars.peek().is_some_and(|&(_, next)| next == '\\') => Some('}'),
            _ => None,
        };
        if let Some(close) = close {
            if let Some(end) = text[at + 1..].find(close) {
                let end = at + 1 + end;
                while chars.next_if(|&(pos, _)| pos <= end).is_some() {}
                continue;
            }
            // An unterminated tag is literal, including the rest of the cue.
            visible.push((at, ch));
            visible.extend(chars);
            break;
        }
        if ch == '&' && text[at..].starts_with("&nbsp;") {
            visible.push((at, ' '));
            for _ in 0..5 {
                chars.next();
            }
        } else {
            visible.push((at, ch));
        }
    }
    let end = visible.iter().rposition(|&(_, ch)| !ch.is_whitespace()).map_or(0, |i| i + 1);
    let mut start = end;
    while let Some(&(_, ch @ (',' | '，' | '.' | '。'))) = start.checked_sub(1).and_then(|i| visible.get(i)) {
        if matches!(ch, '.' | '。') && start >= 3 && visible[start - 3..start].iter().all(|&(_, c)| c == ch) {
            break;
        }
        start -= 1;
    }
    if start == end {
        return Cow::Borrowed(text);
    }
    let mut formatted = String::with_capacity(text.len());
    let mut previous = 0;
    for &(at, ch) in &visible[start..end] {
        formatted.push_str(&text[previous..at]);
        previous = at + ch.len_utf8();
    }
    formatted.push_str(&text[previous..]);
    Cow::Owned(formatted)
}
