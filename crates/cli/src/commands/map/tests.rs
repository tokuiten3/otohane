use super::*;
use otohane_io::script::Line;
use otohane_io::{analysis::SourceAsrSegment, script::LineKind};
use otohane_plan::{
    decisions::BindingInput,
    edit_v3::{
        check_ledger, BoundaryCatalog, BoundaryPoint, CheckFinding, DropReasonV3, SegmentKindV3,
        SegmentV3,
    },
    interval::DisjointSpans,
    time::{Clock, SampleRate, Source},
};
use otohane_plan::{
    decisions::{AnalysisSet, SourceBinding},
    edit_v3::{BoundaryOrigin, CheckEvidence, EditLedgerV3},
    interval::SourceRange,
};

fn id(value: impl Into<String>) -> Id {
    Id::parse(value.into()).unwrap()
}

fn evidence_fixture() -> (SourceBinding, Script, AnalysisSet, Vec<SourceAsrSegment>) {
    let clock = Clock::<Source>::new(7, SampleRate::new(48_000).unwrap()).unwrap();
    let raw = BindingInput {
        work_id: "work".into(),
        track_id: "track".into(),
        source_id: "source".into(),
        sha256: "ab".repeat(32),
        clock,
        frame_count: 600_000,
    };
    let binding = SourceBinding::parse(raw.clone()).unwrap();
    let script = Script {
        compiled: None,
        readings: Default::default(),
        events: Default::default(),
        sha256: "cd".repeat(32),
        lines: vec![
            Line {
                id: "L1".into(),
                line_number: 1,
                kind: LineKind::Dialogue("はじめ".into()),
            },
            Line {
                id: "L2".into(),
                line_number: 2,
                kind: LineKind::Dialogue("つぎ".into()),
            },
        ],
    };
    let discovery = AnalysisSet {
        binding: SourceBinding::parse(raw).unwrap(),
        marker: None,
        candidates: Vec::new(),
        candidate_groups: Vec::new(),
        candidate_edges: Vec::new(),
        candidate_ranges: Vec::new(),
    };
    let asr = vec![SourceAsrSegment {
        asr_index: 0,
        id: "asr-1".into(),
        range: SourceRange::from_values(clock, 408_000, 504_000).unwrap(),
        text: "無駄です".into(),
        dialogue_id: Some("L2".into()),
        raw_dialogue_id: Some("L2".into()),
        position_verified: true,
    }];
    (binding, script, discovery, asr)
}

