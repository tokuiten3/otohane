use super::*;
use crate::types::qc_support::{hash, measured_value, pcm, ramp, snapshot, timeline};
use crate::{
    gap_qc::check_voice_gaps,
    physical_qc::{finding_with_id, PcmEncoding, OUTPUT_RATE},
    seam_qc::check_fade_choices,
};
use otohane_plan::{
    snapshot::InputSnapshot,
    timeline::{FadeChoice, FadeFallback, TimelineIr},
};

const QUIET_WINDOW: usize = OUTPUT_RATE as usize / 20;

struct Case {
    snapshot: InputSnapshot,
    ir: TimelineIr,
    fades: Vec<MeasurementResult<FadeChoice>>,
    gaps: Vec<MeasurementResult<VoiceGapMetric>>,
}

fn case(gap: i64, frames: i64, fallback: FadeFallback, active: bool) -> Case {
    let snapshot = snapshot(3, 144_000);
    let ir = timeline(gap, Some(ramp(frames, fallback)));
    let center = ir.seams()[1].at.value() as usize;
    let mut samples = vec![[0.005; 2]; ir.length() as usize];
    if active {
        samples[center - QUIET_WINDOW..center].fill([0.03, -0.03]);
    }
    let voice = pcm(samples.as_flattened(), PcmEncoding::Pcm24);
    let fades = check_fade_choices(&snapshot, &ir, hash(8), &voice).unwrap();
    let gaps = check_voice_gaps(&snapshot, &ir, hash(8), &voice, None, None).unwrap();
    Case {
        snapshot,
        ir,
        fades,
        gaps,
    }
}

fn with_finding<T>(
    context: MeasurementContext,
    state: MeasurementState<T>,
    severity: Severity,
    reason: &str,
) -> MeasurementResult<T> {
    let finding = finding_with_id(
        &context,
        context.id().as_str().into(),
        severity,
        reason.into(),
    )
    .unwrap();
    MeasurementResult::new(context, state, vec![finding]).unwrap()
}
fn protected_metric(result: &MeasurementResult<VoiceGapMetric>) -> (usize, f64, f64, f64) {
    let VoiceGapMetric::ProtectedShortFade {
        program_frame,
        fallback_fade_ms,
        adjacent_voice_db,
        gap_ms,
    } = measured_value(result)
    else {
        panic!("expected a protected short fade measurement");
    };
    (
        *program_frame,
        *fallback_fade_ms,
        *adjacent_voice_db,
        *gap_ms,
    )
}

fn assert_demoted(
    result: &MeasurementResult<FadeChoice>,
    original: &MeasurementResult<FadeChoice>,
    cover: &MeasurementResult<VoiceGapMetric>,
) {
    assert_eq!(result.context().id(), original.context().id());
    assert_eq!(result.context().target(), original.context().target());
    assert_eq!(result.state(), original.state());
    let [report] = result.findings() else {
        panic!("expected one report")
    };
    let [review] = original.findings() else {
        panic!("expected one review")
    };
    assert_eq!(report.id(), review.id());
    assert_eq!(report.reason(), review.reason());
    assert_eq!(report.severity(), Severity::Report);
    assert_ne!(report.fingerprint(), review.fingerprint());
    let conditions = result.context().conditions();
    assert_eq!(
        conditions["review_covered_by"],
        cover.context().id().as_str()
    );
    assert_eq!(
        conditions["review_covered_by_fingerprint"],
        cover.findings()[0].fingerprint().to_hex()
    );
}

