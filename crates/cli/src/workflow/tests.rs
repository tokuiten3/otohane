use super::*;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
    decisions::*,
    measurement::{MeasurementResult, MeasurementState, MeasurementTarget},
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
};

fn hash(n: u8) -> ContentHash {
    ContentHash::parse_hex(&format!("{n:02x}").repeat(32)).unwrap()
}
fn binding() -> BindingInput {
    BindingInput {
        work_id: "work".into(),
        track_id: "track".into(),
        source_id: "edit".into(),
        sha256: hash(1).to_hex(),
        clock: Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap(),
        frame_count: 1000,
    }
}
fn snapshot(id: u8) -> InputSnapshot {
    let b = binding();
    let edit = MediaAsset::new(
        MediaId::new("edit").unwrap(),
        b.clock.rate(),
        1000,
        Channels::Stereo,
    )
    .unwrap();
    InputSnapshot::new(InputSnapshotInput {
        identity: hash(id),
        source: SourceBinding::parse(b.clone()).unwrap(),
        bundle: ChannelBundle::new(b.clock, edit.clone(), None, None).unwrap(),
        audio: vec![AudioIdentity::new(AudioRole::Edit, edit, hash(1), b.clock).unwrap()],
        config: hash(4),
        script: hash(5),
        profile: VersionedContent::new("profile".into(), "1".into(), hash(6)).unwrap(),
        se_labels: None,
        se_catalog: None,
    })
    .unwrap()
}
fn required_measurements() -> BTreeSet<Id> {
    [Id::parse("measurement".into()).unwrap()].into()
}

fn referral(subject: &str) -> Referral {
    let recommended = Id::parse("keep".into()).unwrap();
    Referral {
        subject_id: Id::parse(subject.into()).unwrap(),
        reason: "The evidence conflicts at the edit boundary.".into(),
        candidates: vec![
            ReferralCandidate {
                id: recommended.clone(),
                description: "Keep the first onset.".into(),
            },
            ReferralCandidate {
                id: Id::parse("cut".into()).unwrap(),
                description: "Remove the first onset.".into(),
            },
        ],
        recommended,
    }
}

fn measurement(
    snapshot: &InputSnapshot,
    state: MeasurementState<()>,
    severity: Option<Severity>,
) -> MeasurementResult<()> {
    measurement_of_check("measurement", snapshot, state, severity)
}

fn measurement_of_check(
    check_id: &str,
    snapshot: &InputSnapshot,
    state: MeasurementState<()>,
    severity: Option<Severity>,
) -> MeasurementResult<()> {
    use otohane_plan::{
        measurement::{
            Finding, FindingInput, MeasurementContext, MeasurementContextInput, RenderScope,
        },
        observation::{MethodIdentity, MethodIdentityInput},
        timeline::{GapPurpose, ItemRequest, SilentGap, TimelineIr},
    };
    use std::collections::BTreeMap;
    let gap = SilentGap::new(1, GapPurpose::DeclaredPause, "program").unwrap();
    let ir = TimelineIr::new(
        Clock::new(2, SampleRate::new(48_000).unwrap()).unwrap(),
        vec![ItemRequest::Silence(gap)],
        vec![],
        vec![],
    )
    .unwrap();
    let target =
        MeasurementTarget::rendered(snapshot, &ir, hash(6), hash(7), RenderScope::Mix).unwrap();
    let version = VersionedContent::new("meter".into(), "1".into(), hash(9)).unwrap();
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: version.clone(),
        parameters: BTreeMap::new(),
        parameters_hash: hash(9),
        models: BTreeMap::new(),
        runtime: version,
        provider: "test".into(),
    })
    .unwrap();
    let context = MeasurementContext::new(MeasurementContextInput {
        id: "measurement".into(),
        check_id: check_id.into(),
        target,
        method,
        required: true,
        conditions: BTreeMap::new(),
    })
    .unwrap();
    let findings = severity
        .into_iter()
        .map(|severity| {
            Finding::new(
                FindingInput {
                    id: "finding".into(),
                    fingerprint: hash(8),
                    severity,
                    reason: "reason".into(),
                },
                &context,
            )
            .unwrap()
        })
        .collect();
    MeasurementResult::new(context, state, findings).unwrap()
}

