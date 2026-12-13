use crate::vod::Cue;
use filmcraft_captions::Format;
use vod_store::GroupCueInput;

enum Voice<'a> {
    Unknown,
    Number(u8),
    Named(&'a str),
}

fn voice(label: &str) -> Voice<'_> {
    let label = label.trim();
    if matches!(label, "" | "未知" | "归属待核对" | "?") || label.eq_ignore_ascii_case("unknown") || label.eq_ignore_ascii_case("unassigned") {
        return Voice::Unknown;
    }
    let number = label
        .strip_prefix("说话人")
        .map(str::trim)
        .or_else(|| label.strip_prefix(['S', 's']))
        .filter(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    match number {
        Some(n) => n.parse::<u8>().ok().filter(|n| (1..=8).contains(n)).map_or(Voice::Unknown, Voice::Number),
        None => Voice::Named(label),
    }
}

/// SRT has no voice field. In an explicitly imported group file, recognize the review format
/// `【说话人 2】对白` / `【归属待核对】对白`, and anonymous labels such as `S2: Dialogue`.
fn attribution(cue: &Cue, format: Format) -> (Voice<'_>, usize) {
    if let Some(label) = &cue.speaker {
        return (voice(label), 0);
    }
    if format == Format::Srt {
        let start = cue.text.trim_start();
        let tagged = start.strip_prefix('【').and_then(|s| s.split_once('】')).or_else(|| start.split_once([':', '：']));
        if let Some((label, body)) = tagged
            && let voice @ (Voice::Number(_) | Voice::Unknown) = voice(label)
            && !label.trim().is_empty()
        {
            return (voice, cue.text.len() - body.trim_start().len());
        }
    }
    (Voice::Unknown, 0)
}

/// The shared VTT parser extracts a single voice. For mixed-voice cues it retains all spans;
/// keep the dialogue together at its original time without displaying or sending voice names.
fn strip_voice_tags(text: &mut String) {
    let mut out = String::new();
    let (mut search, mut kept) = (0, 0);
    while let Some(i) = text[search..].find('<') {
        let start = search + i;
        let rest = &text[start..];
        if rest.starts_with("</v>") {
            search = start + 4;
        } else if rest.strip_prefix("<v").is_some_and(|s| s.starts_with([' ', '.', '\t'])) {
            let Some(end) = rest.find('>') else { break };
            search = start + end + 1;
        } else {
            search = start + 1;
            continue;
        }
        out.push_str(&text[kept..start]);
        kept = search;
    }
    if kept != 0 {
        out.push_str(&text[kept..]);
        *text = out;
    }
}

pub(super) fn group_cues(format: Format, cues: Vec<Cue>) -> Vec<GroupCueInput> {
    // Explicit S1..S8 labels are reserved even if a named voice appears before them. Other voice
    // names map consistently to the remaining slots in chronological order, never leaving the import.
    let mut used = cues.iter().fold(0u8, |used, cue| match attribution(cue, format).0 {
        Voice::Number(n) => used | (1 << (n - 1)),
        _ => used,
    });
    let mut named: Vec<(String, u8)> = Vec::new();
    cues.into_iter()
        .filter_map(|mut cue| {
            let (voice, prefix) = attribution(&cue, format);
            let speaker = match voice {
                Voice::Unknown => None,
                Voice::Number(n) => Some(n),
                Voice::Named(name) => named.iter().find_map(|(seen, n)| (seen == name).then_some(*n)).or_else(|| {
                    let next = (1..=8).find(|n| used & (1 << (*n - 1)) == 0)?;
                    used |= 1 << (next - 1);
                    named.push((name.to_owned(), next));
                    Some(next)
                }),
            };
            if prefix != 0 {
                cue.text.drain(..prefix);
            }
            if format == Format::WebVtt && cue.speaker.is_none() {
                strip_voice_tags(&mut cue.text);
            }
            (!cue.text.trim().is_empty()).then_some(GroupCueInput { start_ms: cue.start_ms, end_ms: cue.end_ms, text: cue.text, speaker })
        })
        .collect()
}
