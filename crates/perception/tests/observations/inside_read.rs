use super::dialogue_fixture::{
    analysis_input, dialogue_fixture, dialogue_input, occ, target, word,
};
use super::edit_fixture;
use super::lexical_scene::{analyze_scene, ctc_regions, lexical_scene, SceneSpec, V};
use super::scene::{scores, Scene};
use observation::dialogue::{DialogueAnalysis, DialogueInput};
use otohane_perception::observation;
use otohane_plan::decisions::{CandidateInput, DiscoveryGroupKindInput};
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::interval::{DisjointSpans, SourceRange};

#[test]
fn inside_read_cues_and_restarts_become_scoped_or_plain_spans() {
    use observation::dialogue::analyze_dialogue;
    use otohane_plan::{decisions::DiscoveryGroupKindInput, observation::AsrPositionEvidence};

    let (snapshot, method) = dialogue_fixture(288_000, false);
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-1",
        DisjointSpans::new(clock, vec![extent]).unwrap(),
        [
            (24_000, 79_200, "リテク、あいう"),
            (96_000, 120_000, "あいう"),
            (168_000, 220_800, "あ、リテク、いう"),
            (240_000, 288_000, "かきあいうえ"),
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
            range(24_000, 74_000),
            range(97_000, 118_000),
            range(169_920, 174_720),
            range(182_400, 216_000),
            range(240_000, 246_000),
            range(249_600, 288_000),
        ]
        .into_iter()
        .collect::<Vec<_>>(),
    )
    .unwrap();
    let envelope = scene.audible_envelope("envelope-1", 0..extent.len(), &audible);
    let emissions = scene.emissions(
        "emission-1",
        &["-", "*", "a", "b", "c", "d", "e", "f", "g", "h", "s", "t"],
        480,
        |start| {
            let class = match start {
                24_000..28_800 | 190_080..194_880 => 8,
                28_800..33_600 | 194_880..199_680 => 9,
                33_600..43_200 | 96_000..105_600 => 2,
                43_200..52_800 | 105_600..115_200 => 3,
                52_800..62_400 | 115_200..120_000 => 4,
                182_400..190_080 => 5,
                199_680..207_360 => 6,
                207_360..216_000 => 7,
                169_920..172_320 => 10,
                172_320..174_720 => 11,
                240_000..244_800 | 268_800..278_400 => 4,
                244_800..249_600 | 278_400..288_000 => 5,
                249_600..259_200 => 2,
                259_200..268_800 => 3,
                _ => 0,
            };
            scores(12, class)
        },
    );
    let protected = DisjointSpans::empty(clock);
    let script = ["あいう", "あ、いう", "かきあいうえ"];
    let l1 = &["a", "b", "c"];
    let l2 = &["d", "e", "f"];
    let l3 = &["a", "b", "c", "d"];
    let words0 = [
        word(0..3, "リテク", &["g", "h"]),
        word(4..5, "ア", &["a"]),
        word(5..6, "イ", &["b"]),
        word(6..7, "ウ", &["c"]),
    ];
    let words1 = [
        word(0..1, "ア", &["a"]),
        word(1..2, "イ", &["b"]),
        word(2..3, "ウ", &["c"]),
    ];
    let words2 = [
        word(0..1, "ア", &["d"]),
        word(2..5, "リテク", &["g", "h"]),
        word(6..7, "イ", &["e"]),
        word(7..8, "ウ", &["f"]),
    ];
    let words3 = [
        word(0..1, "カ", &["c"]),
        word(1..2, "キ", &["d"]),
        word(2..3, "ア", &["a"]),
        word(3..4, "イ", &["b"]),
        word(4..5, "ウ", &["c"]),
        word(5..6, "エ", &["d"]),
    ];
    let targets = [
        target(0, &words0),
        target(1, &words1),
        target(2, &words2),
        target(3, &words3),
    ];
    let output = analyze_dialogue(
        DialogueInput {
            occurrences: &[
                occ("L1", &[0], l1),
                occ("L1", &[1], l1),
                occ("L2", &[2], l2),
                occ("L3", &[3], l3),
            ],
            restart_targets: &targets,
            script: &script,
            script_readings: &[("L1", l1), ("L2", l2), ("L3", l3)],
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

    let scoped = output
        .candidate_groups
        .iter()
        .find(|q| q.id == "group-inside-cue-L1-24000-33600")
        .expect("embedded retake cue inside the first take");
    assert!(matches!(
        &scoped.kind,
        DiscoveryGroupKindInput::Span { take_candidate_id: Some(take_candidate_id), .. }
            if take_candidate_id == "take-L1-24000-79200"
    ));
    for id in [
        "group-inside-cue-L2-190080-199680",
        "group-inside-restart-L3-240000-249600",
    ] {
        assert!(
            output.candidate_groups.iter().any(|q| q.id == id
                && matches!(
                    q.kind,
                    DiscoveryGroupKindInput::Span {
                        take_candidate_id: None,
                        ..
                    }
                )),
            "missing plain span group {id}"
        );
    }

    analysis_input(&snapshot, &output, None).validate().unwrap();
    let kept_sources = |reject_cued: bool| {
        let (start, end) = if reject_cued {
            (24_000, 79_200)
        } else {
            (91_680, 129_120)
        };
        let mut drops = vec![
            (start, end, DropReasonV3::Retake),
            (190_080, 199_680, DropReasonV3::Cue),
            (240_000, 249_600, DropReasonV3::Retake),
        ];
        if !reject_cued {
            drops.push((24_000, 33_600, DropReasonV3::Cue));
        }
        edit_fixture::retained_sources(&snapshot, &drops, None)
    };

    let kept = kept_sources(false);
    assert_eq!(
        kept,
        [
            range(0, 24_000),
            range(33_600, 91_680),
            range(129_120, 190_080),
            range(199_680, 240_000),
            range(249_600, extent.len()),
        ]
    );

    let kept = kept_sources(true);
    assert_eq!(
        kept,
        [
            range(0, 24_000),
            range(79_200, 190_080),
            range(199_680, 240_000),
            range(249_600, extent.len()),
        ]
    );
}

#[test]
fn inside_gap_phonemes_are_not_edit_candidates_but_spoken_cues_are() {
    use observation::dialogue::analyze_dialogue;
    use otohane_plan::observation::AsrPositionEvidence;

    let (snapshot, method) = dialogue_fixture(384_000, false);
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-1",
        DisjointSpans::new(clock, vec![extent]).unwrap(),
        [
            (24_000, 96_000, "あいう"),
            (108_000, 180_000, "りてく、あいう"),
            (192_000, 264_000, "いてく、あいう"),
            (276_000, 348_000, "あ、リテイク、あいう"),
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
            range(24_000, 33_600),
            range(38_400, 43_200),
            range(48_000, 57_600),
            range(62_400, 67_200),
            range(72_000, 81_600),
            range(108_000, 152_000),
            range(192_000, 236_000),
            range(276_000, 326_400),
        ]
        .into_iter()
        .collect::<Vec<_>>(),
    )
    .unwrap();
    let envelope = scene.audible_envelope("envelope-1", 0..extent.len(), &audible);
    let emissions = scene.emissions(
        "emission-1",
        &["-", "*", "a", "b", "c", "g", "h", "s", "t"],
        480,
        |start| {
            let class = match start {
                24_000..33_600 => 2,
                38_400..40_800 => 7,
                40_800..43_200 => 8,
                48_000..57_600 => 3,
                72_000..81_600 => 4,
                108_000..112_800 | 192_000..196_800 | 280_800..285_600 => 5,
                112_800..117_600 | 196_800..201_600 | 285_600..290_400 => 6,
                124_800..129_600 | 208_800..213_600 | 297_600..302_400 => 2,
                129_600..134_400 | 218_400..223_200 | 307_200..312_000 => 3,
                139_200..144_000 | 228_000..232_800 | 316_800..321_600 => 4,
                276_000..280_800 => 7,
                _ => 0,
            };
            scores(9, class)
        },
    );
    let protected = DisjointSpans::empty(clock);
    let script = ["あいう", "あいう", "あいう", "あいう"];
    let l = &["a", "b", "c"];
    let plain = [
        word(0..1, "ア", &["a"]),
        word(1..2, "イ", &["b"]),
        word(2..3, "ウ", &["c"]),
    ];
    let cued = [
        word(0..3, "リテク", &["g", "h"]),
        word(4..5, "ア", &["a"]),
        word(5..6, "イ", &["b"]),
        word(6..7, "ウ", &["c"]),
    ];
    let cued3 = [
        word(0..1, "ア", &["s"]),
        word(2..6, "リテイク", &["g", "h"]),
        word(7..8, "ア", &["a"]),
        word(8..9, "イ", &["b"]),
        word(9..10, "ウ", &["c"]),
    ];
    let targets = [
        target(0, &plain),
        target(1, &cued),
        target(2, &cued),
        target(3, &cued3),
    ];
    let output = analyze_dialogue(
        DialogueInput {
            occurrences: &[
                occ("L1", &[0], l),
                occ("L2", &[1], l),
                occ("L3", &[2], l),
                occ("L4", &[3], l),
            ],
            restart_targets: &targets,
            script: &script,
            script_readings: &[("L1", l), ("L2", l), ("L3", l), ("L4", l)],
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

    let inside: Vec<_> = output
        .candidate_groups
        .iter()
        .filter(|q| q.id.starts_with("group-inside"))
        .map(|q| q.id.as_str())
        .collect();
    assert_eq!(
        inside.len(),
        3,
        "unexpected inside candidate_groups: {inside:?}"
    );
    assert!(inside.iter().all(|id| !id.contains("untranscribed")));
    for line in ["L2", "L3", "L4"] {
        assert!(
            inside
                .iter()
                .any(|id| id.starts_with(&format!("group-inside-cue-{line}-"))),
            "missing cue group for {line}: {inside:?}"
        );
    }
}

fn inside_kind_counts(dialogue: &DialogueAnalysis) -> (usize, usize) {
    (
        dialogue
            .candidate_groups
            .iter()
            .filter(|group| group.id.starts_with("group-inside-cue-"))
            .count(),
        dialogue
            .candidate_groups
            .iter()
            .filter(|group| group.id.starts_with("group-inside-restart-"))
            .count(),
    )
}

fn expect_span_candidate(
    dialogue: &DialogueAnalysis,
    kind: &str,
    dialogue_id: &str,
    start: i64,
    end: i64,
) {
    let candidate_id = format!("inside-{kind}-{dialogue_id}-{start}-{end}");
    let group_id = format!("group-{candidate_id}");
    let group = dialogue
        .candidate_groups
        .iter()
        .find(|group| group.id == group_id)
        .unwrap_or_else(|| {
            panic!(
                "missing {group_id}: {:?}",
                dialogue
                    .candidate_groups
                    .iter()
                    .map(|q| &q.id)
                    .collect::<Vec<_>>()
            )
        });
    assert!(
        matches!(&group.kind, DiscoveryGroupKindInput::Span { candidate_id: id, take_candidate_id: None } if id == &candidate_id),
        "{group_id} must be a plain span for {candidate_id}"
    );
    assert!(
        dialogue.candidates.iter().any(|candidate| {
            matches!(candidate, CandidateInput { id, start: s, end: e }
                if id == &candidate_id && *s == start && *e == end)
        }),
        "missing range candidate {candidate_id} at {start}..{end}"
    );
}

#[test]
fn inside_report_head_cue_mixed_segment_uses_local_timing() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 96_000, "りてく、あいう、えがお", V),
            (120_000, 150_000, "かき", V),
        ],
        sounds: &[(24_000, 41_000), (48_000, 72_000), (120_000, 150_000)],
        ctc: Some(ctc_regions(&[
            (26_000, 40_000, &["g", "h"]),
            (50_000, 66_000, &["a", "b", "c"]),
            (122_000, 148_000, &["f", "g"]),
        ])),
    });
    let opening = [
        word(0..3, "りてく", &["g", "h"]),
        word(4..7, "あいう", &["a", "b", "c"]),
        word(8..11, "えがお", &["s", "t"]),
    ];
    let tail = [word(0..2, "かき", &["f", "g"])];
    let script: &[&str] = &["a", "b", "c", "d", "e", "f", "g"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうえおかき", &[0, 1])],
        &[target(0, &opening), target(1, &tail)],
    );
    expect_span_candidate(&dialogue, "cue", "L1", 24_000, 41_000);
    assert_eq!(inside_kind_counts(&dialogue), (1, 0));
}

