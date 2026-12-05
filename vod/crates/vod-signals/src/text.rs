//! Text comparison that survives recognition errors: case and punctuation are ignored, and texts
//! are compared by the character pairs they share.

use std::collections::BTreeSet;

/// Lower case, letters and digits only (Chinese characters count as letters).
pub(crate) fn fold(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).collect()
}

/// Neighbouring character pairs.
pub(crate) fn pairs(folded: &str) -> BTreeSet<(char, char)> {
    let chars: Vec<char> = folded.chars().collect();
    chars.windows(2).map(|w| (w[0], w[1])).collect()
}

/// How much of `wanted` was heard in `heard`: the share of its pairs that `heard` has.
pub(crate) fn heard(wanted: &BTreeSet<(char, char)>, heard: &BTreeSet<(char, char)>) -> f32 {
    if wanted.is_empty() {
        return 0.0;
    }
    wanted.intersection(heard).count() as f32 / wanted.len() as f32
}

pub(crate) fn contains_any(folded: &str, words: &[&str]) -> bool {
    words.iter().any(|w| folded.contains(w))
}

/// Laughter written out: three 哈 or 笑死, `hhh`, `www`, `lol`.
pub(crate) fn laughs(text: &str) -> bool {
    let folded = fold(text);
    folded.chars().filter(|c| *c == '哈').count() >= 3 || ["笑死", "hhh", "www", "lol", "lmao"].iter().any(|w| folded.contains(w))
}
