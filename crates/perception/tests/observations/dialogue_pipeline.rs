use super::dialogue_fixture::{
    analysis_input, dialogue_fixture, dialogue_input, occ, target, word,
};
use super::scene::{hash, scores, Scene};
use observation::dialogue::DialogueInput;
use otohane_perception::observation;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::AsrPositionEvidence as Position;
use otohane_plan::observation::{
    Observation, ObservationInput, ObservationOrigin, ObservationState, ObservationSubject,
    ObservationValue,
};
use otohane_plan::snapshot::AudioRole;

#[test]
fn ordinary_observations_produce_dialogue_take_and_independent_gap_evidence() {
    use observation::dialogue::{
        DialogueMarkers, MarkerRelation, TakeBoundaryIssue, TakeBoundaryReason,
    };
    use otohane_plan::{
        decisions::{CandidateInput, DiscoveryGroupKindInput, EvidenceState},
        observation::{MarkerPulse, MarkerPulses, ObservationAbsence, ObservationKind},
    };

    let run = |with_marker: bool,
               with_wrong_marker: bool,
               with_breath_in_pause,
               phonetic_gap,
               origin| {
        let (snapshot, method) = dialogue_fixture(288_000, with_marker);
        let extent = snapshot.bundle().extent();
        let clock = extent.clock();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let scene = Scene {
            origin,
            ..Scene::edit(&snapshot, &method)
        };
        let script = ["ねえ", "あのこと"];
        let asr = scene.asr(
            "asr-1",
            scene.spans(&[(0, extent.len())]),
            [
                (28_800, 57_600, "ねえ"),
                (105_600, 134_400, "ねえ"),
                (168_000, 268_800, "あの、あのこと"),
            ]
            .map(|(start, end, text)| (range(start, end), text, Position::ProviderVerified)),
        );
        let emissions = scene.emissions(
            "emission-1",
            &["-", "a", "b", "c", "d", "*"],
            480,
            |start| {
                let class = match start {
                    33_600..38_400 | 108_000..112_800 | 172_800..177_600 | 213_600..218_400 => 1,
                    38_400..43_200 | 112_800..117_600 | 177_600..182_400 | 218_400..223_200 => 2,
                    78_720..79_680 | 101_760..102_720 | 223_200..228_000 => 3,
                    81_600..82_560 if phonetic_gap => 3,
                    228_000..232_800 => 4,
                    _ => 0,
                };
                scores(6, class)
            },
        );
        let mut sounding = vec![
            range(24_000, 58_560),
            range(81_600, 82_560),
            range(100_800, 103_680),
            range(104_640, 135_360),
            range(171_840, 183_360),
            range(212_160, 234_240),
        ];
        if with_breath_in_pause {
            sounding.push(range(198_720, 199_680));
        }
        let audible = DisjointSpans::new(clock, sounding).unwrap();
        let envelope = scene.audible_envelope("envelope-1", 0..extent.len(), &audible);
        let marker = Observation::new(
            ObservationInput {
                id: "marker-1".into(),
                snapshot_id: snapshot.identity(),
                subject: ObservationSubject {
                    role: AudioRole::Marker,
                    media_id: snapshot
                        .audio(AudioRole::Marker)
                        .map(|audio| audio.media().id().clone()),
                    range: extent,
                },
                method: with_marker.then(|| method.clone()),
                origin: with_marker.then_some(ObservationOrigin::Live),
                provenance: None,
                state: if with_marker {
                    ObservationState::Observed(ObservationValue::Marker(MarkerPulses {
                        pulses: [9_600, 81_600, 106_000, 109_440]
                            .into_iter()
                            .filter(|&at| (at != 81_600 && at != 106_000) || with_wrong_marker)
                            .map(|at| MarkerPulse {
                                at: clock.at(at).unwrap(),
                                range: range(at, at + 1),
                                channel: 0,
                            })
                            .chain((!with_wrong_marker).then(|| MarkerPulse {
                                at: clock.at(109_440).unwrap(),
                                range: range(109_440, 109_441),
                                channel: 1,
                            }))
                            .collect(),
                    }))
                } else {
                    ObservationState::NotObserved {
                        requested: ObservationKind::Marker,
                        reason: ObservationAbsence::NotRequested,
                    }
                },
            },
            &snapshot,
        )
        .unwrap();
        let protected = DisjointSpans::empty(clock);
        let targets = [
            word(0..2, "アノ", &["a", "b"]),
            word(3..5, "アノ", &["a", "b"]),
            word(5..7, "コト", &["c", "d"]),
        ];
        let input = DialogueInput {
            marker: Some(&marker),
            occurrences: &[
                occ("L1", &[0], &["a", "b"]),
                occ("L1", &[1], &["a", "b"]),
                occ("L2", &[2], &[]),
            ],
            restart_targets: &[target(2, &targets)],
            script: &script,
            ..dialogue_input(
                &snapshot,
                &asr,
                Some(&emissions),
                &envelope,
                &audible,
                &protected,
            )
        };
        let (output, gaps) = observation::gaps::analyze_with_gaps(
            input,
            &[],
            &Default::default(),
            &Default::default(),
            None,
        )
        .unwrap();
        if with_marker && with_wrong_marker && phonetic_gap && origin == ObservationOrigin::Live {
            let (without_ctc, gaps) = observation::gaps::analyze_with_gaps(
                DialogueInput {
                    emissions: None,
                    ..input
                },
                &[],
                &Default::default(),
                &Default::default(),
                None,
            )
            .unwrap();
            assert!(without_ctc.alignments.is_empty() && without_ctc.restarts.is_empty());
            assert!(gaps.candidate_groups.is_empty());
            assert!(without_ctc
                .protected
                .contains(range(104_640, 105_600))
                .unwrap());

            let limited_envelope = scene.audible_envelope("envelope-1", 0..135_360, &audible);
            let limited_audible = audible
                .intersection(&DisjointSpans::new(clock, vec![range(0, 135_360)]).unwrap())
                .unwrap();
            let (blocked, _) = observation::gaps::analyze_with_gaps(
                DialogueInput {
                    envelope: &limited_envelope,
                    audible: &limited_audible,
                    ..input
                },
                &[],
                &Default::default(),
                &Default::default(),
                None,
            )
            .unwrap();
            assert!(blocked
                .candidate_groups
                .iter()
                .any(|q| q.id == "group-take-L1"));
            assert_eq!(blocked.reads[0].retained, Some(range(24_000, 58_560)));
            assert_eq!(blocked.reads[1].retained, None);
            let reads: Vec<_> = blocked
                .reads
                .iter()
                .filter(|read| read.dialogue_id == "L1")
                .collect();
            assert_eq!(
                reads.iter().map(|read| read.coarse).collect::<Vec<_>>(),
                [range(28_800, 57_600), range(105_600, 134_400)]
            );
            assert_eq!(
                reads
                    .iter()
                    .flat_map(|read| read.boundary_issues())
                    .copied()
                    .collect::<Vec<_>>(),
                [TakeBoundaryIssue {
                    range: range(100_800, 135_360),
                    reason: TakeBoundaryReason::MissingQuietAfter,
                }]
            );
            println!("take L1: missing quiet after 100800..135360 -> reported and asked");
        }
        if phonetic_gap {
            assert!(matches!(
                gaps.candidates.as_slice(),
                [CandidateInput {
                    start: 81_600,
                    end: 82_560,
                    ..
                }]
            ));
            let [reason] = gaps.reasons.as_slice() else {
                panic!("expected one short-gap group")
            };
            assert_eq!(reason.evidence.alignment, EvidenceState::Disagree);
            assert_eq!(
                reason.evidence.marker,
                if !with_marker {
                    EvidenceState::Unavailable
                } else if with_wrong_marker {
                    EvidenceState::Disagree
                } else {
                    EvidenceState::Agree
                }
            );
            assert!(matches!(gaps.candidate_groups.as_slice(), [group]
                if matches!(&group.kind, DiscoveryGroupKindInput::SpanGroup { evidence, .. }
                    if evidence == &reason.evidence)));
            let [independent] = reason.independent.as_slice() else {
                panic!("expected independent CTC evidence")
            };
            assert_eq!(independent.range, range(81_600, 82_560));
            assert_eq!(
                independent.observation_id.as_str(),
                "ctc-gap-emission-1-81600-82560"
            );
            assert_eq!(independent.snapshot_id, snapshot.identity());
            assert_eq!(independent.origin, origin);
            assert_eq!(
                reason.candidates[0].independent_observations.as_slice(),
                std::slice::from_ref(&independent.observation_id)
            );
        } else {
            assert!(gaps.candidates.is_empty() && gaps.candidate_groups.is_empty());
        }
        analysis_input(&snapshot, &output, Some(&gaps))
            .validate()
            .unwrap();
        assert_eq!(output.reads[0].lexical, Some(range(33_600, 43_200)));
        assert_eq!(output.reads[1].lexical, Some(range(108_000, 117_600)));
        assert!(output.protected.contains(range(100_800, 103_680)).unwrap());
        assert!(output.protected.contains(range(104_640, 105_600)).unwrap());
        assert!(!output.protected.intersects(range(81_600, 82_560)).unwrap());
        assert!(matches!(output.candidate_groups.first(), Some(group)
            if matches!(&group.kind, DiscoveryGroupKindInput::Take { dialogue_id, candidate_ids } if dialogue_id == "L1" && candidate_ids.len() == 2)));
        assert!(output.candidate_groups[1..]
            .iter()
            .all(|group| group.id == "group-between-takes-L1-58560-100800"));
        assert!(matches!(
            &output.candidates[..2],
            [
                CandidateInput {
                    start: 24_000,
                    end: 58_560,
                    ..
                },
                CandidateInput {
                    start: 100_800,
                    end: 135_360,
                    ..
                },
            ]
        ));
        if with_marker {
            let DialogueMarkers::Observed(markers) = &output.markers else {
                panic!("expected measured Marker")
            };
            assert_eq!(
                markers.first().unwrap().relation,
                MarkerRelation::PossibleSlate
            );
            if with_wrong_marker {
                assert_eq!(markers.len(), 4);
                assert_eq!(markers[1].relation, MarkerRelation::Uncorroborated);
                assert_eq!(markers[2].relation, MarkerRelation::Uncorroborated);
                assert_eq!(markers[3].relation, MarkerRelation::Uncorroborated);
                assert_eq!(markers[2].restart_at, None);
                assert_eq!(markers[3].restart_at, None);
                println!(
                    "markers 106000 and 109440: ambiguous restart 108000, both uncorroborated"
                );
            } else {
                assert_eq!(markers.len(), 3);
                for marker in &markers[1..] {
                    assert_eq!(marker.relation, MarkerRelation::CorroboratedRestart);
                    assert_eq!(marker.restart_at, Some(108_000));
                }
                println!("stereo marker 109440: both channels corroborate restart 108000");
            }
        } else {
            assert_eq!(output.markers, DialogueMarkers::Unavailable);
        }
        if with_breath_in_pause {
            assert!(output.restarts.is_empty());
        } else {
            assert_eq!(output.restarts.len(), 1);
            assert_eq!(output.restarts[0].first_source, range(168_000, 192_000));
            assert_eq!(output.restarts[0].restart_source, range(208_800, 268_800));
        }
        output
    };

    let live = run(true, true, false, true, ObservationOrigin::Live);
    let replay = run(
        true,
        true,
        false,
        true,
        ObservationOrigin::Replay {
            cache_key: hash('9'),
        },
    );
    let unmarked = run(false, false, false, true, ObservationOrigin::Live);
    run(true, true, true, false, ObservationOrigin::Live);
    run(true, false, false, true, ObservationOrigin::Live);
    assert_eq!(live.reads, replay.reads);
    assert_eq!(live.restarts, replay.restarts);
    assert_eq!(live.markers, replay.markers);
    assert_eq!(live.reads, unmarked.reads);
    assert_eq!(live.restarts, unmarked.restarts);
    println!("dialogue CTC 33600..43200, 108000..117600; take alternatives 24000..58560 and 100800..135360; protected breath 100800..103680 and onset 104640..105600");
    println!("short gap 57600..105600: independent CTC yielded group-gap-57600-105600 at 81600..82560; Marker disagree/agree/unavailable by variant; envelope and Marker alone yielded no group");
    println!("CAL-09: 31200-frame pause -> 168000..192000 and 208800..268800; breath in the omitted part -> no split; Marker slate / uncorroborated / corroborated at 108000 / absent");
}
