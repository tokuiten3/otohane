use otohane_foundation::config::ProjectConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use super::kana::kana_axes;
use super::performed_sound::{classify_sound, has_project_sound, SoundKind};
use super::text_alignment::Utterance;

pub use super::kana::fold_text;

const UNBOUND_MIN_KANA: usize = 8;

pub fn retake_markers(project_config: &ProjectConfig) -> Vec<String> {
    otohane_foundation::config::vocabulary_for(project_config)
        .expect("load retake vocabulary")
        .retake_markers
        .clone()
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetakePair {
    pub previous_observation_id: String,
    pub marker_observation_id: String,
    pub replacement_observation_id: String,
    pub similarity: f64,
}

pub struct ProtectedScriptTexts(HashSet<String>);

impl ProtectedScriptTexts {
    pub fn new<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        Self(
            lines
                .into_iter()
                .map(fold_text)
                .filter(|text| !text.is_empty())
                .collect(),
        )
    }
}

pub fn fold_markers<'a>(words: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for word in words {
        let folded = fold_text(word);
        if !folded.is_empty() && seen.insert(folded.clone()) {
            out.push((word.into(), folded));
        }
    }
    out
}
pub const DEFAULT_SHORT_MAX_LEN: usize = 24;

fn default_folded_markers(project_config: &ProjectConfig) -> Vec<(String, String)> {
    fold_markers(retake_markers(project_config).iter().map(String::as_str))
}
pub fn is_strong_retake_declaration(
    text: &str,
    protected: &ProtectedScriptTexts,
    project_config: &ProjectConfig,
) -> bool {
    let folded = fold_text(text);
    !folded.is_empty()
        && folded.chars().count() <= DEFAULT_SHORT_MAX_LEN
        && !protected.0.contains(&folded)
        && default_folded_markers(project_config)
            .iter()
            .any(|(_, marker)| marker == &folded)
}

