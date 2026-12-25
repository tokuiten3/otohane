use super::dialogue_fixture::{
    analysis_input, dialogue_fixture, dialogue_input, occ, target, word,
};
use super::edit_fixture;
use super::scene::{scores, Scene};
use observation::dialogue::{DialogueInput, DialogueOccurrence};
use otohane_perception::observation;
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::AsrPositionEvidence as Position;
use otohane_plan::observation::AsrPositionEvidence::{ProviderVerified as V, Unverified as U};

#[derive(Clone, Copy)]
struct TakeScene<'a> {
    segments: &'a [(i64, i64, Position)],
    occurrences: &'a [DialogueOccurrence<'a>],
    sounds: &'a [(i64, i64)],
    envelope: (i64, i64),
    lexical: &'a [(i64, i64)],
    asr_coverage: &'a [(i64, i64)],
}

const TAKE_EXTENT: (i64, i64) = (0, 192_000);
const TWO_READS: TakeScene<'static> = TakeScene {
    segments: &[(24_000, 48_000, V), (96_000, 120_000, V)],
    occurrences: &[occ("L1", &[0], &["a"]), occ("L1", &[1], &["a"])],
    sounds: &[(24_000, 48_000), (96_000, 120_000)],
    envelope: TAKE_EXTENT,
    lexical: &[(30_000, 35_040), (100_800, 105_600)],
    asr_coverage: &[TAKE_EXTENT],
};
const THREE_READS: TakeScene<'static> = TakeScene {
    segments: &[
        (24_000, 48_000, V),
        (72_000, 96_000, V),
        (120_000, 144_000, V),
    ],
    occurrences: &[
        occ("L1", &[0], &["a"]),
        occ("L1", &[1], &["a"]),
        occ("L1", &[2], &["a"]),
    ],
    sounds: &[(24_000, 48_000), (72_000, 96_000), (120_000, 144_000)],
    lexical: &[(30_000, 35_040), (76_800, 81_600)],
    ..TWO_READS
};

fn analyze_take_fixture(spec: TakeScene<'_>) -> observation::dialogue::DialogueAnalysis {
    use observation::dialogue::analyze_dialogue;

    let (snapshot, method) = dialogue_fixture(TAKE_EXTENT.1, false);
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-test",
        scene.spans(spec.asr_coverage),
        spec.segments
            .iter()
            .map(|&(a, b, position)| (scene.range(a, b), "a", position)),
    );
    let emissions = scene.emissions("ctc-test", &["-", "a", "*"], 480, |a| {
        scores(
            3,
            usize::from(spec.lexical.iter().any(|&(s, e)| s <= a && a < e)),
        )
    });
    let envelope = scene.envelope("env-test", spec.envelope.0..spec.envelope.1, |_| false);
    let audible = scene.spans(spec.sounds);
    let protected = scene.spans(&[]);
    analyze_dialogue(
        DialogueInput {
            occurrences: spec.occurrences,
            ..dialogue_input(
                &snapshot,
                &asr,
                Some(&emissions),
                &envelope,
                &audible,
                &protected,
            )
        },
        &Default::default(),
    )
    .unwrap()
}

#[test]
fn take_boundary_scenarios() {
    use observation::dialogue::TakeBoundaryReason as Reason;
    let scenarios = [
        (
            "midpoint",
            TakeScene {
                segments: &[
                    (24_000, 48_000, V),
                    (96_000, 120_960, V),
                    (130_560, 150_720, V),
                ],
                occurrences: &[
                    occ("L1", &[0], &["a"]),
                    occ("L1", &[1], &["a"]),
                    occ("L2", &[2], &["a"]),
                ],
                sounds: &[
                    (24_000, 48_000),
                    (96_000, 120_960),
                    (125_760, 126_720),
                    (130_560, 150_720),
                ],
                lexical: &[(30_000, 35_040), (115_200, 120_960), (135_360, 140_160)],
                ..TWO_READS
            },
            Reason::CrossesDialogueBoundary,
            true,
            Some((96_000, 126_720)),
        ),
        (
            "overlap",
            TakeScene {
                segments: &[
                    (28_800, 57_600, V),
                    (57_600, 70_000, U),
                    (96_000, 120_000, V),
                ],
                occurrences: &[occ("L1", &[0], &["a"]), occ("L1", &[2], &["a"])],
                sounds: &[(24_000, 70_960), (96_000, 120_000)],
                lexical: &[(33_600, 38_400), (100_800, 105_600)],
                ..TWO_READS
            },
            Reason::OverlapsOtherSpeech,
            true,
            Some((57_600, 70_000)),
        ),
        (
            "unmeasured",
            TakeScene {
                sounds: &[(24_000, 48_000)],
                envelope: (0, 60_480),
                lexical: &[(30_000, 35_040)],
                ..TWO_READS
            },
            Reason::UnmeasuredAudio,
            false,
            None,
        ),
        (
            "silent",
            TakeScene {
                sounds: &[(24_000, 48_000)],
                lexical: &[(30_000, 35_040)],
                ..TWO_READS
            },
            Reason::NoAudibleRead,
            false,
            None,
        ),
        (
            "no quiet before",
            TakeScene {
                envelope: (24_000, 192_000),
                ..TWO_READS
            },
            Reason::MissingQuietBefore,
            true,
            None,
        ),
        (
            "no pronunciation",
            TakeScene {
                occurrences: &[occ("L1", &[0], &[]), occ("L1", &[1], &[])],
                lexical: &[],
                ..TWO_READS
            },
            Reason::MissingPronunciation,
            true,
            None,
        ),
    ];
    for (name, spec, reason, expect_take, issue_range) in scenarios {
        let output = analyze_take_fixture(spec);
        let issues: Vec<_> = output
            .reads
            .iter()
            .filter(|r| r.dialogue_id == "L1")
            .flat_map(|r| r.boundary_issues())
            .map(|i| (i.range.start().value(), i.range.end().value(), i.reason))
            .collect();
        assert!(issues.iter().any(|i| i.2 == reason), "{name}: {issues:?}");
        let asked = output
            .candidate_groups
            .iter()
            .any(|q| q.id == "group-take-L1");
        assert_eq!(asked, expect_take, "{name}");
        if let Some((start, end)) = issue_range {
            assert!(issues.contains(&(start, end, reason)), "{name}: {issues:?}");
        }
    }
}

