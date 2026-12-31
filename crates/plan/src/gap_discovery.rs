use std::collections::BTreeSet;

use crate::{
    decisions::{
        AsrSegmentRef, CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput, EvidenceState,
        Id, SpanGroupEvidence,
    },
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrPositionEvidence, AsrTranscript, Observation, ObservationKind, ObservationOrigin,
        ObservationState, ObservationValue,
    },
    snapshot::{AudioRole, ContentHash, InputSnapshot, VersionedContent},
    time::{Clock, Source},
    Error, Result,
};

const DEFAULT_LONG_WAIT_SECONDS: f64 = 5.0;
const MIN_LONG_WAIT_SECONDS: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReasonKind {
    LongWait,
    AudibleWithoutAsr,
    UnverifiedSpeechPosition,
    UnboundSpeech,
}

impl GapReasonKind {
    fn id_component(self) -> &'static str {
        match self {
            Self::LongWait => "wait",
            Self::AudibleWithoutAsr => "audible",
            Self::UnverifiedSpeechPosition => "unverified",
            Self::UnboundSpeech => "unbound",
        }
    }
}

pub fn gap_candidate_id(kind: GapReasonKind, audible: bool, start: i64, end: i64) -> String {
    let audio = if audible { "sound" } else { "quiet" };
    format!("gap-{}-{audio}-{start}-{end}", kind.id_component())
}

/// The facts a gap candidate ID carries. Older IDs name only some of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GapCandidateFacts {
    pub kind: Option<GapReasonKind>,
    pub audible: Option<bool>,
}

