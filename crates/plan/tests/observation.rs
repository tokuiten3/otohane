#![cfg(test)]

#[path = "support/method.rs"]
mod method;
mod support;
use method::method;
use otohane_plan::{bundle::MediaId, interval::SourceRange, observation::*, snapshot::AudioRole};
use support::{hash, source};

fn covered(
    start: i64,
    end: i64,
) -> otohane_plan::interval::DisjointSpans<otohane_plan::time::Source> {
    otohane_plan::interval::DisjointSpans::new(source(), vec![range(start, end)]).unwrap()
}
fn range(start: i64, end: i64) -> SourceRange {
    SourceRange::from_values(source(), start, end).unwrap()
}
fn raw(value: ObservationValue) -> ObservationInput {
    ObservationInput {
        provenance: None,
        origin: Some(ObservationOrigin::Live),
        id: "observation".into(),
        snapshot_id: hash(3),
        subject: ObservationSubject {
            role: AudioRole::Edit,
            media_id: Some(MediaId::new("edit").unwrap()),
            range: range(0, 1000),
        },
        method: Some(method(&[
            ("preprocessing", "none"),
            ("window_samples", "960"),
            ("hop_samples", "480"),
        ])),
        state: ObservationState::Observed(value),
    }
}
fn asr() -> ObservationValue {
    ObservationValue::Asr(AsrTranscript {
        unplaced_ranges: None,
        coverage: covered(0, 1000),
        unaligned: vec![],
        segments: vec![AsrSegment {
            position: AsrPositionEvidence::ProviderVerified,
            text: "声".into(),
            range: range(10, 30),
        }],
    })
}

fn envelope() -> AcousticEnvelope {
    let windows = [(0, 960), (480, 1000)].map(|(start, end)| EnvelopeWindow {
        range: range(start, end),
        channels: vec![
            ChannelEnvelope {
                rms: 0.2,
                peak: 0.4
            };
            2
        ],
    });
    AcousticEnvelope {
        windows: windows.to_vec(),
    }
}

fn provenance_input() -> ObservationProvenanceInput {
    ObservationProvenanceInput {
        environment: [("python".into(), "3.12.1".into())].into(),
        output_hashes: [("emission".into(), hash(4))].into(),
        raw_identity: Some("{\"python\":\"3.12.1\"}".into()),
    }
}

#[test]
fn provenance_preserves_audit_record_and_rejects_empty_fields() {
    let input = provenance_input();
    let provenance = ObservationProvenance::new(input.clone()).unwrap();
    assert_eq!(provenance.environment, input.environment);
    assert_eq!(provenance.output_hashes, input.output_hashes);
    assert_eq!(
        provenance.raw_identity.as_deref(),
        input.raw_identity.as_deref()
    );
    for (key, value) in [(" ", "3.12"), ("python", " ")] {
        let mut bad = input.clone();
        bad.environment = [(key.into(), value.into())].into();
        assert!(ObservationProvenance::new(bad).is_err());
    }
    let mut bad = input.clone();
    bad.output_hashes = [(" ".into(), hash(4))].into();
    assert!(ObservationProvenance::new(bad).is_err());
    let mut bad = input;
    bad.raw_identity = Some(" ".into());
    assert!(ObservationProvenance::new(bad).is_err());
}

#[test]
fn acquisition_provenance_is_separate_from_state_origin_and_conditions() {
    let snapshot = support::snapshot(false);
    let mut input = raw(asr());
    let without_details = Observation::new(input.clone(), &snapshot).unwrap();
    assert!(without_details.provenance().is_none());
    let provenance = ObservationProvenance::new(provenance_input()).unwrap();
    input.provenance = Some(provenance.clone());
    input.origin = Some(ObservationOrigin::Replay { cache_key: hash(5) });
    let replay = Observation::new(input.clone(), &snapshot).unwrap();
    assert_eq!(replay.provenance(), Some(&provenance));
    assert_eq!(replay.method(), without_details.method());
    assert_eq!(replay.state(), without_details.state());
    assert_eq!(replay.can_reuse_cache(), without_details.can_reuse_cache());
    input.state = ObservationState::Failed {
        requested: ObservationKind::Asr,
        failure: ObservationFailure {
            kind: ObservationFailureKind::ExecutionFailed,
            code: "execution".into(),
            reason: "failed after runtime started".into(),
        },
    };
    assert_eq!(
        Observation::new(input.clone(), &snapshot)
            .unwrap()
            .provenance(),
        Some(&provenance)
    );
    input.provenance = None;
    assert!(Observation::new(input.clone(), &snapshot)
        .unwrap()
        .provenance()
        .is_none());
    input.state = ObservationState::NotObserved {
        requested: ObservationKind::Asr,
        reason: ObservationAbsence::NotRequested,
    };
    input.method = None;
    input.origin = None;
    assert!(Observation::new(input.clone(), &snapshot).is_ok());
    input.provenance = Some(provenance);
    assert_eq!(
        Observation::new(input, &snapshot).unwrap_err(),
        otohane_plan::Error::Invalid("unattempted observation cannot have acquisition provenance")
    );
}

