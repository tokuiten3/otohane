#![cfg(test)]

#[path = "support/method.rs"]
mod method;
mod support;
use method::method;
use otohane_plan::measurement::FindingInput as MeasurementFindingInput;
use otohane_plan::{
    bundle::MediaId, decisions::*, measurement::*, observation::ObservationSubject,
    snapshot::AudioRole, time::Clock,
};
use std::collections::BTreeMap;
use support::{hash, source};

fn make_finding(
    ctx: &MeasurementContext,
    id: &str,
    severity: Severity,
    reason: &str,
) -> otohane_plan::Result<Finding> {
    Finding::new(
        MeasurementFindingInput {
            id: id.into(),
            fingerprint: hash(7),
            severity,
            reason: reason.into(),
        },
        ctx,
    )
}

fn context(required: bool) -> MeasurementContext {
    let snapshot = support::snapshot(false);
    let subject = ObservationSubject {
        role: AudioRole::Edit,
        media_id: Some(MediaId::new("edit").unwrap()),
        range: snapshot.bundle().extent(),
    };
    MeasurementContext::new(MeasurementContextInput {
        id: "measurement-1".into(),
        check_id: "CAL-12".into(),
        target: MeasurementTarget::analysis(&snapshot, subject).unwrap(),
        method: method(&[]),
        required,
        conditions: BTreeMap::from([("coverage".into(), "all channels".into())]),
    })
    .unwrap()
}

#[test]
fn completion_is_derived_from_measurement_state_and_stop_findings() {
    for required in [true, false] {
        let ctx = context(required);
        for (state, blocks) in [
            (
                MeasurementState::Unmeasured {
                    reason: "no valid window".into(),
                },
                required,
            ),
            (MeasurementState::Measured(Vec::<FiniteValue>::new()), false),
            (
                MeasurementState::NotApplicable {
                    reason: "no SE placements".into(),
                },
                false,
            ),
        ] {
            let result = MeasurementResult::new(ctx.clone(), state, vec![]).unwrap();
            assert_eq!(result.blocks_completion(), blocks);
        }
        for severity in [Severity::Report, Severity::Review, Severity::Stop] {
            let finding = make_finding(&ctx, "finding", severity, "synthetic finding").unwrap();
            let result = MeasurementResult::new(
                ctx.clone(),
                MeasurementState::Measured(FiniteValue::new(0.0).unwrap()),
                vec![finding],
            )
            .unwrap();
            assert_eq!(result.blocks_completion(), severity == Severity::Stop);
        }
        assert!(MeasurementResult::<()>::new(
            ctx,
            MeasurementState::Unmeasured { reason: " ".into() },
            vec![]
        )
        .is_err());
    }
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(FiniteValue::new(value).is_err());
    }
    assert_eq!(FiniteValue::new(0.0).unwrap().value(), 0.0);
}

#[test]
fn findings_cannot_cross_measurement_contexts_or_duplicate_ids() {
    let ctx = context(true);
    let finding = make_finding(&ctx, "finding", Severity::Review, "review").unwrap();
    assert!(MeasurementResult::new(
        context(false),
        MeasurementState::Measured(()),
        vec![finding.clone()]
    )
    .is_err());
    assert!(MeasurementResult::new(
        ctx.clone(),
        MeasurementState::Measured(()),
        vec![finding.clone(), finding]
    )
    .is_err());
    assert!(make_finding(&ctx, "finding", Severity::Review, "").is_err());
    assert!(make_finding(&ctx, "finding", Severity::Unmeasured, "no PCM").is_err());
}

#[test]
fn finding_producer_reaches_exact_review_only_decision_acceptance() {
    let ctx = context(true);
    let findings: Vec<_> = [("review", Severity::Review), ("stop", Severity::Stop)]
        .into_iter()
        .map(|(name, severity)| make_finding(&ctx, name, severity, "synthetic").unwrap())
        .collect();
    let registry = FindingRegistry::parse(
        findings
            .iter()
            .map(|finding| otohane_plan::decisions::FindingInput {
                id: finding.id().as_str().into(),
                fingerprint: finding.fingerprint().to_hex(),
                severity: finding.severity(),
            })
            .collect(),
    )
    .unwrap();
    let review = Id::parse("review".into()).unwrap();
    let stop = Id::parse("stop".into()).unwrap();
    assert!(registry
        .validate_acceptance(&review, &hash(7).to_hex())
        .is_ok());
    assert!(registry
        .validate_acceptance(&review, &hash(8).to_hex())
        .is_err());
    assert!(registry
        .validate_acceptance(&stop, &hash(7).to_hex())
        .is_err());
    let unmeasured = MeasurementResult::<()>::new(
        ctx,
        MeasurementState::Unmeasured {
            reason: "no PCM".into(),
        },
        vec![findings[0].clone()],
    )
    .unwrap();
    assert!(unmeasured.blocks_completion());
}

#[test]
fn rendered_measurements_bind_ir_pcm_and_existing_scope() {
    let snapshot = support::snapshot(false);
    let ir = support::voice_timeline(
        snapshot.bundle().clone(),
        Clock::new(1, source().rate()).unwrap(),
        &[("left", 0, 50), ("right", 100, 150)],
    );

    let target =
        MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Seam(0))
            .unwrap();
    assert_eq!(target.snapshot_id(), snapshot.identity());
    assert_eq!(target.ir_hash(), Some(hash(8)));
    assert_eq!(target.pcm_hash(), Some(hash(9)));
    assert_eq!(
        target.scope(),
        &MeasurementScope::Rendered(RenderScope::Seam(0))
    );
    assert!(
        MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Seam(1))
            .is_err()
    );
    assert!(MeasurementTarget::rendered(
        &snapshot,
        &ir,
        hash(8),
        hash(9),
        RenderScope::SePlacement(Id::parse("absent".into()).unwrap())
    )
    .is_err());
}

#[test]
fn rendered_target_rejects_an_ir_from_another_input_bundle() {
    use otohane_plan::bundle::{ChannelBundle, Channels};
    let snapshot = support::snapshot(false);
    let other = support::media("OTHER", source().rate(), 1000, Channels::Stereo);
    let bundle = ChannelBundle::new(source(), other, None, None).unwrap();
    let ir = support::voice_timeline(
        bundle,
        Clock::new(1, source().rate()).unwrap(),
        &[("other", 0, 50)],
    );

    assert!(
        MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Mix).is_err()
    );
}

#[test]
fn not_applicable_measurements_cannot_contain_any_finding() {
    let ctx = context(true);
    for severity in [Severity::Report, Severity::Review, Severity::Stop] {
        let finding = make_finding(&ctx, "finding", severity, "synthetic").unwrap();
        assert!(MeasurementResult::<()>::new(
            ctx.clone(),
            MeasurementState::NotApplicable {
                reason: "no target".into()
            },
            vec![finding.clone()]
        )
        .is_err());
        assert!(MeasurementResult::<()>::new(
            ctx.clone(),
            MeasurementState::Unmeasured {
                reason: "missing PCM".into()
            },
            vec![finding]
        )
        .is_ok());
    }
}