pub fn dialogue_retake_pairs(
    transcript: &[Utterance<'_>],
    protected: &ProtectedScriptTexts,
    project_config: &ProjectConfig,
) -> Vec<RetakePair> {
    let mut ordered = transcript.to_vec();
    ordered.sort_by_key(|item| (item.start_frame, item.end_frame, item.observation_id));
    ordered
        .array_windows()
        .filter_map(|[previous, marker, replacement]| {
            if !is_strong_retake_declaration(marker.text, protected, project_config) {
                return None;
            }
            let left = fold_text(previous.text);
            let right = fold_text(replacement.text);
            let (a, b) = (left.chars().count(), right.chars().count());
            if a.min(b) < 4 || a.min(b) as f64 / (a.max(b) as f64) < 0.8 {
                return None;
            }
            let similarity = super::text_dp::sequence_ratio(&left, &right);
            (similarity >= 0.9).then(|| RetakePair {
                previous_observation_id: previous.observation_id.into(),
                marker_observation_id: marker.observation_id.into(),
                replacement_observation_id: replacement.observation_id.into(),
                similarity,
            })
        })
        .collect()
}

fn cue_markers(project_config: &ProjectConfig) -> Vec<Vec<char>> {
    let mut seen = HashSet::new();
    retake_markers(project_config)
        .iter()
        .filter_map(|marker| {
            let folded = fold_text(&marker.replace(['っ', 'ッ'], ""));
            (!folded.is_empty() && seen.insert(folded.clone())).then(|| folded.chars().collect())
        })
        .collect()
}

pub fn strip_stage_notes(text: &str) -> String {
    const PAIRS: &[(char, char)] = &[
        ('（', '）'),
        ('(', ')'),
        ('[', ']'),
        ('【', '】'),
        ('＜', '＞'),
        ('<', '>'),
    ];
    let mut out = String::new();
    let mut closing: Option<char> = None;
    for ch in text.chars() {
        match closing {
            Some(end) if ch == end => closing = None,
            Some(_) => {}
            None => match PAIRS.iter().find(|(open, _)| *open == ch) {
                Some((_, end)) => closing = Some(*end),
                None => out.push(ch),
            },
        }
    }
    out
}

fn char_bag_overlap(a: &[char], b: &[char]) -> usize {
    let mut remaining = b.to_vec();
    let mut count = 0;
    for ch in a {
        if let Some(pos) = remaining.iter().position(|other| other == ch) {
            remaining.swap_remove(pos);
            count += 1;
        }
    }
    count
}

fn common_subsequence(a: &[char], b: &[char]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y {
                diagonal + 1
            } else {
                row[j + 1].max(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

fn has_repeated_kana_unit(word: &str) -> bool {
    let chars: Vec<char> = kana_axes(word)
        .surface
        .chars()
        .filter(|c| !"ぁぃぅぇぉー〜っ".contains(*c))
        .collect();
    (1..=chars.len() / 2).any(|n| {
        chars.len().is_multiple_of(n) && (0..chars.len()).all(|i| chars[i] == chars[i % n])
    })
}

pub fn is_lexical(stripped: &str, project_config: &ProjectConfig) -> bool {
    classify_sound(stripped, project_config) == SoundKind::Words
}

pub fn is_speechlike(stripped: &str, project_config: &ProjectConfig) -> bool {
    if !is_lexical(stripped, project_config) || has_project_sound(stripped, project_config) {
        return false;
    }
    let words: Vec<&str> = stripped
        .split(clause_delimiter)
        .filter(|t| !t.is_empty())
        .collect();
    let performed = stripped
        .split(|ch: char| ch.is_whitespace() || "、。,.!?！？…・♡♥～〜「」『』（）()".contains(ch))
        .any(|t| {
            !t.is_empty()
                && matches!(
                    classify_sound(t, project_config),
                    SoundKind::Performed | SoundKind::Cough | SoundKind::Swallow
                )
        });
    let mimetic = words
        .iter()
        .any(|w| kana_axes(w).surface.chars().count() >= 4 && has_repeated_kana_unit(w))
        || words
            .iter()
            .all(|w| has_repeated_kana_unit(w) || kana_axes(w).surface.chars().count() <= 2);
    !performed && !mimetic
}

fn cue_marker_clause(markers: &[Vec<char>], piece: &str, project_config: &ProjectConfig) -> bool {
    if classify_sound(piece, project_config) != SoundKind::Words {
        return false;
    }
    let clause: Vec<char> = fold_text(&piece.replace(['っ', 'ッ'], ""))
        .chars()
        .collect();
    if clause.len() < 3 {
        return false;
    }
    markers.iter().any(|marker| {
        let bag = char_bag_overlap(&clause, marker);
        bag >= 3
            && bag * 3 >= marker.len() * 2
            && bag * 3 >= clause.len() * 2
            && common_subsequence(&clause, marker) >= 2
    })
}

pub(crate) fn clause_delimiter(ch: char) -> bool {
    ch.is_whitespace() || "、。,.!?！？…・♡♥～〜「」『』（）()-".contains(ch)
}

fn cue_clause(text: &str, project_config: &ProjectConfig) -> bool {
    let markers = cue_markers(project_config);
    text.split(clause_delimiter)
        .filter(|t| !t.is_empty())
        .chain(std::iter::once(text))
        .any(|piece| cue_marker_clause(&markers, piece, project_config))
}

pub fn is_pure_retake_cue(text: &str, project_config: &ProjectConfig) -> bool {
    let stripped = strip_stage_notes(text);
    if !is_lexical(&stripped, project_config) || has_project_sound(&stripped, project_config) {
        return false;
    }
    let markers = cue_markers(project_config);
    let mut cue = false;
    for piece in stripped.split(clause_delimiter) {
        if piece.is_empty() {
            continue;
        }
        if cue_marker_clause(&markers, piece, project_config) {
            cue = true;
        } else if is_speechlike(piece, project_config) {
            return false;
        }
    }
    cue
}

pub fn is_unbound_speech_or_retake_cue(text: &str, project_config: &ProjectConfig) -> bool {
    let stripped = strip_stage_notes(text);
    if !is_lexical(&stripped, project_config) || has_project_sound(&stripped, project_config) {
        return false;
    }
    if cue_clause(&stripped, project_config) {
        return true;
    }
    let kana_len = kana_axes(&stripped).pronunciation.chars().count();
    kana_len >= UNBOUND_MIN_KANA && is_speechlike(&stripped, project_config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_speech_and_retake_cues_match_script_review_without_false_positives() {
        for expected_true in [
            "リテク…",
            "いてく…",
            "もう一回",
            "コホン、リテク…",
            "読み方なんでしたっけ…",
        ] {
            assert!(
                is_unbound_speech_or_retake_cue(expected_true, &Default::default()),
                "expected true for {expected_true:?}"
            );
        }
        for expected_false in [
            "はぁ…",
            "んっ…",
            "ふぅ…",
            "10…",
            "はい…",
            "くいて",
            "いく",
            "さあ、いくぞ",
            "ありがとういく",
            "あ、あ、あ、あ、あ、あ、あ、あ、あ…",
            "ことん…",
            "ふぅっ",
        ] {
            assert!(
                !is_unbound_speech_or_retake_cue(expected_false, &Default::default()),
                "expected false for {expected_false:?}"
            );
        }
    }
}
