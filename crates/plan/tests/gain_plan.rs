#![cfg(test)]

use otohane_plan::*;
mod support;
use bundle::Channels;
use edit::{GainReference, DEFAULT_PEAK_CEILING_DBFS};
use gain_plan::*;
use interval::{AssetRange, SourceRange};
use measurement::*;
use se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId};
use snapshot::InputSnapshot;
use std::collections::BTreeMap;
use support::{hash, method::method, source};
use time::{Asset, Clock, Program, ProgramFrame};
use timeline::{ClipRequest, ItemRequest, TimelineIr};

type Measured = (InputSnapshot, MeasurementResult<RetainedVoice>);

fn producer_in_work(work: &str, track: &str, loudness: Option<f64>, peak: f64) -> Measured {
    let raw = support::binding(work, track, "edit", hash(1), source(), 1000);
    let snapshot = InputSnapshot::new(support::bound_input(raw, Channels::Stereo, None)).unwrap();
    let ir = support::voice_timeline(
        snapshot.bundle().clone(),
        Clock::new(1, source().rate()).unwrap(),
        &[("voice", 0, 50)],
    );
    let context = MeasurementContext::new(MeasurementContextInput {
        id: format!("measurement-{track}"),
        check_id: "retained-voice".into(),
        target: MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Voice)
            .unwrap(),
        method: method(&[]),
        required: true,
        conditions: BTreeMap::new(),
    })
    .unwrap();
    let state = match loudness {
        Some(loudness) => MeasurementState::Measured(RetainedVoice {
            integrated_lufs: FiniteValue::new(loudness).unwrap(),
            sample_peak_dbfs: FiniteValue::new(peak).unwrap(),
        }),
        None => MeasurementState::Unmeasured {
            reason: "meter has no valid windows".into(),
        },
    };
    (
        snapshot,
        MeasurementResult::new(context, state, vec![]).unwrap(),
    )
}

