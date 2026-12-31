use std::collections::BTreeSet;

use crate::{
    decisions::Id,
    discovery::{AsrSegmentRef, CandidateInput, EvidenceState, SpanGroupEvidence},
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrTranscript, Observation, ObservationKind,
        ObservationOrigin,
    },
    snapshot::{AudioRole, InputSnapshot, VersionedContent},
    time::{Clock, Source},
    Error, Result,
};
use otohane_foundation::config::params::LONG_WAIT_SECONDS;

const DEFAULT_LONG_WAIT_SECONDS: f64 = 5.0;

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
pub struct GapGroup {
    pub id: String,
    pub evidence: SpanGroupEvidence,
    pub candidates: Vec<GapCandidateReason>,
    pub independent: Vec<IndependentGapEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndependentGapEvidence {
    pub observation_id: Id,
    pub range: SourceRange,
    pub method: VersionedContent,
    pub origin: ObservationOrigin,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct GapDiscovery {
    pub candidates: Vec<CandidateInput>,
    pub groups: Vec<GapGroup>,
}

impl GapDiscovery {
    fn push_group(
        &mut self,
        evidence: SpanGroupEvidence,
        pieces: Vec<GapPiece>,
        independent: Vec<IndependentGapEvidence>,
    ) {
        let mut candidates = Vec::with_capacity(pieces.len());
        for GapPiece {
            range,
            kind,
            audible,
        } in pieces
        {
            let (start, end) = (range.start().value(), range.end().value());
            let candidate_id = gap_candidate_id(kind, audible, start, end);
            self.candidates.push(CandidateInput {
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
                    .filter(|item| {
                        item.range.start().value() < end && start < item.range.end().value()
                    })
                    .map(|item| item.observation_id.clone())
                    .collect(),
            });
        }
        self.groups.push(GapGroup {
            id: format!(
                "group-gap-{}-{}",
                evidence.range.start().value(),
                evidence.range.end().value()
            ),
            evidence,
            candidates,
            independent,
        });
    }
}

pub struct DialogueGapRange {
    pub asr_index: usize,
    pub range: SourceRange,
    pub scripted: bool,
}

#[derive(Default)]
pub struct GapOptions<'a> {
    pub conflicts: &'a [IndependentGapEvidence],
    pub script_segments: Option<&'a BTreeSet<usize>>,
    pub unbound_unverified: Option<&'a BTreeSet<usize>>,
    pub dialogue_ranges: &'a [DialogueGapRange],
    pub long_wait_s: Option<f64>,
}

struct GapPiece {
    range: SourceRange,
    kind: GapReasonKind,
    audible: bool,
}

struct Speech {
    verified: Vec<AsrSegmentRef>,
    verified_coverage: DisjointSpans<Source>,
    unbound: DisjointSpans<Source>,
    uncertain: DisjointSpans<Source>,
}

impl Speech {
    fn bind(
        transcript: &AsrTranscript,
        clock: Clock<Source>,
        options: &GapOptions<'_>,
    ) -> Result<Self> {
        let segments = |position| {
            transcript
                .segments
                .iter()
                .enumerate()
                .filter(move |(_, segment)| segment.position == position)
                .map(|(index, segment)| AsrSegmentRef {
                    index,
                    range: segment.range,
                })
        };
        let (verified, mut unbound): (Vec<_>, Vec<_>) =
            segments(AsrPositionEvidence::ProviderVerified).partition(|reference| {
                options
                    .script_segments
                    .is_none_or(|indices| indices.contains(&reference.index))
            });
        if let Some(extra) = options.unbound_unverified {
            unbound.extend(
                segments(AsrPositionEvidence::Unverified).filter(|reference| {
                    extra.contains(&reference.index)
                        && options
                            .script_segments
                            .is_none_or(|indices| !indices.contains(&reference.index))
                }),
            );
        }
        let mut resolved = BTreeSet::new();
        for part in options.dialogue_ranges {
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
        let coverage = |references: &[AsrSegmentRef], scripted| {
            coverage_from_ranges(
                clock,
                references
                    .iter()
                    .filter(|reference| !resolved.contains(&reference.index))
                    .map(|reference| reference.range)
                    .chain(
                        options
                            .dialogue_ranges
                            .iter()
                            .filter(|part| part.scripted == scripted)
                            .map(|part| part.range),
                    ),
            )
        };
        Ok(Self {
            verified_coverage: coverage(&verified, true)?,
            unbound: coverage(&unbound, false)?,
            uncertain: coverage_from_ranges(
                clock,
                segments(AsrPositionEvidence::Unverified).map(|reference| reference.range),
            )?,
            verified,
        })
    }
}

struct Flanks<'a> {
    verified: &'a [AsrSegmentRef],
    by_end: Vec<&'a AsrSegmentRef>,
    by_start: Vec<(i64, usize)>,
    first_position_from: Vec<usize>,
}

impl<'a> Flanks<'a> {
    fn new(verified: &'a [AsrSegmentRef]) -> Self {
        let mut by_end: Vec<_> = verified.iter().collect();
        by_end.sort_by_key(|reference| (reference.range.end().value(), reference.index));
        let mut by_start: Vec<_> = verified
            .iter()
            .enumerate()
            .map(|(position, reference)| (reference.range.start().value(), position))
            .collect();
        by_start.sort_unstable();
        let mut first_position_from = vec![usize::MAX; by_start.len() + 1];
        for i in (0..by_start.len()).rev() {
            first_position_from[i] = first_position_from[i + 1].min(by_start[i].1);
        }
        Self {
            verified,
            by_end,
            by_start,
            first_position_from,
        }
    }

