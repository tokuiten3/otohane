use super::super::cover;
use super::{
    audible_frames, plan_error, rate_frames, source_range, DialogueInput, DialogueRead,
    MarkerMatch, MarkerRecoveryEvidence, MarkerRecoveryKind, RecoveryProposal, ANCHOR_TOLERANCE_MS,
    MIN_SOUND_MS,
};
use crate::observation::line_reading;
use crate::Result;
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{
    CtcEmissions, CtcToken, Observation, ObservationState, ObservationValue, ASR_MIN_CTC_SCORE,
};

const PREFIX_MIN_MEAN: f64 = 0.35;
const ENTIRE_MIN_MEAN: f64 = 0.40;
const MIN_SUPPORTED_RATIO: f64 = 0.75;
const MIN_AUDIBLE_RATIO: f64 = 0.50;
const HEAD_PADDING_MS: i64 = 100;
const TAIL_PADDING_MS: i64 = 200;
const MIN_KANA_PER_SECOND: f64 = 1.9;
const PAUSE_ALLOWANCE_SECONDS: f64 = 1.0;

fn x10000(value: f64) -> u32 {
    (value.clamp(0.0, 1.0) * 10_000.0).round_ties_even() as u32
}

fn audible_ratio(input: &DialogueInput<'_>, window: SourceRange) -> Result<f64> {
    Ok(audible_frames(input, window)? as f64 / window.len() as f64)
}

fn ratio_holds(supported: usize, total: usize) -> bool {
    supported as f64 >= total as f64 * MIN_SUPPORTED_RATIO
}

