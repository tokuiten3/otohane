mod competition;
mod scoring;

use competition::resolve_competition;
use scoring::score_proposal;
use std::collections::BTreeSet;

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{AsrTranscript, CtcEmissions, Observation},
    time::Source,
};

use super::{
    plan_error, point_span, DialogueAnalysis, DialogueInput, DialogueMarkers, DialogueRead,
    MarkerMatch, MarkerRelation,
};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerRecoveryKind {
    Prefix,
    EntireReading,
}

/// Scores are stored as integers so analyses stay byte-for-byte reproducible
/// and `DialogueRead` keeps its `Eq` implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerRecoveryEvidence {
    pub kind: MarkerRecoveryKind,
    pub marker_frame: i64,
    pub marker_channel: u32,
    pub search_window: SourceRange,
    pub recovered_lexical: SourceRange,
    pub missing_lexical: SourceRange,
    pub original_coarse: Option<SourceRange>,
    pub original_asr_indices: Vec<usize>,
    pub emission_id: String,
    pub alignment_id: String,
    pub total_tokens: usize,
    pub supported_tokens: usize,
    pub mean_probability_x10000: u32,
    pub missing_total_tokens: usize,
    pub missing_supported_tokens: usize,
    pub missing_mean_probability_x10000: u32,
}

pub(super) struct RecoveryProposal {
    pub dialogue_id: String,
    pub replace_read_index: Option<usize>,
    pub coarse: SourceRange,
    pub lexical: SourceRange,
    pub retained: SourceRange,
    pub missing: SourceRange,
    pub evidence: MarkerRecoveryEvidence,
    pub alignment: Observation,
}

const SEARCH_BEFORE_MS: i64 = 5_000;
const SEARCH_AFTER_MS: i64 = 8_000;
const NEARBY_ANCHOR_SECONDS: i64 = 20;
const SCRIPT_NEIGHBORS: usize = 2;
const MIN_MISSING_LABELS: usize = 6;
const MIN_SOUND_MS: i64 = 150;
const ANCHOR_TOLERANCE_MS: i64 = 200;

fn rate_frames(input: &DialogueInput<'_>, milliseconds: i64) -> i64 {
    i64::from(input.snapshot.bundle().clock().rate().hz()) * milliseconds / 1_000
}

fn source_range(input: &DialogueInput<'_>, start: i64, end: i64) -> Option<SourceRange> {
    SourceRange::from_values(input.snapshot.bundle().clock(), start, end).ok()
}

fn audible_frames(input: &DialogueInput<'_>, window: SourceRange) -> Result<i64> {
    let mut heard = 0_i64;
    for span in input.audible.spans() {
        if let Some(part) = window.intersection(*span).map_err(plan_error)? {
            heard += part.len();
        }
    }
    Ok(heard)
}

fn barriers(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    baseline: &DialogueAnalysis,
    allowed_segments: &[usize],
    allowed_read: Option<usize>,
) -> Vec<SourceRange> {
    transcript
        .segments
        .iter()
        .enumerate()
        .filter(|(index, _)| !allowed_segments.contains(index))
        .map(|(_, segment)| segment.range)
        .chain(transcript.unaligned.iter().map(|text| text.window))
        .chain(
            baseline
                .reads
                .iter()
                .enumerate()
                .filter(|(index, _)| Some(*index) != allowed_read)
                .flat_map(|(_, read)| std::iter::once(read.coarse).chain(read.lexical)),
        )
        .chain(input.protected.spans().iter().copied())
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "Clarity compares independent source, marker, transcript and emission constraints"
)]
fn window_clear(
    input: &DialogueInput<'_>,
    emission: &Observation,
    transcript: &AsrTranscript,
    emissions: &CtcEmissions,
    baseline: &DialogueAnalysis,
    measured: &DisjointSpans<Source>,
    window: SourceRange,
    allowed_segments: &[usize],
    allowed_read: Option<usize>,
) -> Result<bool> {
    let extent = input.snapshot.bundle().extent();
    if !extent.contains(window).map_err(plan_error)?
        || !emission
            .subject()
            .range
            .contains(window)
            .map_err(plan_error)?
        || crate::observation::gaps::covered_frames(emissions, window).is_none()
        || !measured.contains(window).map_err(plan_error)?
        || audible_frames(input, window)? < rate_frames(input, MIN_SOUND_MS)
    {
        return Ok(false);
    }
    for barrier in barriers(input, transcript, baseline, allowed_segments, allowed_read) {
        if barrier.intersects(window).map_err(plan_error)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn heard_labels<'a>(input: &DialogueInput<'a>, segments: &[usize]) -> Option<Vec<&'a str>> {
    let mut heard = Vec::new();
    for segment in segments {
        for word in super::words::segment_words(input, *segment)? {
            heard.extend_from_slice(word.labels);
        }
    }
    (!heard.is_empty()).then_some(heard)
}

