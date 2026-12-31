#![cfg(test)]

mod support;
use otohane_foundation::config::FadeParams;
use otohane_plan::{
    bundle::Channels,
    decisions::{BindingInput, MarkerBinding, SourceBinding},
    edit_v3::{
        check_ledger, plan_voice_v3, BoundaryCatalog, BoundaryOrigin, BoundaryPoint, CheckEvidence,
        CheckFinding, DropContent, DropProof, DropReasonV3, EditLedgerV3, HeardLineV3,
        PerformanceAttribution, ReadyEditLedgerV3, ScriptLineCheck, SeAnchorRole, SeAnchorV3,
        SeamCrossfadeV3, SegmentKindV3, SegmentV3, VoicePlanInput,
    },
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    snapshot::{ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent},
    time::{Clock, SampleRate, Source},
    timeline::{
        FadeLaw, GapPurpose, SeamRequest, SeamTransition, SilenceInsertion, SilentGap, TimelineIr,
        TransitionRequest,
    },
    Error, Result,
};
use support::edit::{binding, binding_input, drop, empty_evidence, id, keep};

use proptest::prelude::*;
use std::collections::BTreeSet;

fn snapshot(source: &BindingInput, with_marker: bool) -> InputSnapshot {
    let hash = ContentHash::parse_hex(&source.sha256).unwrap();
    InputSnapshot::new(InputSnapshotInput {
        identity: hash,
        config: hash,
        script: hash,
        profile: VersionedContent::new("profile".into(), "1".into(), hash).unwrap(),
        ..support::bound_input(source.clone(), Channels::Mono, with_marker.then_some(hash))
    })
    .unwrap()
}

fn voice_input(clock: Clock<Source>) -> VoicePlanInput {
    VoicePlanInput {
        program_clock: Clock::new(2, clock.rate()).unwrap(),
        clean: DisjointSpans::empty(clock),
        split_points: vec![],
        gain: GainDb::unity(),
        seam_requests: vec![],
    }
}

fn segment(name: &str, start: i64, end: i64, kind: SegmentKindV3) -> SegmentV3 {
    SegmentV3 {
        id: id(name),
        start: id(format!("b{start}")),
        end: id(format!("b{end}")),
        kind,
    }
}

fn reviewed_drop(
    reason: DropReasonV3,
    heard: Option<&str>,
    content: Option<DropContent>,
    performance_lines: Vec<otohane_plan::decisions::Id>,
) -> SegmentKindV3 {
    SegmentKindV3::Drop {
        reason,
        heard: heard.map(id),
        content,
        replaced_by: None,
        in_place: false,
        lines: vec![],
        performance_lines,
        note: None,
    }
}

fn attributed(mut kind: SegmentKindV3, dialogue: &[&str], performance: &[&str]) -> SegmentKindV3 {
    match &mut kind {
        SegmentKindV3::Use {
            lines,
            performance_lines,
            ..
        }
        | SegmentKindV3::Drop {
            lines,
            performance_lines,
            ..
        } => {
            *lines = dialogue.iter().copied().map(id).collect();
            *performance_lines = performance.iter().copied().map(id).collect();
        }
        SegmentKindV3::Unreviewed { .. } => panic!("fixture is reviewed"),
    }
    kind
}

fn ready_ledger(segments: Vec<SegmentV3>, anchors: Vec<SeAnchorV3>) -> ReadyEditLedgerV3 {
    ReadyEditLedgerV3::try_from(ledger(segments, anchors).unwrap()).unwrap()
}

fn point_anchor(frame: i64) -> SeAnchorV3 {
    SeAnchorV3 {
        source: None,
        pan: None,
        se_key: id(format!("se-{frame}")),
        boundary_id: id(format!("b{frame}")),
        role: SeAnchorRole::Point,
    }
}

fn catalog(binding: &SourceBinding) -> BoundaryCatalog {
    BoundaryCatalog::new(
        binding,
        (0..=binding.frame_count())
            .map(|frame| BoundaryPoint {
                id: id(format!("b{frame}")),
                frame: binding.clock().at(frame).unwrap(),
                origin: BoundaryOrigin::CandidateEdge,
            })
            .collect(),
    )
    .unwrap()
}

#[test]
fn non_lexical_drop_checks_listening_coverage_source_energy_and_anchors() {
    let clock = binding().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let line = id("acting");
    let next = id("next");
    let previous = id("previous");
    let point = point_anchor(40);
    let shifted = point_anchor(70);
    let script_lines = [(&previous, false), (&line, true), (&next, false)]
        .map(|(id, non_lexical)| ScriptLineCheck {
            id: id.clone(),
            non_lexical,
            adjacent_se_keys: non_lexical
                .then(|| shifted.se_key.clone())
                .into_iter()
                .collect(),
        })
        .to_vec();
    let use_lines = |lines| SegmentKindV3::Use {
        lines,
        order: None,
        attenuation_db: None,
        performance_lines: vec![],
        note: None,
    };
    let make = |gap, lines| {
        ledger(
            vec![
                segment("first", 0, 20, use_lines(vec![previous.clone()])),
                segment("gap", 20, 40, gap),
                segment("last", 40, 100, use_lines(lines)),
            ],
            vec![point.clone(), shifted.clone()],
        )
        .unwrap()
    };
    let reviewed = |heard, content| reviewed_drop(DropReasonV3::Wait, Some(heard), content, vec![]);
    let evidence = CheckEvidence {
        dialogue_lines: vec![previous.clone(), line.clone(), next.clone()],
        script_lines,
        drop_proofs: [(id("gap"), DropProof::LogVerified)].into(),
        known_clips: Some(
            [
                ("short-001".into(), vec![range(20, 40)]),
                ("short-002".into(), vec![range(20, 39)]),
                ("chapter-001".into(), vec![range(0, 100)]),
                ("take-001".into(), vec![range(20, 40)]),
            ]
            .into_iter()
            .collect(),
        ),
        ..empty_evidence(clock)
    };
    let assigned = vec![line.clone(), next.clone()];
    let mut unproven = evidence.clone();
    unproven.drop_proofs.clear();
    let mut unresolved = evidence.clone();
    unresolved
        .drop_proofs
        .insert(id("gap"), DropProof::Unresolved);
    for (gap, evidence) in [
        (drop(DropReasonV3::Wait), &evidence),
        (reviewed("drop-002", None), &evidence),
        (reviewed("drop-002", Some(DropContent::Noise)), &unproven),
        (reviewed("short-001", Some(DropContent::Noise)), &unproven),
        (reviewed("chapter-001", Some(DropContent::Noise)), &unproven),
        (reviewed("take-001", Some(DropContent::Noise)), &unproven),
        (reviewed("short-001", Some(DropContent::Noise)), &unresolved),
    ] {
        let (report, ready) =
            ReadyEditLedgerV3::check(make(gap, assigned.clone()), evidence.clone());
        assert!(ready.is_none());
        let finding = report
            .findings
            .iter()
            .find_map(|finding| match finding {
                CheckFinding::NonLexicalLineAdjacentDrop(drop) => Some(drop),
                _ => None,
            })
            .unwrap();
        assert_eq!(finding.line_id, line);
        assert_eq!(finding.segment_id, id("gap"));
        assert_eq!(
            finding.se_anchor_ids,
            [point.se_key.clone(), shifted.se_key.clone()]
        );
    }
    let mut no_covering_short = evidence.clone();
    no_covering_short
        .known_clips
        .as_mut()
        .unwrap()
        .remove("short-001");
    for (heard, evidence) in [("short-001", &evidence), ("drop-002", &no_covering_short)] {
        let mut audible = evidence.clone();
        audible.non_quiet_drop_segments.insert(id("gap"));
        let silence = make(
            reviewed(heard, Some(DropContent::Silence)),
            assigned.clone(),
        );
        let quiet = check_ledger(&silence, evidence);
        assert!(!quiet.is_blocking());
        assert!(quiet.findings.is_empty());
        assert!(quiet.non_lexical_drops[0].verified_non_performance);
        assert!(check_ledger(&silence, &audible).is_blocking());
        for content in [DropContent::Noise, DropContent::Staff, DropContent::Breath] {
            let ledger = make(reviewed(heard, Some(content)), assigned.clone());
            let report = check_ledger(&ledger, &audible);
            assert!(!report.is_blocking());
            assert!(
                matches!(report.findings.as_slice(), [CheckFinding::NonLexicalLineAdjacentDrop(drop)]
                if drop.non_quiet && drop.verified_non_performance)
            );
        }
    }
    let unassigned = check_ledger(
        &make(drop(DropReasonV3::Noise), vec![next.clone()]),
        &evidence,
    );
    assert_eq!(unassigned.non_lexical_drops[0].line_id, line);
    let (restored, ready) = ReadyEditLedgerV3::check(
        make(use_lines(vec![line.clone()]), vec![next.clone()]),
        evidence.clone(),
    );
    assert!(ready.is_some());
    assert!(restored.findings.is_empty());
    let mut lexical = evidence;
    lexical.script_lines[1].non_lexical = false;
    lexical.known_clips = None;
    let (quiet, ready) =
        ReadyEditLedgerV3::check(make(drop(DropReasonV3::Wait), vec![line, next]), lexical);
    assert!(ready.is_some());
    assert!(quiet.findings.is_empty());
}