#[expect(
    clippy::too_many_arguments,
    reason = "The score combines independent window, transcript, marker and acoustic evidence"
)]
pub(super) fn score_proposal(
    input: &DialogueInput<'_>,
    emission: &Observation,
    emissions: &CtcEmissions,
    marker: &MarkerMatch,
    dialogue_id: &str,
    labels: &[&str],
    prefix: Option<(usize, usize, &DialogueRead)>,
    window: SourceRange,
    missing_range: SourceRange,
    kana_count: usize,
) -> Result<Option<RecoveryProposal>> {
    let kind = if prefix.is_some() {
        MarkerRecoveryKind::Prefix
    } else {
        MarkerRecoveryKind::EntireReading
    };
    let id = format!(
        "marker-ctc-{}-{}-{}",
        dialogue_id,
        marker.pulse.at.value(),
        missing_range.start().value()
    );
    let target = crate::observation::line_reading::with_wildcards(labels);
    let alignment =
        crate::observation::align_ctc(input.snapshot, emission, id.clone(), window, &target)?;
    let ObservationState::Observed(ObservationValue::CtcAlignment(aligned)) = alignment.state()
    else {
        return Ok(None);
    };
    let semantic: Vec<CtcToken> = aligned
        .tokens
        .iter()
        .filter(|token| token.label != "*")
        .cloned()
        .collect();
    if semantic.len() != labels.len() {
        return Ok(None);
    }
    let Some(full) = line_reading::lexical_score(&semantic, emissions, ASR_MIN_CTC_SCORE)? else {
        return Ok(None);
    };
    let rate = i64::from(input.snapshot.bundle().clock().rate().hz());
    let max_seconds = PAUSE_ALLOWANCE_SECONDS + kana_count as f64 / MIN_KANA_PER_SECOND;
    let mean_floor = match kind {
        MarkerRecoveryKind::Prefix => PREFIX_MIN_MEAN,
        MarkerRecoveryKind::EntireReading => ENTIRE_MIN_MEAN,
    };
    if (full.range.len() as f64 / rate as f64) > max_seconds
        || full.mean_probability < mean_floor
        || !ratio_holds(full.supported_tokens, full.total_tokens)
        || audible_ratio(input, full.range)? < MIN_AUDIBLE_RATIO
    {
        return Ok(None);
    }
    let (missing_score, coarse, retained_end) = if let Some((count, _, anchor)) = prefix {
        let Some(missing) =
            line_reading::lexical_score(&semantic[..count], emissions, ASR_MIN_CTC_SCORE)?
        else {
            return Ok(None);
        };
        let Some(observed) =
            line_reading::lexical_score(&semantic[count..], emissions, ASR_MIN_CTC_SCORE)?
        else {
            return Ok(None);
        };
        let onset = anchor.coarse.start().value();

        if missing.mean_probability < mean_floor
            || !ratio_holds(missing.supported_tokens, missing.total_tokens)
            || missing.range.len() < rate_frames(input, MIN_SOUND_MS)
            || audible_ratio(input, missing.range)? < MIN_AUDIBLE_RATIO
            || missing.range.start().value() < missing_range.start().value()
            || missing.range.end().value() > onset + rate_frames(input, ANCHOR_TOLERANCE_MS)
            || (observed.range.start().value() - onset).abs()
                > rate_frames(input, ANCHOR_TOLERANCE_MS)
        {
            return Ok(None);
        }
        (
            missing,
            cover(anchor.coarse, full.range)?,
            anchor.held_range().end().value(),
        )
    } else {
        (full, full.range, i64::MIN)
    };
    let missing = missing_score.range;
    let retained = source_range(
        input,
        full.range
            .start()
            .value()
            .saturating_sub(rate_frames(input, HEAD_PADDING_MS))
            .max(window.start().value()),
        full.range
            .end()
            .value()
            .saturating_add(rate_frames(input, TAIL_PADDING_MS))
            .min(window.end().value())
            .max(retained_end),
    );
    let Some(retained) = retained else {
        return Ok(None);
    };
    if !retained.contains(full.range).map_err(plan_error)? {
        return Ok(None);
    }
    Ok(Some(RecoveryProposal {
        dialogue_id: dialogue_id.to_owned(),
        replace_read_index: prefix.map(|(_, index, _)| index),
        coarse,
        lexical: full.range,
        retained,
        missing,
        evidence: MarkerRecoveryEvidence {
            kind,
            marker_frame: marker.pulse.at.value(),
            marker_channel: marker.pulse.channel,
            search_window: window,
            recovered_lexical: full.range,
            missing_lexical: missing,
            original_coarse: prefix.map(|(_, _, read)| read.coarse),
            original_asr_indices: prefix
                .map_or_else(Vec::new, |(_, _, read)| read.segments.clone()),
            emission_id: emission.id().as_str().into(),
            alignment_id: id,
            total_tokens: full.total_tokens,
            supported_tokens: full.supported_tokens,
            mean_probability_x10000: x10000(full.mean_probability),
            missing_total_tokens: missing_score.total_tokens,
            missing_supported_tokens: missing_score.supported_tokens,
            missing_mean_probability_x10000: x10000(missing_score.mean_probability),
        },
        alignment,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_plan::observation::CtcFrame;
    use otohane_plan::time::{Clock, SampleRate, Source};
    #[test]
    fn marker_lexical_support_uses_the_asr_floor_not_the_mean_floor() {
        let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let emissions = CtcEmissions {
            labels: ["-", "a", "*"].map(str::to_owned).to_vec(),
            blank_index: 0,
            frames: (0..4)
                .map(|index| CtcFrame {
                    range: range(index * 10, index * 10 + 10),
                    log_probs: vec![0.0; 3],
                })
                .collect(),
        };
        let probabilities = [0.25_f64, 0.50, 0.50, 0.50];
        let tokens: Vec<_> = probabilities
            .into_iter()
            .enumerate()
            .map(|(index, probability)| CtcToken {
                label: "a".into(),
                range: range(index as i64 * 10, index as i64 * 10 + 10),
                log_probability: probability.ln(),
            })
            .collect();
        let score = line_reading::lexical_score(&tokens, &emissions, ASR_MIN_CTC_SCORE)
            .unwrap()
            .unwrap();
        assert_eq!(score.supported_tokens, 4);
        assert!(score.mean_probability >= PREFIX_MIN_MEAN);
        assert!(ratio_holds(score.supported_tokens, score.total_tokens));
    }
}
