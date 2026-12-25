use std::collections::{BTreeMap, BTreeSet};

use otohane_io::script::{LineKind, Script};
use otohane_perception::dialogue::kana::fold_text;
use otohane_plan::edit_v3::{EditLedgerV3, SegmentKindV3};
use serde::{Deserialize, Serialize};

use super::{archive::Archive, planning::ShortRequest, Span};
use crate::commands::util::intersects;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecisionPoint {
    pub segment_id: String,
    pub range: Span,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asr_text: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub short_clips: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matching_lines: Vec<String>,
}

pub(super) struct Review {
    pub points: Vec<DecisionPoint>,
    missing_groups: Vec<Vec<String>>,
    scriptless: bool,
}

#[derive(Clone, Serialize)]
pub struct ReviewQuestion {
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
    prompt: &'static str,
    choices: &'static [&'static str],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    line_ids: Vec<String>,
    candidates: Vec<DecisionPoint>,
}

impl Review {
    pub fn questions(self, speaker: Option<&str>) -> Vec<ReviewQuestion> {
        let speaker = speaker.map(str::to_owned);
        if self.scriptless {
            return self
                .points
                .into_iter()
                .filter(|p| p.audible || !p.asr_text.is_empty())
                .map(|point| ReviewQuestion {
                    speaker: speaker.clone(),
                    prompt: "この原音区間を採用しますか？",
                    choices: &["採用", "削除", "保留"],
                    line_ids: vec![],
                    candidates: vec![point],
                })
                .collect();
        }
        self.missing_groups
            .into_iter()
            .map(|line_ids| {
                let ids: BTreeSet<_> = line_ids.iter().collect();
                let candidates: Vec<_> = self
                    .points
                    .iter()
                    .filter(|point| point.candidate_lines.iter().any(|id| ids.contains(id)))
                    .map(|point| {
                        let mut point = point.clone();
                        point.candidate_lines.retain(|id| ids.contains(id));
                        point.matching_lines.retain(|id| ids.contains(id));
                        point
                    })
                    .collect();
                let (prompt, choices): (_, &[_]) = if candidates.is_empty() {
                    (
                        "対応する未判定音声が見つかりません。未割当の台詞をどう扱いますか？",
                        &["原音を再確認", "未収録として記録", "保留"],
                    )
                } else {
                    (
                        "未割当の台詞に、どの候補音声を採用しますか？",
                        &["試聴して割当", "未収録として記録", "保留"],
                    )
                };
                ReviewQuestion {
                    speaker: speaker.clone(),
                    prompt,
                    choices,
                    line_ids,
                    candidates,
                }
            })
            .collect()
    }
}

const MIN_MATCH_CHARS: usize = 3;

pub(super) fn review(
    archive: &Archive,
    script: &Script,
    ledger: &EditLedgerV3,
    audible: &[Span],
    short: &[ShortRequest],
) -> Review {
    let dialogue: Vec<(&str, String)> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line.id.as_str(), fold_text(text))),
            _ => None,
        })
        .collect();
    let order: BTreeMap<&str, usize> = dialogue
        .iter()
        .enumerate()
        .map(|(index, (line, _))| (*line, index))
        .collect();
    let assigned: Vec<_> = ledger
        .resolved_segments()
        .flat_map(|(segment, range)| {
            let lines = match &segment.kind {
                SegmentKindV3::Use { lines, .. } => lines.as_slice(),
                _ => &[],
            };
            lines
                .iter()
                .filter_map(|id| order.get(id.as_str()))
                .map(move |&i| (range, i))
        })
        .collect();
    let mut resolved: BTreeSet<_> = assigned.iter().map(|&(_, i)| i).collect();
    resolved.extend(
        ledger
            .omitted_lines()
            .iter()
            .filter_map(|row| order.get(row.line_id.as_str())),
    );
    let missing_groups = dialogue
        .split(|(id, _)| resolved.contains(&order[id]))
        .filter(|group| !group.is_empty())
        .map(|group| group.iter().map(|(id, _)| (*id).to_owned()).collect())
        .collect();
    let points = ledger
        .resolved_segments()
        .filter(|(segment, _)| matches!(segment.kind, SegmentKindV3::Unreviewed { .. }))
        .map(|(segment, span)| {
            let range = [span.start().value(), span.end().value()];
            let audible = intersects(audible, range);
            let asr_text: Vec<_> = archive
                .asr
                .iter()
                .filter(|asr| asr.range.intersects(span).unwrap_or(false))
                .map(|asr| asr.text.trim())
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .collect();
            let short_clips = short
                .iter()
                .enumerate()
                .filter(|(_, clip)| clip.range.intersects(span).unwrap_or(false))
                .map(|(index, _)| ledger.binding().clip_id("short", index))
                .collect();
            let (mut candidate_lines, mut matching_lines) = (Vec::new(), Vec::new());
            if audible || !asr_text.is_empty() {
                let after = assigned
                    .iter()
                    .filter(|(span, _)| span.end().value() <= range[0])
                    .map(|&(_, i)| i)
                    .max();
                let before = assigned
                    .iter()
                    .filter(|(span, _)| span.start().value() >= range[1])
                    .map(|&(_, i)| i)
                    .min();
                let heard = fold_text(&asr_text.concat());
                for (index, (line, text)) in dialogue.iter().enumerate() {
                    if resolved.contains(&index)
                        || after.is_some_and(|after| index <= after)
                        || before.is_some_and(|before| index >= before)
                    {
                        continue;
                    }
                    candidate_lines.push((*line).to_owned());
                    let long_enough = |folded: &str| folded.chars().count() >= MIN_MATCH_CHARS;
                    if long_enough(text)
                        && long_enough(&heard)
                        && (heard.contains(text.as_str()) || text.contains(heard.as_str()))
                    {
                        matching_lines.push((*line).to_owned());
                    }
                }
            }
            DecisionPoint {
                segment_id: segment.id.as_str().to_owned(),
                range,
                audible,
                asr_text,
                short_clips,
                candidate_lines,
                matching_lines,
            }
        })
        .collect();
    Review {
        points,
        missing_groups,
        scriptless: dialogue.is_empty(),
    }
}
