#![cfg(test)]

mod support;

use otohane_plan::{
    decisions::Id,
    discovery::{AnalysisSet, CandidateInput, EvidenceState},
    edit_v3::DropReasonV3,
    gap_discovery::{
        build, gap_candidate_id, AdditionalEvidenceKind, GapCandidateFacts, GapDiscovery,
        GapOptions, GapReasonKind, IndependentGapEvidence, UnverifiedSpeechKind,
    },
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
        EnvelopeWindow, Observation, ObservationAbsence, ObservationFailure,
        ObservationFailureKind, ObservationKind, ObservationOrigin, ObservationState,
        ObservationValue, UnalignedText,
    },
    snapshot::InputSnapshot,
    time::{Clock, SampleRate, Source},
    Result,
};
use support::{edit, method};

const FRAMES: i64 = 12_000;

struct Fixture {
    clock: Clock<Source>,
    snapshot: InputSnapshot,
}

impl Fixture {
    fn new() -> Self {
        Self::with_frames(FRAMES)
    }

    fn with_frames(frames: i64) -> Self {
        let clock = Clock::new(1, SampleRate::new(1_000).unwrap()).unwrap();
        let snapshot = InputSnapshot::new(support::source_input(clock, frames, false)).unwrap();
        Self { clock, snapshot }
    }

    fn measured(
        &self,
        asr: &Observation,
        audible: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
    ) -> GapDiscovery {
        self.discover(asr, &self.full_envelope(audible), audible, protected)
    }
    fn discover(
        &self,
        asr: &Observation,
        envelope: &Observation,
        audible: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
    ) -> GapDiscovery {
        self.discover_with(asr, envelope, audible, protected, GapOptions::default())
            .unwrap()
    }
    fn discover_with(
        &self,
        asr: &Observation,
        envelope: &Observation,
        audible: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        options: GapOptions<'_>,
    ) -> Result<GapDiscovery> {
        build(&self.snapshot, asr, envelope, audible, protected, options)
    }
    fn evidence(
        &self,
        id: &str,
        kind: AdditionalEvidenceKind,
        range: SourceRange,
    ) -> IndependentGapEvidence {
        IndependentGapEvidence {
            snapshot_id: self.snapshot.identity(),
            observation_id: Id::parse(id.into()).unwrap(),
            range,
            kind,
            method: self.snapshot.profile().clone(),
            origin: ObservationOrigin::Live,
            reason: "synthetic independent observation".into(),
        }
    }
    fn range(&self, start: i64, end: i64) -> SourceRange {
        SourceRange::from_values(self.clock, start, end).unwrap()
    }

    fn spans(&self, intervals: &[(i64, i64)]) -> DisjointSpans<Source> {
        DisjointSpans::new(
            self.clock,
            intervals
                .iter()
                .map(|&(start, end)| self.range(start, end))
                .collect(),
        )
        .unwrap()
    }

    fn asr(
        &self,
        coverage: &[(i64, i64)],
        speech: &[(i64, i64, AsrPositionEvidence)],
        unaligned: &[(i64, i64)],
    ) -> Observation {
        self.observation(
            "asr",
            ObservationState::Observed(ObservationValue::Asr(AsrTranscript {
                unplaced_ranges: None,
                coverage: self.spans(coverage),
                segments: speech
                    .iter()
                    .map(|&(start, end, position)| AsrSegment {
                        position,
                        range: self.range(start, end),
                        text: "声".into(),
                    })
                    .collect(),
                unaligned: unaligned
                    .iter()
                    .map(|&(start, end)| UnalignedText {
                        text: "未整列".into(),
                        window: self.range(start, end),
                    })
                    .collect(),
            })),
            &[],
        )
    }

