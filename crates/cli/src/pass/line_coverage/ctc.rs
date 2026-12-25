use otohane_foundation::config::ProjectConfig;
use std::io;

use otohane_perception::dialogue::performed_sound::{classify_sound, SoundKind};
use otohane_perception::observation::check_line_reading;
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{
    AsrTranscript, CtcEmissions, Observation, ObservationState, ObservationValue,
};
use otohane_plan::snapshot::InputSnapshot;

use super::reading::{clause_spans, clause_text, ctc_reading_kana_count};
use super::{CtcEvidence, Row, Status};
use crate::commands::util::InvalidResultExt;
use crate::pass::dialogue::RecordedDialogue;
use crate::pass::source_frames;

// Half the slow Japanese reading rate (3.8 mora/s) reported by SpeedSpeech-JA-2022:
// https://ast-astrec.nict.go.jp/release/speedspeech_ja_2022/download_en.html
// Count kana (including small kana) conservatively and allow one second for pauses.
const CTC_MIN_KANA_PER_SECOND: f64 = 1.9;
const CTC_READING_PAUSE_ALLOWANCE_SECONDS: f64 = 1.0;
/// Below this many CTC labels a reading is found by chance as often as when it
/// is spoken: reversed labels of 4–5-label lines pass the score and length
/// gates about as often as the real readings, and rarely from 6 labels up.
const CTC_MIN_READING_LABELS: usize = 6;

fn ctc_reading_rejection(
    labels: usize,
    matched_seconds: f64,
    kana_count: Option<usize>,
) -> Option<&'static str> {
    let Some(count) = kana_count else {
        return Some("ctc_reading_length_unavailable");
    };
    if matched_seconds
        > CTC_READING_PAUSE_ALLOWANCE_SECONDS + count as f64 / CTC_MIN_KANA_PER_SECOND
    {
        return Some("ctc_reading_too_long");
    }
    (labels < CTC_MIN_READING_LABELS).then_some("ctc_reading_too_short")
}

pub(super) fn check_unbound_readings(
    snapshot: &InputSnapshot,
    transcript: &AsrTranscript,
    local: &RecordedDialogue,
    rows: &mut [Row],
    project_config: &ProjectConfig,
) -> io::Result<()> {
    let anchors: Vec<Vec<_>> = rows
        .iter()
        .map(|row| {
            row.takes
                .iter()
                .filter_map(|take| Some((take.source_frames?, take.status == Status::Covered)))
                .collect()
        })
        .collect();
    let mut following = vec![None; rows.len()];
    let mut next = None;
    for (index, anchor) in anchors.iter().enumerate().rev() {
        following[index] = next;
        if !anchor.is_empty() {
            next = Some(index);
        }
    }
    let mut previous = None;
    for (index, row) in rows.iter_mut().enumerate() {
        let prior = previous;
        if !anchors[index].is_empty() {
            previous = Some(index);
        }
        if row.reason != "no_unique_asr_binding" {
            continue;
        }
        let (Some(prior), Some(next)) = (prior, following[index]) else {
            continue;
        };
        let left = &anchors[prior];
        let right = &anchors[next];
        if left.iter().map(|(span, _)| span[1]).min() > right.iter().map(|(span, _)| span[0]).max()
        {
            continue;
        }
        let mut takes: Vec<_> = left.iter().chain(right).copied().collect();
        takes.sort_unstable_by_key(|&(span, _)| span);
        if takes.windows(2).any(|pair| pair[0].0[1] > pair[1].0[0]) {
            continue;
        }
        let Some(labels) = local
            .line_phones
            .get(&row.line.line_id)
            .filter(|phones| !phones.is_empty())
            .map(|phones| phones.iter().map(String::as_str).collect::<Vec<_>>())
            .or_else(|| {
                local
                    .line_romanizations
                    .get(&row.line.line_id)
                    .map(|text| crate::pass::dialogue::labels(text))
            })
        else {
            continue;
        };
        let ObservationState::Observed(ObservationValue::CtcEmissions(emissions)) =
            local.emissions.state()
        else {
            continue;
        };
        let kana_count = ctc_reading_kana_count(
            &row.line.expected_text,
            local.line_words.get(&row.line.line_id).map(Vec::as_slice),
            project_config,
        );
        let mut first_no_match = None;
        let mut rejected = None;
        let mut incomplete = false;
        let mut inconclusive = None;
        for [(left, left_covered), (right, right_covered)] in takes.array_windows() {
            if left[1] == right[0] {
                continue;
            }
            let Ok(window) =
                SourceRange::from_values(transcript.coverage.clock(), left[1], right[0])
            else {
                incomplete = true;
                continue;
            };
            if !transcript.coverage.contains(window).or_invalid()?
                || !ctc_reading_usable(&local.emissions, emissions, window, &labels)
            {
                incomplete = true;
                continue;
            }
            let checked = check_line_reading(
                snapshot,
                &local.emissions,
                format!("line-coverage-{}", row.line.line_id),
                window,
                &labels,
            )
            .or_invalid()?;
            if !matches!(
                checked.alignment.state(),
                ObservationState::Observed(ObservationValue::CtcAlignment(_))
            ) {
                incomplete = true;
                continue;
            }
            let mut evidence = CtcEvidence {
                emission_id: local.emissions.id().as_str().to_owned(),
                window_source_frames: source_frames(window),
                matched_source_frames: None,
                rejected_source_frames: None,
                mean_probability: checked.matched.map(|matched| matched.mean_probability),
                supported_tokens: checked.matched.map(|matched| matched.supported_tokens),
                total_tokens: checked.matched.map(|matched| matched.total_tokens),
            };
            if let Some(matched) = checked.matched {
                let matched_seconds = (matched.range.end().value() - matched.range.start().value())
                    as f64
                    / f64::from(window.clock().rate().hz());
                match ctc_reading_rejection(labels.len(), matched_seconds, kana_count) {
                    Some(reason) => {
                        evidence.rejected_source_frames = Some(source_frames(matched.range));
                        rejected.get_or_insert((reason, evidence));
                    }
                    None => {
                        evidence.matched_source_frames = Some(source_frames(matched.range));
                        row.status = Status::Uncertain;
                        row.reason = "ctc_reading_found".into();
                        row.ctc = Some(evidence);
                        break;
                    }
                }
            } else if !is_asr_reading(&row.line.expected_text, project_config)
                || !left_covered
                || !right_covered
                || asr_window_inconclusive(transcript, window, project_config)
            {
                inconclusive.get_or_insert(evidence);
            } else {
                first_no_match.get_or_insert(evidence);
            }
        }
        if row.ctc.is_none() {
            let fallback = rejected
                .map(|(reason, evidence)| (row.status, reason, evidence))
                .or_else(|| {
                    inconclusive.map(|evidence| (row.status, "asr_window_inconclusive", evidence))
                })
                .or_else(|| {
                    first_no_match
                        .filter(|_| !incomplete)
                        .map(|evidence| (Status::Missing, "asr_unbound_ctc_no_match", evidence))
                });
            if let Some((status, reason, evidence)) = fallback {
                row.status = status;
                row.reason = reason.into();
                row.ctc = Some(evidence);
            }
        }
    }
    Ok(())
}