#[test]
fn inside_report_head_cue_exact_prefix_remote_miss() {
    let scene = lexical_scene(SceneSpec {
        segments: &[(24_000, 120_000, "リテク、あいうえお", V)],
        sounds: &[(24_000, 36_000), (48_000, 60_000), (80_000, 100_000)],
        ctc: Some(ctc_regions(&[
            (26_000, 34_000, &["g", "h"]),
            (50_000, 58_000, &["a", "b"]),
        ])),
    });
    let read = [
        word(0..3, "リテク", &["g", "h"]),
        word(4..6, "あい", &["a", "b"]),
        word(6..9, "うえお", &["c", "d", "e"]),
    ];
    let script: &[&str] = &["a", "b", "c", "d", "e"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうえお", &[0])],
        &[target(0, &read)],
    );
    expect_span_candidate(&dialogue, "cue", "L1", 24_000, 36_000);
    assert_eq!(inside_kind_counts(&dialogue), (1, 0));
}

#[test]
fn inside_report_head_cue_omitted_onset_borrows_into_cue() {
    let scene = lexical_scene(SceneSpec {
        segments: &[(24_000, 96_000, "いてく、わたしの", V)],
        sounds: &[
            (24_500, 25_500),
            (29_000, 41_000),
            (49_000, 61_000),
            (70_000, 80_000),
        ],
        ctc: Some(ctc_regions(&[
            (30_000, 38_000, &["g", "a"]),
            (50_000, 58_000, &["b", "c"]),
        ])),
    });
    let words = [
        word(0..3, "いてく", &["g", "a"]),
        word(4..7, "わたし", &["b", "c"]),
        word(7..8, "の", &["d", "e"]),
    ];
    let script: &[&str] = &["a", "b", "c", "d", "e"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうえお", &[0])],
        &[target(0, &words)],
    );
    expect_span_candidate(&dialogue, "cue", "L1", 29_000, 41_000);
    assert_eq!(inside_kind_counts(&dialogue), (1, 0));
    let lexical = dialogue.reads[0]
        .lexical
        .expect("the line read keeps a lexical range");
    assert!(
        lexical.start().value() >= 29_000 && lexical.start().value() < 41_000,
        "the borrowed line onset stays inside the cue: {lexical:?}"
    );

    let scripted: &[&str] = &["g", "a", "b", "c", "d", "e"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", scripted, "いてくわたしの", &[0])],
        &[target(0, &words)],
    );
    assert!(
        !dialogue
            .candidate_groups
            .iter()
            .any(|group| group.id.starts_with("group-inside-cue-")),
        "scripted cue text must not become a cue: {:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );

    let scene = lexical_scene(SceneSpec {
        segments: &[(24_000, 96_000, "いてくわたしの", V)],
        sounds: &[(29_000, 41_000), (49_000, 61_000), (70_000, 80_000)],
        ctc: Some(ctc_regions(&[
            (30_000, 38_000, &["g", "a"]),
            (50_000, 58_000, &["b", "c"]),
        ])),
    });
    let words = [
        word(0..3, "いてく", &["g", "a"]),
        word(3..5, "わた", &["b", "c"]),
        word(5..7, "しの", &["d", "e"]),
    ];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうえお", &[0])],
        &[target(0, &words)],
    );
    assert!(
        !dialogue
            .candidate_groups
            .iter()
            .any(|group| group.id.starts_with("group-inside-cue-")),
        "an undelimited cue-like opening must not become a cue: {:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );
}

#[test]
fn inside_report_head_cue_rejects_breath_in_cue() {
    let scene = lexical_scene(SceneSpec {
        segments: &[(24_000, 96_000, "いてく、はぁ、わたしの", V)],
        sounds: &[(29_000, 41_000), (49_000, 61_000), (70_000, 80_000)],
        ctc: Some(ctc_regions(&[
            (30_000, 38_000, &["g", "a"]),
            (50_000, 58_000, &["b", "c"]),
        ])),
    });
    let words = [
        word(0..3, "いてく", &["g"]),
        word(4..6, "はぁ", &["h"]),
        word(7..10, "わたし", &["b", "c"]),
        word(10..11, "の", &["d", "e"]),
    ];
    let script: &[&str] = &["a", "b", "c", "d", "e"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうえお", &[0])],
        &[target(0, &words)],
    );
    assert!(
        !dialogue
            .candidate_groups
            .iter()
            .any(|group| group.id.starts_with("group-inside-cue-")),
        "a cue containing a performed breath must not become a cue: {:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );
}

#[test]
fn inside_report_take_head_cue_is_scoped() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 60_000, "となりのねこと", V),
            (120_000, 150_000, "はーい、リテク。", V),
            (160_000, 210_000, "となりのねこ", V),
            (220_000, 270_000, "とはなした", V),
        ],
        sounds: &[
            (20_000, 62_000),
            (118_000, 152_000),
            (158_000, 212_000),
            (218_000, 272_000),
        ],
        ctc: Some(ctc_regions(&[
            (26_000, 58_000, &["b", "c", "d", "e", "f"]),
            (122_000, 148_000, &["s", "g", "h"]),
            (162_000, 208_000, &["b", "c", "d"]),
        ])),
    });
    let first = [
        word(0..3, "となり", &["b", "c"]),
        word(3..6, "のねこ", &["d", "e"]),
        word(6..7, "と", &["f"]),
    ];
    let cue_words = [
        word(0..3, "はーい", &["s"]),
        word(4..7, "リテク", &["g", "h"]),
    ];
    let kept1 = [word(0..6, "となりのねこ", &["b", "c", "d"])];
    let kept2 = [word(0..5, "とはなした", &["e", "f"])];
    let script: &[&str] = &["b", "c", "d", "e", "f"];
    let targets = [
        target(0, &first),
        target(1, &cue_words),
        target(2, &kept1),
        target(3, &kept2),
    ];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[
            ("L1", script, "あいうえお", &[0]),
            ("L1", script, "あいうえお", &[1, 2, 3]),
        ],
        &targets,
    );

    let group = dialogue
        .candidate_groups
        .iter()
        .find(|group| group.id == "group-inside-cue-L1-120000-150000")
        .expect("the cue-only segment becomes a scoped span");
    let DiscoveryGroupKindInput::Span {
        candidate_id,
        take_candidate_id: Some(take_candidate_id),
    } = &group.kind
    else {
        panic!("a cue inside a take must be scoped to its take: {group:?}");
    };
    assert!(candidate_id.starts_with("inside-cue-"));
    assert!(dialogue.candidates.iter().any(|candidate| {
        matches!(candidate, CandidateInput { id, start, end }
            if id == candidate_id && *start == 120_000 && *end == 150_000)
    }));
    let CandidateInput { start, end, .. } = dialogue
        .candidates
        .iter()
        .find(|candidate| matches!(candidate, CandidateInput { id, .. } if id == take_candidate_id))
        .expect("the owning take candidate");
    assert!(
        take_candidate_id.starts_with("take-L1-")
            && *start <= 120_000
            && 150_000 <= *end
            && *start > 60_000,
        "the cue must belong to the second take, not the first: {take_candidate_id}"
    );
    assert_eq!(inside_kind_counts(&dialogue), (1, 0));
}

