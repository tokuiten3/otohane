use super::*;
use crate::{
    gap_qc::{check_voice_gaps, protected_fade_reviews, VoiceGapMetric},
    qc_support::{hash, measured_value, ramp, snapshot, timeline, voice_wav},
};
use otohane_plan::timeline::FadeFallback;

const QUIET_WINDOW: usize = OUTPUT_RATE as usize / 20;

struct Case {
    uncovered: Vec<MeasurementResult<FadeChoice>>,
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
    let voice = voice_wav(samples.as_flattened());
    let rendered = crate::RenderedVoice {
        binding: &otohane_plan::measurement::RenderBinding::new(&snapshot, &ir, hash(8)).unwrap(),
        pcm: &voice.pcm,
    };
    let gaps = check_voice_gaps(rendered, None, None).unwrap();
    let check = |covers: &_| check_fade_choices(rendered, covers).unwrap();
    let uncovered = check(&BTreeMap::new());
    let fades = check(&protected_fade_reviews(&gaps));
    Case {
        uncovered,
        fades,
        gaps,
    }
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
    assert_eq!(conditions.len(), 3);
    assert_eq!(conditions["contract"], "CAL-10");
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
        let Case {
            uncovered,
            fades,
            gaps,
        } = case(gap, frames, fallback, active);
        assert_eq!(uncovered.len(), 1);
        assert_eq!(uncovered[0].context().conditions().len(), 1);
        let review = &uncovered[0].findings()[0];
        assert_eq!(review.severity(), Severity::Review);
        assert_eq!(review.id().as_str(), "voice.seam.fade-choice.1");
        assert_eq!(gaps.len(), usize::from(cover));
        if !cover {
            assert_eq!(fades, uncovered);
            continue;
        }
        let (frame, ms, db, gap_ms) = protected_metric(&gaps[0]);
        assert_eq!(
            (frame, ms, gap_ms),
            (72_000, frames as f64 / 48.0, gap as f64 / 48.0)
        );
        assert!(if active { db > -42.0 } else { db < -42.0 });
        assert_demoted(&fades[0], &uncovered[0], &gaps[0]);
        assert_eq!(gaps[0].findings()[0].severity(), Severity::Review);
    }
}

#[test]
fn cached_measurements_keep_their_json_shape() {
    let json = r#"{"seam":3,"program_frame":4800,"levels":{"level_before_db":-20.5,"level_after_db":null,"floor_before_db":-60.0,"floor_after_db":null}}"#;
    let cached = CachedSeamMeasurement {
        seam: 3,
        program_frame: 4800,
        levels: SeamLevels {
            level_before_db: Some(-20.5),
            level_after_db: None,
            floor_before_db: Some(-60.0),
            floor_after_db: None,
        },
    };
    assert_eq!(serde_json::to_string(&cached).unwrap(), json);
    assert_eq!(
        serde_json::from_str::<CachedSeamMeasurement>(json).unwrap(),
        cached
    );
    let unknown = json.replace("floor_after_db", "floor_db");
    assert!(serde_json::from_str::<CachedSeamMeasurement>(&unknown).is_err());
}