#[test]
fn snapshot_to_observation_to_text_consumer_preserves_original_text_and_provenance() {
    let snapshot = support::snapshot(false);
    let mut input = raw(asr());
    let observation = Observation::new(input.clone(), &snapshot).unwrap();
    assert_eq!(observation.kind(), ObservationKind::Asr);
    assert_eq!(observation.snapshot_id(), snapshot.identity());
    assert_eq!(observation.id().as_str(), "observation");
    assert_eq!(observation.method().unwrap().provider.as_str(), "synthetic");
    if let ObservationState::Observed(ObservationValue::Asr(transcript)) = observation.state() {
        assert_eq!(transcript.segments[0].text, "声");
        assert_eq!(transcript.segments[0].range, range(10, 30));
    } else {
        panic!("observation kind changed");
    }
    input.snapshot_id = hash(9);
    assert!(Observation::new(input, &snapshot).is_err());
    let mut input = raw(asr());
    input.subject.media_id = Some(MediaId::new("other").unwrap());
    assert!(Observation::new(input, &snapshot).is_err());
    let mut input = raw(asr());
    input.method = None;
    input.origin = None;
    assert!(Observation::new(input, &snapshot).is_err());
}

#[test]
fn not_requested_failed_and_observed_empty_remain_distinct() {
    let snapshot = support::snapshot(false);
    let mut input = raw(ObservationValue::Asr(AsrTranscript {
        unplaced_ranges: None,
        coverage: covered(0, 1000),
        unaligned: vec![],
        segments: vec![],
    }));
    let empty = Observation::new(input.clone(), &snapshot).unwrap();
    input.state = ObservationState::Failed {
        requested: ObservationKind::Asr,
        failure: ObservationFailure {
            kind: ObservationFailureKind::ExecutionFailed,
            code: "timeout".into(),
            reason: "worker timed out".into(),
        },
    };
    let failed = Observation::new(input.clone(), &snapshot).unwrap();
    input.state = ObservationState::NotObserved {
        requested: ObservationKind::Asr,
        reason: ObservationAbsence::NotRequested,
    };
    input.method = None;
    input.origin = None;
    let skipped = Observation::new(input.clone(), &snapshot).unwrap();
    assert!(
        matches!(empty.state(), ObservationState::Observed(ObservationValue::Asr(t)) if t.segments.is_empty())
    );
    assert!(
        matches!(failed.state(), ObservationState::Failed { failure, .. } if failure.code == "timeout")
    );
    assert!(matches!(
        skipped.state(),
        ObservationState::NotObserved { .. }
    ));
    assert_eq!(
        [empty.kind(), failed.kind(), skipped.kind()],
        [ObservationKind::Asr; 3]
    );
    input.state = ObservationState::NotObserved {
        requested: ObservationKind::Asr,
        reason: ObservationAbsence::NotApplicable { reason: " ".into() },
    };
    assert!(Observation::new(input, &snapshot).is_err());
}