pub(super) fn ctc_reading_usable(
    emission: &Observation,
    emissions: &CtcEmissions,
    window: SourceRange,
    labels: &[&str],
) -> bool {
    let supported = |label: &str| {
        emissions
            .labels
            .iter()
            .enumerate()
            .any(|(index, candidate)| index != emissions.blank_index && candidate == label)
    };
    if labels.is_empty()
        || labels.contains(&"*")
        || labels.iter().any(|label| !supported(label))
        || !emission.subject().range.contains(window).unwrap_or(false)
    {
        return false;
    }
    let start = emissions
        .frames
        .partition_point(|frame| frame.range.end().value() <= window.start().value());
    let end = emissions
        .frames
        .partition_point(|frame| frame.range.start().value() < window.end().value());
    let frames = &emissions.frames[start..end];
    frames
        .first()
        .is_some_and(|frame| frame.range.start().value() <= window.start().value())
        && frames
            .last()
            .is_some_and(|frame| frame.range.end().value() >= window.end().value())
        && frames
            .windows(2)
            .all(|pair| pair[0].range.end() == pair[1].range.start())
}

fn is_asr_reading(text: &str, project_config: &ProjectConfig) -> bool {
    clause_spans(text).into_iter().any(|span| {
        !matches!(
            classify_sound(&clause_text(text, span), project_config),
            SoundKind::None | SoundKind::Cough | SoundKind::Swallow
        )
    })
}

fn asr_window_inconclusive(
    transcript: &AsrTranscript,
    window: SourceRange,
    project_config: &ProjectConfig,
) -> bool {
    let overlaps = |range: SourceRange| {
        crate::commands::util::overlaps(source_frames(range), source_frames(window))
    };
    transcript
        .segments
        .iter()
        .any(|segment| overlaps(segment.range) && is_asr_reading(&segment.text, project_config))
        || transcript.unaligned.iter().any(|text| {
            window.contains(text.window).unwrap_or(false)
                && is_asr_reading(&text.text, project_config)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_or_long_ctc_readings_are_rejected() {
        assert_eq!(ctc_reading_rejection(10, 2.0, Some(5)), None);
        let five_exact_phones = ["ch", "sh", "ts", "ky", "cl"];
        assert_eq!(
            ctc_reading_rejection(five_exact_phones.len(), 1.0, Some(5)),
            Some("ctc_reading_too_short")
        );
        let six_exact_phones = ["ch", "sh", "ts", "ky", "cl", "N"];
        assert_eq!(
            ctc_reading_rejection(six_exact_phones.len(), 1.0, Some(5)),
            None
        );
        assert_eq!(
            ctc_reading_rejection(5, 1.0, Some(3)),
            Some("ctc_reading_too_short")
        );
        assert_eq!(
            ctc_reading_rejection(4, 9.0, Some(2)),
            Some("ctc_reading_too_long")
        );
        assert_eq!(
            ctc_reading_rejection(10, 1.0, None),
            Some("ctc_reading_length_unavailable")
        );
    }
}
