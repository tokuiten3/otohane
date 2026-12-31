use super::dialogue_fixture::{analysis_input, target, word};
use super::edit_fixture;
use super::lexical_scene::{
    analyze_scene, analyze_scene_with_pickups, ctc_regions, lexical_scene, LexicalScene, SceneSpec,
    Script, U, V,
};
use otohane_perception::observation::dialogue::{DialogueAnalysis, RestartTarget, RestartWord};
use otohane_plan::discovery::{CandidateInput, DiscoveryGroupKindInput};
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::gap_discovery::GapDiscovery;
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::AsrPositionEvidence as Position;
use std::collections::BTreeMap;

const L1: &[&str] = &["a", "b", "c", "d"];
const L1_EIGHT: &[&str] = &["a", "b", "c", "d", "e", "f", "g", "h"];
const L2: &[&str] = &["g", "h"];

const REREAD_CD: &[RestartWord<'static>] = &[word(0..1, "カ", &["c"]), word(1..2, "キ", &["d"])];
const REREAD_CDE: &[RestartWord<'static>] = &[
    word(0..1, "カ", &["c"]),
    word(1..2, "キ", &["d"]),
    word(2..3, "ク", &["e"]),
];
const ONLY_F: &[RestartWord<'static>] = &[word(0..1, "カ", &["f"])];
const ONLY_G: &[RestartWord<'static>] = &[word(0..1, "キ", &["g"])];
const ONLY_H: &[RestartWord<'static>] = &[word(0..1, "ク", &["h"])];
const L2_GH: &[RestartWord<'static>] = &[word(0..1, "サ", &["g"]), word(1..2, "シ", &["h"])];
const L1_FULL: &[RestartWord<'static>] = &[
    word(0..1, "ア", &["a"]),
    word(1..2, "イ", &["b"]),
    word(2..3, "ウ", &["c"]),
    word(3..4, "エ", &["d"]),
];
const TRAILING_ST: &[RestartWord<'static>] = &[
    word(0..1, "ア", &["a"]),
    word(1..2, "イ", &["b"]),
    word(2..3, "ウ", &["c"]),
    word(3..4, "エ", &["d"]),
    word(4..6, "スタ", &["s"]),
    word(6..12, "ッフカクニン", &["t"]),
];
const COLLISION_CDG: &[RestartWord<'static>] = &[
    word(0..1, "カ", &["c"]),
    word(1..2, "キ", &["d"]),
    word(2..3, "サ", &["g"]),
];

const SEGMENTS_MAIN: &[(i64, i64, &str, Position)] = &[
    (24_000, 79_200, "あいうえ", V),
    (86_400, 105_600, "すたっふかくにん", U),
    (120_000, 158_400, "かき", V),
    (180_000, 220_800, "さし", V),
];
const SOUNDS_MAIN: &[(i64, i64)] = &[
    (20_000, 79_200),
    (86_400, 105_600),
    (116_000, 158_400),
    (180_000, 220_800),
];
const MAIN_LINES: &[Script<'static>] = &[("L1", L1, "あいうえ", &[0]), ("L2", L2, "さし", &[3])];
const MAIN_TARGETS: &[RestartTarget<'static>] =
    &[target(0, L1_FULL), target(2, REREAD_CD), target(3, L2_GH)];

fn main_ctc() -> Vec<(i64, i64, usize)> {
    ctc_regions(&[
        (24_000, 79_200, &["a", "b", "c", "d"]),
        (86_400, 105_600, &["s", "t"]),
        (120_000, 158_400, &["c", "d"]),
        (180_000, 220_800, &["g", "h"]),
    ])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MidlineChoice {
    Reread,
    Original,
    Pickup,
}

fn midline_decisions(
    scene: &LexicalScene,
    dialogue: &DialogueAnalysis,
    gaps: &GapDiscovery,
    staff: (i64, i64),
    choice: MidlineChoice,
) -> Vec<SourceRange> {
    let input = analysis_input(&scene.snapshot, dialogue, Some(gaps));
    let question_list = input.candidate_groups.clone();
    let ranges: BTreeMap<_, _> = input
        .candidates
        .iter()
        .map(|c| (c.id.clone(), (c.start, c.end)))
        .collect();
    input.validate().unwrap();
    let hits_staff = |candidate_id: &str| {
        let (start, end) = ranges[candidate_id];
        start < staff.1 && staff.0 < end
    };
    let pickup = question_list.iter().find_map(|group| match &group.kind {
        DiscoveryGroupKindInput::MoveBefore {
            candidate_ids,
            before_candidate_ids,
        } => Some((&candidate_ids[0], &before_candidate_ids[0])),
        _ => None,
    });
    let mut drops = Vec::new();
    let mut drop_candidate = |id: &str, reason| {
        let (start, end) = ranges[id];
        drops.push((start, end, reason));
    };
    for group in &question_list {
        match &group.kind {
            DiscoveryGroupKindInput::Take { candidate_ids, .. }
                if candidate_ids.iter().any(|id| id.contains("take-prefix-")) =>
            {
                let original_exists = candidate_ids
                    .iter()
                    .any(|id| id.contains("take-original-suffix-"));
                for id in candidate_ids {
                    let rejected = match choice {
                        MidlineChoice::Pickup => pickup.is_none_or(|(source, _)| source != id),
                        _ if pickup.is_some_and(|(source, _)| source == id) => true,
                        MidlineChoice::Reread => id.contains("take-original-suffix-"),
                        MidlineChoice::Original => {
                            original_exists && id.contains("take-reread-suffix-")
                        }
                    };
                    if rejected {
                        drop_candidate(id, DropReasonV3::Retake);
                    }
                }
            }
            DiscoveryGroupKindInput::Take { candidate_ids, .. } => {
                let (_, rejected) = candidate_ids.split_last().unwrap();
                for id in rejected {
                    drop_candidate(id, DropReasonV3::Retake);
                }
            }
            DiscoveryGroupKindInput::Span { candidate_id, .. } => {
                if hits_staff(candidate_id) {
                    drop_candidate(candidate_id, DropReasonV3::Staff);
                }
            }
            DiscoveryGroupKindInput::SpanGroup { candidate_ids, .. } => {
                for id in candidate_ids.iter().filter(|id| hits_staff(id)) {
                    drop_candidate(id, DropReasonV3::Staff);
                }
            }
            DiscoveryGroupKindInput::MoveBefore { .. } => {}
            other @ DiscoveryGroupKindInput::DialogueKeep { .. } => {
                panic!("unexpected group kind in midline fixture: {other:?}")
            }
        }
    }
    let moved = (choice == MidlineChoice::Pickup).then(|| {
        let (source, before) = pickup.expect("midline fixture offers a tail pickup");
        (ranges[source], ranges[before].0)
    });
    edit_fixture::retained_sources(&scene.snapshot, &drops, moved)
}

fn kept_at(kept: &[SourceRange], point: i64) -> bool {
    kept.iter()
        .any(|range| range.start().value() <= point && point < range.end().value())
}

fn midline_take_ids(dialogue: &DialogueAnalysis) -> Vec<String> {
    dialogue
        .candidate_groups
        .iter()
        .filter(|group| group.id.starts_with("group-take-midline-"))
        .map(|group| group.id.clone())
        .collect()
}

const MIDLINE_PREFIXES: &[&str] = &[
    "take-prefix-L1-",
    "take-reread-suffix-L1-",
    "take-original-suffix-L1-",
];

fn expect_midline_take<'a>(
    dialogue: &'a DialogueAnalysis,
    count: usize,
    prefixes: &[&str],
) -> (&'a str, &'a [String]) {
    assert_eq!(midline_take_ids(dialogue), ["group-take-midline-L1"]);
    let group = dialogue
        .candidate_groups
        .iter()
        .find(|group| group.id == "group-take-midline-L1")
        .unwrap();
    let DiscoveryGroupKindInput::Take {
        dialogue_id,
        candidate_ids,
    } = &group.kind
    else {
        panic!("midline group must be a take");
    };
    assert_eq!(candidate_ids.len(), count, "{candidate_ids:?}");
    for prefix in prefixes {
        assert!(
            candidate_ids.iter().any(|id| id.starts_with(prefix)),
            "missing {prefix} in {candidate_ids:?}"
        );
    }
    (dialogue_id, candidate_ids)
}

fn expect_no_midline(dialogue: &DialogueAnalysis) {
    assert!(
        midline_take_ids(dialogue).is_empty(),
        "unexpected midline take: {:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );
    assert!(!dialogue.candidates.iter().any(|candidate| {
        matches!(candidate, CandidateInput { id, .. }
            if id.starts_with("take-prefix-")
                || id.starts_with("take-original-suffix-")
                || id.starts_with("take-reread-suffix-"))
    }));
}

fn check_no_midline(spec: SceneSpec<'_>, lines: &[Script<'_>], targets: &[RestartTarget<'_>]) {
    let scene = lexical_scene(spec);
    let (dialogue, _) = analyze_scene(&scene, lines, targets);
    expect_no_midline(&dialogue);
}

#[test]
fn midline_reread_splits_prefix_and_suffix_into_one_take_group() {
    let scene = lexical_scene(SceneSpec {
        segments: SEGMENTS_MAIN,
        sounds: SOUNDS_MAIN,
        ctc: Some(main_ctc()),
    });
    let (dialogue, gaps) = analyze_scene(&scene, MAIN_LINES, MAIN_TARGETS);
    assert_eq!(
        dialogue
            .alignments
            .iter()
            .map(|a| a.id().as_str())
            .collect::<Vec<_>>(),
        [
            "midline-ctc-0",
            "midline-ctc-2",
            "dialogue-ctc-1",
            "restart-ctc-0",
            "restart-ctc-1",
            "restart-ctc-2"
        ]
    );

    let (dialogue_id, _) = expect_midline_take(&dialogue, 3, MIDLINE_PREFIXES);
    assert_eq!(dialogue_id, "L1");
    assert!(!dialogue
        .candidate_groups
        .iter()
        .any(|q| q.id == "group-take-L1"));
    assert!(!dialogue.candidates.iter().any(|candidate| {
        matches!(candidate, CandidateInput { id, .. } if id.starts_with("take-L1-"))
    }));
    let l1_reads: Vec<_> = dialogue
        .reads
        .iter()
        .filter(|read| read.dialogue_id == "L1")
        .collect();
    assert_eq!(l1_reads.len(), 2);
    assert_eq!(l1_reads[0].segments, [0]);
    assert_eq!(l1_reads[1].segments, [2]);

    let clock = scene.audible.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    for kept in [
        range(30_000, 40_000),
        range(56_000, 70_000),
        range(130_000, 140_000),
    ] {
        assert!(dialogue.protected.contains(kept).unwrap());
    }
    assert!(!dialogue
        .protected
        .intersects(range(86_400, 105_600))
        .unwrap());
    assert!(
        !gaps.candidates.iter().any(|candidate| {
            matches!(candidate, CandidateInput { start, end, .. }
                if *start < 140_000 && 130_000 < *end)
        }),
        "the reread suffix must stay bound, not gap-asked"
    );
    assert!(
        dialogue
            .candidates
            .iter()
            .chain(&gaps.candidates)
            .any(|candidate| {
                matches!(candidate, CandidateInput { start, end, .. }
                    if *start < 105_600 && 86_400 < *end)
            }),
        "the staff utterance must still be asked"
    );

    let points = [30_000, 70_000, 95_000, 130_000, 200_000];
    let cases = [
        (
            "midline-reread",
            MidlineChoice::Reread,
            [true, false, false, true, true],
        ),
        (
            "midline-reread-alt",
            MidlineChoice::Original,
            [true, true, false, false, true],
        ),
    ];
    for (id, choice, expected) in cases {
        let kept = midline_decisions(&scene, &dialogue, &gaps, (86_400, 105_600), choice);
        for (point, want) in points.into_iter().zip(expected) {
            assert_eq!(kept_at(&kept, point), want, "{id} at {point}");
        }
    }
}

#[test]
fn midline_reread_trims_same_segment_staff_into_an_outside_group() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 79_200, "あいうえすたっふかくにん", V),
            (120_000, 158_400, "かき", V),
            (180_000, 220_800, "さし", V),
        ],
        sounds: &[
            (20_000, 50_000),
            (56_000, 79_200),
            (116_000, 158_400),
            (180_000, 220_800),
        ],
        ctc: Some(ctc_regions(&[
            (28_800, 46_080, &["a", "b", "c", "d"]),
            (58_080, 78_240, &["s", "t"]),
            (124_800, 148_800, &["c", "d"]),
            (184_800, 208_800, &["g", "h"]),
        ])),
    });
    let (dialogue, gaps) = analyze_scene(
        &scene,
        &[("L1", L1, "あいうえ", &[0]), ("L2", L2, "さし", &[2])],
        &[
            target(0, TRAILING_ST),
            target(1, REREAD_CD),
            target(2, L2_GH),
        ],
    );

    expect_midline_take(&dialogue, 3, MIDLINE_PREFIXES);

    let outside = dialogue
        .candidates
        .iter()
        .find(|candidate| {
            matches!(candidate, CandidateInput { id, .. } if id == "outside-L1-56000-79200")
        })
        .expect("trimmed staff tail becomes an outside candidate");
    assert_eq!((outside.start, outside.end), (56_000, 79_200));
    assert!(dialogue.candidate_groups.iter().any(|group| {
        group.id == "group-outside-L1-56000-79200"
            && matches!(
                group.kind,
                DiscoveryGroupKindInput::Span {
                    take_candidate_id: None,
                    ..
                }
            )
    }));

    let clock = scene.audible.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    assert!(!dialogue
        .protected
        .intersects(range(60_000, 75_000))
        .unwrap());
    assert!(
        !gaps.candidates.iter().any(|candidate| {
            matches!(candidate, CandidateInput { start, end, .. }
                if *start < 140_000 && 130_000 < *end)
        }),
        "the reread suffix must stay bound, not gap-asked"
    );

    let kept = midline_decisions(
        &scene,
        &dialogue,
        &gaps,
        (56_000, 79_200),
        MidlineChoice::Reread,
    );
    for (point, want) in [
        (30_000, true),
        (65_000, false),
        (130_000, true),
        (200_000, true),
    ] {
        assert_eq!(kept_at(&kept, point), want, "staff answer at {point}");
    }
}

#[test]
fn midline_reread_needs_a_strict_later_suffix_with_ctc_support() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 79_200, "あいうえ", V),
            (120_000, 158_400, "あいうえ", V),
            (180_000, 220_800, "さし", V),
        ],
        sounds: &[(20_000, 79_200), (116_000, 158_400), (180_000, 220_800)],
        ctc: Some(ctc_regions(&[
            (24_000, 79_200, &["a", "b", "c", "d"]),
            (120_000, 158_400, &["a", "b", "c", "d"]),
            (180_000, 220_800, &["g", "h"]),
        ])),
    });
    let (dialogue, _) = analyze_scene(
        &scene,
        &[
            ("L1", L1, "あいうえ", &[0]),
            ("L1", L1, "あいうえ", &[1]),
            ("L2", L2, "さし", &[2]),
        ],
        &[target(0, L1_FULL), target(1, L1_FULL), target(2, L2_GH)],
    );
    expect_no_midline(&dialogue);
    assert!(
        dialogue
            .candidate_groups
            .iter()
            .any(|q| q.id == "group-take-L1"),
        "two complete reads must keep the ordinary take group"
    );

    const COLLIDE_L2: &[&str] = &["c", "d", "g"];
    check_no_midline(
        SceneSpec {
            segments: &[
                (24_000, 79_200, "あいうえ", V),
                (120_000, 158_400, "かき", V),
                (180_000, 220_800, "かきさ", V),
            ],
            sounds: &[(20_000, 79_200), (116_000, 158_400), (180_000, 220_800)],
            ctc: Some(ctc_regions(&[
                (24_000, 79_200, &["a", "b", "c", "d"]),
                (120_000, 158_400, &["c", "d"]),
                (180_000, 220_800, &["c", "d", "g"]),
            ])),
        },
        &[
            ("L1", L1, "あいうえ", &[0]),
            ("L2", COLLIDE_L2, "かきさ", &[2]),
        ],
        &[
            target(0, L1_FULL),
            target(1, REREAD_CD),
            target(2, COLLISION_CDG),
        ],
    );

    check_no_midline(
        SceneSpec {
            segments: &[
                (24_000, 79_200, "あいうえ", V),
                (86_400, 105_600, "すたっふかくにん", U),
                (120_000, 158_400, "かき", U),
                (180_000, 220_800, "さし", V),
            ],
            sounds: SOUNDS_MAIN,
            ctc: Some(main_ctc()),
        },
        &[("L1", L1, "あいうえ", &[0]), ("L2", L2, "さし", &[3])],
        &[target(0, L1_FULL), target(3, L2_GH)],
    );

    check_no_midline(
        SceneSpec {
            segments: SEGMENTS_MAIN,
            sounds: SOUNDS_MAIN,
            ctc: None,
        },
        MAIN_LINES,
        MAIN_TARGETS,
    );

    check_no_midline(
        SceneSpec {
            segments: &[
                (24_000, 79_200, "あいうえ", U),
                (86_400, 105_600, "すたっふかくにん", U),
                (120_000, 158_400, "かき", V),
                (180_000, 220_800, "さし", V),
            ],
            sounds: SOUNDS_MAIN,
            ctc: Some(main_ctc()),
        },
        &[("L1", L1, "あいうえ", &[0]), ("L2", L2, "さし", &[3])],
        &[target(3, L2_GH)],
    );

    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 79_200, "あいうえ", V),
            (120_000, 158_400, "かき", V),
            (180_000, 220_800, "さし", V),
            (240_000, 288_000, "あいうえ", V),
        ],
        sounds: &[
            (20_000, 79_200),
            (116_000, 158_400),
            (180_000, 220_800),
            (236_000, 288_000),
        ],
        ctc: Some(ctc_regions(&[
            (24_000, 79_200, &["a", "b", "c", "d"]),
            (120_000, 158_400, &["c", "d"]),
            (180_000, 220_800, &["g", "h"]),
            (240_000, 288_000, &["a", "b", "c", "d"]),
        ])),
    });
    let (dialogue, _) = analyze_scene(
        &scene,
        &[
            ("L1", L1, "あいうえ", &[0]),
            ("L1", L1, "あいうえ", &[3]),
            ("L2", L2, "さし", &[2]),
        ],
        &[
            target(0, L1_FULL),
            target(1, REREAD_CD),
            target(2, L2_GH),
            target(3, L1_FULL),
        ],
    );
    expect_no_midline(&dialogue);
    assert!(
        dialogue
            .candidate_groups
            .iter()
            .any(|q| q.id == "group-take-L1"),
        "a repeated line must keep the ordinary take group"
    );

    let scene = lexical_scene(SceneSpec {
        segments: SEGMENTS_MAIN,
        sounds: SOUNDS_MAIN,
        ctc: Some(main_ctc()),
    });
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", L1, "あいうえ", &[0, 2]), ("L2", L2, "さし", &[3])],
        MAIN_TARGETS,
    );
    assert_eq!(midline_take_ids(&dialogue), ["group-take-midline-L1"]);

    check_no_midline(
        SceneSpec {
            segments: SEGMENTS_MAIN,
            sounds: SOUNDS_MAIN,
            ctc: Some(main_ctc()),
        },
        &[
            ("L1", L1, "あいうえ", &[0, 2]),
            ("L3", &["s", "t"], "すた", &[1]),
            ("L2", L2, "さし", &[3]),
        ],
        MAIN_TARGETS,
    );
}

