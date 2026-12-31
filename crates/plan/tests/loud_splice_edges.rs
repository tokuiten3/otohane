#![cfg(test)]

#[path = "support/edit.rs"]
mod edit;
use edit::{binding, empty_evidence as evidence, id, keep};
use otohane_plan::{
    decisions::{Id, SourceBinding},
    edit_v3::{
        check_ledger, BoundaryCatalog, BoundaryOrigin, BoundaryPoint, CheckFinding, DropReasonV3,
        EditLedgerV3, LoudSpliceEvidence, ReadyEditLedgerV3, SegmentKindV3, SegmentV3,
        SpliceEdgeDirection, SpliceEdgeLevels,
    },
    interval::SourceRange,
    time::Clock,
};

fn drop() -> SegmentKindV3 {
    edit::drop(DropReasonV3::Retake)
}

fn unreviewed() -> SegmentKindV3 {
    SegmentKindV3::Unreviewed { note: None }
}

fn boundary_id(binding: &SourceBinding, frame: i64, origin: BoundaryOrigin) -> Id {
    if origin == BoundaryOrigin::Minted {
        id(format!("mint:{}:{frame}", binding.sha256().to_hex()))
    } else {
        id(format!("b{frame}"))
    }
}

fn ledger(
    parts: Vec<(i64, i64, SegmentKindV3)>,
    origins: &[(i64, BoundaryOrigin)],
) -> EditLedgerV3 {
    let binding = binding();
    let mut frames = vec![0, binding.frame_count()];
    for &(start, end, _) in &parts {
        frames.extend([start, end]);
    }
    frames.extend(origins.iter().map(|&(frame, _)| frame));
    frames.sort_unstable();
    frames.dedup();
    let origin = |frame| {
        origins
            .iter()
            .find(|&&(at, _)| at == frame)
            .map_or(BoundaryOrigin::CandidateEdge, |&(_, origin)| origin)
    };
    let edge = |frame| boundary_id(&binding, frame, origin(frame));
    let catalog = BoundaryCatalog::new(
        &binding,
        frames
            .into_iter()
            .map(|frame| BoundaryPoint {
                id: edge(frame),
                frame: binding.clock().at(frame).unwrap(),
                origin: if frame == 0 || frame == binding.frame_count() {
                    BoundaryOrigin::SourceEdge
                } else {
                    origin(frame)
                },
            })
            .collect(),
    )
    .unwrap();
    let segments = parts
        .into_iter()
        .enumerate()
        .map(|(index, (start, end, kind))| SegmentV3 {
            id: id(format!("segment-{index}")),
            start: edge(start),
            end: edge(end),
            kind,
        })
        .collect();
    EditLedgerV3::new(binding, None, catalog, segments, vec![]).unwrap()
}

fn loud(point: otohane_plan::time::SourceFrame) -> LoudSpliceEvidence {
    LoudSpliceEvidence {
        point,
        levels: SpliceEdgeLevels {
            before_dbfs_centi: -3_000,
            after_dbfs_centi: -3_100,
            crossing_dbfs_centi: None,
            floor_dbfs_centi: -7_800,
            quiet_below_dbfs_centi: -6_200,
            threshold_dbfs_centi: -4_800,
        },
        nearest_quiet_valley: None,
    }
}

#[test]
fn splice_edges_include_only_reading_and_candidate_use_drop_boundaries() {
    for origin in [
        BoundaryOrigin::ReadingEdge,
        BoundaryOrigin::CandidateEdge,
        BoundaryOrigin::Minted,
        BoundaryOrigin::QuietValley,
        BoundaryOrigin::Marker,
        BoundaryOrigin::SourceEdge,
    ] {
        let draft = ledger(
            vec![(0, 20, keep(None)), (20, 100, drop())],
            &[(20, origin)],
        );
        let edges = draft.splice_edges();
        if matches!(
            origin,
            BoundaryOrigin::ReadingEdge | BoundaryOrigin::CandidateEdge
        ) {
            assert_eq!(edges.len(), 1, "{origin:?}");
            assert_eq!(edges[0].boundary.frame.value(), 20);
            assert_eq!(edges[0].direction, SpliceEdgeDirection::UseToDrop);
            assert_eq!(
                edges[0].left_range,
                SourceRange::from_values(draft.binding().clock(), 0, 20).unwrap()
            );
            assert_eq!(
                edges[0].right_range,
                SourceRange::from_values(draft.binding().clock(), 20, 100).unwrap()
            );
        } else {
            assert!(edges.is_empty(), "{origin:?}");
        }
    }

    let candidate = ledger(
        vec![(0, 20, drop()), (20, 100, keep(None))],
        &[(20, BoundaryOrigin::CandidateEdge)],
    );
    let edges = candidate.splice_edges();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].direction, SpliceEdgeDirection::DropToUse);
    assert_eq!(edges[0].use_segment_id, id("segment-1"));
    assert_eq!(edges[0].drop_segment_id, id("segment-0"));

    for parts in [
        vec![(0, 50, keep(None)), (50, 100, keep(None))],
        vec![(0, 50, drop()), (50, 100, drop())],
        vec![(0, 50, keep(None)), (50, 100, unreviewed())],
        vec![(0, 50, unreviewed()), (50, 100, keep(None))],
    ] {
        let draft = ledger(parts, &[(50, BoundaryOrigin::ReadingEdge)]);
        assert!(draft.splice_edges().is_empty());
    }
}