    fn asr_with_gap(&self, gap_start: i64, gap_end: i64) -> Observation {
        use AsrPositionEvidence::ProviderVerified;
        let end = self.snapshot.bundle().frames();
        self.asr(
            &[(0, end)],
            &[
                (0, gap_start, ProviderVerified),
                (gap_end, end, ProviderVerified),
            ],
            &[],
        )
    }

    fn envelope(
        &self,
        intervals: &[(i64, i64)],
        window: &str,
        hop: &str,
        audible: &DisjointSpans<Source>,
    ) -> Observation {
        self.observation(
            "envelope",
            ObservationState::Observed(ObservationValue::Envelope(AcousticEnvelope {
                windows: intervals
                    .iter()
                    .map(|&(start, end)| {
                        let range = self.range(start, end);
                        let rms = if audible.intersects(range).unwrap() {
                            0.1
                        } else {
                            0.0
                        };
                        EnvelopeWindow {
                            range,
                            channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
                        }
                    })
                    .collect(),
            })),
            &[("window_samples", window), ("hop_samples", hop)],
        )
    }

    fn full_envelope(&self, audible: &DisjointSpans<Source>) -> Observation {
        self.stepped_envelope(1_000, audible)
    }

    fn stepped_envelope(&self, step: i64, audible: &DisjointSpans<Source>) -> Observation {
        let intervals = (0..self.snapshot.bundle().frames() / step)
            .map(|index| (index * step, (index + 1) * step))
            .collect::<Vec<_>>();
        let step = step.to_string();
        self.envelope(&intervals, &step, &step, audible)
    }

    fn observation(
        &self,
        id: &str,
        state: ObservationState<ObservationValue>,
        parameters: &[(&str, &str)],
    ) -> Observation {
        method::observation(
            &self.snapshot,
            id,
            self.snapshot.bundle().extent(),
            state,
            ObservationOrigin::Live,
            parameters,
        )
    }
}

fn candidates(output: &GapDiscovery) -> Vec<(i64, i64, GapReasonKind)> {
    output
        .candidates
        .iter()
        .map(|candidate| {
            let CandidateInput { id, start, end } = candidate;
            (
                *start,
                *end,
                output
                    .reasons
                    .iter()
                    .flat_map(|reason| &reason.candidates)
                    .find(|reason| &reason.candidate_id == id)
                    .unwrap()
                    .kind,
            )
        })
        .collect()
}

#[test]
fn normal_breaths_and_exactly_five_seconds_do_not_create_groups() {
    use AsrPositionEvidence::{ProviderVerified, Unverified};
    let f = Fixture::new();
    let asr = f.asr(
        &[(0, FRAMES)],
        &[
            (0, 1_000, ProviderVerified),
            (2_200, 2_400, Unverified),
            (6_000, 7_000, ProviderVerified),
            (8_500, FRAMES, ProviderVerified),
        ],
        &[],
    );
    let audible = f.spans(&[
        (1_000, 1_200),
        (2_200, 2_400),
        (5_700, 6_000),
        (8_100, 8_300),
    ]);
    let protected = f.spans(&[(1_000, 1_200), (5_700, 6_000)]);
    let output = f.measured(&asr, &audible, &protected);
    assert!(output.candidate_groups.is_empty());
    assert!(output.candidates.is_empty());
    assert!(output.reasons.is_empty());
    assert_eq!(output.unverified_speech[0].range, f.range(2_200, 2_400));
    assert_eq!(
        output.unverified_speech[0].kind,
        UnverifiedSpeechKind::Segment(1)
    );
    let quiet = f.spans(&[]);
    let output = f.measured(&asr, &quiet, &quiet);
    assert!(
        output.candidate_groups.is_empty(),
        "5 s is not longer than 5 s"
    );
}

