use otohane_plan::{
    interval::SourceRange,
    observation::{CtcEmissions, CtcToken, Observation, LINE_READING_MIN_CTC_SCORE},
    snapshot::InputSnapshot,
};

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

pub(super) const MIN_LOCATED_LABELS: usize = 6;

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
    let matched = match (alignment.ctc_alignment(), emission.ctc_emissions()) {
        (Some(value), Some(emissions)) => supported_reading(&value.tokens, emissions)?,
        _ => None,
    };
    Ok(LineReadingCheck { alignment, matched })
}

pub(super) fn supported_reading(
    tokens: &[CtcToken],
    emissions: &CtcEmissions,
) -> Result<Option<LineReadingMatch>> {
    Ok(lexical_score(tokens, emissions, LINE_READING_MIN_CTC_SCORE)?.filter(supported))
}

fn supported(score: &LineReadingMatch) -> bool {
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
                range: SourceRange::new(first, last)?,
                mean_probability: rounded_frame_weighted_mean,
                supported_tokens: supported,
                total_tokens: total,
            }))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
pub(super) fn scored_tokens(probability: f64) -> (Vec<CtcToken>, CtcEmissions) {
    use otohane_plan::{
        observation::CtcFrame,
        time::{Clock, SampleRate, Source},
    };
    let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
    let (tokens, frames) = (0..2)
        .map(|i| {
            let range = SourceRange::from_values(clock, i * 10, i * 10 + 10).unwrap();
            (
                CtcToken {
                    label: "a".into(),
                    range,
                    log_probability: probability.ln(),
                },
                CtcFrame {
                    range,
                    log_probs: vec![0.0; 3],
                },
            )
        })
        .unzip();
    (
        tokens,
        CtcEmissions {
            labels: ["-", "a", "*"].map(str::to_owned).to_vec(),
            blank_index: 0,
            frames,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn lexical(probability: f32) -> LineReadingMatch {
        let (tokens, emissions) = scored_tokens(f64::from(probability));
        lexical_score(&tokens, &emissions, LINE_READING_MIN_CTC_SCORE)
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
