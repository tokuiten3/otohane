use super::*;
use crate::qc_support::{hash, snapshot, timeline};
use otohane_plan::{measurement::RenderScope, observation::CtcFrame};

fn target() -> MeasurementTarget {
    MeasurementTarget::rendered(
        &snapshot(3, 144000),
        &timeline(0, None),
        hash(8),
        hash(9),
        RenderScope::Voice,
    )
    .unwrap()
}

#[test]
fn source_ctc_detects_mid_phone_head_and_tail_but_not_touching() {
    let snapshot = snapshot(3, 144000);
    let range = |s, e| SourceRange::from_values(snapshot.bundle().clock(), s, e).unwrap();
    let ctc = CtcEmissions {
        labels: vec!["-".into(), "k".into()],
        blank_index: 0,
        frames: (0..150)
            .map(|i| CtcFrame {
                range: range(i * 960, i * 960 + 960),
                log_probs: if matches!(i, 1 | 2 | 4) {
                    vec![-9., -0.01]
                } else {
                    vec![-0.01, -9.]
                },
            })
            .collect(),
    };
    let peaks = super::peaks(&ctc, snapshot.bundle().extent()).unwrap();
    let check = |head, tail| {
        super::measure(
            &target(),
            hash(1),
            snapshot.bundle().extent(),
            [Some(range(head, tail))],
            Some(&peaks),
        )
        .unwrap()
    };
    let result = check(1920, 4000);
    assert_eq!(result.findings().len(), 2);
    assert!(result
        .findings()
        .iter()
        .all(|f| f.severity() == Severity::Review));
    assert!(check(960, 4800).findings().is_empty());
    let inspect = |clips| {
        super::measure(
            &target(),
            hash(1),
            snapshot.bundle().extent(),
            clips,
            Some(&peaks),
        )
        .unwrap()
    };
    let left = Some(range(0, 1920));
    let right = Some(range(1920, 144000));
    assert!(inspect([left, right]).findings().is_empty());
    assert_eq!(inspect([right, left]).findings().len(), 1);
}

#[test]
fn source_ctc_without_full_coverage_is_unmeasured() {
    let snapshot = snapshot(3, 144000);
    let extent = snapshot.bundle().extent();
    let range = |s, e| SourceRange::from_values(snapshot.bundle().clock(), s, e).unwrap();
    let emissions = |indices: Vec<i64>| CtcEmissions {
        labels: vec!["-".into(), "k".into()],
        blank_index: 0,
        frames: indices
            .into_iter()
            .map(|i| CtcFrame {
                range: range(i * 960, i * 960 + 960),
                log_probs: vec![-0.01, -9.],
            })
            .collect(),
    };
    for complete in [(0..150).collect(), (0..149).collect()] {
        assert!(super::peaks(&emissions(complete), extent).is_some());
    }
    for partial in [
        vec![],
        (0..148).collect(),
        (1..150).collect(),
        (0..150).filter(|&i| i != 75).collect(),
    ] {
        let peaks = super::peaks(&emissions(partial), extent);
        assert!(peaks.is_none());
        let result = super::measure(
            &target(),
            hash(1),
            extent,
            [Some(range(1920, 4000))],
            peaks.as_deref(),
        )
        .unwrap();
        assert!(result.context().required());
        assert!(matches!(
            result.state(),
            MeasurementState::Unmeasured { .. }
        ));
    }
}