#[test]
fn faint_sound_near_the_floor_is_a_quiet_wait() {
    use GapReasonKind::{AudibleWithoutAsr, LongWait};
    let f = Fixture::new();
    let asr = f.asr_with_gap(1_000, 10_000);
    let level = |start: i64| match start {
        2_000..=4_000 => 0.002,
        5_000..=6_000 => 0.1,
        _ => 0.001,
    };
    let windows = (0..FRAMES)
        .step_by(1_000)
        .map(|start| EnvelopeWindow {
            range: f.range(start, start + 1_000),
            channels: vec![
                ChannelEnvelope {
                    rms: level(start),
                    peak: level(start)
                };
                2
            ],
        })
        .collect();
    let envelope = f.observation(
        "envelope",
        ObservationState::Observed(ObservationValue::Envelope(AcousticEnvelope { windows })),
        &[("window_samples", "1000"), ("hop_samples", "1000")],
    );
    let audible = f.spans(&[(2_000, 7_000)]);
    let protected = f.spans(&[(1_000, 1_200), (9_800, 10_000)]);
    let output = f.discover(&asr, &envelope, &audible, &protected);
    assert_eq!(
        candidates(&output),
        [
            (1_200, 4_000, LongWait),
            (4_000, 7_000, AudibleWithoutAsr),
            (7_000, 9_800, LongWait),
        ]
    );
}

#[test]
fn a_long_gap_stays_eligible_when_breath_splits_it_into_short_parts() {
    use GapReasonKind::{AudibleWithoutAsr, LongWait};
    let f = Fixture::new();
    let asr = f.asr_with_gap(1_000, 10_000);
    let audible = f.spans(&[(5_300, 5_400), (5_600, 5_700)]);
    let protected = f.spans(&[(1_000, 1_200), (9_800, 10_000)]);
    let envelope = f.full_envelope(&audible);
    let output = f.discover(&asr, &envelope, &audible, &protected);
    assert_eq!(
        candidates(&output),
        [
            (1_200, 5_300, LongWait),
            (5_300, 5_700, AudibleWithoutAsr),
            (5_700, 9_800, LongWait),
        ]
    );
    let group_id = "group-gap-1000-10000";
    assert_eq!(output.candidate_groups.len(), 1);
    let reason = &output.reasons[0];
    assert_eq!(reason.group_id, group_id);
    assert_eq!(reason.evidence.asr_id, *asr.id());
    assert_eq!(reason.evidence.envelope_id, *envelope.id());
    assert_eq!(reason.evidence.acoustic, EvidenceState::Disagree);
    let mut raw_groups = AnalysisSet {
        binding: f.snapshot.source_binding().clone(),
        marker: None,
        candidates: output.candidates,
        candidate_groups: output.candidate_groups,
        candidate_edges: vec![],
        candidate_ranges: vec![],
    };
    raw_groups.validate().unwrap();
    let kept = edit::retained_sources(
        &f.snapshot,
        &[
            (1_200, 5_300, DropReasonV3::Wait),
            (5_700, 9_800, DropReasonV3::Wait),
        ],
        None,
    );
    assert_eq!(
        kept,
        [
            f.range(0, 1_200),
            f.range(5_300, 5_700),
            f.range(9_800, FRAMES)
        ]
    );
    raw_groups.candidates[0].end = 5_301;
    assert!(raw_groups.validate().is_err());
}

#[test]
fn five_seconds_and_one_sample_is_one_group_after_protection_and_activity_split() {
    use GapReasonKind::{AudibleWithoutAsr, LongWait};
    let f = Fixture::new();
    let audible = f.spans(&[(3_000, 3_100)]);
    let envelope = f.full_envelope(&audible);
    let protected = f.spans(&[(1_000, 1_100), (5_901, 6_001)]);
    let asr = |end| f.asr_with_gap(1_000, end);
    assert!(f
        .discover(&asr(6_000), &envelope, &audible, &protected)
        .candidate_groups
        .is_empty());
    let output = f.discover(&asr(6_001), &envelope, &audible, &protected);
    assert_eq!(output.candidate_groups.len(), 1);
    assert_eq!(
        candidates(&output),
        [
            (1_100, 3_000, LongWait),
            (3_000, 3_100, AudibleWithoutAsr),
            (3_100, 5_901, LongWait),
        ]
    );
}