#[test]
fn marker_absence_is_unrequested_and_present_pulses_are_evidence_not_cuts() {
    let snapshot = support::snapshot(false);
    let mut input = raw(asr());
    input.subject.role = AudioRole::Marker;
    input.subject.media_id = None;
    input.method = None;
    input.origin = None;
    input.state = ObservationState::NotObserved {
        requested: ObservationKind::Marker,
        reason: ObservationAbsence::NotRequested,
    };
    assert_eq!(
        Observation::new(input.clone(), &snapshot).unwrap().kind(),
        ObservationKind::Marker
    );
    let snapshot = support::snapshot(true);
    assert!(Observation::new(input.clone(), &snapshot).is_err());
    input.subject.media_id = Some(MediaId::new("marker").unwrap());
    input.method = Some(method(&[]));
    input.origin = Some(ObservationOrigin::Live);
    input.state = ObservationState::Observed(ObservationValue::Marker(MarkerPulses {
        pulses: vec![MarkerPulse {
            at: source().at(21).unwrap(),
            range: range(20, 25),
            channel: 0,
        }],
    }));
    let observation = Observation::new(input.clone(), &snapshot).unwrap();
    assert_eq!(observation.subject().role, AudioRole::Marker);
    input.subject.role = AudioRole::Edit;
    assert!(Observation::new(input, &snapshot).is_err());
}

#[test]
fn ctc_shape_clock_and_log_zero_are_preserved_with_explicit_preprocessing() {
    let snapshot = support::snapshot(false);
    let emissions = CtcEmissions {
        labels: vec!["blank".into(), "声".into()],
        blank_index: 0,
        frames: vec![CtcFrame {
            range: range(10, 20),
            log_probs: vec![0.0, f64::NEG_INFINITY],
        }],
    };
    assert!(Observation::new(
        raw(ObservationValue::CtcEmissions(emissions.clone())),
        &snapshot
    )
    .is_ok());
    let mut bad = emissions.clone();
    bad.blank_index = 2;
    assert!(Observation::new(raw(ObservationValue::CtcEmissions(bad)), &snapshot).is_err());
    let mut bad = emissions.clone();
    bad.frames[0].log_probs.pop();
    assert!(Observation::new(raw(ObservationValue::CtcEmissions(bad)), &snapshot).is_err());
    for p in [f64::NAN, f64::INFINITY, 0.1] {
        let mut bad = emissions.clone();
        bad.frames[0].log_probs[0] = p;
        assert!(Observation::new(raw(ObservationValue::CtcEmissions(bad)), &snapshot).is_err());
    }
    let mut input = raw(ObservationValue::CtcEmissions(emissions));
    input.method = Some(method(&[]));
    input.origin = Some(ObservationOrigin::Live);
    assert!(Observation::new(input, &snapshot).is_err());
    let alignment = CtcAlignment {
        tokens: vec![CtcToken {
            label: "声".into(),
            range: range(10, 20),
            log_probability: -0.1,
        }],
    };
    assert!(Observation::new(raw(ObservationValue::CtcAlignment(alignment)), &snapshot).is_ok());
}

#[test]
fn overlapping_envelope_windows_keep_channel_shape_and_explicit_measurement_conditions() {
    let snapshot = support::snapshot(false);
    let envelope = envelope();
    let good = raw(ObservationValue::Envelope(envelope.clone()));
    let observation = Observation::new(good.clone(), &snapshot).unwrap();
    assert_eq!(
        observation.method().unwrap().parameters["window_samples"],
        "960"
    );
    let mut missing = good;
    missing.method = Some(method(&[]));
    assert!(Observation::new(missing, &snapshot).is_err());
    let mut bad = envelope.clone();
    bad.windows[0].channels.pop();
    assert!(Observation::new(raw(ObservationValue::Envelope(bad)), &snapshot).is_err());
    let mut bad = envelope;
    bad.windows[0].channels[0].rms = f64::NAN;
    assert!(Observation::new(raw(ObservationValue::Envelope(bad)), &snapshot).is_err());
}

#[test]
fn unattempted_observations_cannot_claim_method_provenance() {
    let snapshot = support::snapshot(false);
    for reason in [
        ObservationAbsence::NotRequested,
        ObservationAbsence::NotApplicable {
            reason: "not applicable".into(),
        },
    ] {
        let mut input = raw(asr());
        input.state = ObservationState::NotObserved {
            requested: ObservationKind::Asr,
            reason,
        };
        assert!(Observation::new(input, &snapshot).is_err());
    }
}