fn ledger(binding: &SourceBinding, take2: Span) -> EditLedgerV3 {
    let clock = binding.clock();
    let points = [0, 50_000, 336_000, 504_000, take2[0], take2[1], 600_000]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|frame| BoundaryPoint {
            id: id(format!("b{frame}")),
            frame: clock.at(frame).unwrap(),
            origin: BoundaryOrigin::CandidateEdge,
        })
        .collect();
    let keep = |order, line| SegmentKindV3::Use {
        order: Some(order),
        attenuation_db: None,
        lines: vec![id(line)],
        performance_lines: vec![],
        note: None,
    };
    let wait = || SegmentKindV3::Drop {
        reason: DropReasonV3::Wait,
        content: None,
        heard: None,
        replaced_by: None,
        in_place: false,
        lines: vec![],
        performance_lines: vec![],
        note: None,
    };
    let segments = [
        (0, 50_000, keep(1, "L1")),
        (50_000, take2[0], wait()),
        (take2[0], take2[1], keep(2, "L2")),
        (take2[1], 600_000, wait()),
    ]
    .into_iter()
    .map(|(start, end, kind)| SegmentV3 {
        id: id(format!("segment-{start}-{end}")),
        start: id(format!("b{start}")),
        end: id(format!("b{end}")),
        kind,
    })
    .collect();
    EditLedgerV3::new(
        binding.clone(),
        None,
        BoundaryCatalog::new(binding, points).unwrap(),
        segments,
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn a_clean_take_two_uses_recovered_ranges_without_a_dialogue_outside_finding() {
    let (binding, script, discovery, asr) = evidence_fixture();
    let clock = binding.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let recovered = range(336_000, 504_000);
    let ordinary = BTreeMap::from([
        ("L1".into(), vec![range(0, 50_000)]),
        ("L2".into(), vec![range(408_000, 504_000)]),
    ]);
    let ranges = v3_dialogue_ranges(
        &script,
        &binding,
        &discovery,
        &ordinary,
        &asr,
        &Default::default(),
    )
    .unwrap();
    assert!(!ranges[&id("L2")].contains(&recovered));

    let mut with_recovery = ordinary;
    with_recovery.get_mut("L2").unwrap().push(recovered);
    let ranges = v3_dialogue_ranges(
        &script,
        &binding,
        &discovery,
        &with_recovery,
        &asr,
        &Default::default(),
    )
    .unwrap();
    let evidence = CheckEvidence {
        dialogue_lines: vec![id("L1"), id("L2")],
        dialogue_ranges: ranges,
        performance_lines: vec![],
        script_lines: vec![],
        audible_spans: DisjointSpans::empty(clock),
        non_quiet_drop_segments: Default::default(),
        loud_splice_edges: Default::default(),
        marker_points: vec![],
        known_clips: None,
        drop_proofs: BTreeMap::new(),
    };
    let clean = check_ledger(&ledger(&binding, [336_000, 504_000]), &evidence);
    assert!(
        !clean
            .findings
            .iter()
            .any(|finding| matches!(finding, CheckFinding::DialogueLineOutsideUse { .. })),
        "{:?}",
        clean.findings
    );
    let unrelated = check_ledger(&ledger(&binding, [100_000, 200_000]), &evidence);
    assert!(unrelated.findings.iter().any(|finding| matches!(
        finding,
        CheckFinding::DialogueLineOutsideUse { line_id, .. } if line_id == &id("L2")
    )));
    assert!(unrelated.is_blocking());
}

#[test]
fn map_valley_method_defaults_old_catalogs_to_legacy() {
    let map = Map {
        schema: SCHEMA.into(),
        work_id: "synthetic".into(),
        track_id: "Tr1".into(),
        analysis_id: "a".repeat(64),
        snapshot_sha256: "b".repeat(64),
        valley_method: audio::ValleyMethod::LocalV2,
        source: super::Source {
            source_id: "source".into(),
            sha256: "c".repeat(64),
            clock_id: 7,
            sample_rate: 48_000,
            frame_count: 1,
        },
        marker: None,
        boundaries: vec![],
        audible_spans: vec![],
        marker_points: vec![],
        dialogue_lines: vec![],
        performance_lines: vec![],
        takes: vec![],
        short_clips: vec![],
        chapters: vec![],
        draft_edit: DRAFT.into(),
        decision_points: vec![],
        activity_boundaries: false,
    };
    let mut value = serde_json::to_value(&map).unwrap();
    assert_eq!(value["valley_method"], "local_v2");
    value.as_object_mut().unwrap().remove("valley_method");
    let old: Map = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(old.valley_method, audio::ValleyMethod::Legacy);
    value["valley_method"] = serde_json::json!("legacy");
    assert_eq!(
        serde_json::from_value::<Map>(value).unwrap().valley_method,
        audio::ValleyMethod::Legacy
    );
    let mut invalid = serde_json::to_value(map).unwrap();
    invalid["valley_method"] = serde_json::json!("unknown");
    assert!(serde_json::from_value::<Map>(invalid).is_err());
}

#[test]
fn take_groups_populate_dialogue_ranges_without_verified_asr_positions() {
    use otohane_plan::decisions::{CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput};
    let (binding, script, mut discovery, _asr) = evidence_fixture();
    let clock = binding.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    discovery.candidates = vec![
        CandidateInput {
            id: "t1".into(),
            start: 100_000,
            end: 200_000,
        },
        CandidateInput {
            id: "t2".into(),
            start: 300_000,
            end: 400_000,
        },
    ];
    discovery.candidate_groups = vec![DiscoveryGroupInput {
        id: "group-take-L2".into(),
        kind: DiscoveryGroupKindInput::Take {
            dialogue_id: "L2".into(),
            candidate_ids: vec!["t1".into(), "t2".into()],
        },
    }];
    let ordinary = BTreeMap::from([("L1".into(), vec![range(0, 50_000)])]);
    let ranges = v3_dialogue_ranges(
        &script,
        &binding,
        &discovery,
        &ordinary,
        &[],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        ranges[&id("L2")],
        vec![
            range(100_000, 200_000),
            range(200_000, 300_000),
            range(300_000, 400_000),
        ]
    );
}

#[test]
fn mid_line_retake_gap_bridges_only_without_intervening_lines() {
    let (binding, script, discovery, _asr) = evidence_fixture();
    let clock = binding.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let ordinary = BTreeMap::from([
        ("L1".into(), vec![range(150_000, 180_000)]),
        (
            "L2".into(),
            vec![range(50_000, 100_000), range(200_000, 250_000)],
        ),
    ]);
    let ranges = v3_dialogue_ranges(
        &script,
        &binding,
        &discovery,
        &ordinary,
        &[],
        &Default::default(),
    )
    .unwrap();
    assert_eq!(
        ranges[&id("L2")],
        vec![range(50_000, 100_000), range(200_000, 250_000)]
    );
}