#[test]
fn a_candidate_uses_measured_boundaries_when_asr_edges_lack_protection() {
    use AsrPositionEvidence::ProviderVerified;
    let f = Fixture::new();
    let asr = f.asr_with_gap(1_001, 9_001);
    let silent = f.spans(&[]);
    let left_only = f.spans(&[(1_001, 1_201)]);
    let right_only = f.spans(&[(8_801, 9_001)]);
    let envelope = f.full_envelope(&silent);
    for (protected, start, end) in [(left_only, 1_201, 9_000), (right_only, 2_000, 8_801)] {
        let output = f.discover(&asr, &envelope, &silent, &protected);
        assert_eq!(candidates(&output), [(start, end, GapReasonKind::LongWait)]);
    }

    let multiple = f.asr(
        &[(0, FRAMES)],
        &[
            (0, 500, ProviderVerified),
            (5_700, 5_800, ProviderVerified),
            (11_100, FRAMES, ProviderVerified),
        ],
        &[],
    );
    let protected = f.spans(&[(400, 600), (5_600, 5_700), (11_000, 11_200)]);
    let output = f.discover(&multiple, &envelope, &silent, &protected);
    assert_eq!(output.reasons[0].evidence.range, f.range(500, 5_700));
    assert_eq!(output.reasons[1].evidence.range, f.range(5_800, 11_100));
    assert_eq!(
        candidates(&output)[1],
        (6_000, 11_000, GapReasonKind::LongWait)
    );

    let partial = f.asr(&[(0, 6_001)], &[], &[]);
    let output = f.discover(&partial, &envelope, &silent, &silent);
    assert_eq!(output.reasons[0].evidence.range, f.range(0, 6_001));
    assert_eq!(candidates(&output), [(0, 6_000, GapReasonKind::LongWait)]);
}

