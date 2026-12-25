use otohane_plan::{
    interval::SourceRange,
    observation::{
        CtcEmissions, CtcToken, Observation, ObservationState, ObservationValue,
        LINE_READING_MIN_CTC_SCORE,
    },
    snapshot::InputSnapshot,
};

use super::plan_error;
use crate::{Error, Result};

#[derive(Debug)]
pub struct LineReadingCheck {
    pub alignment: Observation,
    pub matched: Option<LineReadingMatch>,
}

#[derive(Debug, Clone, Copy)]
pub struct LineReadingMatch {
    pub range: SourceRange,
    pub mean_probability: f64,
    pub supported_tokens: usize,
    pub total_tokens: usize,
}

pub(super) fn with_wildcards<'a>(labels: &[&'a str]) -> Vec<&'a str> {
    std::iter::once("*")
        .chain(labels.iter().copied())
        .chain(std::iter::once("*"))
        .collect()
}

pub fn check_line_reading(
    snapshot: &InputSnapshot,
    emission: &Observation,
    id: String,
    window: SourceRange,
    labels: &[&str],
) -> Result<LineReadingCheck> {
    if labels.is_empty() || labels.contains(&"*") {
        return Err(Error::value(
            "line reading labels must be nonempty and non-wildcard",
        ));
    }
    let target = with_wildcards(labels);
    let alignment = super::align_ctc(snapshot, emission, id, window, &target)?;
    let matched = match (alignment.state(), emission.state()) {
        (
            ObservationState::Observed(ObservationValue::CtcAlignment(value)),
            ObservationState::Observed(ObservationValue::CtcEmissions(emissions)),
        ) => lexical_score(&value.tokens, emissions, LINE_READING_MIN_CTC_SCORE)?,
        _ => None,
    }
    .filter(supported);
    Ok(LineReadingCheck { alignment, matched })
}

pub(super) fn supported(score: &LineReadingMatch) -> bool {
    score.mean_probability >= LINE_READING_MIN_CTC_SCORE
        && score.supported_tokens >= score.total_tokens.div_ceil(2)
}

pub(super) fn lexical_score(
    tokens: &[CtcToken],
    emissions: &CtcEmissions,
    min_token_probability: f64,
) -> Result<Option<LineReadingMatch>> {
    let mut first = None;
    let mut last = None;
    let mut count = 0;
    let mut sum = 0.0;
    let mut supported = 0;
    let mut total = 0;
    for token in tokens.iter().filter(|t| t.label != "*") {
        let begin = emissions
            .frames
            .partition_point(|f| f.range.start().value() < token.range.start().value());
        let end = emissions
            .frames
            .partition_point(|f| f.range.end().value() <= token.range.end().value());
        let n = end - begin;
        count += n;
        let probability = token.log_probability.exp();
        sum += n as f64 * probability;
        total += 1;
        supported += usize::from(probability >= min_token_probability);
        first.get_or_insert(token.range.start());
        last = Some(token.range.end());
    }
    match (first, last) {
        (Some(first), Some(last)) if count > 0 => {
            let rounded_frame_weighted_mean =
                (sum / count as f64 * 10_000.0).round_ties_even() / 10_000.0;
            Ok(Some(LineReadingMatch {
                range: SourceRange::new(first, last).map_err(plan_error)?,
                mean_probability: rounded_frame_weighted_mean,
                supported_tokens: supported,
                total_tokens: total,
            }))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_plan::{
        observation::CtcFrame,
        time::{Clock, SampleRate, Source},
    };

    fn lexical(probability: f32) -> LineReadingMatch {
        let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let emissions = CtcEmissions {
            labels: ["-", "a", "b", "*"].map(str::to_owned).to_vec(),
            blank_index: 0,
            frames: (0..2)
                .map(|index| CtcFrame {
                    range: range(index * 10, index * 10 + 10),
                    log_probs: vec![0.0; 4],
                })
                .collect(),
        };
        let probability = f64::from(probability);
        let token = |index: i64| CtcToken {
            label: "a".into(),
            range: range(index * 10, index * 10 + 10),
            log_probability: probability.ln(),
        };
        lexical_score(
            &[token(0), token(1)],
            &emissions,
            LINE_READING_MIN_CTC_SCORE,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn line_reading_rejects_055_and_accepts_f32_encoded_060() {
        let rejected = lexical(0.55);
        assert_eq!(rejected.mean_probability, 0.55);
        assert!(!supported(&rejected));

        let accepted = lexical(0.60);
        assert!(accepted.mean_probability >= LINE_READING_MIN_CTC_SCORE);
        assert_eq!(accepted.supported_tokens, accepted.total_tokens);
        assert!(supported(&accepted));
    }
}