impl GapCandidateFacts {
    pub fn from_id(id: &str) -> Option<Self> {
        let mut parts = id.strip_prefix("gap-")?.split('-');
        let kind = parts.next();
        Some(Self {
            kind: [
                GapReasonKind::LongWait,
                GapReasonKind::AudibleWithoutAsr,
                GapReasonKind::UnverifiedSpeechPosition,
                GapReasonKind::UnboundSpeech,
            ]
            .into_iter()
            .find(|candidate| kind == Some(candidate.id_component())),
            audible: match parts.next() {
                Some("sound") => Some(true),
                Some("quiet") => Some(false),
                _ => None,
            },
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GapCandidateReason {
    pub candidate_id: String,
    pub kind: GapReasonKind,
    pub audible: bool,
    pub independent_observations: Vec<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GapReason {
    pub group_id: String,
    pub evidence: SpanGroupEvidence,
    pub candidates: Vec<GapCandidateReason>,
    pub independent: Vec<IndependentGapEvidence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdditionalEvidenceKind {
    IndependentNonPerformance,
    ConflictingAlignment,
    AsrAndEnvelopeOnly,
    MarkerOnly,
    Unmeasured,
    ProtectedVoice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndependentGapEvidence {
    pub snapshot_id: ContentHash,
    pub observation_id: Id,
    pub range: SourceRange,
    pub kind: AdditionalEvidenceKind,
    pub method: VersionedContent,
    pub origin: ObservationOrigin,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedSpeechKind {
    Segment(usize),
    UnalignedWindow(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedSpeechEvidence {
    pub asr_id: Id,
    pub range: SourceRange,
    pub kind: UnverifiedSpeechKind,
}

#[derive(Debug, Clone)]
pub struct GapDiscovery {
    pub candidates: Vec<CandidateInput>,
    pub candidate_groups: Vec<DiscoveryGroupInput>,
    pub reasons: Vec<GapReason>,
    pub unverified_speech: Vec<UnverifiedSpeechEvidence>,
    pub asr_coverage: ObservationState<DisjointSpans<Source>>,
    pub envelope_coverage: ObservationState<DisjointSpans<Source>>,
}

pub struct DialogueGapRange {
    pub asr_index: usize,
    pub range: SourceRange,
    pub scripted: bool,
}

#[derive(Default)]
pub struct GapOptions<'a> {
    pub additional: &'a [IndependentGapEvidence],
    pub script_segments: Option<&'a BTreeSet<usize>>,
    pub unbound_unverified: Option<&'a BTreeSet<usize>>,
    pub dialogue_ranges: &'a [DialogueGapRange],
    pub long_wait_s: Option<f64>,
}

pub fn build(
    snapshot: &InputSnapshot,
    asr: &Observation,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    options: GapOptions<'_>,
) -> Result<GapDiscovery> {
    let GapOptions {
        additional,
        script_segments,
        unbound_unverified,
        dialogue_ranges,
        long_wait_s,
    } = options;
    let long_wait_seconds = match long_wait_s {
        Some(seconds) => {
            if !seconds.is_finite() || seconds < MIN_LONG_WAIT_SECONDS {
                return Err(Error::Invalid(
                    "long_wait_s must be finite and at least 0.5 seconds",
                ));
            }
            seconds
        }
        None => DEFAULT_LONG_WAIT_SECONDS,
    };
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let minimum_frames_f64 = (long_wait_seconds * f64::from(clock.rate().hz())).round();
    if !minimum_frames_f64.is_finite() || minimum_frames_f64 > (i64::MAX / 2) as f64 {
        return Err(Error::Invalid("long_wait_s overflows frame count"));
    }
    let minimum = minimum_frames_f64 as i64;
    check_observation(snapshot, asr, ObservationKind::Asr)?;
    check_observation(snapshot, envelope, ObservationKind::Envelope)?;
    if protected.clock() != clock {
        return Err(Error::ClockMismatch);
    }
    for &range in protected.spans() {
        if !extent.contains(range)? {
            return Err(Error::OutOfBounds);
        }
    }
    let mut evidence_ids = BTreeSet::new();
    for evidence in additional {
        if evidence.snapshot_id != snapshot.identity() || !extent.contains(evidence.range)? {
            return Err(Error::Invalid(
                "gap evidence does not bind this source snapshot",
            ));
        }
        if evidence.reason.trim().is_empty() {
            return Err(Error::Invalid("gap evidence requires a reason"));
        }
        if !evidence_ids.insert(&evidence.observation_id)
            || [asr.id(), envelope.id()].contains(&&evidence.observation_id)
        {
            return Err(Error::Invalid(
                "gap evidence must identify a separate observation",
            ));
        }
    }
    let mut independent_by_start: Vec<_> = additional
        .iter()
        .filter(|evidence| {
            matches!(
                evidence.kind,
                AdditionalEvidenceKind::IndependentNonPerformance
                    | AdditionalEvidenceKind::ConflictingAlignment
            )
        })
        .collect();
    independent_by_start.sort_by_key(|evidence| evidence.range.start().value());

    let asr_coverage = evidence_coverage(asr, clock)?;
    let envelope_coverage = evidence_coverage(envelope, clock)?;
    let empty = DisjointSpans::empty(clock);
    let measured = match &envelope_coverage {
        ObservationState::Observed(coverage) => coverage,
        ObservationState::NotObserved { .. } | ObservationState::Failed { .. } => &empty,
    };
    if !audible.difference(measured)?.spans().is_empty() {
        return Err(Error::Invalid("audible range lacks envelope measurements"));
    }

    let mut output = GapDiscovery {
        candidates: Vec::new(),
        candidate_groups: Vec::new(),
        reasons: Vec::new(),
        unverified_speech: Vec::new(),
        asr_coverage,
        envelope_coverage,
    };
    let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
        return Ok(output);
    };
    output.unverified_speech = unverified_speech(transcript, asr.id());
    let ObservationState::Observed(ObservationValue::Envelope(acoustics)) = envelope.state() else {
        return Ok(output);
    };
    let ObservationState::Observed(measured) = &output.envelope_coverage else {
        return Ok(output);
    };
    let present = present_sound(acoustics, clock)?;
    let known = transcript.coverage.intersection(measured)?;
    let (verified, mut unbound): (Vec<_>, Vec<_>) = transcript
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.position == AsrPositionEvidence::ProviderVerified)
        .map(|(index, segment)| AsrSegmentRef {
            index,
            range: segment.range,
        })
        .partition(|reference| {
            script_segments.is_none_or(|indices| indices.contains(&reference.index))
        });
    if let Some(extra) = unbound_unverified {
        unbound.extend(
            transcript
                .segments
                .iter()
                .enumerate()
                .filter(|(index, segment)| {
                    segment.position == AsrPositionEvidence::Unverified
                        && extra.contains(index)
                        && script_segments.is_none_or(|indices| !indices.contains(index))
                })
                .map(|(index, segment)| AsrSegmentRef {
                    index,
                    range: segment.range,
                }),
        );
        unbound.sort_by_key(|reference| (reference.range.start().value(), reference.index));
    }
    let mut resolved = BTreeSet::new();
    for part in dialogue_ranges {
        let segment = transcript
            .segments
            .get(part.asr_index)
            .ok_or(Error::Invalid(
                "unknown ASR segment in dialogue source range",
            ))?;
        if segment.position != AsrPositionEvidence::ProviderVerified
            || !segment.range.contains(part.range)?
        {
            return Err(Error::Invalid(
                "dialogue source range does not bind verified ASR",
            ));
        }
        resolved.insert(part.asr_index);
    }
    let ranges = |references: &[AsrSegmentRef], scripted| {
        let mut ranges: Vec<_> = references
            .iter()
            .filter(|reference| !resolved.contains(&reference.index))
            .map(|reference| reference.range)
            .collect();
        ranges.extend(
            dialogue_ranges
                .iter()
                .filter(|part| part.scripted == scripted)
                .map(|part| part.range),
        );
        ranges
    };
    let verified_coverage = coverage_from_ranges(clock, ranges(&verified, true))?;
    let unbound = coverage_from_ranges(clock, ranges(&unbound, false))?;
    let uncertain = coverage_from_ranges(
        clock,
        output
            .unverified_speech
            .iter()
            .filter(|item| matches!(item.kind, UnverifiedSpeechKind::Segment(_)))
            .map(|item| item.range),
    )?;
    let has_verified_read = !known.intersection(&verified_coverage)?.spans().is_empty();
    let has_unbound_speech = !known.intersection(&unbound)?.spans().is_empty();
    let gaps = if !has_verified_read && !has_unbound_speech {
        known.difference(audible)?
    } else {
        known.difference(&verified_coverage)?
    };
    let mut boundaries = BTreeSet::new();
    for range in acoustics
        .windows
        .iter()
        .map(|window| window.range)
        .chain(audible.spans().iter().copied())
        .chain(protected.spans().iter().copied())
    {
        boundaries.extend([range.start().value(), range.end().value()]);
    }

    let audible_present = audible.intersection(&present)?;
    let mut by_end: Vec<&AsrSegmentRef> = verified.iter().collect();
    by_end.sort_by_key(|reference| (reference.range.end().value(), reference.index));
    let mut by_start: Vec<(i64, usize)> = verified
        .iter()
        .enumerate()
        .map(|(position, reference)| (reference.range.start().value(), position))
        .collect();
    by_start.sort_unstable();
    let mut first_position_from = vec![usize::MAX; by_start.len() + 1];
    for i in (0..by_start.len()).rev() {
        first_position_from[i] = first_position_from[i + 1].min(by_start[i].1);
    }
    for &gap in gaps.spans() {
        let long_gap = gap.len() > minimum && (has_verified_read || !has_unbound_speech);
        let eligible = DisjointSpans::new(clock, vec![gap])?.difference(protected)?;
        let mut pieces = Vec::new();
        let first = unbound
            .spans()
            .partition_point(|span| span.end().value() <= gap.start().value());
        for &range in unbound.spans()[first..]
            .iter()
            .take_while(|span| span.start().value() < gap.end().value())
        {
            for &part in DisjointSpans::new(clock, vec![range])?
                .intersection(&eligible)?
                .spans()
            {
                if part.len() > minimum {
                    split_unbound_piece(part, audible, &boundaries, &mut pieces)?;
                } else {
                    pieces.push((part, GapReasonKind::UnboundSpeech, true));
                }
            }
        }
        let eligible = eligible.difference(&unbound)?;
        let first = independent_by_start
            .partition_point(|evidence| evidence.range.start().value() < gap.start().value());
        let mut independent = Vec::new();
        for &evidence in independent_by_start[first..]
            .iter()
            .take_while(|evidence| evidence.range.start().value() < gap.end().value())
        {
            if eligible.contains(evidence.range)? && audible.contains(evidence.range)? {
                independent.push(evidence.clone());
            }
        }
        let source_evidence = DisjointSpans::covering(
            clock,
            independent.iter().map(|evidence| evidence.range).collect(),
        )?;
        if !long_gap && independent.is_empty() && pieces.is_empty() {
            continue;
        }
        let left_asr = by_end[..by_end
            .partition_point(|reference| reference.range.end().value() <= gap.start().value())]
            .last()
            .map(|reference| (*reference).clone());
        let right_asr = verified
            .get(
                first_position_from
                    [by_start.partition_point(|&(start, _)| start < gap.end().value())],
            )
            .cloned();
        let (quiet, sounding) = if !long_gap {
            let shown = if pieces.is_empty() {
                source_evidence.clone()
            } else {
                source_evidence.union(&overlapping(audible, gap)?)?
            };
            (
                DisjointSpans::empty(clock),
                join_short_gaps(&eligible, &shown)?,
            )
        } else {
            let sounding = join_short_gaps(&eligible, &overlapping(&audible_present, gap)?)?;
            (eligible.difference(&sounding)?, sounding)
        };
        for (&range, is_audible) in quiet
            .spans()
            .iter()
            .map(|range| (range, false))
            .chain(sounding.spans().iter().map(|range| (range, true)))
        {
            let Some(range) = bounded_piece(range, &boundaries)? else {
                continue;
            };
            if long_gap && is_audible && uncertain.intersects(range)? {
                let whole = DisjointSpans::new(clock, vec![range])?;
                for &part in whole.intersection(&uncertain)?.spans() {
                    pieces.push((part, GapReasonKind::UnverifiedSpeechPosition, true));
                }
                for &part in whole.difference(&uncertain)?.spans() {
                    pieces.push((part, GapReasonKind::AudibleWithoutAsr, true));
                }
                continue;
            }
            {
                let kind = if uncertain.intersects(range)? {
                    GapReasonKind::UnverifiedSpeechPosition
                } else if is_audible {
                    GapReasonKind::AudibleWithoutAsr
                } else {
                    GapReasonKind::LongWait
                };
                pieces.push((range, kind, is_audible));
            }
        }
        if pieces.is_empty() {
            continue;
        }
        pieces.sort_by_key(|(range, ..)| range.start().value());
        if gap.end() == extent.end() {
            if let (Some((last, _, true)), Some(window)) =
                (pieces.last_mut(), acoustics.windows.last())
            {
                if window.range.end() == extent.end()
                    && window.range.start().value() <= last.end().value()
                    && last.end().value() < extent.end().value()
                {
                    let tail = SourceRange::new(last.end(), extent.end())?;
                    if eligible.contains(tail)?
                        && !audible.intersects(tail)?
                        && !uncertain.intersects(tail)?
                    {
                        *last = SourceRange::new(last.start(), extent.end())?;
                    }
                }
            }
        }
        let acoustic = if pieces
            .iter()
            .any(|(_, kind, audible)| *audible || *kind == GapReasonKind::UnverifiedSpeechPosition)
        {
            EvidenceState::Disagree
        } else {
            EvidenceState::Agree
        };
        let evidence = SpanGroupEvidence {
            range: gap,
            asr_id: asr.id().clone(),
            envelope_id: envelope.id().clone(),
            left_asr,
            right_asr,
            marker: EvidenceState::Unavailable,
            alignment: if independent
                .iter()
                .any(|item| item.kind == AdditionalEvidenceKind::ConflictingAlignment)
            {
                EvidenceState::Disagree
            } else {
                EvidenceState::Unavailable
            },
            acoustic,
        };
        independent.sort_by_key(|item| (item.range.start().value(), item.observation_id.clone()));
        add_group(&mut output, evidence, pieces, independent);
    }
    Ok(output)
}

fn unverified_speech(transcript: &AsrTranscript, id: &Id) -> Vec<UnverifiedSpeechEvidence> {
    let segments = transcript
        .segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.position == AsrPositionEvidence::Unverified)
        .map(|(index, segment)| UnverifiedSpeechEvidence {
            asr_id: id.clone(),
            range: segment.range,
            kind: UnverifiedSpeechKind::Segment(index),
        });
    let windows = transcript
        .unaligned
        .iter()
        .enumerate()
        .map(|(index, text)| UnverifiedSpeechEvidence {
            asr_id: id.clone(),
            range: text.window,
            kind: UnverifiedSpeechKind::UnalignedWindow(index),
        });
    let mut items: Vec<_> = segments.chain(windows).collect();
    items.sort_by_key(|item| item.range.start().value());
    items
}

fn split_unbound_piece(
    part: SourceRange,
    audible: &DisjointSpans<Source>,
    boundaries: &BTreeSet<i64>,
    pieces: &mut Vec<(SourceRange, GapReasonKind, bool)>,
) -> Result<()> {
    let whole = DisjointSpans::new(part.clock(), vec![part])?;
    let mut quiet = Vec::new();
    if audible.intersects(part)? {
        for &gap in whole.difference(audible)?.spans() {
            let Some(range) = bounded_piece(gap, boundaries)? else {
                continue;
            };
            if range.len() >= short_gap_frames(part.clock()) {
                quiet.push(range);
            }
        }
    }
    let quiet = DisjointSpans::new(part.clock(), quiet)?;
    pieces.extend(
        whole
            .difference(&quiet)?
            .spans()
            .iter()
            .map(|&range| (range, GapReasonKind::UnboundSpeech, true)),
    );
    pieces.extend(
        quiet
            .spans()
            .iter()
            .map(|&range| (range, GapReasonKind::LongWait, false)),
    );
    Ok(())
}

fn short_gap_frames(clock: Clock<Source>) -> i64 {
    i64::from(clock.rate().hz() / 2)
}

const PRESENT_SOUND_ABOVE_FLOOR_DB: f64 = 18.0;
const FLOOR_QUANTILE: f64 = 0.1;

fn present_sound(
    acoustics: &crate::observation::AcousticEnvelope,
    clock: Clock<Source>,
) -> Result<DisjointSpans<Source>> {
    let power: Vec<f64> = acoustics
        .windows
        .iter()
        .map(|window| {
            let channels = window.channels.len().max(1) as f64;
            window.channels.iter().map(|c| c.rms * c.rms).sum::<f64>() / channels
        })
        .collect();
    let mut sorted = power.clone();
    sorted.sort_by(f64::total_cmp);
    let Some(&floor) =
        sorted.get(((sorted.len().saturating_sub(1)) as f64 * FLOOR_QUANTILE) as usize)
    else {
        return DisjointSpans::new(clock, Vec::new());
    };
    let cutoff = floor.max(f64::MIN_POSITIVE) * 10f64.powf(PRESENT_SOUND_ABOVE_FLOOR_DB / 10.0);
    let reach = short_gap_frames(clock) / 2;
    let mut kept: Vec<SourceRange> = Vec::new();
    let (mut lo, mut hi, mut sum, mut frames) = (0usize, 0usize, 0.0f64, 0i64);
    for window in &acoustics.windows {
        let (start, end) = (
            window.range.start().value() - reach,
            window.range.end().value() + reach,
        );
        while hi < acoustics.windows.len() && acoustics.windows[hi].range.start().value() < end {
            let len = acoustics.windows[hi].range.len();
            sum += power[hi] * len as f64;
            frames += len;
            hi += 1;
        }
        while lo < hi && acoustics.windows[lo].range.end().value() <= start {
            let len = acoustics.windows[lo].range.len();
            sum -= power[lo] * len as f64;
            frames -= len;
            lo += 1;
        }
        if frames > 0 && sum / frames as f64 >= cutoff {
            match kept.last_mut() {
                Some(last) if last.end() == window.range.start() => {
                    *last = SourceRange::new(last.start(), window.range.end())?;
                }
                _ => kept.push(window.range),
            }
        }
    }
    DisjointSpans::new(clock, kept)
}

fn overlapping(spans: &DisjointSpans<Source>, range: SourceRange) -> Result<DisjointSpans<Source>> {
    let all = spans.spans();
    let first = all.partition_point(|span| span.end().value() <= range.start().value());
    let count = all[first..]
        .iter()
        .take_while(|span| span.start().value() < range.end().value())
        .count();
    DisjointSpans::new(spans.clock(), all[first..first + count].to_vec())
}

fn join_short_gaps(
    eligible: &DisjointSpans<Source>,
    sounding: &DisjointSpans<Source>,
) -> Result<DisjointSpans<Source>> {
    let clock = eligible.clock();
    let half_second = short_gap_frames(clock);
    let mut joined: Vec<SourceRange> = Vec::new();
    for &span in eligible.intersection(sounding)?.spans() {
        if let Some(previous) = joined.last_mut() {
            if span.start().value() - previous.end().value() < half_second {
                let combined = SourceRange::new(previous.start(), span.end())?;
                if eligible.contains(combined)? {
                    *previous = combined;
                    continue;
                }
            }
        }
        joined.push(span);
    }
    DisjointSpans::new(clock, joined)
}

fn bounded_piece(range: SourceRange, boundaries: &BTreeSet<i64>) -> Result<Option<SourceRange>> {
    let mut inside = boundaries.range(range.start().value()..=range.end().value());
    let (Some(&start), Some(&end)) = (inside.next(), inside.next_back()) else {
        return Ok(None);
    };
    Ok(Some(SourceRange::from_values(range.clock(), start, end)?))
}

fn add_group(
    output: &mut GapDiscovery,
    evidence: SpanGroupEvidence,
    pieces: Vec<(SourceRange, GapReasonKind, bool)>,
    independent: Vec<IndependentGapEvidence>,
) {
    let group_id = format!(
        "group-gap-{}-{}",
        evidence.range.start().value(),
        evidence.range.end().value()
    );
    let mut candidates = Vec::new();
    for (range, kind, audible) in pieces {
        let (start, end) = (range.start().value(), range.end().value());
        let candidate_id = gap_candidate_id(kind, audible, start, end);
        output.candidates.push(CandidateInput {
            id: candidate_id.clone(),
            start,
            end,
        });
        candidates.push(GapCandidateReason {
            candidate_id,
            kind,
            audible,
            independent_observations: independent
                .iter()
                .filter(|item| item.range.start().value() < end && start < item.range.end().value())
                .map(|item| item.observation_id.clone())
                .collect(),
        });
    }
    output.candidate_groups.push(DiscoveryGroupInput {
        id: group_id.clone(),
        kind: DiscoveryGroupKindInput::SpanGroup {
            candidate_ids: candidates
                .iter()
                .map(|candidate| candidate.candidate_id.clone())
                .collect(),
            evidence: evidence.clone(),
        },
    });
    output.reasons.push(GapReason {
        group_id,
        evidence,
        candidates,
        independent,
    });
}

fn check_observation(
    snapshot: &InputSnapshot,
    observation: &Observation,
    kind: ObservationKind,
) -> Result<()> {
    let subject = observation.subject();
    if observation.snapshot_id() != snapshot.identity()
        || observation.kind() != kind
        || subject.role != AudioRole::Edit
        || subject.media_id.as_ref() != Some(snapshot.bundle().edit().id())
    {
        return Err(Error::Invalid(
            "gap evidence does not bind the requested original audio and observation kind",
        ));
    }
    if !snapshot.bundle().extent().contains(subject.range)? {
        return Err(Error::OutOfBounds);
    }
    Ok(())
}

fn evidence_coverage(
    observation: &Observation,
    clock: Clock<Source>,
) -> Result<ObservationState<DisjointSpans<Source>>> {
    Ok(match observation.state() {
        ObservationState::Observed(ObservationValue::Asr(transcript)) => {
            ObservationState::Observed(transcript.coverage.clone())
        }
        ObservationState::Observed(ObservationValue::Envelope(envelope)) => {
            ObservationState::Observed(coverage_from_ranges(
                clock,
                envelope.windows.iter().map(|window| window.range),
            )?)
        }
        ObservationState::NotObserved { requested, reason } => ObservationState::NotObserved {
            requested: *requested,
            reason: reason.clone(),
        },
        ObservationState::Failed { requested, failure } => ObservationState::Failed {
            requested: *requested,
            failure: failure.clone(),
        },
        ObservationState::Observed(_) => {
            return Err(Error::Invalid("gap evidence requires ASR or envelope"))
        }
    })
}

fn coverage_from_ranges(
    clock: Clock<Source>,
    ranges: impl IntoIterator<Item = SourceRange>,
) -> Result<DisjointSpans<Source>> {
    DisjointSpans::covering(clock, ranges.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
        decisions::{BindingInput, SourceBinding},
        observation::{
            AcousticEnvelope, AsrSegment, ChannelEnvelope, EnvelopeWindow, MethodIdentity,
            MethodIdentityInput, ObservationInput, ObservationSubject,
        },
        snapshot::{AudioIdentity, InputSnapshotInput},
        time::SampleRate,
    };
    use std::collections::BTreeMap;

    struct SyntheticGapFixture {
        clock: Clock<Source>,
        snapshot: InputSnapshot,
        extent: SourceRange,
    }

    impl SyntheticGapFixture {
        fn new(rate_hz: u32, frames: i64) -> Result<Self> {
            let rate = SampleRate::new(rate_hz)?;
            let clock = Clock::new(1, rate)?;
            let sha = ContentHash::from([1_u8; 32]);
            let raw = BindingInput {
                work_id: "work".into(),
                track_id: "Tr1".into(),
                source_id: "edit".into(),
                sha256: sha.to_hex(),
                clock,
                frame_count: frames,
            };
            let edit = MediaAsset::new(MediaId::new("edit")?, rate, frames, Channels::Stereo)?;
            let audio = vec![AudioIdentity::new(
                AudioRole::Edit,
                edit.clone(),
                sha,
                clock,
            )?];
            let snapshot = InputSnapshot::new(InputSnapshotInput {
                identity: ContentHash::from([3_u8; 32]),
                source: SourceBinding::parse(raw)
                    .map_err(|_| Error::Invalid("invalid synthetic binding"))?,
                bundle: ChannelBundle::new(clock, edit, None, None)?,
                audio,
                config: ContentHash::from([4_u8; 32]),
                script: ContentHash::from([5_u8; 32]),
                profile: VersionedContent::new(
                    "profile".into(),
                    "v1".into(),
                    ContentHash::from([6_u8; 32]),
                )?,
                se_labels: None,
                se_catalog: None,
            })?;
            let extent = SourceRange::from_values(clock, 0, frames)?;
            Ok(Self {
                clock,
                snapshot,
                extent,
            })
        }

        fn range(&self, start: i64, end: i64) -> Result<SourceRange> {
            SourceRange::from_values(self.clock, start, end)
        }

        fn spans(&self, intervals: &[(i64, i64)]) -> Result<DisjointSpans<Source>> {
            let mut ranges = Vec::with_capacity(intervals.len());
            for &(start, end) in intervals {
                ranges.push(self.range(start, end)?);
            }
            DisjointSpans::new(self.clock, ranges)
        }

        fn observation(
            &self,
            id: &str,
            value: ObservationValue,
            parameters: &[(&str, &str)],
        ) -> Result<Observation> {
            let hash = ContentHash::from([0xaa_u8; 32]);
            let method = MethodIdentity::new(MethodIdentityInput {
                implementation: VersionedContent::new("synthetic-meter".into(), "v1".into(), hash)?,
                parameters: parameters
                    .iter()
                    .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
                parameters_hash: hash,
                models: BTreeMap::new(),
                runtime: VersionedContent::new("synthetic-runtime".into(), "v1".into(), hash)?,
                provider: "synthetic".into(),
            })?;
            Observation::new(
                ObservationInput {
                    id: id.into(),
                    snapshot_id: self.snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Edit,
                        media_id: Some(self.snapshot.bundle().edit().id().clone()),
                        range: self.extent,
                    },
                    method: Some(method),
                    origin: Some(ObservationOrigin::Live),
                    provenance: None,
                    state: ObservationState::Observed(value),
                },
                &self.snapshot,
            )
        }

        fn asr_and_envelope(
            &self,
            segments: &[(i64, i64)],
            step: i64,
        ) -> Result<(Observation, Observation, DisjointSpans<Source>)> {
            let audible = self.spans(segments)?;
            let mut asr_segments = Vec::with_capacity(segments.len());
            for &(start, end) in segments {
                asr_segments.push(AsrSegment {
                    position: AsrPositionEvidence::ProviderVerified,
                    range: self.range(start, end)?,
                    text: "声".into(),
                });
            }
            let asr = self.observation(
                "asr",
                ObservationValue::Asr(AsrTranscript {
                    unplaced_ranges: None,
                    coverage: DisjointSpans::new(self.clock, vec![self.extent])?,
                    segments: asr_segments,
                    unaligned: Vec::new(),
                }),
                &[],
            )?;
            let mut windows = Vec::new();
            let mut start = 0;
            while start < self.extent.len() {
                let end = (start + step).min(self.extent.len());
                let range = self.range(start, end)?;
                let rms = if audible.intersects(range)? {
                    0.1
                } else {
                    0.0001
                };
                windows.push(EnvelopeWindow {
                    range,
                    channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
                });
                start = end;
            }
            let step_str = step.to_string();
            let envelope = self.observation(
                "env",
                ObservationValue::Envelope(AcousticEnvelope { windows }),
                &[("window_samples", &step_str), ("hop_samples", &step_str)],
            )?;
            Ok((asr, envelope, audible))
        }
    }

    #[test]
    fn preset_long_wait_thresholds_change_long_wait_candidates() {
        let fixture = SyntheticGapFixture::new(1_000, 10_000).expect("fixture");
        let (asr, envelope, audible) = fixture
            .asr_and_envelope(&[(0, 1_000), (5_000, 6_000)], 500)
            .expect("asr and envelope");
        let empty = DisjointSpans::empty(fixture.clock);

        let default_none = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions::default(),
        )
        .expect("default none");
        let default_explicit = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(5.0),
                ..Default::default()
            },
        )
        .expect("default explicit");
        let asmr = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(5.0),
                ..Default::default()
            },
        )
        .expect("asmr");
        let narration = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(3.0),
                ..Default::default()
            },
        )
        .expect("narration");
        let dialogue = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(3.0),
                ..Default::default()
            },
        )
        .expect("dialogue");

        let long_wait_ranges = |discovery: &GapDiscovery| -> Vec<(i64, i64)> {
            discovery
                .reasons
                .iter()
                .flat_map(|reason| &reason.candidates)
                .filter(|candidate| candidate.kind == GapReasonKind::LongWait)
                .filter_map(|candidate| {
                    discovery
                        .candidates
                        .iter()
                        .find(|entry| entry.id == candidate.candidate_id)
                        .map(|entry| (entry.start, entry.end))
                })
                .collect()
        };

        assert!(long_wait_ranges(&default_none).is_empty());
        assert!(long_wait_ranges(&default_explicit).is_empty());
        assert!(long_wait_ranges(&asmr).is_empty());
        assert_eq!(
            long_wait_ranges(&narration),
            vec![(1_000, 5_000), (6_000, 10_000)]
        );
        assert_eq!(
            long_wait_ranges(&dialogue),
            vec![(1_000, 5_000), (6_000, 10_000)]
        );
    }

    #[test]
    fn long_wait_s_validates_minimum_and_rounds_to_exact_frames() {
        let fixture = SyntheticGapFixture::new(1_000, 4_000).expect("fixture");
        let (asr, envelope, audible) = fixture
            .asr_and_envelope(&[(0, 1_000), (2_500, 4_000)], 500)
            .expect("asr and envelope");
        let empty = DisjointSpans::empty(fixture.clock);

        for invalid in [0.49, 0.0, -1.0, f64::NAN, f64::INFINITY] {
            let err = build(
                &fixture.snapshot,
                &asr,
                &envelope,
                &audible,
                &empty,
                GapOptions {
                    long_wait_s: Some(invalid),
                    ..Default::default()
                },
            );
            assert!(err.is_err());
        }

        let at_boundary = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(1.5),
                ..Default::default()
            },
        )
        .expect("at boundary");
        assert!(at_boundary.candidates.is_empty());

        let just_below = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(1.499),
                ..Default::default()
            },
        )
        .expect("just below");
        assert_eq!(just_below.candidates.len(), 1);
        assert_eq!(
            just_below.reasons[0].candidates[0].kind,
            GapReasonKind::LongWait
        );

        let min_valid = build(
            &fixture.snapshot,
            &asr,
            &envelope,
            &audible,
            &empty,
            GapOptions {
                long_wait_s: Some(0.5),
                ..Default::default()
            },
        )
        .expect("min valid");
        assert_eq!(min_valid.candidates.len(), 1);
    }
}