#[test]
fn envelope_values_must_match_recorded_windows_hops_and_rms_peak_order() {
    let snapshot = support::snapshot(false);
    let good = envelope();
    for (index, replacement) in [
        (0, range(0, 959)),
        (1, range(481, 1000)),
        (1, range(480, 999)),
    ] {
        let mut bad = good.clone();
        bad.windows[index].range = replacement;
        assert!(Observation::new(raw(ObservationValue::Envelope(bad)), &snapshot).is_err());
    }
    let mut bad = good.clone();
    bad.windows[0].channels[0].rms = 0.5;
    assert!(Observation::new(raw(ObservationValue::Envelope(bad)), &snapshot).is_err());
    assert!(Observation::new(raw(ObservationValue::Envelope(good)), &snapshot).is_ok());
}

#[test]
fn asr_rejects_empty_text_and_reversed_starts_but_keeps_overlapping_chunks() {
    let snapshot = support::snapshot(false);
    let segment = |start, end| AsrSegment {
        position: AsrPositionEvidence::ProviderVerified,
        text: "声".into(),
        range: range(start, end),
    };
    let mut blank = segment(10, 30);
    blank.text.clear();
    for (segments, valid) in [
        (vec![blank], false),
        (vec![segment(20, 40), segment(10, 30)], false),
        (vec![segment(10, 30), segment(20, 40)], true),
    ] {
        let transcript = AsrTranscript {
            unplaced_ranges: None,
            coverage: covered(0, 1000),
            unaligned: vec![],
            segments,
        };
        assert_eq!(
            Observation::new(raw(ObservationValue::Asr(transcript)), &snapshot).is_ok(),
            valid
        );
    }
}

#[test]
fn marker_pulses_must_be_ordered_by_observed_sample() {
    let snapshot = support::snapshot(true);
    let mut input = raw(ObservationValue::Marker(MarkerPulses {
        pulses: vec![
            MarkerPulse {
                at: source().at(31).unwrap(),
                range: range(30, 35),
                channel: 0,
            },
            MarkerPulse {
                at: source().at(21).unwrap(),
                range: range(20, 25),
                channel: 0,
            },
        ],
    }));
    input.subject.role = AudioRole::Marker;
    input.subject.media_id = Some(MediaId::new("marker").unwrap());
    assert!(Observation::new(input, &snapshot).is_err());
}

#[test]
fn ctc_alphabet_cannot_contain_blank_text_or_duplicate_labels() {
    let snapshot = support::snapshot(false);
    for labels in [vec!["".into(), "声".into()], vec!["声".into(), "声".into()]] {
        let emissions = CtcEmissions {
            labels,
            blank_index: 0,
            frames: vec![],
        };
        assert!(
            Observation::new(raw(ObservationValue::CtcEmissions(emissions)), &snapshot).is_err()
        );
    }
}

#[test]
fn unverified_segments_and_unaligned_windows_keep_their_distinct_position_evidence() {
    let snapshot = support::snapshot(false);
    let transcript = AsrTranscript {
        unplaced_ranges: None,
        coverage: covered(0, 1000),
        segments: vec![AsrSegment {
            text: "推定位置".into(),
            range: range(20, 40),

            position: AsrPositionEvidence::Unverified,
        }],
        unaligned: vec![UnalignedText {
            text: "未整列の文字".into(),
            window: range(0, 1000),
        }],
    };
    let observation =
        Observation::new(raw(ObservationValue::Asr(transcript.clone())), &snapshot).unwrap();
    let ObservationState::Observed(ObservationValue::Asr(actual)) = observation.state() else {
        panic!("ASR was replaced")
    };
    assert_eq!(actual, &transcript);
    assert_eq!(actual.segments[0].position, AsrPositionEvidence::Unverified);
    assert_eq!(actual.unaligned[0].window, range(0, 1000));
    let mut invalid = transcript;
    invalid.unaligned[0].window = range(990, 1010);
    assert!(Observation::new(raw(ObservationValue::Asr(invalid)), &snapshot).is_err());
}