#[test]
fn take_boundary_unverified_position() {
    let output = analyze_take_fixture(TakeScene {
        segments: &[
            (24_000, 48_000, V),
            (72_000, 96_000, V),
            (120_000, 144_000, U),
        ],
        ..THREE_READS
    });
    assert!(output.reads[2].alignment_index.is_none());
    assert!(output.reads[2].retained.is_some());
    assert!(output
        .candidate_groups
        .iter()
        .any(|q| q.id == "group-take-L1"));
}

#[test]
fn take_boundary_offers_an_unbounded_read_by_its_transcript() {
    let output = analyze_take_fixture(TakeScene {
        occurrences: &[
            occ("L1", &[0], &["a"]),
            occ("L1", &[1], &["a"]),
            occ("L1", &[2], &[]),
        ],
        ..THREE_READS
    });
    assert!(output.reads[2].retained.is_none());
    assert!(output.protected.contains(output.reads[2].coarse).unwrap());
    let take = output.candidate_groups.iter().find_map(|q| match &q.kind {
        otohane_plan::decisions::DiscoveryGroupKindInput::Take { candidate_ids, .. } => {
            Some(candidate_ids.len())
        }
        _ => None,
    });
    assert_eq!(take, Some(3));
}

#[test]
fn single_read_missing_pronunciation_does_not_hold_a_take() {
    let output = analyze_take_fixture(TakeScene {
        occurrences: &[
            occ("L1", &[0], &["a"]),
            occ("L1", &[1], &["a"]),
            occ("L2", &[2], &[]),
        ],
        ..THREE_READS
    });
    let candidate_groups: Vec<_> = output
        .candidate_groups
        .iter()
        .map(|q| q.id.as_str())
        .collect();
    assert_eq!(
        candidate_groups
            .iter()
            .filter(|id| id.starts_with("group-take"))
            .collect::<Vec<_>>(),
        [&"group-take-L1"]
    );
    assert!(output.reads[2].retained.is_none());
}

#[test]
fn single_reads_without_silence_do_not_hold_a_take() {
    let output = analyze_take_fixture(TakeScene {
        segments: &[(24_000, 48_000, V), (48_000, 72_000, V)],
        occurrences: &[occ("L1", &[0], &["a"]), occ("L2", &[1], &["a"])],
        sounds: &[(24_000, 72_000)],
        lexical: &[(30_000, 35_040), (52_800, 57_600)],
        ..TWO_READS
    });
    assert!(output.candidate_groups.iter().all(|q| !matches!(
        q.kind,
        otohane_plan::decisions::DiscoveryGroupKindInput::Take { .. }
    )));
    assert!(output.reads.iter().all(|read| read.retained.is_none()));
}

#[test]
fn take_spanning_asr_coverage_gap_can_use_acoustic_boundaries() {
    let output = analyze_take_fixture(TakeScene {
        segments: &[
            (24_000, 48_000, V),
            (96_000, 108_000, V),
            (120_000, 144_000, V),
        ],
        occurrences: &[occ("L1", &[0], &["a"]), occ("L1", &[1, 2], &["a"])],
        sounds: &[(24_000, 48_000), (96_000, 108_000), (120_000, 144_000)],
        lexical: &[(30_000, 35_040)],
        asr_coverage: &[(0, 108_000), (120_000, 192_000)],
        ..TWO_READS
    });
    assert!(output.reads[1].alignment_index.is_none());
    assert_eq!(output.reads[1].retained, Some(output.reads[1].coarse));
    assert_eq!(output.candidate_groups[0].id, "group-take-L1");
    assert_eq!(output.candidates.len(), 2);
}