#[test]
fn inside_report_segment_restart_keeps_scripted_repetition() {
    let scene = lexical_scene(SceneSpec {
        segments: &[
            (24_000, 60_000, "あいう", V),
            (80_000, 110_000, "かきくさ", V),
            (130_000, 190_000, "かきくさし", V),
            (210_000, 250_000, "はさたち", V),
        ],
        sounds: &[
            (22_000, 62_000),
            (78_000, 112_000),
            (128_000, 192_000),
            (208_000, 252_000),
        ],
        ctc: Some(ctc_regions(&[
            (26_000, 58_000, &["a", "b"]),
            (82_000, 108_000, &["c", "d"]),
            (132_000, 188_000, &["c", "d", "e", "f", "g"]),
        ])),
    });
    let first = [word(0..3, "あいう", &["a", "b"])];
    let partial = [word(0..4, "かきくさ", &["c", "d"])];
    let complete = [word(0..5, "かきくさし", &["c", "d", "e", "f", "g"])];
    let last = [word(0..4, "はさたち", &["h", "s"])];
    let script: &[&str] = &["a", "b", "c", "d", "e", "f", "g", "h", "s"];
    let targets = [
        target(0, &first),
        target(1, &partial),
        target(2, &complete),
        target(3, &last),
    ];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[("L1", script, "あいうかきくさしはさたち", &[0, 1, 2, 3])],
        &targets,
    );
    expect_span_candidate(&dialogue, "restart", "L1", 80_000, 110_000);
    assert_eq!(inside_kind_counts(&dialogue), (0, 1));

    let repeated: &[&str] = &["a", "b", "c", "d", "c", "d", "e", "f", "g", "h", "s"];
    let (dialogue, _) = analyze_scene(
        &scene,
        &[(
            "L1",
            repeated,
            "あいうかきくさかきくさしはさたち",
            &[0, 1, 2, 3],
        )],
        &targets,
    );
    assert!(
        !dialogue.candidate_groups.iter().any(|group| {
            group.id.starts_with("group-inside-restart-")
                || group.id.starts_with("group-inside-cue-")
        }),
        "a scripted repetition must not become a restart: {:?}",
        dialogue
            .candidate_groups
            .iter()
            .map(|q| &q.id)
            .collect::<Vec<_>>()
    );
}