fn ledger(segments: Vec<SegmentV3>, anchors: Vec<SeAnchorV3>) -> Result<EditLedgerV3> {
    let binding = binding();
    let boundaries = catalog(&binding);
    EditLedgerV3::new(binding, None, boundaries, segments, anchors)
}

fn ranges(ir: &TimelineIr) -> Vec<(i64, i64)> {
    ir.items()
        .iter()
        .map(|item| {
            let range = item.voice().unwrap().source();
            (range.start().value(), range.end().value())
        })
        .collect()
}

#[test]
fn short_use_requires_two_drops_and_no_dialogue_or_performance() {
    let binding = SourceBinding::parse(binding_input(300)).unwrap();
    let clock = binding.clock();
    let check = |kind, length: i64, left, right| {
        let ledger = EditLedgerV3::new(
            binding.clone(),
            None,
            BoundaryCatalog::new(
                &binding,
                [0, 50, 50 + length, 300]
                    .map(|frame| BoundaryPoint {
                        id: id(format!("b{frame}")),
                        frame: clock.at(frame).unwrap(),
                        origin: BoundaryOrigin::CandidateEdge,
                    })
                    .to_vec(),
            )
            .unwrap(),
            vec![
                segment("left", 0, 50, left),
                segment("island", 50, 50 + length, kind),
                segment("right", 50 + length, 300, right),
            ],
            vec![],
        )
        .unwrap();
        check_ledger(
            &ledger,
            &CheckEvidence {
                dialogue_lines: vec![id("line")],
                performance_lines: vec![id("acting")],
                ..empty_evidence(clock)
            },
        )
        .findings
        .into_iter()
        .find(|finding| matches!(finding, CheckFinding::OrphanShortUse { .. }))
    };
    let dropped = || drop(DropReasonV3::Noise);
    let finding = check(keep(None), 149, dropped(), dropped()).unwrap();
    assert_eq!(
        finding,
        CheckFinding::OrphanShortUse {
            segment_id: id("island"),
            range: SourceRange::from_values(clock, 50, 199).unwrap(),
        }
    );
    assert!(!finding.is_blocking());
    for (length, left, right, lines, performances) in [
        (150, dropped(), dropped(), &[][..], &[][..]),
        (149, keep(None), dropped(), &[], &[]),
        (149, dropped(), keep(None), &[], &[]),
        (149, dropped(), dropped(), &["line"], &[]),
        (149, dropped(), dropped(), &[], &["acting"]),
    ] {
        assert!(check(
            attributed(keep(None), lines, performances),
            length,
            left,
            right
        )
        .is_none());
    }
}