#[test]
fn splice_edges_follow_playback_order_but_keep_true_source_ranges() {
    let draft = ledger(
        vec![
            (0, 10, drop()),
            (10, 40, keep(Some(2))),
            (40, 50, drop()),
            (50, 80, keep(Some(1))),
            (80, 100, drop()),
        ],
        &[
            (10, BoundaryOrigin::ReadingEdge),
            (40, BoundaryOrigin::ReadingEdge),
            (50, BoundaryOrigin::CandidateEdge),
            (80, BoundaryOrigin::CandidateEdge),
        ],
    );
    let edges = draft.splice_edges();
    assert_eq!(
        edges
            .iter()
            .map(|edge| edge.boundary.frame.value())
            .collect::<Vec<_>>(),
        vec![50, 80, 10, 40]
    );
    assert_eq!(edges[0].left_range.start().value(), 40);
    assert_eq!(edges[0].right_range.start().value(), 50);
    assert_eq!(edges[2].left_range.start().value(), 0);
    assert_eq!(edges[2].right_range.start().value(), 10);
}

#[test]
fn splice_edges_use_the_retained_side_boundary_and_ignore_unused_catalog_points() {
    let binding = binding();
    let clock = binding.clock();
    let catalog = BoundaryCatalog::new(
        &binding,
        [
            ("start", 0, BoundaryOrigin::SourceEdge),
            ("use-end", 20, BoundaryOrigin::ReadingEdge),
            ("drop-start", 20, BoundaryOrigin::CandidateEdge),
            ("unused", 30, BoundaryOrigin::ReadingEdge),
            ("end", 100, BoundaryOrigin::SourceEdge),
        ]
        .into_iter()
        .map(|(name, frame, origin)| BoundaryPoint {
            id: id(name),
            frame: clock.at(frame).unwrap(),
            origin,
        })
        .collect(),
    )
    .unwrap();
    let draft = EditLedgerV3::new(
        binding,
        None,
        catalog,
        vec![
            SegmentV3 {
                id: id("use"),
                start: id("start"),
                end: id("use-end"),
                kind: keep(None),
            },
            SegmentV3 {
                id: id("drop"),
                start: id("drop-start"),
                end: id("end"),
                kind: drop(),
            },
        ],
        vec![],
    )
    .unwrap();
    let edges = draft.splice_edges();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].boundary.id, id("use-end"));
    assert_eq!(edges[0].boundary.origin, BoundaryOrigin::ReadingEdge);
}

#[test]
fn loud_splice_warning_preserves_ready_and_foreign_clock_is_reported() {
    let clock = binding().clock();
    let draft = ledger(
        vec![(0, 20, keep(None)), (20, 100, drop())],
        &[(20, BoundaryOrigin::ReadingEdge)],
    );
    let mut measured = evidence(clock);
    measured
        .loud_splice_edges
        .insert(20, loud(clock.at(20).unwrap()));
    let (report, ready) = ReadyEditLedgerV3::check(draft.clone(), measured.clone());
    assert_eq!(report.findings.len(), 1);
    assert!(matches!(
        &report.findings[0],
        CheckFinding::LoudSpliceEdge { .. }
    ));
    assert!(!report.findings[0].is_blocking());
    assert!(!report.is_blocking());
    assert!(ready.is_some());

    let other_clock = Clock::new(2, clock.rate()).unwrap();
    let foreign_point = other_clock.at(20).unwrap();
    measured.loud_splice_edges.insert(20, loud(foreign_point));
    let report = check_ledger(&draft, &measured);
    assert!(matches!(
        report.findings.as_slice(),
        [CheckFinding::SpliceEvidenceClockMismatch { point, .. }] if *point == foreign_point
    ));
    assert!(report.is_blocking());
    measured.loud_splice_edges.clear();
    measured
        .loud_splice_edges
        .insert(30, loud(clock.at(30).unwrap()));
    assert!(check_ledger(&draft, &measured).findings.is_empty());

    measured.loud_splice_edges.clear();
    measured
        .loud_splice_edges
        .insert(20, loud(clock.at(20).unwrap()));
    measured.dialogue_lines.push(id("missing"));
    let (report, ready) = ReadyEditLedgerV3::check(draft, measured);
    assert!(report.is_blocking());
    assert!(ready.is_none());
    assert!(report
        .findings
        .iter()
        .any(|finding| matches!(finding, CheckFinding::LoudSpliceEdge { .. })));
    assert!(report
        .findings
        .iter()
        .any(|finding| matches!(finding, CheckFinding::MissingDialogueLine { .. })));
}