#[test]
fn trailing_staff_after_a_complete_read_is_clipped_and_asked_outside() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 86_400, "あいうえすたっふかくにん", V),
            (180_000, 220_800, "さし", V),
        ],
        sounds: &[(20_000, 62_000), (68_000, 86_400), (180_000, 220_800)],
        ctc: Some(ctc_regions(&[
            (28_800, 54_240, &["a", "b", "c", "d"]),
            (70_080, 85_440, &["s", "t"]),
            (184_800, 208_800, &["g", "h"]),
        ])),
    });
    let (dialogue, gaps) = analyze_scene(
        &scene,
        &[("L1", L1, "あいうえ", &[0]), ("L2", L2, "さし", &[1])],
        &[target(0, TRAILING_ST), target(1, L2_GH)],
    );

    let read = dialogue
        .reads
        .iter()
        .find(|read| read.dialogue_id == "L1")
        .expect("the clipped first read");
    assert_eq!(read.coarse.end().value(), 68_000);
    let retained = read.retained.expect("clean clipped read");
    assert_eq!(retained.start().value(), 20_000, "breath lead-in is kept");
    assert_eq!(retained.end().value(), 68_000);
    assert!(dialogue.candidates.iter().any(|candidate| {
        matches!(candidate, CandidateInput { id, start, end }
            if id == "outside-L1-68000-86400" && *start == 68_000 && *end == 86_400)
    }));
    assert!(midline_take_ids(&dialogue).is_empty());
    let clock = scene.audible.clock();
    let staff = SourceRange::from_values(clock, 68_000, 86_400).unwrap();
    assert!(!dialogue.protected.intersects(staff).unwrap());

    let kept = midline_decisions(
        &scene,
        &dialogue,
        &gaps,
        (68_000, 86_400),
        MidlineChoice::Reread,
    );
    for (point, want) in [
        (21_000, true),
        (30_000, true),
        (75_000, false),
        (200_000, true),
    ] {
        assert_eq!(kept_at(&kept, point), want, "trailing staff at {point}");
    }
}