pub(super) fn recover(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    markers: &DialogueMarkers,
    baseline: &DialogueAnalysis,
    skip_lines: &BTreeSet<String>,
) -> Result<Vec<RecoveryProposal>> {
    let (Some((emission, emissions)), DialogueMarkers::Observed(matches)) =
        (input.emission_data(), markers)
    else {
        return Ok(Vec::new());
    };
    let rate = i64::from(input.snapshot.bundle().clock().rate().hz());
    let extent = input.snapshot.bundle().extent();
    let clock = extent.clock();
    let tolerance = rate_frames(input, ANCHOR_TOLERANCE_MS);
    let mut proposals = Vec::new();
    for marker in matches {
        let whole_line = match marker.relation {
            MarkerRelation::Uncorroborated => true,
            MarkerRelation::CorroboratedRestart => false,
            MarkerRelation::PossibleSlate | MarkerRelation::Unmeasured => continue,
        };
        let pulse = marker.pulse.at.value();
        let Some(measured_pulse) = point_span(measured, pulse) else {
            continue;
        };
        let start = pulse
            .saturating_sub(rate_frames(input, SEARCH_BEFORE_MS))
            .max(measured_pulse.start().value())
            .max(emission.subject().range.start().value())
            .max(extent.start().value());
        let end = pulse
            .saturating_add(rate_frames(input, SEARCH_AFTER_MS))
            .min(measured_pulse.end().value())
            .min(emission.subject().range.end().value())
            .min(extent.end().value());
        let Some(search_window) = source_range(input, start, end) else {
            continue;
        };

        let mut lines = BTreeSet::new();
        for anchor in baseline.reads.iter().filter(|read| {
            let delta = if read.coarse.start().value() >= pulse {
                read.coarse.start().value() - pulse
            } else {
                pulse - read.coarse.end().value()
            };
            delta <= rate * NEARBY_ANCHOR_SECONDS
        }) {
            if let Some(position) = input
                .script_readings
                .iter()
                .position(|&(id, _)| id == anchor.dialogue_id)
            {
                let low = position.saturating_sub(SCRIPT_NEIGHBORS);
                let high = (position + SCRIPT_NEIGHBORS).min(input.script_readings.len() - 1);
                lines.extend(low..=high);
            }
        }
        let free = DisjointSpans::new(clock, vec![search_window])
            .map_err(plan_error)?
            .difference(&super::merged(
                extent,
                barriers(input, transcript, baseline, &[], None),
            )?)
            .map_err(plan_error)?;
        for &position in &lines {
            let (line_id, labels) = input.script_readings[position];
            let Some(kana_count) = input.script_kana_counts.get(position).copied().flatten() else {
                continue;
            };
            if skip_lines.contains(line_id)
                || labels.len() < MIN_MISSING_LABELS
                || kana_count == 0
                || !super::ctc_labels_supported(emission, search_window, labels)?
            {
                continue;
            }
            for (read_index, read) in baseline.reads.iter().enumerate() {
                let onset = read.coarse.start().value();
                if read.dialogue_id != line_id
                    || read.marker_recovery.is_some()
                    || read.segments.is_empty()
                    || read.resolution == super::SourceResolution::ResolvedParts
                    || read.inside.neighbor_before.is_some()
                    || read.inside.neighbor_after.is_some()
                    || onset <= start
                    || onset > end
                    || (marker.relation == MarkerRelation::CorroboratedRestart
                        && marker.restart_at != read.lexical.map(|l| l.start().value()))
                    || !input.occurrences.iter().any(|occurrence| {
                        occurrence.dialogue_id == line_id && occurrence.segments == read.segments
                    })
                {
                    continue;
                }
                let Some(heard) = heard_labels(input, &read.segments) else {
                    continue;
                };
                if heard.len() >= labels.len() || !labels.ends_with(&heard) {
                    continue;
                }
                let missing_count = labels.len() - heard.len();
                if missing_count < MIN_MISSING_LABELS {
                    continue;
                }
                let own = barriers(
                    input,
                    transcript,
                    baseline,
                    &read.segments,
                    Some(read_index),
                );
                let missing_start = own
                    .iter()
                    .map(|barrier| barrier.end().value())
                    .filter(|&barrier_end| barrier_end <= onset)
                    .max()
                    .unwrap_or(start)
                    .max(start);
                let Some(missing_range) = source_range(input, missing_start, onset) else {
                    continue;
                };
                let Some(window) = source_range(input, missing_start, read.coarse.end().value())
                else {
                    continue;
                };
                if missing_range.len() < rate_frames(input, MIN_SOUND_MS)
                    || !window_clear(
                        input,
                        emission,
                        transcript,
                        emissions,
                        baseline,
                        measured,
                        window,
                        &read.segments,
                        Some(read_index),
                    )?
                {
                    continue;
                }
                if let Some(proposal) = score_proposal(
                    input,
                    emission,
                    emissions,
                    marker,
                    line_id,
                    labels,
                    Some((missing_count, read_index, read)),
                    window,
                    missing_range,
                    kana_count,
                )? {
                    proposals.push(proposal);
                }
            }
            if !whole_line {
                continue;
            }
            for &window in free.spans() {
                if baseline.reads.iter().any(|read| {
                    read.dialogue_id == line_id
                        && (read.coarse.start().value() - window.end().value()).abs() <= tolerance
                }) || !window_clear(
                    input,
                    emission,
                    transcript,
                    emissions,
                    baseline,
                    measured,
                    window,
                    &[],
                    None,
                )? {
                    continue;
                }
                if let Some(proposal) = score_proposal(
                    input, emission, emissions, marker, line_id, labels, None, window, window,
                    kana_count,
                )? {
                    proposals.push(proposal);
                }
            }
        }
    }
    Ok(resolve_competition(proposals))
}

#[cfg(test)]
mod tests;