#[test]
fn declared_crossfades_reserve_program_frames_on_both_sides_of_automatic_fades() {
    let mut input = binding_input(27_000);
    input.clock = Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap();
    let snapshot = snapshot(&input, false);
    let binding = snapshot.source_binding();
    let clock = binding.clock();
    let boundary = |frame| BoundaryPoint {
        id: id(format!("b{frame}")),
        frame: clock.at(frame).unwrap(),
        origin: BoundaryOrigin::CandidateEdge,
    };
    let ledger = EditLedgerV3::new(
        binding.clone(),
        None,
        BoundaryCatalog::new(
            binding,
            [0, 6000, 12000, 15000, 21000, 27000].map(boundary).to_vec(),
        )
        .unwrap(),
        vec![
            segment("first", 0, 6000, keep(None)),
            segment("first-gap", 6000, 12000, drop(DropReasonV3::Wait)),
            segment("middle", 12000, 15000, keep(None)),
            segment("second-gap", 15000, 21000, drop(DropReasonV3::Noise)),
            segment("last", 21000, 27000, keep(None)),
        ],
        vec![],
    )
    .unwrap();
    let spans = |ranges: &[(i64, i64)]| {
        DisjointSpans::new(
            clock,
            ranges
                .iter()
                .map(|&(start, end)| SourceRange::from_values(clock, start, end).unwrap())
                .collect(),
        )
        .unwrap()
    };
    let mut input = voice_input(clock);
    input.clean = spans(&[(6000, 12000)]);
    let measured = spans(&[(0, 27000)]);
    let empty = spans(&[]);
    let fade = |left, right, before_ms, after_ms| SeamCrossfadeV3 {
        left_segment: id(left),
        right_segment: id(right),
        before_ms,
        after_ms,
        note: None,
    };
    let first = fade("first", "middle", 0.0, 62.5);
    let second = fade("middle", "last", 50.0, 0.0);
    let base = plan_voice_v3(&snapshot, &ledger.clone().try_into().unwrap(), input).unwrap();
    let automatic = base
        .with_cal10_fades(
            &measured,
            &measured,
            &empty,
            &[],
            &BTreeSet::new(),
            &FadeParams::default(),
        )
        .unwrap();
    let apply = |fades| {
        let edit = ledger.clone().with_seam_crossfades(fades).unwrap();
        base.with_cal10_fades(
            &measured,
            &measured,
            &empty,
            edit.crossfade_overrides(),
            &BTreeSet::new(),
            &FadeParams::default(),
        )
    };
    assert_eq!(apply(vec![]).unwrap(), automatic);
    assert!(automatic.seams()[0].affected().unwrap().end().value() > 6600);
    for (overrides, index, program) in [
        (vec![first.clone()], 0, (6000, 9000)),
        (vec![second.clone()], 1, (6600, 9000)),
    ] {
        let ir = apply(overrides).unwrap();
        let seam = ir.seams()[index];
        let SeamTransition::Crossfade(crossfade) = seam.transition else {
            panic!("expected declared crossfade")
        };
        assert_eq!(seam.choice, None);
        assert_eq!(crossfade.law, FadeLaw::EqualPower);
        assert_eq!(
            (
                crossfade.program.start().value(),
                crossfade.program.end().value()
            ),
            program
        );
        assert!(ir.seams()[1 - index].choice.is_some());
        if let (Some(left), Some(right)) = (ir.seams()[0].affected(), ir.seams()[1].affected()) {
            assert!(left.end().value() <= right.start().value());
        }
        assert_eq!(ir.items(), base.items());
        assert_eq!(ir.with_added_se(vec![]).unwrap(), ir);
    }
    assert_eq!(
        apply(vec![first.clone(), second]),
        Err(Error::Invalid("seam_crossfades overlap an adjacent fade"))
    );

    let edit = ledger.with_seam_crossfades(vec![first]).unwrap();
    for purpose in [GapPurpose::DeclaredPause, GapPurpose::SeSpacing] {
        let spaced = base
            .with_inserted_silence(vec![SilenceInsertion {
                at: base.seams()[0].at,
                gap: SilentGap::new(1200, purpose, "gap").unwrap(),
            }])
            .unwrap();
        let error = spaced
            .with_cal10_fades(
                &measured,
                &measured,
                &empty,
                edit.crossfade_overrides(),
                &BTreeSet::new(),
                &FadeParams::default(),
            )
            .unwrap_err();
        assert!(error.to_string().contains("adjacent voice-to-voice seam"));
    }
}

#[test]
fn boundary_catalog_checks_clock_extent_and_mint_provenance() {
    let binding = binding();
    let clock = binding.clock();
    let point = |name: &str, origin| BoundaryPoint {
        id: id(name),
        frame: clock.at(50).unwrap(),
        origin,
    };
    let valid = format!("mint:{}:50", binding.sha256().to_hex());
    assert!(BoundaryCatalog::new(&binding, vec![point(&valid, BoundaryOrigin::Minted)]).is_ok());
    assert_eq!(
        BoundaryCatalog::new(&binding, vec![point(&valid, BoundaryOrigin::CandidateEdge)]),
        Err(Error::Invalid("mint prefix requires a minted boundary"))
    );
    for bad in [
        "bad".to_string(),
        format!("mint:{}:51", binding.sha256().to_hex()),
        format!("mint:{}:50", "00".repeat(32)),
    ] {
        assert!(BoundaryCatalog::new(&binding, vec![point(&bad, BoundaryOrigin::Minted)]).is_err());
    }
    let mut point = point("edge", BoundaryOrigin::SourceEdge);
    assert_eq!(
        BoundaryCatalog::new(&binding, vec![point.clone(), point.clone()]),
        Err(Error::DuplicateId)
    );
    point.frame = clock.at(101).unwrap();
    assert_eq!(
        BoundaryCatalog::new(&binding, vec![point.clone()]),
        Err(Error::OutOfBounds)
    );
    point.frame = Clock::new(2, clock.rate()).unwrap().at(50).unwrap();
    assert_eq!(
        BoundaryCatalog::new(&binding, vec![point]),
        Err(Error::ClockMismatch)
    );
}

proptest! {
    #[test]
    fn partition_accepts_only_contiguous_source_order(cut in 2..98i64) {
        let left = segment("left", 0, cut, keep(None));
        let right = |start| segment("right", start, 100, drop(DropReasonV3::Wait));
        prop_assert!(ledger(vec![left.clone(), right(cut)], vec![]).is_ok());
        prop_assert!(ledger(vec![left.clone(), right(cut + 1)], vec![]).is_err());
        prop_assert_eq!(ledger(vec![left.clone(), right(cut - 1)], vec![]), Err(Error::Overlap));
        prop_assert!(ledger(vec![right(cut), left.clone()], vec![]).is_err());
        prop_assert!(ledger(vec![left.clone()], vec![]).is_err());
        let mut duplicate = right(cut);
        duplicate.id = left.id.clone();
        prop_assert_eq!(ledger(vec![left, duplicate], vec![]), Err(Error::DuplicateId));
    }
}

#[test]
fn explicit_order_reorders_uses_and_split_points_stay_with_their_use() {
    let make = |a, b| {
        ledger(
            vec![
                segment("first", 0, 20, keep(a)),
                segment("second", 20, 100, keep(b)),
            ],
            vec![],
        )
    };
    assert!(make(Some(1), None).is_err());
    assert!(make(Some(1), Some(1)).is_err());
    assert!(ledger(
        vec![
            segment("empty", 0, 0, keep(None)),
            segment("whole", 0, 100, keep(None))
        ],
        vec![]
    )
    .is_err());
    let snapshot = snapshot(&binding_input(100), false);
    let clock = snapshot.source_binding().clock();
    let mut input = voice_input(clock);
    input.split_points = [100, 70, 20, 0, 5, 70]
        .map(|frame| clock.at(frame).unwrap())
        .to_vec();
    let ready = ReadyEditLedgerV3::try_from(make(Some(2), Some(1)).unwrap()).unwrap();
    assert_eq!(
        ranges(&plan_voice_v3(&snapshot, &ready, input.clone()).unwrap()),
        [(20, 70), (70, 100), (0, 5), (5, 20)]
    );
    input.split_points.push(clock.at(101).unwrap());
    assert_eq!(
        plan_voice_v3(&snapshot, &ready, input.clone()),
        Err(Error::OutOfBounds)
    );
    input.split_points = vec![Clock::new(3, clock.rate()).unwrap().at(10).unwrap()];
    assert_eq!(
        plan_voice_v3(&snapshot, &ready, input),
        Err(Error::ClockMismatch)
    );
}