#[test]
fn midline_reread_and_tail_pickup_are_alternatives_for_one_line() {
    let mut segments = SEGMENTS_MAIN.to_vec();
    segments.push((264_000, 302_400, "あいうえ", V));
    let mut sounds = SOUNDS_MAIN.to_vec();
    sounds.push((264_000, 302_400));
    let scene = lexical_scene(SceneSpec {
        segments: &segments,
        sounds: &sounds,
        ctc: Some(ctc_regions(&[
            (24_000, 79_200, L1),
            (86_400, 105_600, &["s", "t"]),
            (120_000, 158_400, &["c", "d"]),
            (180_000, 220_800, &["g", "h"]),
            (264_000, 302_400, L1),
        ])),
    });
    let pickup_line: Script = ("L1", L1, "あいうえ", &[4]);
    let lines: Vec<Script> = MAIN_LINES.iter().copied().chain([pickup_line]).collect();
    let targets = [
        target(0, L1_FULL),
        target(2, REREAD_CD),
        target(3, L2_GH),
        target(4, L1_FULL),
    ];
    let (dialogue, gaps) = analyze_scene_with_pickups(&scene, &lines, &targets, &[4]);

    let (dialogue_id, candidate_ids) = expect_midline_take(&dialogue, 4, MIDLINE_PREFIXES);
    assert_eq!(dialogue_id, "L1");
    let moves: Vec<_> = dialogue
        .candidate_groups
        .iter()
        .filter(|group| matches!(group.kind, DiscoveryGroupKindInput::MoveBefore { .. }))
        .collect();
    assert_eq!(
        moves.len(),
        1,
        "{:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );
    let DiscoveryGroupKindInput::MoveBefore {
        candidate_ids: move_candidates,
        before_candidate_ids,
    } = &moves[0].kind
    else {
        panic!("fixture has another shape");
    };
    assert_eq!(move_candidates.len(), 1);
    let pickup_id = move_candidates[0].clone();
    assert!(
        candidate_ids.contains(&pickup_id),
        "move candidate {pickup_id} is not in the take: {candidate_ids:?}"
    );
    assert_eq!(before_candidate_ids.len(), 1);
    assert_eq!(
        before_candidate_ids[0],
        candidate_ids
            .iter()
            .find(|id| id.starts_with("take-prefix-L1-"))
            .expect("midline prefix candidate")
            .clone()
    );

    let staff = (86_400, 105_600);
    let parts_kept = midline_decisions(&scene, &dialogue, &gaps, staff, MidlineChoice::Reread);
    for (point, want) in [
        (30_000, true),
        (70_000, false),
        (130_000, true),
        (200_000, true),
        (280_000, false),
    ] {
        assert_eq!(
            kept_at(&parts_kept, point),
            want,
            "prefix+reread at {point}"
        );
    }

    let pickup_kept = midline_decisions(&scene, &dialogue, &gaps, staff, MidlineChoice::Pickup);
    for point in [30_000, 70_000, 130_000] {
        assert!(
            !kept_at(&pickup_kept, point),
            "rejected partial candidate still kept at {point}"
        );
    }
    let position = |kept: &[SourceRange], point: i64| {
        kept.iter()
            .position(|range| range.start().value() <= point && point < range.end().value())
    };
    let pickup_pos = position(&pickup_kept, 280_000).expect("the adopted pickup is kept");
    let l2_pos = position(&pickup_kept, 200_000).expect("L2 stays in place");
    assert!(
        pickup_pos < l2_pos,
        "the moved pickup must play before L2 in the timeline"
    );
    assert_eq!(
        pickup_kept
            .iter()
            .filter(|range| { range.start().value() <= 280_000 && 280_000 < range.end().value() })
            .count(),
        1,
        "the moved pickup must appear once, not also at its recorded position"
    );
}

#[test]
fn split_read_without_overlap_keeps_its_internal_pause() {
    for gap in [40_000_i64, 57_000] {
        let second = 55_000 + gap;
        let second_end = second + 31_000;
        let scene = lexical_scene(SceneSpec {
            segments: &[
                (24_000, 55_000, "あい", V),
                (second, second_end, "うえ", V),
                (180_000, 220_800, "さし", V),
            ],
            sounds: &[
                (20_000, 55_000),
                (62_000, 66_000),
                (second - 4_000, second_end),
                (180_000, 220_800),
            ],
            ctc: Some(ctc_regions(&[
                (24_000, 55_000, &["a", "b"]),
                (second, second_end, &["c", "d"]),
                (180_000, 220_800, &["g", "h"]),
            ])),
        });
        let (dialogue, gaps) = analyze_scene(
            &scene,
            &[("L1", L1, "あいうえ", &[0, 1]), ("L2", L2, "さし", &[2])],
            &[
                target(0, &L1_FULL[..2]),
                target(1, REREAD_CD),
                target(2, L2_GH),
            ],
        );

        expect_no_midline(&dialogue);
        let l1: Vec<_> = dialogue
            .reads
            .iter()
            .filter(|read| read.dialogue_id == "L1")
            .collect();
        assert_eq!(l1.len(), 1, "gap {gap}");
        assert_eq!(l1[0].segments, [0, 1]);
        let clock = scene.audible.clock();
        let pause = SourceRange::from_values(clock, 55_000, second - 4_000).unwrap();
        assert!(
            dialogue.protected.contains(pause).unwrap(),
            "gap {gap}: the internal pause must stay protected"
        );
        assert!(
            !gaps.candidates.iter().any(|candidate| {
                matches!(candidate, CandidateInput { start: a, end: b, .. }
                    if *a < pause.end().value() && pause.start().value() < *b)
            }),
            "gap {gap}: no gap candidate may cover the pause"
        );
        assert!(
            !dialogue
                .candidate_groups
                .iter()
                .any(|group| group.id.starts_with("group-between-takes-")),
            "gap {gap}: a single read must not ask between takes"
        );
    }
}

#[test]
fn grouped_midline_reread_requires_and_replaces_the_repeated_phrase() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 55_000, "あい", V),
            (86_400, 105_600, "うえ", V),
            (120_000, 158_400, "うえお", V),
            (180_000, 200_000, "か", V),
            (220_000, 240_000, "き", V),
            (260_000, 280_000, "く", V),
        ],
        sounds: &[
            (20_000, 55_000),
            (82_000, 105_600),
            (116_000, 158_400),
            (166_000, 170_000),
            (176_000, 200_000),
            (216_000, 240_000),
            (256_000, 280_000),
        ],
        ctc: Some(ctc_regions(&[
            (24_000, 55_000, &["a", "b"]),
            (86_400, 105_600, &["c", "d"]),
            (120_000, 158_400, &["c", "d", "e"]),
            (180_000, 200_000, &["f"]),
            (220_000, 240_000, &["g"]),
            (260_000, 280_000, &["h"]),
        ])),
    });
    let (dialogue, gaps) = analyze_scene(
        &scene,
        &[("L1", L1_EIGHT, "あいうえおかきく", &[0, 1, 2, 3, 4, 5])],
        &[
            target(0, &L1_FULL[..2]),
            target(1, REREAD_CD),
            target(2, REREAD_CDE),
            target(3, ONLY_F),
            target(4, ONLY_G),
            target(5, ONLY_H),
        ],
    );

    let (_, candidate_ids) = expect_midline_take(&dialogue, 2, &MIDLINE_PREFIXES[..2]);
    assert!(!candidate_ids
        .iter()
        .any(|id| id.contains("original-suffix")));

    let l1_reads: Vec<_> = dialogue
        .reads
        .iter()
        .filter(|read| read.dialogue_id == "L1")
        .collect();
    assert_eq!(l1_reads.len(), 2);
    assert_eq!(l1_reads[0].segments, [0]);
    assert_eq!(l1_reads[1].segments, [2, 3, 4, 5]);

    let clock = scene.audible.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    for pause in [range(160_000, 165_000), range(205_000, 215_000)] {
        assert!(
            dialogue.protected.contains(pause).unwrap(),
            "the reread's inner pause must stay protected: {pause:?}"
        );
    }
    let unfinished = (86_400, 105_600);
    assert!(
        !dialogue
            .candidates
            .iter()
            .chain(&gaps.candidates)
            .any(|candidate| {
                matches!(candidate, CandidateInput { id, start, end }
                    if id.starts_with("take-")
                        && *start < unfinished.1
                        && unfinished.0 < *end)
            }),
        "no take candidate may cover the unfinished B"
    );
    assert!(
        dialogue
            .candidates
            .iter()
            .chain(&gaps.candidates)
            .any(|candidate| {
                matches!(candidate, CandidateInput { start, end, .. }
                    if *start < unfinished.1 && unfinished.0 < *end)
            }),
        "the unfinished B must still be asked"
    );

    let kept = midline_decisions(
        &scene,
        &dialogue,
        &gaps,
        (82_000, 105_600),
        MidlineChoice::Reread,
    );
    for (point, want) in [
        (30_000, true),
        (95_000, false),
        (140_000, true),
        (190_000, true),
        (230_000, true),
        (270_000, true),
    ] {
        assert_eq!(kept_at(&kept, point), want, "grouped reread at {point}");
    }
}

