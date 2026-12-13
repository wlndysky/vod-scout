use std::collections::{BTreeMap, BTreeSet};
use vod_store::{GroupAttribution, GroupCue, GroupTurn};

use super::{
    asr,
    group_runtime::{Turn, is_padded_end},
};

// Initial conservative thresholds. A short overlapping turn can still be marked for review.
// This algorithm and its thresholds are included in the persisted recognition recipe.
pub(super) const REVISION: &str = "exclusive-60-lead-18-overlap-12-v1";

pub(super) fn number_turns(mut raw: Vec<Turn>, duration_samples: i64) -> Result<Vec<GroupTurn>, String> {
    const SAMPLES_PER_MS: i64 = asr::RATE as i64 / 1000;
    let duration_ms = duration_samples / SAMPLES_PER_MS;
    for turn in &mut raw {
        if turn.start_ms < 0
            || turn.start_ms > duration_ms
            || (turn.start_ms == duration_ms && duration_samples % SAMPLES_PER_MS == 0)
            || turn.end_ms <= turn.start_ms
            || (turn.end_ms > duration_ms && !is_padded_end(turn.end_ms, duration_samples))
        {
            return Err("The speaker model returned an invalid source interval".into());
        }
        turn.end_ms = turn.end_ms.min(duration_ms);
    }
    raw.retain(|t| t.end_ms > t.start_ms);
    raw.sort_unstable_by(|a, b| (&a.start_ms, &a.label, &a.end_ms).cmp(&(&b.start_ms, &b.label, &b.end_ms)));
    let mut ids = BTreeMap::new();
    Ok(raw
        .into_iter()
        .map(|t| {
            let next = u8::try_from(ids.len() + 1).ok().filter(|n| *n <= 8);
            let speaker = *ids.entry(t.label.clone()).or_insert(next);
            GroupTurn { start_ms: t.start_ms, end_ms: t.end_ms, label: t.label, speaker }
        })
        .collect())
}

/// Time coverage of nonoverlapping intervals. Prefix totals make each query independent of the
/// length of the cue, including a long cue overlapping many other cues.
#[derive(Default)]
struct Coverage(Vec<(i64, i64, i64)>);

impl Coverage {
    fn add(&mut self, start: i64, end: i64) {
        let previous = self.0.last().map_or(0, |&(a, b, sum)| sum + b - a);
        self.0.push((start, end, previous));
    }

    fn before(&self, ms: i64) -> i64 {
        let i = self.0.partition_point(|&(start, _, _)| start < ms);
        self.0.get(i.wrapping_sub(1)).map_or(0, |&(start, end, sum)| sum + ms.min(end) - start)
    }

    fn between(&self, start: i64, end: i64) -> i64 {
        self.before(end) - self.before(start)
    }
}

pub(super) fn align(cues: &[GroupCue], turns: &[GroupTurn]) -> Vec<GroupAttribution> {
    let mut exclusive: [Coverage; 8] = Default::default();
    let (mut overlap, mut speech) = (Coverage::default(), Coverage::default());
    let mut events = Vec::with_capacity(turns.len() * 2);
    for turn in turns {
        let label = (turn.label.as_str(), turn.speaker);
        events.extend([(turn.start_ms, label, 1i32), (turn.end_ms, label, -1i32)]);
    }
    events.sort_unstable_by_key(|event| event.0);
    let mut active = BTreeMap::new();
    let mut previous = 0;
    for group in events.chunk_by(|a, b| a.0 == b.0) {
        let now = group[0].0;
        if now > previous && !active.is_empty() {
            speech.add(previous, now);
            if active.len() > 1 {
                overlap.add(previous, now);
            } else if let Some(((_, Some(speaker)), _)) = active.first_key_value() {
                exclusive[usize::from(*speaker) - 1].add(previous, now);
            }
        }
        for &(_, label, delta) in group {
            let count = active.entry(label).or_insert(0);
            *count += delta;
            if *count == 0 {
                active.remove(&label);
            }
        }
        previous = now;
    }
    // Also retain evidence from separately transcribed/labelled overlapping dialogue lines.
    // For each known speaker, the farthest active end is enough to detect this.
    let mut dialogue = BTreeSet::new();
    let mut latest = [None; 8];
    for row in cues {
        let Some(speaker) = row.cue.speaker else { continue };
        for (i, other) in latest.iter().enumerate() {
            if i + 1 != usize::from(speaker)
                && let Some((end, id)) = other
                && *end > row.cue.start_ms
            {
                dialogue.insert(row.id);
                dialogue.insert(*id);
            }
        }
        let slot = &mut latest[usize::from(speaker) - 1];
        if slot.is_none_or(|(end, _)| end < row.cue.end_ms) {
            *slot = Some((row.cue.end_ms, row.id));
        }
    }
    let mut existing = 0u8;
    let mut imports_by_turn = [0u8; 8];
    let mut turns_by_import = [0u8; 8];
    let mut rows: Vec<_> = cues
        .iter()
        .map(|row| {
            let (start, end) = (row.cue.start_ms, row.cue.end_ms);
            let duration = end - start;
            let overlapping = overlap.between(start, end);
            let mut rank = std::array::from_fn::<_, 8, _>(|i| (exclusive[i].between(start, end), i as u8 + 1));
            rank.sort_unstable();
            let (best, speaker) = rank[7];
            let runner_up = rank[6].0;
            let assignment =
                (best * 100 >= duration * 60 && (best - runner_up) * 100 >= duration * 18 && overlapping * 100 <= duration * 12).then_some(speaker);
            let (speaker, source) = if let Some(imported) = row.cue.speaker {
                let label = imported - 1;
                existing |= 1 << label;
                if let Some(speaker) = assignment {
                    imports_by_turn[usize::from(speaker - 1)] |= 1 << label;
                    turns_by_import[usize::from(label)] |= 1 << (speaker - 1);
                }
                (Some(imported), "import")
            } else if assignment.is_some() {
                (assignment, "auto")
            } else {
                (None, "unknown")
            };
            let overlap = if overlapping > 0 || dialogue.contains(&row.id) {
                "yes"
            } else if speech.between(start, end) == 0 {
                "uncertain"
            } else {
                "none"
            };
            GroupAttribution { cue: row.id, speaker, source, overlap }
        })
        .collect();
    if existing == 0 {
        return rows;
    }

    // Runtime labels are numbered independently. Match confident overlapping cues in both
    // directions so an ambiguous runtime speaker cannot acquire a trusted existing label.
    let mut mapped = 0u8;
    let mut labels = imports_by_turn.map(|mask| {
        if mask.count_ones() != 1 {
            return None;
        }
        let label = mask.trailing_zeros() as u8;
        if turns_by_import[usize::from(label)].count_ones() != 1 {
            return None;
        }
        mapped |= mask;
        Some(label + 1)
    });
    if mapped == existing {
        // Only add new labels when every existing speaker already has an unambiguous counterpart.
        let mut unused = (1u8..=8).filter(|label| existing & (1 << (*label - 1)) == 0);
        let mut unanchored = imports_by_turn.map(|mask| mask == 0);
        for speaker in rows.iter().filter(|row| row.source == "auto").filter_map(|row| row.speaker) {
            let index = usize::from(speaker - 1);
            if std::mem::take(&mut unanchored[index]) {
                labels[index] = unused.next();
            }
        }
    }
    for row in rows.iter_mut().filter(|row| row.source == "auto") {
        row.speaker = row.speaker.and_then(|speaker| labels[usize::from(speaker - 1)]);
        if row.speaker.is_none() {
            row.source = "unknown";
        }
    }
    rows
}
