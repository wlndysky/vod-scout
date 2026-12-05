//! Thanks for paid chat events, and Super Chats read aloud.

use crate::text::{contains_any, fold, heard, pairs};
use crate::{Cue, Kind, Paid, PaidKind, Signal};
use std::collections::BTreeSet;

/// Words that thank (folded: lower case, no punctuation).
pub const THANKS_WORDS: &[&str] = &["谢谢", "感谢", "多谢", "谢了", "谢过", "感恩", "thank", "thx", "ありがとう"];
/// Words that name something paid.
pub const PAID_WORDS: &[&str] =
    &["sc", "醒目留言", "superchat", "舰长", "上舰", "续舰", "提督", "总督", "大航海", "上船", "老板", "礼物", "投喂", "打赏", "充电", "红包", "member"];

/// How long after a paid event the streamer may still thank for it (Super Chats are often read
/// in batches).
const READ_WINDOW_MS: i64 = 10 * 60_000;
/// How long before its event a thanks may be heard (the log's clock is never exact).
const EARLY_MS: i64 = 30_000;
/// How much of a Super Chat has to be heard for it to count as read aloud.
const READ_SHARE: f32 = 0.6;
/// A Super Chat needs this many character pairs to be recognised when read.
const MIN_PAIRS: usize = 3;

/// The text a cue and the one after it say, as character pairs (a Super Chat read aloud often
/// runs over two subtitle lines).
fn heard_pairs(cues: &[Cue<'_>]) -> Vec<BTreeSet<(char, char)>> {
    let folded: Vec<String> = cues.iter().map(|c| fold(c.text)).collect();
    (0..cues.len()).map(|i| pairs(&format!("{}{}", folded[i], folded.get(i + 1).map_or("", String::as_str)))).collect()
}

/// Thanks and Super Chats read aloud. `paid` is in media time; without a chat log only thanks
/// that name what was paid for count. `extra_words` adds thanks words (folded).
pub fn thanks(cues: &[Cue<'_>], paid: &[Paid<'_>], extra_words: &[String]) -> Vec<Signal> {
    let mut paid: Vec<&Paid<'_>> = paid.iter().collect();
    paid.sort_by_key(|p| p.at_ms);
    let extra: Vec<&str> = extra_words.iter().map(String::as_str).filter(|w| !w.is_empty()).collect();
    let said = heard_pairs(cues);
    let chats: Vec<(String, BTreeSet<(char, char)>)> = paid.iter().map(|p| (fold(p.user), pairs(&fold(p.text)))).collect();
    let mut out = Vec::new();
    for (i, c) in cues.iter().enumerate() {
        let folded = fold(c.text);
        let thanking = contains_any(&folded, THANKS_WORDS) || contains_any(&folded, &extra);
        let lo = paid.partition_point(|p| p.at_ms < c.start_ms - READ_WINDOW_MS);
        let hi = paid.partition_point(|p| p.at_ms <= c.start_ms + EARLY_MS);
        let near = lo..hi.max(lo);
        // the most recent paid event this cue names, or whose Super Chat it reads
        let named = near.clone().rev().find(|&j| chats[j].0.chars().count() >= 2 && folded.contains(&chats[j].0));
        let read =
            near.clone().rev().find(|&j| paid[j].kind == PaidKind::SuperChat && chats[j].1.len() >= MIN_PAIRS && heard(&chats[j].1, &said[i]) >= READ_SHARE);
        let strength: f32 = match (thanking, named, read) {
            (true, Some(_), _) => 0.9,
            (_, _, Some(_)) => 0.8,
            (true, None, None) if contains_any(&folded, PAID_WORDS) => {
                if near.is_empty() {
                    0.5
                } else {
                    0.7
                }
            }
            // a thanks while paid events are waiting to be read; weak on its own
            (true, None, None) if !near.is_empty() => 0.4,
            _ => continue,
        };
        let who = named.or(read).or_else(|| near.clone().next_back());
        let rich = who.is_some_and(|j| paid[j].price >= 100);
        out.push(Signal {
            kind: Kind::Thanks,
            start_ms: c.start_ms,
            end_ms: c.end_ms.max(c.start_ms + 1),
            strength: if rich { (strength + 0.1).min(1.0) } else { strength },
            detail: who.filter(|_| named.is_some() || read.is_some()).map(|j| paid[j].user.trim().to_string()).unwrap_or_default(),
        });
    }
    out
}