#[test]
fn short_sounding_gaps_require_independent_evidence_and_preserve_protection() {
    use AdditionalEvidenceKind::*;
    let f = Fixture::new();
    let asr = f.asr_with_gap(1_000, 4_000);
    let audible = f.spans(&[(0, 1_100), (2_000, 2_200), (2_650, 2_800), (3_900, FRAMES)]);
    let envelope = f.full_envelope(&audible);
    let protected = f.spans(&[(900, 1_100), (3_900, 4_100)]);
    let evidence = |kind, range| f.evidence("independent", kind, range);
    let run = |items: &[IndependentGapEvidence]| {
        f.discover_with(
            &asr,
            &envelope,
            &audible,
            &protected,
            GapOptions {
                additional: items,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let default = f.discover(&asr, &envelope, &audible, &protected);
    let no_evidence = run(&[]);
    assert_eq!(format!("{default:?}"), format!("{no_evidence:?}"));
    let short = f.range(2_000, 2_200);
    assert!(
        run(&[evidence(IndependentNonPerformance, f.range(2_400, 2_600))])
            .candidate_groups
            .is_empty()
    );
    assert!(
        run(&[evidence(IndependentNonPerformance, f.range(1_000, 1_100))])
            .candidate_groups
            .is_empty()
    );
    let audible_evidence = run(&[evidence(IndependentNonPerformance, short)]);
    assert_eq!(
        candidates(&audible_evidence),
        [(2_000, 2_200, GapReasonKind::AudibleWithoutAsr)]
    );
    assert_eq!(
        audible_evidence.reasons[0].candidates[0].independent_observations[0].as_str(),
        "independent"
    );
    let nearby = f.evidence(
        "second-observation",
        IndependentNonPerformance,
        f.range(2_650, 2_800),
    );
    let joined = run(&[evidence(IndependentNonPerformance, short), nearby]);
    assert_eq!(
        candidates(&joined),
        [(2_000, 2_800, GapReasonKind::AudibleWithoutAsr)]
    );
    assert_eq!(
        joined.reasons[0].candidates[0]
            .independent_observations
            .len(),
        2
    );
    assert_eq!(
        run(&[evidence(ConflictingAlignment, short)]).reasons[0]
            .evidence
            .alignment,
        EvidenceState::Disagree
    );
}

#[test]
fn observations_without_verified_speech_keep_uncertain_evidence_without_grouping_performance() {
    use AsrPositionEvidence::Unverified;
    let f = Fixture::new();
    let asr = f.asr(
        &[(0, FRAMES)],
        &[(100, 3_800, Unverified), (6_100, 11_500, Unverified)],
        &[(4_200, 4_400)],
    );
    let empty = f.spans(&[]);
    let audible = f.spans(&[(0, 4_000), (6_000, FRAMES)]);
    let output = f.measured(&asr, &audible, &empty);
    assert!(output.candidate_groups.is_empty());
    let evidence: Vec<_> = output
        .unverified_speech
        .iter()
        .map(|item| (item.range, item.kind))
        .collect();
    assert_eq!(
        evidence,
        [
            (f.range(100, 3_800), UnverifiedSpeechKind::Segment(0)),
            (
                f.range(4_200, 4_400),
                UnverifiedSpeechKind::UnalignedWindow(0)
            ),
            (f.range(6_100, 11_500), UnverifiedSpeechKind::Segment(1)),
        ]
    );
    let no_speech_in_first_part = f.spans(&[(6_000, FRAMES)]);
    let output = f.measured(&asr, &no_speech_in_first_part, &empty);
    assert_eq!(
        candidates(&output),
        [(0, 6_000, GapReasonKind::UnverifiedSpeechPosition)]
    );
}

#[test]
fn evidence_and_flanking_segment_references_follow_source_order() {
    use AsrPositionEvidence::ProviderVerified;
    let f = Fixture::new();
    let asr = f.asr(
        &[(0, FRAMES)],
        &[
            (0, 100, ProviderVerified),
            (5_300, 5_500, ProviderVerified),
            (10_900, FRAMES, ProviderVerified),
        ],
        &[],
    );
    let silent = f.spans(&[]);
    let protected = f.spans(&[(100, 150), (5_250, 5_300), (5_500, 5_550), (10_850, 10_900)]);
    let output = f.measured(&asr, &silent, &protected);
    assert_eq!(
        output
            .candidate_groups
            .iter()
            .map(|q| q.id.as_str())
            .collect::<Vec<_>>(),
        ["group-gap-100-5300", "group-gap-5500-10900",]
    );
    for (index, reason) in output.reasons.iter().enumerate() {
        assert_eq!(reason.group_id, output.candidate_groups[index].id);
        let evidence = &reason.evidence;
        assert_eq!(evidence.left_asr.as_ref().unwrap().index, index);
        assert_eq!(evidence.right_asr.as_ref().unwrap().index, index + 1);
        assert_eq!(
            evidence.left_asr.as_ref().unwrap().range.end(),
            evidence.range.start()
        );
        assert_eq!(
            evidence.right_asr.as_ref().unwrap().range.start(),
            evidence.range.end()
        );
        assert_eq!(evidence.marker, EvidenceState::Unavailable);
        assert_eq!(evidence.alignment, EvidenceState::Unavailable);
        assert_eq!(evidence.acoustic, EvidenceState::Agree);
    }
}

#[test]
fn unmeasured_and_failed_envelope_are_not_silence() {
    let f = Fixture::new();
    let empty = f.spans(&[]);
    let asr = f.asr(&[(0, FRAMES)], &[], &[]);
    let partial = f.envelope(&[(0, 2_000), (10_000, 12_000)], "2000", "10000", &empty);
    let output = f.discover(&asr, &partial, &empty, &empty);
    assert!(output.candidates.is_empty());
    assert_eq!(
        output.envelope_coverage,
        ObservationState::Observed(f.spans(&[(0, 2_000), (10_000, 12_000)]))
    );
    let unmeasured_sound = f.spans(&[(3_000, 4_000)]);
    assert!(f
        .discover_with(
            &asr,
            &partial,
            &unmeasured_sound,
            &empty,
            GapOptions::default()
        )
        .is_err());

    let without_windows = f.envelope(&[], "2000", "10000", &empty);
    let output = f.discover(&asr, &without_windows, &empty, &empty);
    assert_eq!(
        output.envelope_coverage,
        ObservationState::Observed(empty.clone())
    );
    assert!(output.candidates.is_empty());
    for state in [
        ObservationState::NotObserved {
            requested: ObservationKind::Envelope,
            reason: ObservationAbsence::NotRequested,
        },
        ObservationState::Failed {
            requested: ObservationKind::Envelope,
            failure: ObservationFailure {
                kind: ObservationFailureKind::ExecutionFailed,
                code: "failed".into(),
                reason: "analysis did not finish".into(),
            },
        },
    ] {
        let observation = f.observation("envelope", state.clone(), &[]);
        let output = f.discover(&asr, &observation, &empty, &empty);
        let expected = match state {
            ObservationState::NotObserved { requested, reason } => {
                ObservationState::NotObserved { requested, reason }
            }
            ObservationState::Failed { requested, failure } => {
                ObservationState::Failed { requested, failure }
            }
            ObservationState::Observed(_) => panic!("fixture is not observed"),
        };
        assert_eq!(output.envelope_coverage, expected);
        assert!(output.candidate_groups.is_empty());
    }
}

#[test]
fn unverified_asr_is_its_own_piece_within_the_sounding_wait() {
    use AsrPositionEvidence::{ProviderVerified, Unverified};
    use GapReasonKind::{AudibleWithoutAsr, LongWait, UnverifiedSpeechPosition};
    let f = Fixture::new();
    let asr = f.asr(
        &[(0, FRAMES)],
        &[
            (0, 1_000, ProviderVerified),
            (4_300, 4_800, Unverified),
            (11_000, FRAMES, ProviderVerified),
        ],
        &[(9_000, 9_200)],
    );
    let audible = f.spans(&[(1_300, 2_800), (4_000, 5_500), (9_000, 9_300)]);
    let protected = f.spans(&[(1_000, 1_500), (10_800, 11_000)]);
    let output = f.measured(&asr, &audible, &protected);
    assert_eq!(
        candidates(&output),
        [
            (1_500, 2_800, AudibleWithoutAsr),
            (2_800, 4_000, LongWait),
            (4_000, 4_300, AudibleWithoutAsr),
            (4_300, 4_800, UnverifiedSpeechPosition),
            (4_800, 5_500, AudibleWithoutAsr),
            (5_500, 9_000, LongWait),
            (9_000, 9_300, AudibleWithoutAsr),
            (9_300, 10_800, LongWait),
        ]
    );
}

#[test]
fn promoted_unverified_unbound_segment_emits_unbound_speech_in_short_gap() {
    use std::collections::BTreeSet;
    use AsrPositionEvidence::{ProviderVerified, Unverified};
    use GapReasonKind::UnboundSpeech;
    let f = Fixture::new();
    let asr = f.asr(
        &[(0, FRAMES)],
        &[
            (0, 1_000, ProviderVerified),
            (1_500, 2_000, Unverified),
            (4_000, 6_000, ProviderVerified),
            (6_500, 7_000, Unverified),
            (9_000, FRAMES, ProviderVerified),
        ],
        &[],
    );
    let audible = f.spans(&[(1_500, 2_000), (6_500, 7_000)]);
    let protected = f.spans(&[]);
    let bound = BTreeSet::from([0, 2, 4]);
    let unbound_unverified = BTreeSet::from([1]);
    let output = f
        .discover_with(
            &asr,
            &f.full_envelope(&audible),
            &audible,
            &protected,
            GapOptions {
                script_segments: Some(&bound),
                unbound_unverified: Some(&unbound_unverified),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(candidates(&output), [(1_500, 2_000, UnboundSpeech)]);
    assert_eq!(output.candidate_groups.len(), 1);
    assert_eq!(output.candidate_groups[0].id, "group-gap-1000-4000");
}

proptest::proptest! {
#[test]
fn the_last_audible_candidate_absorbs_the_quiet_terminal_fraction(tail in 1_i64..1_000) {
    use AsrPositionEvidence::ProviderVerified;
    use GapReasonKind::AudibleWithoutAsr;
    let f = Fixture::new();
    let asr = f.asr(&[(0, FRAMES)], &[(0, 9_000, ProviderVerified)], &[]);
    let audible = f.spans(&[(0, FRAMES - tail)]);
    let envelope = f.full_envelope(&audible);
    let additional = [f.evidence(
        "tail-evidence",
        AdditionalEvidenceKind::ConflictingAlignment,
        f.range(9_500, FRAMES - tail),
    )];
    let output = f.discover_with(
        &asr,
        &envelope,
        &audible,
        &f.spans(&[]),
        GapOptions { additional: &additional, ..Default::default() },
    )
    .unwrap();
    proptest::prop_assert_eq!(candidates(&output), [(10_000, FRAMES, AudibleWithoutAsr)]);
    proptest::prop_assert_eq!(output.candidate_groups[0].id.as_str(), "group-gap-9000-12000");
    let retained = edit::retained_sources(&f.snapshot, &[(10_000, FRAMES, DropReasonV3::Noise)], None);
    proptest::prop_assert_eq!(retained, [f.range(0, 10_000)]);

    let protected = f.spans(&[(FRAMES - tail, FRAMES)]);
    let output = f.discover_with(
        &asr,
        &envelope,
        &audible,
        &protected,
        GapOptions { additional: &additional, ..Default::default() },
    )
    .unwrap();
    proptest::prop_assert_eq!(candidates(&output), [(10_000, FRAMES - tail, AudibleWithoutAsr)]);
}
}

#[test]
fn a_long_unbound_read_splits_measured_quiet_from_the_remaining_sound() {
    use std::collections::BTreeSet;
    use AsrPositionEvidence::ProviderVerified;
    use GapReasonKind::{LongWait, UnboundSpeech};
    let f = Fixture::with_frames(32_000);
    let asr = f.asr(
        &[(0, 32_000)],
        &[
            (0, 1_000, ProviderVerified),
            (1_000, 29_500, ProviderVerified),
            (29_500, 32_000, ProviderVerified),
        ],
        &[],
    );
    let audible = f.spans(&[
        (0, 1_000),
        (7_000, 10_000),
        (10_200, 14_000),
        (14_800, 16_000),
        (16_800, 19_500),
        (29_500, 32_000),
    ]);
    let envelope = f.stepped_envelope(100, &audible);
    let bound = BTreeSet::from([0, 2]);
    let output = f
        .discover_with(
            &asr,
            &envelope,
            &audible,
            &f.spans(&[]),
            GapOptions {
                script_segments: Some(&bound),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        candidates(&output),
        [
            (1_000, 7_000, LongWait),
            (7_000, 14_000, UnboundSpeech),
            (14_000, 14_800, LongWait),
            (14_800, 16_000, UnboundSpeech),
            (16_000, 16_800, LongWait),
            (16_800, 19_500, UnboundSpeech),
            (19_500, 29_500, LongWait),
        ]
    );
    assert_eq!(output.candidate_groups.len(), 1);
    let reason = &output.reasons[0];
    assert_eq!(reason.group_id, output.candidate_groups[0].id);
    assert_eq!(reason.evidence.acoustic, EvidenceState::Disagree);
    let wait_drops: Vec<_> = candidates(&output)
        .into_iter()
        .filter_map(|(start, end, kind)| {
            (kind == LongWait).then_some((start, end, DropReasonV3::Wait))
        })
        .collect();
    let retained = DisjointSpans::new(
        f.clock,
        edit::retained_sources(&f.snapshot, &wait_drops, None),
    )
    .unwrap();
    assert_eq!(
        retained,
        f.spans(&[
            (0, 1_000),
            (7_000, 14_000),
            (14_800, 16_000),
            (16_800, 19_500),
            (29_500, 32_000),
        ])
    );
}

#[test]
fn a_candidate_id_yields_the_facts_it_was_issued_with() {
    use GapReasonKind::{AudibleWithoutAsr, LongWait, UnboundSpeech, UnverifiedSpeechPosition};
    for kind in [
        LongWait,
        AudibleWithoutAsr,
        UnverifiedSpeechPosition,
        UnboundSpeech,
    ] {
        for audible in [true, false] {
            assert_eq!(
                GapCandidateFacts::from_id(&gap_candidate_id(kind, audible, 100, 200)),
                Some(GapCandidateFacts {
                    kind: Some(kind),
                    audible: Some(audible),
                })
            );
        }
    }
    for (id, kind) in [
        ("gap-unverified-100-200", Some(UnverifiedSpeechPosition)),
        ("gap-next", None),
    ] {
        assert_eq!(
            GapCandidateFacts::from_id(id),
            Some(GapCandidateFacts {
                kind,
                audible: None,
            })
        );
    }
    assert_eq!(GapCandidateFacts::from_id("take-quiet-1"), None);
}

#[test]
fn long_wait_threshold_selects_waits() {
    let f = Fixture::with_frames(10_000);
    let asr = f.asr(
        &[(0, 10_000)],
        &[
            (0, 1_000, AsrPositionEvidence::ProviderVerified),
            (5_000, 6_000, AsrPositionEvidence::ProviderVerified),
        ],
        &[],
    );
    let audible = f.spans(&[(0, 1_000), (5_000, 6_000)]);
    let envelope = f.stepped_envelope(500, &audible);
    let waits = [
        (1_000, 5_000, GapReasonKind::LongWait),
        (6_000, 10_000, GapReasonKind::LongWait),
    ];
    for (long_wait_s, expected) in [
        (None, &[][..]),
        (Some(5.0), &[][..]),
        (Some(3.0), &waits[..]),
    ] {
        let options = GapOptions {
            long_wait_s,
            ..Default::default()
        };
        let output = f
            .discover_with(&asr, &envelope, &audible, &f.spans(&[]), options)
            .unwrap();
        assert_eq!(candidates(&output), expected, "{long_wait_s:?}");
    }
}

#[test]
fn long_wait_threshold_has_a_half_second_minimum_and_exact_frame_rounding() {
    let f = Fixture::with_frames(4_000);
    let asr = f.asr_with_gap(1_000, 2_500);
    let audible = f.spans(&[(0, 1_000), (2_500, 4_000)]);
    let envelope = f.stepped_envelope(500, &audible);
    let discover = |threshold| {
        f.discover_with(
            &asr,
            &envelope,
            &audible,
            &f.spans(&[]),
            GapOptions {
                long_wait_s: Some(threshold),
                ..Default::default()
            },
        )
    };
    for invalid in [0.49, 0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(discover(invalid).is_err(), "{invalid}");
    }
    let wait = [(1_000, 2_500, GapReasonKind::LongWait)];
    for (threshold, expected) in [(0.5, &wait[..]), (1.499, &wait[..]), (1.5, &[][..])] {
        assert_eq!(
            candidates(&discover(threshold).unwrap()),
            expected,
            "{threshold}"
        );
    }
}