    fn around(&self, gap: SourceRange) -> (Option<AsrSegmentRef>, Option<AsrSegmentRef>) {
        let ended = self
            .by_end
            .partition_point(|reference| reference.range.end().value() <= gap.start().value());
        let started = self
            .by_start
            .partition_point(|&(start, _)| start < gap.end().value());
        (
            self.by_end[..ended]
                .last()
                .map(|&reference| reference.clone()),
            self.verified
                .get(self.first_position_from[started])
                .cloned(),
        )
    }
}

pub fn build(
    snapshot: &InputSnapshot,
    asr: &Observation,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    options: GapOptions<'_>,
) -> Result<GapDiscovery> {
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let minimum = long_wait_frames(options.long_wait_s, clock)?;
    check_inputs(snapshot, asr, envelope, protected, options.conflicts)?;
    let mut conflicts: Vec<_> = options.conflicts.iter().collect();
    conflicts.sort_by_key(|evidence| evidence.range.start().value());

    let measured = coverage_from_ranges(
        clock,
        envelope
            .envelope()
            .into_iter()
            .flat_map(|acoustics| &acoustics.windows)
            .map(|window| window.range),
    )?;
    if !audible.difference(&measured)?.spans().is_empty() {
        return Err(Error::Invalid("audible range lacks envelope measurements"));
    }

    let mut output = GapDiscovery {
        candidates: Vec::new(),
        groups: Vec::new(),
    };
    let (Some(transcript), Some(acoustics)) = (asr.asr(), envelope.envelope()) else {
        return Ok(output);
    };
    let present = present_sound(acoustics, clock)?;
    let known = transcript.coverage.intersection(&measured)?;
    let speech = Speech::bind(transcript, clock, &options)?;
    let has_verified_read = !known
        .intersection(&speech.verified_coverage)?
        .spans()
        .is_empty();
    let has_unbound_speech = !known.intersection(&speech.unbound)?.spans().is_empty();
    let gaps = if !has_verified_read && !has_unbound_speech {
        known.difference(audible)?
    } else {
        known.difference(&speech.verified_coverage)?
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
    let flanks = Flanks::new(&speech.verified);
    for &gap in gaps.spans() {
        let long_gap = gap.len() > minimum && (has_verified_read || !has_unbound_speech);
        let eligible = DisjointSpans::new(clock, vec![gap])?.difference(protected)?;
        let mut pieces = Vec::new();
        for &part in overlapping(&speech.unbound, gap)?
            .intersection(&eligible)?
            .spans()
        {
            if part.len() > minimum {
                split_unbound_piece(part, audible, &boundaries, &mut pieces)?;
            } else {
                pieces.push(GapPiece {
                    range: part,
                    kind: GapReasonKind::UnboundSpeech,
                    audible: true,
                });
            }
        }
        let eligible = eligible.difference(&speech.unbound)?;
        let first = conflicts
            .partition_point(|evidence| evidence.range.start().value() < gap.start().value());
        let mut independent = Vec::new();
        for &evidence in conflicts[first..]
            .iter()
            .take_while(|evidence| evidence.range.start().value() < gap.end().value())
        {
            if eligible.contains(evidence.range)? && audible.contains(evidence.range)? {
                independent.push(evidence.clone());
            }
        }
        if !long_gap && independent.is_empty() && pieces.is_empty() {
            continue;
        }
        let (quiet, sounding) = if long_gap {
            let sounding = join_short_gaps(&eligible, &overlapping(&audible_present, gap)?)?;
            (eligible.difference(&sounding)?, sounding)
        } else {
            let mut shown =
                coverage_from_ranges(clock, independent.iter().map(|evidence| evidence.range))?;
            if !pieces.is_empty() {
                shown = shown.union(&overlapping(audible, gap)?)?;
            }
            (
                DisjointSpans::empty(clock),
                join_short_gaps(&eligible, &shown)?,
            )
        };
        for (&range, audible) in quiet
            .spans()
            .iter()
            .map(|range| (range, false))
            .chain(sounding.spans().iter().map(|range| (range, true)))
        {
            let Some(range) = bounded_piece(range, &boundaries)? else {
                continue;
            };
            let uncertain = speech.uncertain.intersects(range)?;
            if long_gap && audible && uncertain {
                let whole = DisjointSpans::new(clock, vec![range])?;
                for (parts, kind) in [
                    (
                        whole.intersection(&speech.uncertain)?,
                        GapReasonKind::UnverifiedSpeechPosition,
                    ),
                    (
                        whole.difference(&speech.uncertain)?,
                        GapReasonKind::AudibleWithoutAsr,
                    ),
                ] {
                    pieces.extend(parts.spans().iter().map(|&range| GapPiece {
                        range,
                        kind,
                        audible,
                    }));
                }
                continue;
            }
            let kind = if uncertain {
                GapReasonKind::UnverifiedSpeechPosition
            } else if audible {
                GapReasonKind::AudibleWithoutAsr
            } else {
                GapReasonKind::LongWait
            };
            pieces.push(GapPiece {
                range,
                kind,
                audible,
            });
        }
        if pieces.is_empty() {
            continue;
        }
        pieces.sort_by_key(|piece| piece.range.start().value());
        if gap.end() == extent.end() {
            extend_into_tail(
                &mut pieces,
                extent,
                acoustics,
                &eligible,
                audible,
                &speech.uncertain,
            )?;
        }
        let acoustic = if pieces
            .iter()
            .any(|piece| piece.audible || piece.kind == GapReasonKind::UnverifiedSpeechPosition)
        {
            EvidenceState::Disagree
        } else {
            EvidenceState::Agree
        };
        let (left_asr, right_asr) = flanks.around(gap);
        let evidence = SpanGroupEvidence {
            range: gap,
            asr_id: asr.id().clone(),
            envelope_id: envelope.id().clone(),
            left_asr,
            right_asr,
            marker: EvidenceState::Unavailable,
            alignment: if independent.is_empty() {
                EvidenceState::Unavailable
            } else {
                EvidenceState::Disagree
            },
            acoustic,
        };
        independent.sort_by_key(|item| (item.range.start().value(), item.observation_id.clone()));
        output.push_group(evidence, pieces, independent);
    }
    Ok(output)
}

fn long_wait_frames(seconds: Option<f64>, clock: Clock<Source>) -> Result<i64> {
    let seconds = seconds.unwrap_or(DEFAULT_LONG_WAIT_SECONDS);
    if !seconds.is_finite() || seconds < *LONG_WAIT_SECONDS.start() {
        return Err(Error::Invalid(
            "long_wait_s must be finite and at least 0.5 seconds",
        ));
    }
    let frames = (seconds * f64::from(clock.rate().hz())).round();
    if !frames.is_finite() || frames > (i64::MAX / 2) as f64 {
        return Err(Error::Invalid("long_wait_s overflows frame count"));
    }
    Ok(frames as i64)
}

fn check_inputs(
    snapshot: &InputSnapshot,
    asr: &Observation,
    envelope: &Observation,
    protected: &DisjointSpans<Source>,
    conflicts: &[IndependentGapEvidence],
) -> Result<()> {
    check_observation(snapshot, asr, ObservationKind::Asr)?;
    check_observation(snapshot, envelope, ObservationKind::Envelope)?;
    let extent = snapshot.bundle().extent();
    if protected.clock() != extent.clock() {
        return Err(Error::ClockMismatch);
    }
    for &range in protected.spans() {
        if !extent.contains(range)? {
            return Err(Error::OutOfBounds);
        }
    }
    let mut ids = BTreeSet::from([asr.id(), envelope.id()]);
    for evidence in conflicts {
        if !extent.contains(evidence.range)? {
            return Err(Error::Invalid(
                "gap evidence does not bind this source snapshot",
            ));
        }
        if !ids.insert(&evidence.observation_id) {
            return Err(Error::Invalid(
                "gap evidence must identify a separate observation",
            ));
        }
    }
    Ok(())
}

fn extend_into_tail(
    pieces: &mut [GapPiece],
    extent: SourceRange,
    acoustics: &AcousticEnvelope,
    eligible: &DisjointSpans<Source>,
    audible: &DisjointSpans<Source>,
    uncertain: &DisjointSpans<Source>,
) -> Result<()> {
    let (Some(last), Some(window)) = (
        pieces.last_mut().filter(|piece| piece.audible),
        acoustics.windows.last(),
    ) else {
        return Ok(());
    };
    let end = last.range.end();
    if window.range.end() != extent.end()
        || window.range.start().value() > end.value()
        || end.value() >= extent.end().value()
    {
        return Ok(());
    }
    let tail = SourceRange::new(end, extent.end())?;
    if eligible.contains(tail)? && !audible.intersects(tail)? && !uncertain.intersects(tail)? {
        last.range = SourceRange::new(last.range.start(), extent.end())?;
    }
    Ok(())
}

fn split_unbound_piece(
    part: SourceRange,
    audible: &DisjointSpans<Source>,
    boundaries: &BTreeSet<i64>,
    pieces: &mut Vec<GapPiece>,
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
            .map(|&range| GapPiece {
                range,
                kind: GapReasonKind::UnboundSpeech,
                audible: true,
            }),
    );
    pieces.extend(quiet.spans().iter().map(|&range| GapPiece {
        range,
        kind: GapReasonKind::LongWait,
        audible: false,
    }));
    Ok(())
}

fn short_gap_frames(clock: Clock<Source>) -> i64 {
    i64::from(clock.rate().hz() / 2)
}

const PRESENT_SOUND_ABOVE_FLOOR_DB: f64 = 18.0;
const FLOOR_QUANTILE: f64 = 0.1;

fn present_sound(
    acoustics: &AcousticEnvelope,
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

fn coverage_from_ranges(
    clock: Clock<Source>,
    ranges: impl IntoIterator<Item = SourceRange>,
) -> Result<DisjointSpans<Source>> {
    DisjointSpans::covering(clock, ranges.into_iter().collect())
}
