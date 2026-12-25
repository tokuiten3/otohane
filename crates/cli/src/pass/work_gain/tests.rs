use super::pauses::collect_pause_targets;
use super::review::is_excessive_offset_boost;
use otohane_plan::{
    edit_v3::{ReadyEditLedgerV3, SegmentKindV3},
    interval::{DisjointSpans, SourceRange},
    pause_bounds::{self, JoinConstraints, PauseBoundsFrames},
    se::GainDb,
    time::Clock,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[test]
fn offset_boost_threshold_matches_calibration() {
    assert!(!is_excessive_offset_boost(3.0));
    assert!(!is_excessive_offset_boost(5.9));
    assert!(is_excessive_offset_boost(6.0));
    assert!(is_excessive_offset_boost(10.9));
}

#[test]
fn stitched_utterance_targets_only_first_use_in_playback_order() {
    use otohane_io::script::UtteranceJoin;
    use otohane_plan::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
        decisions::{BindingInput, Id, SourceBinding},
        edit_v3::{
            BoundaryCatalog, BoundaryOrigin, BoundaryPoint, DropReasonV3, EditLedgerV3, SegmentV3,
        },
        time::SampleRate,
        timeline::{ClipRequest, ItemRequest, TimelineIr},
    };

    let rate = SampleRate::new(48_000).unwrap();
    let clock = Clock::new(7, rate).unwrap();
    let media = MediaAsset::new(MediaId::new("voice").unwrap(), rate, 100, Channels::Mono).unwrap();
    let bound = SourceBinding::parse(BindingInput {
        work_id: "synthetic".into(),
        track_id: "Tr1".into(),
        source_id: media.id().as_str().into(),
        sha256: "a".repeat(64),
        clock,
        frame_count: 100,
    })
    .unwrap();
    let boundary_id = |frame: i64| Id::parse(format!("b-{frame}")).unwrap();
    let boundaries = BoundaryCatalog::new(
        &bound,
        [0, 20, 30, 50, 60, 80, 100]
            .into_iter()
            .map(|frame| BoundaryPoint {
                id: boundary_id(frame),
                frame: clock.at(frame).unwrap(),
                origin: if frame == 0 || frame == 100 {
                    BoundaryOrigin::SourceEdge
                } else {
                    BoundaryOrigin::CandidateEdge
                },
            })
            .collect(),
    )
    .unwrap();
    let segments = vec![
        SegmentV3 {
            id: Id::parse("u0".into()).unwrap(),
            start: boundary_id(0),
            end: boundary_id(20),
            kind: SegmentKindV3::Use {
                order: Some(0),
                attenuation_db: None,
                lines: vec![Id::parse("b0001".into()).unwrap()],
                performance_lines: vec![],
                note: None,
            },
        },
        SegmentV3 {
            id: Id::parse("d1".into()).unwrap(),
            start: boundary_id(20),
            end: boundary_id(30),
            kind: SegmentKindV3::Drop {
                reason: DropReasonV3::Staff,
                content: None,
                heard: None,
                replaced_by: None,
                in_place: false,
                lines: vec![],
                performance_lines: vec![],
                note: None,
            },
        },
        SegmentV3 {
            id: Id::parse("u1_tail".into()).unwrap(),
            start: boundary_id(30),
            end: boundary_id(50),
            kind: SegmentKindV3::Use {
                order: Some(2),
                attenuation_db: None,
                lines: vec![Id::parse("b0002".into()).unwrap()],
                performance_lines: vec![],
                note: None,
            },
        },
        SegmentV3 {
            id: Id::parse("d2".into()).unwrap(),
            start: boundary_id(50),
            end: boundary_id(60),
            kind: SegmentKindV3::Drop {
                reason: DropReasonV3::Staff,
                content: None,
                heard: None,
                replaced_by: None,
                in_place: false,
                lines: vec![],
                performance_lines: vec![],
                note: None,
            },
        },
        SegmentV3 {
            id: Id::parse("u1_head".into()).unwrap(),
            start: boundary_id(60),
            end: boundary_id(80),
            kind: SegmentKindV3::Use {
                order: Some(1),
                attenuation_db: None,
                lines: vec![Id::parse("b0002".into()).unwrap()],
                performance_lines: vec![],
                note: None,
            },
        },
        SegmentV3 {
            id: Id::parse("d3".into()).unwrap(),
            start: boundary_id(80),
            end: boundary_id(100),
            kind: SegmentKindV3::Drop {
                reason: DropReasonV3::Staff,
                content: None,
                heard: None,
                replaced_by: None,
                in_place: false,
                lines: vec![],
                performance_lines: vec![],
                note: None,
            },
        },
    ];
    let ready = ReadyEditLedgerV3::try_from(
        EditLedgerV3::new(bound, None, boundaries, segments, vec![]).unwrap(),
    )
    .unwrap();
    let targets = BTreeMap::from([(
        "b0002".into(),
        UtteranceJoin {
            gap_seconds: 0.0,
            overlap: true,
        },
    )]);
    let (points, source_targets, overlap_starts) =
        collect_pause_targets(&targets, &ready, &BTreeMap::new()).unwrap();
    assert_eq!(points, vec![clock.at(60).unwrap()]);
    assert_eq!(source_targets, BTreeMap::from([(60, 0.0)]));
    assert_eq!(overlap_starts, BTreeSet::from([60]));

    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            ChannelBundle::new(clock, media, None, None).unwrap(),
            DisjointSpans::empty(clock),
            DisjointSpans::empty(clock),
            DisjointSpans::empty(clock),
        )
        .unwrap(),
    );
    let ir = TimelineIr::new(
        Clock::new(8, rate).unwrap(),
        vec![
            ItemRequest::Voice(
                ClipRequest::new(
                    "u0",
                    material.clone(),
                    SourceRange::from_values(clock, 0, 20).unwrap(),
                    GainDb::unity(),
                )
                .unwrap(),
            ),
            ItemRequest::Voice(
                ClipRequest::new(
                    "u1_head",
                    material.clone(),
                    SourceRange::from_values(clock, 60, 80).unwrap(),
                    GainDb::unity(),
                )
                .unwrap(),
            ),
            ItemRequest::Voice(
                ClipRequest::new(
                    "u1_tail",
                    material,
                    SourceRange::from_values(clock, 30, 50).unwrap(),
                    GainDb::unity(),
                )
                .unwrap(),
            ),
        ],
        vec![],
        vec![],
    )
    .unwrap();
    let overlap: BTreeSet<String> = ir
        .items()
        .iter()
        .filter_map(|item| item.voice())
        .filter(|clip| overlap_starts.contains(&clip.source().start().value()))
        .map(|clip| clip.id().to_owned())
        .collect();
    assert_eq!(overlap, BTreeSet::from(["u1_head".to_owned()]));
    let item_targets: BTreeMap<usize, i64> = ir
        .items()
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            item.voice()
                .and_then(|clip| source_targets.get(&clip.source().start().value()))
                .map(|_| (i, 0))
        })
        .collect();
    let mid_line = BTreeSet::from([1]);
    let bounded = pause_bounds::apply(
        &ir,
        PauseBoundsFrames {
            min_frames: 2,
            max_frames: 4,
        },
        &DisjointSpans::new(
            clock,
            vec![
                SourceRange::from_values(clock, 76, 80).unwrap(),
                SourceRange::from_values(clock, 30, 34).unwrap(),
            ],
        )
        .unwrap(),
        &DisjointSpans::empty(clock),
        &DisjointSpans::empty(clock),
        JoinConstraints {
            targets: Some(&item_targets),
            mid_line_joins: Some(&mid_line),
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(bounded.ir, ir);
}