fn check(
    snapshot: &InputSnapshot,
    required: &BTreeSet<Id>,
    measurements: Vec<MeasurementResult<()>>,
    referrals: Vec<Referral>,
) -> Result<(Status, Vec<OutcomeReason>, &'static str), WorkflowError> {
    check_rendered_output(
        snapshot,
        required,
        BuildOutput {
            artifact: "draft",
            measurements,
            referrals,
        },
    )
}

#[test]
fn measurement_results_make_rendered_output_incomplete() {
    let snapshot = snapshot(3);
    let required = required_measurements();
    for (state, severity, reason) in [
        (
            MeasurementState::Measured(()),
            Some(Severity::Stop),
            OutcomeReason::Stop("finding".into()),
        ),
        (
            MeasurementState::Unmeasured {
                reason: "missing".into(),
            },
            None,
            OutcomeReason::RequiredUnmeasured("measurement".into()),
        ),
        (
            MeasurementState::Measured(()),
            Some(Severity::Review),
            OutcomeReason::Review("finding".into()),
        ),
    ] {
        let result = check(
            &snapshot,
            &required,
            vec![measurement(&snapshot, state, severity)],
            vec![],
        )
        .unwrap();
        assert_eq!(
            (result.0, result.0.exit_code(), result.1),
            (Status::Incomplete, 2, vec![reason])
        );
    }
}

#[test]
fn build_waits_for_an_explicit_referral_on_a_review() {
    let snapshot = snapshot(3);
    let required = required_measurements();
    let measured = measurement(
        &snapshot,
        MeasurementState::Measured(()),
        Some(Severity::Review),
    );
    let run_with = |referrals| check(&snapshot, &required, vec![measured.clone()], referrals);
    let valid = referral("finding");
    let pending = run_with(vec![valid.clone()]).unwrap();
    assert_eq!(pending.0.exit_code(), 3);
    assert_eq!(
        pending.1,
        vec![
            OutcomeReason::Review("finding".into()),
            OutcomeReason::Referred(valid.clone())
        ]
    );
    assert_eq!(run_with(vec![]).unwrap().0, Status::Incomplete);
    for invalid in [vec![referral("unrelated")], vec![valid.clone(), valid]] {
        let error = run_with(invalid).unwrap_err();
        assert_eq!(
            (error.status().exit_code(), error.reason()),
            (2, ErrorReason::InvalidReferral)
        );
    }
}

#[test]
fn required_measurements_are_selected_before_build() {
    let snapshot = snapshot(3);
    let mut required = required_measurements();
    let measured = measurement(&snapshot, MeasurementState::Measured(()), None);
    let run_with =
        |required: &BTreeSet<Id>, measurements| check(&snapshot, required, measurements, vec![]);

    let complete = run_with(&required, vec![measured.clone()]).unwrap();
    assert_eq!(complete.0.exit_code(), 0);
    let missing = run_with(&required, vec![]).unwrap();
    assert_eq!(missing.0.exit_code(), 2);
    assert_eq!(
        missing.1,
        vec![OutcomeReason::RequiredMissing("measurement".into())]
    );
    let not_applicable = measurement(
        &snapshot,
        MeasurementState::NotApplicable {
            reason: "no applicable region".into(),
        },
        None,
    );
    assert_eq!(
        run_with(&required, vec![not_applicable])
            .unwrap()
            .0
            .exit_code(),
        0
    );

    assert!(matches!(
        run_with(&required, vec![measured.clone(), measured.clone()]),
        Err(WorkflowError::InvalidBuildOutput)
    ));
    let additional_measurement = Id::parse("another-measurement".into()).unwrap();
    required.insert(additional_measurement.clone());
    let partial = run_with(&required, vec![measured.clone()]).unwrap();
    assert_eq!(partial.0.exit_code(), 2);
    assert_eq!(
        partial.1,
        vec![OutcomeReason::RequiredMissing("another-measurement".into())]
    );
    required.remove(&additional_measurement);
    let other_check = measurement_of_check(
        "other-check",
        &snapshot,
        MeasurementState::Measured(()),
        None,
    );
    assert!(matches!(
        run_with(&required, vec![other_check]),
        Err(WorkflowError::InvalidBuildOutput)
    ));
}