#[test]
fn fade_review_thresholds() {
    use FadeFallback::{ProtectedAudio, ShortBody};
    for (gap, frames, fallback, active, cover) in [
        (0, 240, ProtectedAudio, true, true),
        (24_000, 144, ProtectedAudio, false, true),
        (0, 144, ProtectedAudio, false, false),
        (23_999, 144, ProtectedAudio, false, false),
        (0, 241, ProtectedAudio, true, false),
        (0, 144, ShortBody, true, false),
    ] {
        let Case { fades, gaps, .. } = case(gap, frames, fallback, active);
        assert_eq!(fades.len(), 1);
        assert_eq!(fades[0].findings()[0].severity(), Severity::Review);
        assert_eq!(gaps.len(), usize::from(cover));
        let resolved = resolve(fades.clone(), &gaps).unwrap();
        if !cover {
            assert_eq!(resolved, fades);
            continue;
        }
        let (frame, ms, db, gap_ms) = protected_metric(&gaps[0]);
        assert_eq!(
            (frame, ms, gap_ms),
            (72_000, frames as f64 / 48.0, gap as f64 / 48.0)
        );
        assert!(if active { db > -42.0 } else { db < -42.0 });
        assert_demoted(&resolved[0], &fades[0], &gaps[0]);
        assert_eq!(gaps[0].findings()[0].severity(), Severity::Review);
        assert_eq!(resolve(resolved.clone(), &gaps).unwrap(), resolved);
    }
}
#[test]
fn review_cover_binds_target_state_severity_and_reason() {
    let Case {
        snapshot: snap,
        ir,
        fades,
        gaps,
    } = case(0, 144, FadeFallback::ProtectedAudio, true);
    let cover = &gaps[0];
    let bound = cover.context();
    let reason = cover.findings()[0].reason();
    let review = Severity::Review;
    let make = |ctx, state, severity| with_finding(ctx, state, severity, reason);
    assert!(resolve(vec![], &gaps).unwrap().is_empty());
    assert!(resolve(fades.clone(), &[cover.clone(), cover.clone()]).is_err());
    for (state, severity) in [
        (cover.state().clone(), Severity::Report),
        (cover.state().clone(), Severity::Stop),
        (
            MeasurementState::Unmeasured {
                reason: "not rendered".into(),
            },
            review,
        ),
    ] {
        assert_eq!(
            resolve(fades.clone(), &[make(bound.clone(), state, severity)]).unwrap(),
            fades
        );
    }
    let context = |s: &InputSnapshot, ir_hash, index, check, method| {
        crate::types::RenderMeasurement::new(s, &ir, ir_hash, hash(9), method)
            .unwrap()
            .seam(index, check, false, [])
            .unwrap()
    };
    let other_snapshot = snapshot(2, 144_000);
    for (index, snap, ir_hash) in [
        (0, &snap, hash(8)),
        (1, &snap, hash(8)),
        (1, &snap, hash(7)),
        (1, &other_snapshot, hash(8)),
    ] {
        let ctx = context(
            snap,
            ir_hash,
            index,
            "protected_short_fade",
            bound.method().clone(),
        );
        let result = resolve(fades.clone(), &[make(ctx, cover.state().clone(), review)]);
        if index == 0 {
            assert_eq!(result.unwrap(), fades);
        } else {
            assert!(result.is_err());
        }
    }
    let changed = with_finding(
        bound.clone(),
        cover.state().clone(),
        review,
        "changed reason",
    );
    let first = resolve(fades.clone(), &gaps).unwrap();
    let second = resolve(fades.clone(), std::slice::from_ref(&changed)).unwrap();
    assert_demoted(&second[0], &fades[0], &changed);
    assert_ne!(
        first[0].findings()[0].fingerprint(),
        second[0].findings()[0].fingerprint()
    );
    let later = with_finding(
        context(
            &snap,
            hash(8),
            2,
            "fade-choice",
            fades[0].context().method().clone(),
        ),
        fades[0].state().clone(),
        review,
        fades[0].findings()[0].reason(),
    );
    let ordered = vec![later.clone(), fades[0].clone()];
    assert_eq!(resolve(ordered.clone(), &gaps).unwrap()[0], later);
    let extra = make(
        context(
            &snap,
            hash(8),
            2,
            "protected_short_fade",
            bound.method().clone(),
        ),
        cover.state().clone(),
        review,
    );
    let resolved = resolve(ordered, std::slice::from_ref(&extra)).unwrap();
    assert_demoted(&resolved[0], &later, &extra);
    assert_eq!(resolved[1], fades[0]);
    let unrelated = with_finding(
        crate::types::RenderMeasurement::new(&snap, &ir, hash(8), hash(9), bound.method().clone())
            .unwrap()
            .context(
                RenderScope::Voice,
                "voice.gap.digital_zero_hole.0-4800".into(),
                "voice.gap.digital_zero_hole",
                false,
                [],
            )
            .unwrap(),
        MeasurementState::Measured(VoiceGapMetric::DigitalZeroHole {
            duration_ms: 100.0,
            program_range: 0..4800,
        }),
        review,
        "zero run",
    );
    let fingerprint = unrelated.findings()[0].fingerprint();
    let mut all = gaps;
    all.push(unrelated);
    assert_eq!(resolve(fades, &all).unwrap(), first);
    assert_eq!(all[1].findings()[0].fingerprint(), fingerprint);
    assert_eq!(all[1].findings()[0].severity(), review);
}