#[test]
fn asr_actual_coverage_distinguishes_unobserved_tail_from_observed_empty() {
    let snapshot = support::snapshot(false);
    let transcript = |coverage| {
        ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            coverage,
            segments: vec![],
            unaligned: vec![],
        })
    };
    let missing = Observation::new(
        raw(transcript(otohane_plan::interval::DisjointSpans::empty(
            source(),
        ))),
        &snapshot,
    )
    .unwrap();
    let partial = Observation::new(raw(transcript(covered(0, 600))), &snapshot).unwrap();
    let complete = Observation::new(raw(transcript(covered(0, 1000))), &snapshot).unwrap();
    assert_ne!(missing, partial);
    assert_ne!(partial, complete);
    let ObservationValue::Asr(mut measured) = transcript(covered(0, 600)) else {
        panic!("fixture is an ASR observation")
    };
    measured.unplaced_ranges = Some(otohane_plan::interval::DisjointSpans::empty(source()));
    assert_ne!(
        partial,
        Observation::new(raw(ObservationValue::Asr(measured.clone())), &snapshot).unwrap()
    );
    measured.unplaced_ranges = Some(covered(590, 610));
    assert!(Observation::new(raw(ObservationValue::Asr(measured)), &snapshot).is_err());
    let mut invalid = asr();
    let ObservationValue::Asr(ref mut t) = invalid else {
        panic!("fixture is an ASR observation")
    };
    t.coverage = covered(30, 1000);
    assert!(Observation::new(raw(invalid), &snapshot).is_err());
}

#[test]
fn route_unavailability_and_execution_failure_remain_distinct() {
    let snapshot = support::snapshot(false);
    let failed = |kind| {
        let mut input = raw(asr());
        input.state = ObservationState::Failed {
            requested: ObservationKind::Asr,
            failure: ObservationFailure {
                kind,
                code: "RuntimeError".into(),
                reason: "synthetic failure".into(),
            },
        };
        Observation::new(input, &snapshot).unwrap()
    };
    let unavailable = failed(ObservationFailureKind::Unavailable);
    let execution = failed(ObservationFailureKind::ExecutionFailed);
    assert_ne!(unavailable, execution);
    assert!(!unavailable.can_reuse_cache());
    assert!(!execution.can_reuse_cache());
}

#[test]
fn unknown_models_are_explicit_noncacheable_and_zero_sentinels_are_rejected() {
    let base = method(&[]);
    let model_method = |model| {
        MethodIdentity::new(MethodIdentityInput {
            implementation: base.implementation.clone(),
            parameters: base.parameters.clone(),
            parameters_hash: base.parameters_hash,
            models: std::collections::BTreeMap::from([("asr".into(), model)]),
            runtime: base.runtime.clone(),
            provider: base.provider.as_str().into(),
        })
    };
    assert!(model_method(ModelIdentity::Known { sha256: hash(0) }).is_err());
    assert!(model_method(ModelIdentity::Unknown { reason: " ".into() }).is_err());
    let snapshot = support::snapshot(false);
    let mut input = raw(asr());
    input.method = Some(
        model_method(ModelIdentity::Unknown {
            reason: "provider does not expose model SHA".into(),
        })
        .unwrap(),
    );
    assert!(!Observation::new(input.clone(), &snapshot)
        .unwrap()
        .can_reuse_cache());
    input.method = Some(model_method(ModelIdentity::Known { sha256: hash(9) }).unwrap());
    assert!(Observation::new(input, &snapshot)
        .unwrap()
        .can_reuse_cache());
}

#[test]
fn replay_origin_keeps_original_method_identity_and_unrequested_has_no_origin() {
    let snapshot = support::snapshot(false);
    let mut input = raw(asr());
    let live = Observation::new(input.clone(), &snapshot).unwrap();
    input.origin = Some(ObservationOrigin::Replay { cache_key: hash(8) });
    let replay = Observation::new(input.clone(), &snapshot).unwrap();
    assert_eq!(live.method(), replay.method());
    assert_eq!(
        replay.origin(),
        Some(ObservationOrigin::Replay { cache_key: hash(8) })
    );
    assert_ne!(live, replay);
    input.origin = None;
    assert!(Observation::new(input.clone(), &snapshot).is_err());
    input.state = ObservationState::NotObserved {
        requested: ObservationKind::Asr,
        reason: ObservationAbsence::NotRequested,
    };
    input.method = None;
    assert!(Observation::new(input.clone(), &snapshot).is_ok());
    input.origin = Some(ObservationOrigin::Live);
    assert!(Observation::new(input, &snapshot).is_err());
}
