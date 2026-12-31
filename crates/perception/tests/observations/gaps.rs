use super::dialogue_fixture::{analysis_input, dialogue_fixture, dialogue_input, occ};
use super::edit_fixture;
use super::scene::{scores, Scene};
use observation::dialogue::DialogueInput;
use otohane_foundation::config::ProjectConfig;
use otohane_perception::observation;
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::AsrPositionEvidence as Position;

#[test]
fn hidden_retake_span_decisions_remove_tail_and_call_but_keep_the_reading() {
    let (snapshot, method) = dialogue_fixture(144_000, false);
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let scene = Scene::edit(&snapshot, &method);
    let prior = range(9_600, 57_600);
    let next = range(86_400, 105_600);
    let words = range(14_400, 24_000);
    let tail = range(24_000, 57_600);
    let call = range(57_600, 86_400);
    let coverage = DisjointSpans::new(clock, vec![extent]).unwrap();
    let audible = DisjointSpans::new(clock, vec![prior, range(62_400, 72_000), next]).unwrap();
    let asr = scene.asr(
        "asr-1",
        coverage,
        [(prior, "ab"), (next, "cd")]
            .map(|(range, text)| (range, text, Position::ProviderVerified)),
    );
    let envelope = scene.audible_envelope("envelope-1", 0..extent.len(), &audible);
    let emissions = scene.emissions(
        "emission-1",
        &["-", "*", "a", "b", "c", "d", "r", "i", "t", "e", "k", "u"],
        960,
        |start| {
            let mut log_probs = vec![-9.0; 12];
            match start {
                63_360..71_040 => {
                    let label = [2, 6, 7, 8, 9, 7, 10, 11][((start - 63_360) / 960) as usize];
                    log_probs[0] = -0.7;
                    log_probs[label] = -0.7;
                }
                _ => {
                    let label = match start {
                        14_400..19_200 => 2,
                        19_200..24_000 => 3,
                        28_800..33_600 | 91_200..96_000 => 4,
                        33_600..38_400 | 96_000..100_800 => 5,
                        _ => 0,
                    };
                    log_probs[label] = -0.01;
                }
            }
            log_probs
        },
    );
    let protected = DisjointSpans::empty(clock);
    let (dialogue, gaps) = observation::gaps::analyze_with_gaps(
        DialogueInput {
            occurrences: &[occ("L1", &[0], &["a", "b"]), occ("L2", &[1], &["c", "d"])],
            script: &["ab", "cd"],
            script_readings: &[("L1", &["a", "b"]), ("L2", &["c", "d"])],
            ..dialogue_input(
                &snapshot,
                &asr,
                Some(&emissions),
                &envelope,
                &audible,
                &protected,
            )
        },
        &[],
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(dialogue.reads[0].lexical, Some(words));
    assert_eq!(dialogue.reads[0].retained, Some(range(9_600, 24_000)));
    assert!(dialogue.protected.contains(words).unwrap());
    assert!(!dialogue.protected.intersects(tail).unwrap());
    assert!(!dialogue.protected.intersects(call).unwrap());

    analysis_input(&snapshot, &dialogue, Some(&gaps))
        .validate()
        .unwrap();
    let kept =
        edit_fixture::retained_sources(&snapshot, &[(24_000, 86_400, DropReasonV3::Retake)], None);
    assert_eq!(kept, [range(0, 24_000), range(86_400, extent.len())]);
}

#[test]
fn unbound_retake_cues_and_staff_speech_become_gap_unbound_candidates() {
    use otohane_plan::{discovery::CandidateInput, gap_discovery::GapReasonKind};

    let v = Position::ProviderVerified;
    let u = Position::Unverified;
    let segments = [
        (0, 48_000, v, "はじめの台詞です"),
        (60_000, 80_000, u, "リテク…"),
        (120_000, 168_000, v, "次の台詞です"),
        (180_000, 210_000, u, "いてく…"),
        (240_000, 312_000, u, "読み方なんでしたっけ…"),
        (450_000, 470_000, v, "連続する台詞です"),
        (475_000, 495_000, v, "暗いですか?"),
        (510_000, 530_000, v, "その次の台詞です"),
        (540_000, 555_000, u, "はぁ…"),
        (570_000, 600_000, v, "最後の台詞です"),
    ];
    let sounds = [
        (0, 48_000),
        (60_000, 80_000),
        (120_000, 168_000),
        (180_000, 210_000),
        (240_000, 312_000),
        (450_000, 500_000),
        (510_000, 530_000),
        (540_000, 555_000),
        (570_000, 600_000),
    ];
    let occurrences = [
        occ("L1", &[0], &[]),
        occ("L2", &[2], &[]),
        occ("L3", &[5], &[]),
        occ("L4", &[7], &[]),
        occ("L5", &[9], &[]),
    ];
    let script = [
        "はじめの台詞です",
        "次の台詞です",
        "連続する台詞です",
        "その次の台詞です",
        "最後の台詞です",
    ];
    let script_readings = [
        ("L1", &[][..]),
        ("L2", &[][..]),
        ("L3", &[][..]),
        ("L4", &[][..]),
        ("L5", &[][..]),
    ];
    let (dialogue, gaps) = analyze_gap_fixture(
        600_000,
        &segments,
        &sounds,
        &occurrences,
        &script,
        &script_readings,
        &ProjectConfig::default(),
    );
    let clock = dialogue.protected.clock();
    let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();

    assert!(
        !dialogue
            .protected
            .intersects(range(475_000, 495_000))
            .unwrap(),
        "dialogue protection must not swallow adjacent unbound speech: {:?}",
        dialogue.protected
    );
    let unbound_candidates: Vec<(i64, i64)> =
        gaps.candidates
            .iter()
            .filter_map(|candidate| match candidate {
                CandidateInput { id, start, end }
                    if gaps.reasons.iter().flat_map(|r| &r.candidates).any(|r| {
                        &r.candidate_id == id && r.kind == GapReasonKind::UnboundSpeech
                    }) =>
                {
                    Some((*start, *end))
                }
                _ => None,
            })
            .collect();
    assert_eq!(
        unbound_candidates,
        [
            (60_000, 80_000),
            (180_000, 210_000),
            (240_000, 312_000),
            (475_000, 495_000),
        ]
    );
    assert!(
        gaps.candidate_groups
            .iter()
            .all(|q| q.id != "group-gap-530000-570000"),
        "short gap containing only an unverified breath must not emit a group: {:?}",
        gaps.candidate_groups
    );
}

fn analyze_gap_fixture(
    frames: i64,
    segments: &[(i64, i64, Position, &str)],
    sounds: &[(i64, i64)],
    occurrences: &[observation::dialogue::DialogueOccurrence<'_>],
    script: &[&str],
    script_readings: &[(&str, &[&str])],
    project_config: &ProjectConfig,
) -> (
    observation::dialogue::DialogueAnalysis,
    otohane_plan::gap_discovery::GapDiscovery,
) {
    use observation::dialogue::DialogueInput;
    use observation::gaps::analyze_with_gaps;

    let (snapshot, method) = dialogue_fixture(frames, false);
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-test",
        scene.spans(&[(0, frames)]),
        segments
            .iter()
            .map(|&(a, b, p, t)| (scene.range(a, b), t, p)),
    );
    let emissions = scene.emissions("ctc-test", &["-", "a", "*"], 960, |_| scores(3, 0));
    let audible = scene.spans(sounds);
    let envelope = scene.envelope("env-test", 0..frames, |window| {
        audible.intersects(window).unwrap()
    });
    let protected = scene.spans(&[]);
    analyze_with_gaps(
        DialogueInput {
            occurrences,
            script,
            script_readings,
            ..dialogue_input(
                &snapshot,
                &asr,
                Some(&emissions),
                &envelope,
                &audible,
                &protected,
            )
        },
        &[],
        &Default::default(),
        project_config,
    )
    .unwrap()
}

fn analyze_gap_take_edge(
    leading_unbound: bool,
) -> (
    observation::dialogue::DialogueAnalysis,
    otohane_plan::gap_discovery::GapDiscovery,
) {
    let v = Position::ProviderVerified;
    let script = [
        "いっかいめのはいけつ",
        "にかいめのはいけつ",
        "べつのぎょうです",
    ];
    let script_readings = [("L1", &[][..]), ("L2", &[][..])];
    let (middle, sound, second_read) = if leading_unbound {
        (
            [
                (84_000, 110_000, v, "んっ、はぁ…"),
                (120_000, 144_000, v, script[1]),
            ],
            (88_320, 153_600),
            2,
        )
    } else {
        (
            [
                (120_000, 144_000, v, script[1]),
                (160_000, 178_000, v, "もう一回"),
            ],
            (115_200, 182_400),
            1,
        )
    };
    analyze_gap_fixture(
        307_200,
        &[
            (24_000, 48_000, v, script[0]),
            middle[0],
            middle[1],
            (200_000, 224_000, v, script[2]),
        ],
        &[(24_000, 48_000), sound, (196_800, 230_400)],
        &[
            occ("L1", &[0], &[]),
            occ("L1", &[second_read], &[]),
            occ("L2", &[3], &[]),
        ],
        &script,
        &script_readings,
        &ProjectConfig::default(),
    )
}

fn take_candidate_ranges(dialogue: &observation::dialogue::DialogueAnalysis) -> Vec<(i64, i64)> {
    use otohane_plan::discovery::{CandidateInput, DiscoveryGroupKindInput};
    dialogue
        .candidate_groups
        .iter()
        .filter_map(|group| match &group.kind {
            DiscoveryGroupKindInput::Take { candidate_ids, .. } => Some(candidate_ids),
            _ => None,
        })
        .flatten()
        .filter_map(|id| {
            dialogue
                .candidates
                .iter()
                .find_map(|candidate| match candidate {
                    CandidateInput {
                        id: cid,
                        start,
                        end,
                    } if cid == id => Some((*start, *end)),
                    _ => None,
                })
        })
        .collect()
}

fn check_gap_take_edge(
    leading_unbound: bool,
    expected_take: (i64, i64),
    expected_unbound: (i64, i64),
) {
    use otohane_plan::{
        discovery::{CandidateInput, DiscoveryGroupKindInput},
        gap_discovery::GapReasonKind,
    };

    let (dialogue, gaps) = analyze_gap_take_edge(leading_unbound);
    let takes = take_candidate_ranges(&dialogue);
    assert_eq!(takes.len(), 2, "{takes:?}");
    assert!(
        takes.contains(&expected_take),
        "expected take candidate {expected_take:?} in {takes:?}"
    );
    let gap_ranges: Vec<(i64, i64)> = gaps
        .candidates
        .iter()
        .map(|candidate| (candidate.start, candidate.end))
        .collect();
    for &(start, end) in &gap_ranges {
        for &(take_start, take_end) in &takes {
            assert!(
                end <= take_start || take_end <= start,
                "gap candidate {start}..{end} overlaps take candidate {take_start}..{take_end}"
            );
        }
    }
    let unbound_id = gaps
        .reasons
        .iter()
        .flat_map(|reason| &reason.candidates)
        .filter(|candidate| candidate.kind == GapReasonKind::UnboundSpeech)
        .find_map(|candidate| {
            gaps.candidates.iter().find_map(|item| match item {
                CandidateInput { id, start, end }
                    if *id == candidate.candidate_id
                        && *start == expected_unbound.0
                        && *end == expected_unbound.1 =>
                {
                    Some(id.clone())
                }
                _ => None,
            })
        });
    let Some(unbound_id) = unbound_id else {
        panic!("no unbound-speech gap candidate clipped to {expected_unbound:?}");
    };
    assert!(
        gaps.candidate_groups.iter().any(|group| match &group.kind {
            DiscoveryGroupKindInput::SpanGroup { candidate_ids, .. } => {
                candidate_ids.contains(&unbound_id)
            }
            _ => false,
        }),
        "unbound gap candidate {unbound_id} must be referenced by a span-group group"
    );
}

#[test]
fn gap_candidates_stop_at_take_start() {
    check_gap_take_edge(true, (88_320, 153_600), (84_000, 88_320));
}

#[test]
fn gap_candidates_resume_at_take_end() {
    check_gap_take_edge(false, (115_200, 160_000), (160_000, 178_000));
}

#[test]
fn project_long_wait_threshold_decides_which_pauses_are_asked() {
    use otohane_plan::gap_discovery::GapReasonKind;

    let asks_long_wait = |seconds| {
        let mut config = ProjectConfig::default();
        config.analysis.long_wait_s = seconds;
        let (_, gaps) = analyze_gap_fixture(
            480_000,
            &[
                (0, 48_000, Position::ProviderVerified, "声"),
                (240_000, 288_000, Position::ProviderVerified, "声"),
            ],
            &[(0, 48_000), (240_000, 288_000)],
            &[],
            &[],
            &[],
            &config,
        );
        gaps.reasons
            .iter()
            .flat_map(|reason| &reason.candidates)
            .any(|candidate| candidate.kind == GapReasonKind::LongWait)
    };
    assert!(!asks_long_wait(5.0));
    assert!(asks_long_wait(3.0));
}