#[test]
fn inside_neighbor_prefix_take_rejection_keeps_the_previous_line() {
    use observation::dialogue::analyze_dialogue;
    use otohane_plan::{decisions::CandidateInput, observation::AsrPositionEvidence};

    let (snapshot, method) = dialogue_fixture(240_000, false);
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-1",
        DisjointSpans::new(clock, vec![extent]).unwrap(),
        [
            (24_000, 60_000, "まえ"),
            (72_000, 144_000, "まえあい"),
            (156_000, 204_000, "あいう"),
        ]
        .into_iter()
        .map(|(start, end, text)| {
            (
                range(start, end),
                text,
                AsrPositionEvidence::ProviderVerified,
            )
        }),
    );
    let audible = DisjointSpans::new(
        clock,
        [
            range(24_000, 60_000),
            range(72_000, 144_000),
            range(156_000, 204_000),
        ]
        .into_iter()
        .collect::<Vec<_>>(),
    )
    .unwrap();
    let envelope = scene.audible_envelope("envelope-1", 0..extent.len(), &audible);
    let emissions = scene.emissions(
        "emission-1",
        &["-", "*", "p", "q", "a", "b", "c"],
        480,
        |start| {
            let class = match start {
                24_000..42_000 => 2,
                42_000..60_000 => 3,
                72_000..96_000 => 2,
                96_000..114_000 => 3,
                114_000..132_000 => 4,
                132_000..150_000 => 5,
                156_000..174_000 => 4,
                174_000..192_000 => 5,
                192_000..210_000 => 6,
                _ => 0,
            };
            scores(7, class)
        },
    );
    let protected = DisjointSpans::empty(clock);
    let script = ["まえ", "あいう"];
    let l0 = &["p", "q"];
    let l1 = &["a", "b", "c"];
    let w0 = [word(0..1, "マ", &["p"]), word(1..2, "エ", &["q"])];
    let w1 = [
        word(0..1, "マ", &["p"]),
        word(1..2, "エ", &["q"]),
        word(2..3, "ア", &["a"]),
        word(3..4, "イ", &["b"]),
    ];
    let w2 = [
        word(0..1, "ア", &["a"]),
        word(1..2, "イ", &["b"]),
        word(2..3, "ウ", &["c"]),
    ];
    let targets = [target(0, &w0), target(1, &w1), target(2, &w2)];
    let output = analyze_dialogue(
        DialogueInput {
            occurrences: &[
                occ("L0", &[0], l0),
                occ("L1", &[1], l1),
                occ("L1", &[2], l1),
            ],
            restart_targets: &targets,
            script: &script,
            script_readings: &[("L0", l0), ("L1", l1)],
            ..dialogue_input(
                &snapshot,
                &asr,
                Some(&emissions),
                &envelope,
                &audible,
                &protected,
            )
        },
        &Default::default(),
    )
    .unwrap();

    let mixed = output
        .candidates
        .iter()
        .find_map(|candidate| match candidate {
            CandidateInput { id, start, end } if id.starts_with("take-L1") && *start < 144_000 => {
                Some((*start, *end))
            }
            _ => None,
        })
        .expect("clipped mixed take candidate");
    assert!(
        mixed.0 >= 91_200,
        "mixed take keeps the neighbor head out: {mixed:?}"
    );
    let clean = output
        .candidates
        .iter()
        .find_map(|candidate| match candidate {
            CandidateInput { id, start, end } if id.starts_with("take-L1") && *start >= 144_000 => {
                Some((*start, *end))
            }
            _ => None,
        })
        .expect("clean take candidate");

    analysis_input(&snapshot, &output, None).validate().unwrap();
    let kept = edit_fixture::retained_sources(
        &snapshot,
        &[(mixed.0, mixed.1, DropReasonV3::Retake)],
        None,
    );
    assert!(kept.iter().any(|range| range
        .contains(SourceRange::from_values(clock, clean.0, clean.1).unwrap())
        .unwrap()));
    assert!(
        kept.iter()
            .any(|r| r.start().value() <= 30_000 && r.end().value() >= 50_000),
        "previous line L0 remains: {kept:?}"
    );
    assert!(
        kept.iter()
            .any(|r| r.start().value() <= 80_000 && r.end().value() >= 90_000),
        "neighbor head of the rejected mixed take remains: {kept:?}"
    );
}
