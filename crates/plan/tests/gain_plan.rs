#![cfg(test)]

use otohane_plan::*;
mod support;
use bundle::Channels;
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

#[test]
fn producer_to_gain_consumers_and_unmeasured() {
    let input = [
        producer("A", Some(-20.0), -5.04),
        producer("B", Some(-18.0), -8.0),
    ];
    let GainOutcome::Ready(plan) = test_plan(&request(&input)).unwrap() else {
        panic!("expected plan")
    };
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
        let GainOutcome::Ready(p) = test_plan(&request(&input)).unwrap() else {
            panic!()
        };
        assert_eq!(p.tracks.as_slice()[0].offset_db, expected);
    }
    let input = [producer("A", Some(-20.0), -1.05)];
    let GainOutcome::Ready(p) = test_plan(&request(&input)).unwrap() else {
        panic!()
    };
    assert_eq!(p.common_gain.db(), 0.0);
    assert_eq!(
        se_mix_gain(p.common_gain.db(), -0.15, 0.0).unwrap().db(),
        -0.2
    );
    let input_tenth = [producer("A", Some(-20.0), -1.1)];
    let GainOutcome::Ready(p_tenth) = test_plan(&request(&input_tenth)).unwrap() else {
        panic!()
    };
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
    let GainOutcome::InvalidInputs { issues } =
        gain_plan::plan(&id("work"), &expected, &tracks).unwrap()
    else {
        panic!("expected issues")
    };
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
        assert!(issues.contains(&issue), "missing {issue:?}: {issues:?}");
    }

    let single = [producer("A", Some(-20.0), -4.0)];
    let mut tracks = request(&single);
    tracks[0].audible = false;
    let GainOutcome::InvalidInputs { issues } = test_plan(&tracks).unwrap() else {
        panic!()
    };
    assert_eq!(
        issues,
        vec![GainInputIssue::Inaudible { track_id: id("A") }]
    );
    let GainOutcome::InvalidInputs { issues } = gain_plan::plan(&id("work"), &[], &[]).unwrap()
    else {
        panic!()
    };
    assert_eq!(issues, vec![GainInputIssue::NoExpectedTracks]);
    let other = [producer_in_work("other", "A", Some(-20.0), -4.0)];
    let GainOutcome::InvalidInputs { issues } =
        gain_plan::plan(&id("work"), &[id("A")], &request(&other)).unwrap()
    else {
        panic!()
    };
    assert!(issues.contains(&GainInputIssue::MissingTrack { track_id: id("A") }));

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
    let GainOutcome::InvalidInputs { issues } = test_plan(&tracks).unwrap() else {
        panic!()
    };
    for issue in [
        GainInputIssue::TargetMismatch { track_id: id("A") },
        GainInputIssue::StopFinding { track_id: id("B") },
        GainInputIssue::NotApplicable {
            track_id: id("C"),
            reason: "no voice".into(),
        },
        GainInputIssue::Inaudible { track_id: id("C") },
    ] {
        assert!(issues.contains(&issue));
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