#[test]
fn one_asr_segment_yields_two_reads_and_a_gap_from_the_same_ranges() {
    let line = &["a", "b", "c", "d", "e", "f"];
    let cue = &["g", "h"];
    let scene = lexical_scene(SceneSpec {
        segments: &[(24_000, 135_360, "あいうえおか、りてく、あいうえおか", V)],
        sounds: &[(24_000, 52_800), (64_320, 76_800), (87_360, 134_400)],
        ctc: Some(ctc_regions(&[
            (24_000, 52_800, line),
            (64_320, 76_800, cue),
            (87_360, 134_400, line),
        ])),
    });
    let words = [
        word(0..6, "あいうえおか", line),
        word(7..10, "りてく", cue),
        word(11..17, "あいうえおか", line),
    ];
    let (dialogue, gaps) = analyze_scene(
        &scene,
        &[("L1", line, "あいうえおか", &[0])],
        &[target(0, &words)],
    );
    assert_eq!(
        dialogue
            .alignments
            .iter()
            .map(|a| a.id().as_str())
            .collect::<Vec<_>>(),
        ["source-words-ctc-0", "restart-ctc-0"]
    );
    let [first, middle, last] = dialogue.source_ranges.as_slice() else {
        panic!("expected three source ranges: {:?}", dialogue.source_ranges);
    };
    assert_eq!(first.range.end(), middle.range.start());
    assert_eq!(middle.range.end(), last.range.start());
    assert_eq!(middle.dialogue_id, None);
    assert_eq!(middle.lexical, None, "a short cue supplies no timing");
    assert!(dialogue.protected.contains(first.range).unwrap());
    assert!(dialogue.protected.contains(last.range).unwrap());
    assert!(!dialogue.protected.intersects(middle.range).unwrap());
    let owns = |candidate: &CandidateInput, range: SourceRange| {
        matches!(candidate, CandidateInput { start, end, .. }
            if *start == range.start().value() && *end == range.end().value())
    };
    for part in [first, last] {
        assert!(dialogue
            .candidates
            .iter()
            .any(|candidate| owns(candidate, part.range)));
    }
    assert!(gaps
        .candidates
        .iter()
        .any(|candidate| owns(candidate, middle.range)));
    let kept = midline_decisions(
        &scene,
        &dialogue,
        &gaps,
        (middle.range.start().value(), middle.range.end().value()),
        MidlineChoice::Reread,
    );
    assert!(!kept_at(&kept, first.range.start().value()));
    assert!(!kept_at(&kept, middle.range.start().value()));
    assert!(kept_at(&kept, last.range.start().value()));
}