#[test]
fn only_wait_drops_supply_clean_crossfade_handles() {
    let snapshot = snapshot(&binding_input(100), false);
    let clock = snapshot.source_binding().clock();
    let mut input = voice_input(clock);
    input.seam_requests.push(SeamRequest::new(
        0,
        TransitionRequest::Crossfade {
            before: 2,
            after: 2,
            law: FadeLaw::Linear,
        },
    ));
    let clean = || {
        DisjointSpans::new(
            clock,
            vec![
                SourceRange::from_values(clock, 30, 32).unwrap(),
                SourceRange::from_values(clock, 58, 60).unwrap(),
            ],
        )
        .unwrap()
    };
    for reason in [
        DropReasonV3::Wait,
        DropReasonV3::Retake,
        DropReasonV3::Cue,
        DropReasonV3::Staff,
        DropReasonV3::Noise,
    ] {
        let ready = ready_ledger(
            vec![
                segment("before", 0, 30, keep(None)),
                segment("cut", 30, 60, drop(reason)),
                segment("after", 60, 100, keep(None)),
            ],
            vec![],
        );
        input.clean = DisjointSpans::empty(clock);
        assert_eq!(
            plan_voice_v3(&snapshot, &ready, input.clone()),
            Err(Error::DirtyHandle)
        );
        input.clean = clean();
        let ir = plan_voice_v3(&snapshot, &ready, input.clone());
        if reason == DropReasonV3::Wait {
            assert_eq!(
                ir.unwrap().items()[0].voice().unwrap().material().clean(),
                &input.clean
            );
        } else {
            assert_eq!(ir, Err(Error::DirtyHandle));
        }
    }
}

