use super::pauses::collect_pause_targets;
use super::review::check_offset_boost;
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
    use crate::pass::test_support::{hash, snapshot, voice_timeline};
    use otohane_plan::{
        measurement::{
            MeasurementContext, MeasurementContextInput, MeasurementResult, MeasurementState,
            RenderBinding, RenderScope,
        },
        observation::{MethodIdentity, MethodIdentityInput},
        snapshot::{ContentHash, VersionedContent},
        time::SampleRate,
    };
    use otohane_render::physical_qc::PhysicalMetric;
    use serde_json::json;

    let gain = |offset| {
        serde_json::from_value(json!({
        "median_lufs":-22.0, "common_gain_db":1.0, "tracks":{"Tr1":{
            "snapshot_sha256":"a", "analysis_id":"b","retained_ir_sha256":"c", "retained_pcm_sha256":"d",
            "integrated_lufs":-28.0, "sample_peak_dbfs":-12.0, "offset_db":offset,"applied_gain_db":7.0
        }}
    })).unwrap()
    };
    assert!(check_offset_boost("Tr1", &gain(5.9), &[])
        .unwrap()
        .is_none());
    assert_eq!(
        check_offset_boost("Tr1", &gain(6.0), &[])
            .err()
            .unwrap()
            .to_string(),
        "gain offset review has no measured mix identity"
    );

    let clock = Clock::new(7, SampleRate::new(48000).unwrap()).unwrap();
    let snapshot = snapshot(clock, 48000, hash('a'), None, None);
    let ir = voice_timeline(&snapshot, 9, &[0, 48000]);
    let binding = RenderBinding::new(&snapshot, &ir, hash('b')).unwrap();
    let version = VersionedContent::contract("synthetic", "v1").unwrap();
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: version.clone(),
        runtime: version,
        parameters: BTreeMap::new(),
        parameters_hash: hash('c'),
        models: BTreeMap::new(),
        provider: "synthetic".into(),
    })
    .unwrap();
    let context = MeasurementContext::new(MeasurementContextInput {
        id: "mix.geometry".into(),
        check_id: "mix.geometry".into(),
        target: binding.target(hash('d'), RenderScope::Mix).unwrap(),
        method,
        required: true,
        conditions: BTreeMap::new(),
    })
    .unwrap();
    let mix = MeasurementResult::new(
        context,
        MeasurementState::Measured(PhysicalMetric::Geometry {
            sample_rate: 48000,
            channels: 2,
            frames: 48000,
        }),
        vec![],
    )
    .unwrap();
    let result = check_offset_boost("Tr1", &gain(6.0), &[mix])
        .unwrap()
        .unwrap();
    let receipt = crate::pass::checks::receipt(&result);
    assert_eq!(
        ContentHash::of(serde_json::to_vec(&receipt).unwrap()).to_hex(),
        "07a5820f1459ea92537b6e20ee9c7116d201016ca9ee012694d9ab398869ea48"
    );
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
            targets: item_targets,
            mid_line_joins: BTreeSet::from([1]),
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(bounded.ir, ir);
}