fn producer(track: &str, loudness: Option<f64>, peak: f64) -> Measured {
    producer_in_work("work", track, loudness, peak)
}
fn request(input: &[Measured]) -> Vec<TrackMeasurement<'_>> {
    input
        .iter()
        .map(|(snapshot, measurement)| TrackMeasurement {
            snapshot,
            measurement,
            audible: true,
        })
        .collect()
}
fn id(text: &str) -> decisions::Id {
    decisions::Id::parse(text.into()).unwrap()
}
fn test_plan(tracks: &[TrackMeasurement<'_>]) -> Result<GainOutcome> {
    let expected: Vec<_> = tracks
        .iter()
        .map(|t| t.snapshot.source_binding().track_id().clone())
        .collect();
    gain_plan::plan(&id("work"), &expected, tracks)
}
fn plan_against(reference: &GainReference, measured: &Measured) -> Result<GainOutcome> {
    plan_with_reference(
        &id("work"),
        measured.0.source_binding().track_id(),
        &TrackMeasurement {
            snapshot: &measured.0,
            measurement: &measured.1,
            audible: true,
        },
        reference,
    )
}
fn ready(outcome: Result<GainOutcome>) -> GainPlan {
    match outcome.unwrap() {
        GainOutcome::Ready(plan) => plan,
        other => panic!("expected plan: {other:?}"),
    }
}
fn issues(outcome: Result<GainOutcome>) -> Vec<GainInputIssue> {
    match outcome.unwrap() {
        GainOutcome::InvalidInputs { issues } => issues,
        other => panic!("expected issues: {other:?}"),
    }
}

#[test]
fn producer_to_gain_consumers_and_unmeasured() {
    let input = [
        producer("A", Some(-20.0), -5.04),
        producer("B", Some(-18.0), -8.0),
    ];
    let plan = ready(test_plan(&request(&input)));
    assert_eq!(plan.median_lufs, -19.0);
    assert_eq!(plan.common_gain.db(), 3.0);
    assert_eq!(
        plan.tracks
            .iter()
            .map(|t| (t.offset_db, t.voice_gain.db()))
            .collect::<Vec<_>>(),
        vec![(1.0, 4.0), (-1.0, 2.0)]
    );
    assert_eq!(
        se_mix_gain(plan.common_gain.db(), -1.25, 0.0).unwrap().db(),
        1.8
    );
    let material = support::material(input[0].0.bundle().clone());
    let clip = ClipRequest::new(
        "consumer",
        material,
        SourceRange::from_values(source(), 0, 50).unwrap(),
        plan.tracks.as_slice()[0].voice_gain,
    )
    .unwrap();
    let asset_clock = Clock::<Asset>::new(7, source().rate()).unwrap();
    let asset = SeAsset::new(
        asset_clock,
        support::media("se", source().rate(), 20, Channels::Mono),
    )
    .unwrap();
    let program_clock = Clock::<Program>::new(1, source().rate()).unwrap();
    let placement = SePlacement::once(
        SePlacementId::new("placement").unwrap(),
        asset,
        AssetRange::from_values(asset_clock, 0, 20).unwrap(),
        ProgramFrame::new(program_clock, 0).unwrap(),
        se_mix_gain(plan.common_gain.db(), -1.25, 0.0).unwrap(),
        Pan::center(),
    )
    .unwrap();
    let consumer = TimelineIr::new(
        program_clock,
        vec![ItemRequest::Voice(clip)],
        vec![],
        vec![placement],
    )
    .unwrap();
    assert_eq!(consumer.items()[0].voice().unwrap().gain().db(), 4.0);
    assert_eq!(consumer.se()[0].gain().db(), 1.8);

    let missing = [producer("A", Some(-20.0), -5.0), producer("B", None, -8.0)];
    let outcome = test_plan(&request(&missing)).unwrap();
    assert!(
        matches!(&outcome, GainOutcome::InvalidInputs { issues } if issues.contains(&GainInputIssue::Unmeasured { track_id: id("B"), reason: "meter has no valid windows".into() }))
    );
}
#[test]
fn half_up_clamp_and_limits() {
    for (loudness, expected) in [(-20.1, 0.1), (-19.9, -0.1)] {
        let input = [
            producer("A", Some(loudness), -5.0),
            producer("B", Some(-20.0), -5.0),
        ];
        let p = ready(test_plan(&request(&input)));
        assert_eq!(p.tracks.as_slice()[0].offset_db, expected);
    }
    let input = [producer("A", Some(-20.0), -1.05)];
    let p = ready(test_plan(&request(&input)));
    assert_eq!(p.common_gain.db(), 0.0);
    assert_eq!(
        se_mix_gain(p.common_gain.db(), -0.15, 0.0).unwrap().db(),
        -0.2
    );
    let input_tenth = [producer("A", Some(-20.0), -1.1)];
    let p_tenth = ready(test_plan(&request(&input_tenth)));
    assert_eq!(p_tenth.common_gain.db(), 0.1);
    assert_eq!(
        se_mix_gain(p_tenth.common_gain.db(), -0.15, 0.0)
            .unwrap()
            .db(),
        -0.1
    );
    let clamped = [producer("A", Some(-20.0), -40.0)];
    let out = test_plan(&request(&clamped)).unwrap();
    assert!(matches!(
        out,
        GainOutcome::CommonOutOfRange {
            requested_db: 39.0,
            clamped_quantized_db: 30.0,
            ..
        }
    ));
}

#[test]
fn validation_collects_all_work_membership_measurement_and_mute_issues() {
    let input = [
        producer("A", None, -1.0),
        producer("B", Some(-20.0), -8.0),
        producer_in_work("other", "B", Some(-18.0), -9.0),
        producer("X", Some(-19.0), -6.0),
    ];
    let mut tracks = request(&input);
    tracks[0].audible = false;
    let expected = [id("A"), id("B"), id("C"), id("C")];
    let found = issues(gain_plan::plan(&id("work"), &expected, &tracks));
    for issue in [
        GainInputIssue::DuplicateExpectedTrack { track_id: id("C") },
        GainInputIssue::Inaudible { track_id: id("A") },
        GainInputIssue::Unmeasured {
            track_id: id("A"),
            reason: "meter has no valid windows".into(),
        },
        GainInputIssue::DuplicateMeasurement { track_id: id("B") },
        GainInputIssue::WrongWork {
            track_id: id("B"),
            actual_work_id: id("other"),
        },
        GainInputIssue::UnexpectedTrack { track_id: id("X") },
        GainInputIssue::MissingTrack { track_id: id("C") },
    ] {
        assert!(found.contains(&issue), "missing {issue:?}: {found:?}");
    }

    let single = [producer("A", Some(-20.0), -4.0)];
    let mut tracks = request(&single);
    tracks[0].audible = false;
    let found = issues(test_plan(&tracks));
    assert_eq!(found, vec![GainInputIssue::Inaudible { track_id: id("A") }]);
    let found = issues(gain_plan::plan(&id("work"), &[], &[]));
    assert_eq!(found, vec![GainInputIssue::NoExpectedTracks]);
    let other = [producer_in_work("other", "A", Some(-20.0), -4.0)];
    let found = issues(gain_plan::plan(&id("work"), &[id("A")], &request(&other)));
    assert!(found.contains(&GainInputIssue::MissingTrack { track_id: id("A") }));

    let input = [
        producer("A", Some(-20.0), -4.0),
        producer("B", Some(-20.0), -4.0),
        producer("C", Some(-20.0), -4.0),
    ];
    let ctx = input[0].1.context();
    let ir = support::voice_timeline(
        input[0].0.bundle().clone(),
        Clock::new(1, source().rate()).unwrap(),
        &[("voice", 0, 50)],
    );
    let wrong_context = MeasurementContext::new(MeasurementContextInput {
        id: "wrong".into(),
        check_id: "wrong".into(),
        target: MeasurementTarget::rendered(&input[0].0, &ir, hash(8), hash(9), RenderScope::Mix)
            .unwrap(),
        method: ctx.method().clone(),
        required: true,
        conditions: BTreeMap::new(),
    })
    .unwrap();
    let measured = RetainedVoice {
        integrated_lufs: FiniteValue::new(-20.0).unwrap(),
        sample_peak_dbfs: FiniteValue::new(-4.0).unwrap(),
    };
    let wrong = MeasurementResult::new(
        wrong_context,
        MeasurementState::Measured(measured.clone()),
        vec![],
    )
    .unwrap();
    let ctx = input[1].1.context().clone();
    let stop = Finding::new(
        measurement::FindingInput {
            id: "stop".into(),
            fingerprint: hash(7),
            severity: decisions::Severity::Stop,
            reason: "invalid PCM".into(),
        },
        &ctx,
    )
    .unwrap();
    let failed =
        MeasurementResult::new(ctx, MeasurementState::Measured(measured), vec![stop]).unwrap();
    let not_applicable = MeasurementResult::new(
        input[2].1.context().clone(),
        MeasurementState::<RetainedVoice>::NotApplicable {
            reason: "no voice".into(),
        },
        vec![],
    )
    .unwrap();
    let tracks = [
        TrackMeasurement {
            snapshot: &input[0].0,
            measurement: &wrong,
            audible: true,
        },
        TrackMeasurement {
            snapshot: &input[1].0,
            measurement: &failed,
            audible: true,
        },
        TrackMeasurement {
            snapshot: &input[2].0,
            measurement: &not_applicable,
            audible: false,
        },
    ];
    let found = issues(test_plan(&tracks));
    for issue in [
        GainInputIssue::TargetMismatch { track_id: id("A") },
        GainInputIssue::StopFinding { track_id: id("B") },
        GainInputIssue::NotApplicable {
            track_id: id("C"),
            reason: "no voice".into(),
        },
        GainInputIssue::Inaudible { track_id: id("C") },
    ] {
        assert!(found.contains(&issue));
    }
}

#[test]
fn existing_net_gains_share_fader_without_requantizing_inputs() {
    let gains = [GainDb::new(31.0).unwrap(), GainDb::new(-29.0).unwrap()];
    let result = split_net_gains(&gains).unwrap();
    assert_eq!(result.fader.db(), 1.0);
    assert_eq!(
        result
            .placements
            .iter()
            .map(|p| p.net.db())
            .collect::<Vec<_>>(),
        vec![31.0, -29.0]
    );
    assert_eq!(
        result
            .placements
            .iter()
            .map(|p| p.region.db())
            .collect::<Vec<_>>(),
        vec![30.0, -30.0]
    );

    let incompatible = [GainDb::new(-31.0).unwrap(), GainDb::new(31.0).unwrap()];
    let error = split_net_gains(&incompatible).unwrap_err();
    assert_eq!(error, Error::Invalid("se_track_gain_unresolved"));

    let existing = [GainDb::new(1.234).unwrap(), GainDb::new(-2.345).unwrap()];
    let result = split_net_gains(&existing).unwrap();
    assert_eq!(
        result
            .placements
            .iter()
            .map(|p| p.net.db())
            .collect::<Vec<_>>(),
        vec![1.234, -2.345]
    );
    assert_eq!(
        result
            .placements
            .iter()
            .map(|p| p.region.db())
            .collect::<Vec<_>>(),
        vec![1.2, -2.3]
    );

    let empty = split_net_gains(&[]).unwrap();
    assert_eq!(empty.fader, GainDb::unity());
    assert!(empty.placements.is_empty());
}

#[test]
fn freezing_a_gain_reference_requires_a_reachable_output_under_the_ceiling() {
    let ceiling = DEFAULT_PEAK_CEILING_DBFS;
    let frozen = freeze_gain_reference(-25.0, -5.0, -23.0, ceiling).unwrap();
    assert_eq!(frozen.voice_median_lufs, -25.0);
    assert_eq!(frozen.output_lufs, -23.0);
    assert_eq!(frozen.peak_ceiling_dbfs, -1.0);
    let at_ceiling = freeze_gain_reference(-25.0, -3.0, -23.0, ceiling).unwrap();
    assert_eq!(at_ceiling.output_lufs, -23.0);
    assert_eq!(
        freeze_gain_reference(-25.0, -2.5, -23.0, ceiling),
        Err(Error::Invalid("gain_reference_unreachable"))
    );
    assert!(freeze_gain_reference(f64::NAN, -5.0, -23.0, -1.0).is_err());
    assert!(freeze_gain_reference(-25.0, -5.0, -23.0, 0.5).is_err());
}

#[test]
fn a_reference_keeps_the_common_gain_across_tracks_and_stops_above_its_ceiling() {
    let reference = GainReference::new(-25.0, -23.0, DEFAULT_PEAK_CEILING_DBFS).unwrap();
    for (track, loudness, peak, offset, voice_gain) in [
        ("Tr1", -25.0, -5.0, 0.0, 2.0),
        ("Tr2", -27.0, -6.0, 2.0, 4.0),
    ] {
        let plan = ready(plan_against(
            &reference,
            &producer(track, Some(loudness), peak),
        ));
        assert_eq!(plan.median_lufs, -25.0);
        assert_eq!(plan.common_gain.db(), 2.0);
        assert_eq!(plan.tracks[0].offset_db, offset);
        assert_eq!(plan.tracks[0].voice_gain.db(), voice_gain);
    }
    let too_loud = producer("Tr3", Some(-27.0), -3.5);
    assert_eq!(
        plan_against(&reference, &too_loud),
        Err(Error::Invalid("gain_reference_unreachable"))
    );
}

#[test]
fn a_reference_rejects_a_peak_that_only_quantization_lifts_over_the_ceiling() {
    let reference = GainReference::new(-25.0, -23.04, DEFAULT_PEAK_CEILING_DBFS).unwrap();
    assert_eq!(
        plan_against(&reference, &producer("Tr1", Some(-25.06), -3.02)),
        Err(Error::Invalid("gain_reference_unreachable"))
    );
}

#[test]
fn a_reference_plan_reports_invalid_inputs_and_an_out_of_range_common_gain() {
    let reference = GainReference::new(-25.0, -23.0, DEFAULT_PEAK_CEILING_DBFS).unwrap();
    let (snapshot, measurement) = producer_in_work("other", "Tr2", None, -5.0);
    let found = issues(plan_with_reference(
        &id("work"),
        &id("Tr1"),
        &TrackMeasurement {
            snapshot: &snapshot,
            measurement: &measurement,
            audible: false,
        },
        &reference,
    ));
    for issue in [
        GainInputIssue::MissingTrack {
            track_id: id("Tr1"),
        },
        GainInputIssue::WrongWork {
            track_id: id("Tr2"),
            actual_work_id: id("other"),
        },
        GainInputIssue::Inaudible {
            track_id: id("Tr2"),
        },
    ] {
        assert!(found.contains(&issue), "missing {issue:?}: {found:?}");
    }

    let extreme = GainReference::new(-60.0, -20.0, -1.0).unwrap();
    assert!(matches!(
        plan_against(&extreme, &producer("Tr1", Some(-60.0), -50.0)).unwrap(),
        GainOutcome::CommonOutOfRange {
            requested_db: 40.0,
            clamped_quantized_db: 30.0,
            ..
        }
    ));
}

#[test]
fn ceiling_gain_floors_to_a_tenth_and_keeps_an_exact_tenth() {
    for (peak, expected) in [(-3.06, 2.0), (-0.54, -0.5), (-2.3, 1.3)] {
        let plan = ready(test_plan(&request(&[producer("Tr1", Some(-24.0), peak)])));
        assert_eq!(plan.common_gain.db(), expected);
        assert_eq!(plan.tracks[0].voice_gain.db(), expected);
    }
}