#[test]
fn checks_report_attribution_audibility_and_marker_and_anchor_geometry() {
    use CheckFinding::*;
    let clock = binding().clock();
    let use_kind = attributed(
        keep(None),
        &["duplicate", "duplicate", "unknown-use", "once"],
        &["acted"],
    );
    let drop_kind = attributed(
        drop(DropReasonV3::Noise),
        &["missing", "unknown-drop", "once"],
        &["discarded", "unknown-performance"],
    );
    let ledger = ledger(
        vec![
            segment("use", 0, 20, use_kind),
            segment("drop", 20, 40, drop_kind),
            segment(
                "wait",
                40,
                60,
                reviewed_drop(DropReasonV3::Wait, Some("excerpt"), None, vec![]),
            ),
            segment("after", 60, 80, keep(None)),
            segment("draft", 80, 100, SegmentKindV3::Unreviewed { note: None }),
        ],
        [20, 40, 55, 60].map(point_anchor).to_vec(),
    )
    .unwrap();
    assert!(ReadyEditLedgerV3::try_from(ledger.clone()).is_err());
    let report = check_ledger(
        &ledger,
        &CheckEvidence {
            dialogue_lines: ["missing", "once", "duplicate"].map(id).to_vec(),
            performance_lines: ["acted", "discarded", "absent"].map(id).to_vec(),
            audible_spans: DisjointSpans::new(
                clock,
                vec![SourceRange::from_values(clock, 25, 60).unwrap()],
            )
            .unwrap(),
            marker_points: [0, 10, 20, 60, 80, 100]
                .map(|frame| clock.at(frame).unwrap())
                .to_vec(),
            ..empty_evidence(clock)
        },
    );
    assert!(report.is_blocking());
    let marker_warning = MarkerInsideUse {
        segment_id: id("use"),
        point: clock.at(10).unwrap(),
    };
    assert!(!marker_warning.is_blocking());
    let use_attribution = PerformanceAttribution::Use(id("use"));
    let drop_attribution = PerformanceAttribution::Drop(id("drop"));
    let expected = [
        UnknownDialogueLine {
            line_id: id("unknown-use"),
            segment_id: Some(id("use")),
        },
        MissingHeard {
            segment_id: id("drop"),
        },
        MissingDropContent {
            segment_id: id("drop"),
        },
        UnverifiedHeard {
            segment_id: id("wait"),
            heard: "excerpt".into(),
        },
        MissingDropContent {
            segment_id: id("wait"),
        },
        MissingPerformanceDropNote {
            segment_id: id("drop"),
        },
        UnknownDialogueLine {
            line_id: id("unknown-drop"),
            segment_id: Some(id("drop")),
        },
        UnknownPerformanceLine {
            line_id: id("unknown-performance"),
            segment_id: id("drop"),
        },
        Unreviewed {
            segment_id: id("draft"),
        },
        DuplicateDialogueLine {
            line_id: id("duplicate"),
            count: 2,
        },
        MissingDialogueLine {
            line_id: id("missing"),
        },
        UnassignedPerformanceLine {
            line_id: id("absent"),
        },
        marker_warning,
        SeAnchorInsideDrop {
            anchor: point_anchor(40),
            nearest_retained_boundary: Some(id("b20")),
        },
        SeAnchorInsideDrop {
            anchor: point_anchor(55),
            nearest_retained_boundary: Some(id("b60")),
        },
    ];
    assert_eq!(report.findings.len(), expected.len(), "{report:?}");
    assert!(
        expected
            .iter()
            .all(|finding| report.findings.contains(finding)),
        "{report:?}"
    );
    assert_eq!(
        report.performance_attributions,
        [
            (id("acted"), use_attribution),
            (id("discarded"), drop_attribution),
            (id("absent"), PerformanceAttribution::Unassigned),
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn performance_attribution_prefers_adopted_takes_and_reports_multiple_uses() {
    let annotated = |mut kind, names: &[&str]| {
        if let SegmentKindV3::Drop {
            heard,
            content,
            note,
            ..
        } = &mut kind
        {
            *heard = Some(id("chapter-001"));
            *content = Some(DropContent::Noise);
            *note = Some("不採用テイク".into());
        }
        attributed(kind, &[], names)
    };
    let ledger = ledger(
        vec![
            segment(
                "first-drop",
                0,
                25,
                annotated(drop(DropReasonV3::Retake), &["discarded", "adopted"]),
            ),
            segment(
                "second-drop",
                25,
                50,
                annotated(drop(DropReasonV3::Retake), &["discarded", "adopted"]),
            ),
            segment(
                "first-use",
                50,
                75,
                annotated(keep(None), &["adopted", "conflict", "conflict"]),
            ),
            segment("second-use", 75, 100, annotated(keep(None), &["conflict"])),
        ],
        vec![],
    )
    .unwrap();
    let report = check_ledger(
        &ledger,
        &CheckEvidence {
            performance_lines: ["discarded", "adopted", "conflict"].map(id).to_vec(),
            drop_proofs: ["first-drop", "second-drop"]
                .map(|name| (id(name), DropProof::LogVerified))
                .into(),
            ..empty_evidence(ledger.binding().clock())
        },
    );
    let adopted = PerformanceAttribution::Use(id("first-use"));
    assert_eq!(
        report.findings,
        [
            CheckFinding::ConflictingPerformanceLine {
                line_id: id("adopted"),
                first: PerformanceAttribution::Drop(id("first-drop")),
                other: PerformanceAttribution::Drop(id("second-drop")),
            },
            CheckFinding::ConflictingPerformanceLine {
                line_id: id("discarded"),
                first: PerformanceAttribution::Drop(id("first-drop")),
                other: PerformanceAttribution::Drop(id("second-drop")),
            },
            CheckFinding::ConflictingPerformanceLine {
                line_id: id("conflict"),
                first: adopted.clone(),
                other: PerformanceAttribution::Use(id("second-use")),
            }
        ]
    );
    assert_eq!(
        report.performance_attributions,
        [
            (
                id("discarded"),
                PerformanceAttribution::Drop(id("first-drop"))
            ),
            (id("adopted"), adopted.clone()),
            (id("conflict"), adopted),
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn heard_must_cover_the_entire_drop_even_when_clip_ranges_overlap() {
    let clock = binding().clock();
    let line = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let ledger = ledger(
        vec![
            segment(
                "drop",
                0,
                40,
                reviewed_drop(DropReasonV3::Retake, Some("take"), None, vec![]),
            ),
            segment("keep", 40, 100, keep(None)),
        ],
        vec![],
    )
    .unwrap();
    for (ranges, blocking) in [
        (vec![line(18, 40), line(0, 20)], false),
        (vec![line(0, 20), line(20, 40)], false),
        (vec![line(0, 20), line(21, 40)], true),
    ] {
        let result = check_ledger(
            &ledger,
            &CheckEvidence {
                known_clips: Some([("take".into(), ranges)].into_iter().collect()),
                ..empty_evidence(clock)
            },
        );
        assert_eq!(result.is_blocking(), blocking, "{result:?}");
    }
}

#[test]
fn audible_or_short_flagged_drops_need_specific_listening_evidence_and_content() {
    use CheckFinding::*;
    use DropContent::*;

    let clock = binding().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let segment_id = id("discard");
    for (audible, short, performance) in [
        (vec![range(25, 30)], None, false),
        (vec![], Some(range(10, 50)), false),
        (vec![], Some(range(25, 35)), false),
        (vec![], None, true),
    ] {
        let mut clips = std::collections::BTreeMap::from([
            ("chapter-001".into(), vec![range(0, 100)]),
            ("take-001".into(), vec![range(0, 50)]),
            ("drop-009".into(), vec![range(20, 40)]),
        ]);
        if let Some(short) = short {
            clips.insert("short-001".into(), vec![short]);
        }
        let expected_short_clips = if short == Some(range(10, 50)) {
            vec!["short-001".into()]
        } else {
            vec![]
        };
        let check = |reason, heard: Option<&str>, content, proof: Option<DropProof>| {
            let performance_lines = if performance {
                vec![id("acting")]
            } else {
                vec![]
            };
            let ledger = ledger(
                vec![
                    segment("first", 0, 20, keep(None)),
                    segment(
                        "discard",
                        20,
                        40,
                        SegmentKindV3::Drop {
                            reason,
                            content,
                            heard: heard.map(id),
                            replaced_by: None,
                            in_place: false,
                            lines: vec![],
                            performance_lines: performance_lines.clone(),
                            note: Some("確認済み".into()),
                        },
                    ),
                    segment("last", 40, 100, keep(None)),
                ],
                vec![],
            )
            .unwrap();
            let (report, ready) = ReadyEditLedgerV3::check(
                ledger,
                CheckEvidence {
                    performance_lines,
                    audible_spans: DisjointSpans::new(clock, audible.clone()).unwrap(),
                    known_clips: Some(clips.clone()),
                    drop_proofs: proof
                        .map(|proof| (id("discard"), proof))
                        .into_iter()
                        .collect(),
                    ..empty_evidence(clock)
                },
            );
            assert_eq!(ready.is_none(), report.is_blocking());
            report.findings
        };
        use DropReasonV3::{Cue, Retake, Staff as StaffReason, Wait};
        let listened = Some(DropProof::LogVerified);
        for reason in [Wait, DropReasonV3::Noise, Retake, Cue, StaffReason] {
            assert_eq!(
                check(reason, None, None, None),
                [
                    MissingHeard {
                        segment_id: segment_id.clone()
                    },
                    MissingDropContent {
                        segment_id: segment_id.clone()
                    }
                ]
            );
            assert_eq!(
                check(reason, Some("drop-002"), None, listened),
                [MissingDropContent {
                    segment_id: segment_id.clone()
                }]
            );
            for heard in ["drop-002"]
                .into_iter()
                .chain(expected_short_clips.first().map(String::as_str))
            {
                for proof in [None, Some(DropProof::Unresolved)] {
                    assert_eq!(
                        check(reason, Some(heard), Some(Noise), proof),
                        [UnverifiedHeard {
                            segment_id: segment_id.clone(),
                            heard: heard.into(),
                        }]
                    );
                }
                for proof in [DropProof::LogVerified, DropProof::OwnerConfirmed] {
                    assert!(check(reason, Some(heard), Some(Noise), Some(proof)).is_empty());
                }
            }
        }
        for heard in ["chapter-001", "take-001"] {
            assert_eq!(
                check(DropReasonV3::Noise, Some(heard), Some(Noise), listened),
                [InadequateHeardClip {
                    segment_id: segment_id.clone(),
                    heard: heard.into(),
                    expected_short_clips: expected_short_clips.clone(),
                }]
            );
        }
        for reason in [DropReasonV3::Noise, Wait] {
            assert_eq!(
                check(reason, Some("drop-002"), Some(Performance), listened),
                [PerformanceDroppedAsWaitOrNoise {
                    segment_id: segment_id.clone()
                }]
            );
            for content in [Noise, Silence, Breath, Staff] {
                assert!(check(reason, Some("drop-002"), Some(content), listened).is_empty());
                assert!(check(reason, Some("drop-009"), Some(content), listened).is_empty());
            }
        }
        for invalid in ["drop-003", "fabricated-1"] {
            assert_eq!(
                check(DropReasonV3::Noise, Some(invalid), Some(Noise), listened),
                [InvalidHeardReference {
                    segment_id: segment_id.clone(),
                    heard: invalid.into()
                }]
            );
        }
    }
}

#[test]
fn se_anchors_at_dropped_source_edges_propose_retained_boundaries() {
    let ledger = ledger(
        vec![
            segment("lead", 0, 20, drop(DropReasonV3::Noise)),
            segment("use", 20, 80, keep(None)),
            segment("tail", 80, 100, drop(DropReasonV3::Noise)),
        ],
        [0, 20, 80, 100].map(point_anchor).to_vec(),
    )
    .unwrap();
    let report = check_ledger(&ledger, &empty_evidence(ledger.binding().clock()));
    assert_eq!(
        report.findings,
        [
            CheckFinding::OrphanShortUse {
                segment_id: id("use"),
                range: SourceRange::from_values(ledger.binding().clock(), 20, 80).unwrap(),
            },
            CheckFinding::SeAnchorInsideDrop {
                anchor: point_anchor(0),
                nearest_retained_boundary: Some(id("b20")),
            },
            CheckFinding::SeAnchorInsideDrop {
                anchor: point_anchor(100),
                nearest_retained_boundary: Some(id("b80")),
            },
        ]
    );
}

#[test]
fn se_anchor_roles_are_unique_and_point_is_exclusive_per_key() {
    use SeAnchorRole::{Point, Start, Stop};
    let with_roles = |roles: [SeAnchorRole; 2]| {
        ledger(
            vec![segment("whole", 0, 100, keep(None))],
            roles
                .into_iter()
                .zip([20, 80])
                .map(|(role, frame)| SeAnchorV3 {
                    source: None,
                    pan: None,
                    se_key: id("effect"),
                    boundary_id: id(format!("b{frame}")),
                    role,
                })
                .collect(),
        )
    };
    let mixed = Error::Invalid("mixed point and continuous SE anchor roles");
    for (roles, expected) in [
        ([Point, Point], Some(Error::DuplicateId)),
        ([Start, Start], Some(Error::DuplicateId)),
        ([Stop, Stop], Some(Error::DuplicateId)),
        ([Point, Start], Some(mixed.clone())),
        ([Stop, Point], Some(mixed)),
        ([Start, Stop], None),
    ] {
        assert_eq!(with_roles(roles).err(), expected, "{roles:?}");
    }
}

#[test]
fn evidence_clocks_and_snapshot_marker_binding_are_checked() {
    let binding = binding();
    let clock = binding.clock();
    let other_clock = Clock::new(3, clock.rate()).unwrap();
    let point = other_clock.at(30).unwrap();
    let draft = ledger(vec![segment("whole", 0, 100, keep(None))], vec![]).unwrap();
    let report = check_ledger(
        &draft,
        &CheckEvidence {
            marker_points: vec![point],
            ..empty_evidence(other_clock)
        },
    );
    assert_eq!(
        report.findings,
        [
            CheckFinding::AudibleSpansClockMismatch,
            CheckFinding::MarkerPointClockMismatch { point },
        ]
    );
    let snapshot = snapshot(&binding_input(100), true);
    let mismatch = Error::Invalid("marker snapshot binding mismatch");
    for (digest, expected) in [
        (None, Some(mismatch.clone())),
        (Some(binding.sha256().to_hex()), None),
        (Some("b".repeat(64)), Some(mismatch)),
    ] {
        let marker = digest
            .map(|sha| MarkerBinding::parse("marker".into(), sha, clock, 100, &binding).unwrap());
        let ledger = EditLedgerV3::new(
            binding.clone(),
            marker,
            draft.boundaries().clone(),
            draft.segments().to_vec(),
            vec![],
        )
        .unwrap();
        let ready = ReadyEditLedgerV3::try_from(ledger).unwrap();
        assert_eq!(
            plan_voice_v3(&snapshot, &ready, voice_input(clock)).err(),
            expected
        );
    }
}

#[test]
fn dropping_the_entire_source_leaves_no_program() {
    let source = binding_input(100);
    let snapshot = snapshot(&source, false);
    let ready = ready_ledger(
        vec![segment("whole", 0, 100, drop(DropReasonV3::Wait))],
        vec![],
    );
    assert_eq!(
        plan_voice_v3(&snapshot, &ready, voice_input(source.clock)),
        Err(Error::Invalid("empty program")),
    );
}

#[test]
fn ordered_segments_preserve_voice_length_and_source_mapping() {
    let source = binding_input(100);
    let snapshot = snapshot(&source, false);
    for order in [[0, 3, 4, 2, 5, 1, 6], [0, 3, 4, 1, 5, 2, 6]] {
        let ends = [0, 3, 6, 10, 13, 20, 23, 100];
        let segments = ends
            .windows(2)
            .zip(order)
            .map(|(ends, order)| {
                segment(
                    &format!("part-{order}"),
                    ends[0],
                    ends[1],
                    keep(Some(order)),
                )
            })
            .collect();
        let ready = ready_ledger(segments, vec![]);
        let ir = plan_voice_v3(&snapshot, &ready, voice_input(source.clock)).unwrap();
        let mut expected: Vec<_> = ends.windows(2).zip(order).collect();
        expected.sort_by_key(|(_, order)| *order);
        assert_eq!(
            ranges(&ir),
            expected
                .iter()
                .map(|(ends, _)| (ends[0], ends[1]))
                .collect::<Vec<_>>()
        );
        assert_eq!(ir.length(), 100);
        let frame = if order[5] == 1 { 3 } else { 6 };
        assert_eq!(
            ir.map_source_point(source.clock.at(20).unwrap())
                .unwrap()
                .unwrap()
                .value(),
            frame
        );
    }
}

#[test]
fn anchors_leave_voice_geometry_and_source_binding_is_checked() {
    let source = binding_input(100);
    let original = snapshot(&source, false);
    let make = |anchors| ready_ledger(vec![segment("whole", 0, 100, keep(None))], anchors);
    let baseline = make(vec![]);
    let anchored = make(vec![point_anchor(30)]);
    assert_eq!(
        plan_voice_v3(&original, &baseline, voice_input(source.clock)),
        plan_voice_v3(&original, &anchored, voice_input(source.clock)),
    );
    let mut changed = source;
    changed.sha256 = "f".repeat(64);
    let other = snapshot(&changed, false);
    assert_eq!(
        plan_voice_v3(&other, &anchored, voice_input(changed.clock)),
        Err(Error::Invalid("edit snapshot binding mismatch")),
    );
}

#[test]
fn cal10_handles_stop_at_adjacent_noise_retake_and_unconfirmed_wait() {
    use otohane_plan::timeline::SeamTransition;

    let source = binding_input(100);
    let snapshot = snapshot(&source, false);
    let ready = ready_ledger(
        vec![
            segment("left", 0, 8, keep(None)),
            segment("wait-left", 8, 10, drop(DropReasonV3::Wait)),
            segment("noise", 10, 12, drop(DropReasonV3::Noise)),
            segment("retake", 12, 14, drop(DropReasonV3::Retake)),
            segment("wait", 14, 15, drop(DropReasonV3::Wait)),
            segment("cue", 15, 16, drop(DropReasonV3::Cue)),
            segment("wait-right", 16, 22, drop(DropReasonV3::Wait)),
            segment("right", 22, 100, keep(None)),
        ],
        vec![],
    );
    let clock = source.clock;
    let span = |lo, hi| SourceRange::from_values(clock, lo, hi).unwrap();
    let request = |after| {
        SeamRequest::new(
            0,
            TransitionRequest::Crossfade {
                before: 2,
                after,
                law: FadeLaw::EqualPower,
            },
        )
    };
    let mut input = voice_input(clock);
    input.clean = DisjointSpans::new(clock, vec![span(8, 10), span(16, 22)]).unwrap();
    input.seam_requests = vec![request(2)];
    let ir = plan_voice_v3(&snapshot, &ready, input.clone()).unwrap();
    assert_eq!(ranges(&ir), [(0, 8), (22, 100)]);
    assert_eq!(ir.length(), 86);
    let SeamTransition::Crossfade(fade) = ir.seams()[0].transition else {
        panic!("clean wait supports a crossfade");
    };
    assert_eq!(fade.left_handle, Some(span(8, 10)));
    assert_eq!(fade.right_handle, Some(span(20, 22)));
    let material = ir.items()[0].voice().unwrap().material();
    for blocked in [span(10, 12), span(12, 14), span(14, 15), span(15, 16)] {
        assert_eq!(material.handle(blocked), Err(Error::DirtyHandle));
    }
    for (after, clean) in [
        (Some(3), vec![span(8, 10), span(16, 22)]),
        (Some(2), vec![span(8, 10), span(16, 20)]),
        (None, vec![span(8, 22)]),
    ] {
        let input = VoicePlanInput {
            seam_requests: after.into_iter().map(request).collect(),
            clean: DisjointSpans::new(clock, clean).unwrap(),
            ..input.clone()
        };
        assert_eq!(
            plan_voice_v3(&snapshot, &ready, input),
            Err(Error::DirtyHandle)
        );
    }
}

#[test]
fn cue_anchor_requires_one_candidate_inside_its_utterances_retained_use() {
    let source = binding();
    let assigned = |name| SegmentKindV3::Use {
        order: None,
        attenuation_db: None,
        lines: vec![id(name)],
        performance_lines: vec![],
        note: None,
    };
    let ledger = EditLedgerV3::new(
        source.clone(),
        None,
        catalog(&source),
        vec![
            segment("take", 0, 40, assigned("b0001")),
            segment("discard", 40, 60, drop(DropReasonV3::Wait)),
            segment("other", 60, 100, assigned("b0002")),
        ],
        vec![],
    )
    .unwrap();
    for candidates in [&[][..], &[40, 50, 60, 75], &[10, 20]] {
        assert_eq!(ledger.cue_anchor("b0001", candidates).unwrap(), None);
    }
    let Some(point) = ledger.cue_anchor("b0001", &[20, 45, 80]).unwrap() else {
        panic!("unique retained CTC candidate")
    };
    assert_eq!(point.sample().value(), 20);
    assert_eq!(point.range_id().as_str(), "take");
}

#[test]
fn heard_lines_verify_outside_dialogue_when_clip_intersects_use_segment() {
    let source = binding();
    let clock = source.clock();
    let span = |a, b| SourceRange::from_values(clock, a, b).unwrap();
    let base = EditLedgerV3::new(
        source.clone(),
        None,
        catalog(&source),
        vec![
            segment(
                "drop-retake",
                0,
                40,
                reviewed_drop(
                    DropReasonV3::Retake,
                    Some("short-001"),
                    Some(DropContent::Noise),
                    vec![],
                ),
            ),
            segment(
                "kept-take",
                40,
                100,
                attributed(keep(None), &["b0001"], &[]),
            ),
        ],
        vec![],
    )
    .unwrap();
    let evidence = CheckEvidence {
        dialogue_lines: vec![id("b0001")],
        dialogue_ranges: std::collections::BTreeMap::from([(id("b0001"), vec![span(10, 30)])]),
        known_clips: Some(std::collections::BTreeMap::from([
            ("short-001".to_owned(), vec![span(0, 40)]),
            ("short-002".to_owned(), vec![span(50, 90)]),
        ])),
        drop_proofs: [(id("drop-retake"), DropProof::LogVerified)].into(),
        ..empty_evidence(clock)
    };

    let unverified = check_ledger(&base, &evidence);
    assert_eq!(
        unverified.findings,
        [CheckFinding::DialogueLineOutsideUse {
            line_id: id("b0001"),
            segment_id: id("kept-take")
        }]
    );
    assert!(unverified.is_blocking());

    for bad_clip in ["short-001", "unknown-clip"] {
        let bad = base
            .clone()
            .with_heard_lines(vec![HeardLineV3 {
                line_id: id("b0001"),
                segment_id: id("kept-take"),
                heard: id(bad_clip),
                note: "非交差または未知クリップ".into(),
            }])
            .unwrap();
        let report = check_ledger(&bad, &evidence);
        assert_eq!(
            report.findings,
            [
                CheckFinding::InvalidHeardReference {
                    segment_id: id("kept-take"),
                    heard: bad_clip.to_owned(),
                },
                CheckFinding::DialogueLineOutsideUse {
                    line_id: id("b0001"),
                    segment_id: id("kept-take"),
                },
            ]
        );
        assert!(report.is_blocking());
    }

    let verified = base
        .with_heard_lines(vec![HeardLineV3 {
            line_id: id("b0001"),
            segment_id: id("kept-take"),
            heard: id("short-002"),
            note: "実聴により採用テイクあり".into(),
        }])
        .unwrap();
    let ok_report = check_ledger(&verified, &evidence);
    assert!(ok_report.findings.is_empty(), "{:?}", ok_report.findings);
    assert!(!ok_report.is_blocking());
}

fn discarded(
    reason: DropReasonV3,
    content: Option<DropContent>,
    replaced_by: Option<&str>,
    lines: &[&str],
    performance_lines: &[&str],
) -> EditLedgerV3 {
    let ids = |names: &[&str]| names.iter().copied().map(id).collect::<Vec<_>>();
    ledger(
        vec![
            segment(
                "dropped",
                0,
                40,
                SegmentKindV3::Drop {
                    reason,
                    content,
                    heard: Some(id("drop-001")),
                    replaced_by: replaced_by.map(id),
                    in_place: false,
                    lines: ids(lines),
                    performance_lines: ids(performance_lines),
                    note: Some("reviewed".into()),
                },
            ),
            segment(
                "adopted",
                40,
                100,
                attributed(keep(None), &["L1", "L2"], &["P1"]),
            ),
        ],
        vec![],
    )
    .unwrap()
}

fn proven(proof: Option<DropProof>) -> CheckEvidence {
    let clock = binding().clock();
    let span = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    CheckEvidence {
        dialogue_lines: vec![id("L1"), id("L2")],
        dialogue_ranges: [
            (id("L1"), vec![span(5, 20), span(45, 70)]),
            (id("L2"), vec![span(20, 35), span(70, 95)]),
        ]
        .into(),
        performance_lines: vec![id("P1")],
        drop_proofs: proof
            .map(|proof| (id("dropped"), proof))
            .into_iter()
            .collect(),
        ..empty_evidence(clock)
    }
}

fn unique_performance(ledger: &EditLedgerV3, proof: DropProof) -> bool {
    let report = check_ledger(ledger, &proven(Some(proof)));
    let found = report
        .findings
        .iter()
        .any(|finding| matches!(finding, CheckFinding::UniquePerformance { .. }));
    assert!(!found || report.is_blocking());
    found
}

#[test]
fn performance_is_discarded_only_by_a_retake_whose_lines_are_all_adopted() {
    use DropReasonV3::{Cue, Retake, Staff};
    let performance = Some(DropContent::Performance);
    let listened = DropProof::LogVerified;
    for reason in [Staff, Cue, Retake] {
        assert!(unique_performance(
            &discarded(reason, performance, None, &["L1"], &[]),
            listened
        ));
    }
    for reason in [Staff, Cue] {
        assert!(unique_performance(
            &discarded(reason, performance, Some("adopted"), &["L1"], &[]),
            listened
        ));
    }
    for target in ["adopted", "L1"] {
        assert!(!unique_performance(
            &discarded(Retake, performance, Some(target), &["L1"], &[]),
            listened
        ));
    }
    for (lines, performances, blocked) in [
        (&["L1", "L2"][..], &["P1"][..], false),
        (&["L1", "L9"], &[], true),
        (&["L1"], &["P9"], true),
    ] {
        assert_eq!(
            unique_performance(
                &discarded(Retake, performance, Some("adopted"), lines, performances),
                listened
            ),
            blocked,
            "{lines:?} {performances:?}"
        );
    }
    for target in ["dropped", "missing"] {
        assert!(unique_performance(
            &discarded(Retake, performance, Some(target), &["L1"], &[]),
            listened
        ));
    }
}

#[test]
fn untagged_performance_needs_the_owner_even_with_an_adopted_target() {
    let untagged = discarded(
        DropReasonV3::Retake,
        Some(DropContent::Performance),
        Some("adopted"),
        &[],
        &[],
    );
    assert!(unique_performance(&untagged, DropProof::LogVerified));
    assert!(!unique_performance(&untagged, DropProof::OwnerConfirmed));
}

#[test]
fn a_line_tag_explains_a_performance_only_where_that_line_was_read() {
    let clock = binding().clock();
    let span = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let performance = Some(DropContent::Performance);
    let tagged = |lines: &[&str], performances: &[&str]| {
        discarded(
            DropReasonV3::Retake,
            performance,
            Some("adopted"),
            lines,
            performances,
        )
    };
    let blocked = |ledger: &EditLedgerV3, readings: Vec<SourceRange>, proof| {
        let mut evidence = proven(Some(proof));
        if readings.is_empty() {
            evidence.dialogue_ranges.remove(&id("L1"));
        } else {
            evidence.dialogue_ranges.insert(id("L1"), readings);
        }
        check_ledger(ledger, &evidence)
            .findings
            .iter()
            .any(|finding| matches!(finding, CheckFinding::UniquePerformance { .. }))
    };
    let adopted = span(45, 70);
    for (lines, performances, readings, expected) in [
        (&["L1"][..], &[][..], vec![span(5, 20), adopted], false),
        (&["L1"], &[], vec![adopted], true),
        (&["L1"], &[], vec![], true),
        (&["L1", "L2"], &[], vec![adopted], true),
        (&[], &["P1"], vec![span(5, 20), adopted], true),
    ] {
        let ledger = tagged(lines, performances);
        assert_eq!(
            blocked(&ledger, readings.clone(), DropProof::LogVerified),
            expected,
            "{lines:?} {performances:?} {readings:?}"
        );
        assert!(!blocked(&ledger, readings, DropProof::OwnerConfirmed));
    }
}

#[test]
fn a_reported_performance_or_unknown_blocks_even_a_quiet_drop() {
    let quiet = discarded(DropReasonV3::Wait, None, None, &[], &[]);
    let report = check_ledger(&quiet, &proven(Some(DropProof::Unresolved)));
    assert_eq!(
        report.findings,
        [CheckFinding::UnverifiedHeard {
            segment_id: id("dropped"),
            heard: "drop-001".into(),
        }]
    );
    assert!(report.is_blocking());
}

#[test]
fn a_handwritten_drop_reference_is_not_listening_evidence() {
    let ledger = discarded(
        DropReasonV3::Staff,
        Some(DropContent::Staff),
        None,
        &[],
        &[],
    );
    let handwritten = check_ledger(&ledger, &proven(None));
    assert_eq!(
        handwritten.findings,
        [CheckFinding::UnverifiedHeard {
            segment_id: id("dropped"),
            heard: "drop-001".into(),
        }]
    );
    assert!(handwritten.is_blocking());
    assert!(check_ledger(&ledger, &proven(Some(DropProof::LogVerified)))
        .findings
        .is_empty());
}

#[test]
fn annotations_must_name_an_existing_segment() {
    use otohane_plan::edit_v3::SegmentAnnotationV3;
    let annotate = |target: &str| {
        discarded(DropReasonV3::Retake, None, Some("adopted"), &["L1"], &[]).with_annotations(vec![
            SegmentAnnotationV3 {
                line_id: id("L1"),
                segment_id: id(target),
                source_frames: [40, 100],
                kind: Some("dialogue_ctc".into()),
            },
        ])
    };
    assert_eq!(annotate("adopted").unwrap().annotations().len(), 1);
    assert!(annotate("missing").is_err());
}

#[test]
fn director_cut_requires_owner_confirmation_note_and_no_replacement() {
    let performance = Some(DropContent::Performance);
    let cut = discarded(DropReasonV3::DirectorCut, performance, None, &[], &[]);
    assert!(unique_performance(&cut, DropProof::LogVerified));
    assert!(!unique_performance(&cut, DropProof::OwnerConfirmed));
    assert!(check_ledger(&cut, &proven(Some(DropProof::OwnerConfirmed)))
        .findings
        .is_empty());

    let with_replacement = discarded(
        DropReasonV3::DirectorCut,
        performance,
        Some("adopted"),
        &["L1"],
        &[],
    );
    assert!(unique_performance(
        &with_replacement,
        DropProof::OwnerConfirmed
    ));

    let without_note = ledger(
        vec![
            segment(
                "dropped",
                0,
                40,
                SegmentKindV3::Drop {
                    reason: DropReasonV3::DirectorCut,
                    heard: Some(id("drop-001")),
                    content: performance,
                    replaced_by: None,
                    in_place: false,
                    lines: vec![],
                    performance_lines: vec![],
                    note: Some("   ".into()),
                },
            ),
            segment(
                "adopted",
                40,
                100,
                attributed(keep(None), &["L1", "L2"], &["P1"]),
            ),
        ],
        vec![],
    )
    .unwrap();
    let report = check_ledger(&without_note, &proven(Some(DropProof::OwnerConfirmed)));
    assert_eq!(
        report.findings,
        [CheckFinding::MissingDirectorCutNote {
            segment_id: id("dropped"),
        }]
    );
    assert!(report.is_blocking());
}
