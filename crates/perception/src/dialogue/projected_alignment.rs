use otohane_foundation::config::ProjectConfig;
use std::collections::{HashMap, HashSet};

use super::performed_sound::{classify_sound, SoundKind};
use super::retake::{
    dialogue_retake_pairs, fold_text, is_strong_retake_declaration, ProtectedScriptTexts,
};
use super::text_alignment::{
    self, observed_text_distance, AlignmentResult, RepeatedScriptMatch, ScriptLine, Utterance,
    REPEAT_MAX_DISTANCE,
};

pub fn align_with_retakes(
    dialogue: &[ScriptLine<'_>],
    projected: &[Utterance<'_>],
    project_config: &ProjectConfig,
) -> AlignmentResult {
    projected_alignment(
        dialogue,
        projected,
        |a, b| text_alignment::align(a, b, project_config),
        project_config,
    )
}

type Bindings = HashMap<String, String>;
fn projected_alignment(
    dialogue: &[ScriptLine<'_>],
    projected: &[Utterance<'_>],
    align: impl FnOnce(&[ScriptLine<'_>], &[Utterance<'_>]) -> AlignmentResult,
    project_config: &ProjectConfig,
) -> AlignmentResult {
    let protected = ProtectedScriptTexts::new(dialogue.iter().map(|v| v.text));
    let pairs = dialogue_retake_pairs(projected, &protected, project_config);
    let excluded: HashSet<_> = pairs
        .iter()
        .flat_map(|pair| {
            [
                pair.previous_observation_id.as_str(),
                pair.marker_observation_id.as_str(),
            ]
        })
        .collect();
    let eligible: Vec<_> = projected
        .iter()
        .copied()
        .filter(|v| !excluded.contains(v.observation_id))
        .collect();
    let mut result = align(dialogue, &eligible);
    let bindings: Bindings = result.bindings.iter().cloned().collect();
    result.repeated_matches = locally_ordered_repeats(
        dialogue,
        projected,
        &bindings,
        &result.repeated_matches,
        &protected,
        project_config,
    );
    result
}

const LOCAL_REREAD_LINES: usize = 8;
const DECLARED_FAR_RETURN_MIN_CHARS: usize = 6;

struct Anchor<'a> {
    utterance: &'a Utterance<'a>,
    line: usize,
    latest_end: i64,
}

struct AnchorIndex<'a>(Vec<Anchor<'a>>);

impl<'a> AnchorIndex<'a> {
    fn new(projected: &'a [Utterance<'a>], main: &Bindings, order: &HashMap<&str, usize>) -> Self {
        let mut anchors: Vec<_> = projected
            .iter()
            .filter_map(|utterance| {
                let line = *order.get(main.get(utterance.observation_id)?.as_str())?;
                Some(Anchor {
                    utterance,
                    line,
                    latest_end: utterance.end_frame,
                })
            })
            .collect();
        anchors.sort_by_key(|a| {
            (
                a.utterance.start_frame,
                a.utterance.end_frame,
                a.utterance.observation_id,
            )
        });
        let mut latest_end = i64::MIN;
        for anchor in &mut anchors {
            latest_end = latest_end.max(anchor.latest_end);
            anchor.latest_end = latest_end;
        }
        Self(anchors)
    }

    fn starting_before(&self, frame: i64) -> usize {
        self.0.partition_point(|a| a.utterance.start_frame < frame)
    }

    fn crosses(&self, end: i64, start: i64) -> bool {
        self.0[..self.starting_before(start)]
            .last()
            .is_some_and(|anchor| anchor.latest_end > end)
    }

    fn surrounding_lines(&self, utterance: &Utterance<'_>) -> (Option<usize>, Option<usize>) {
        let previous = self
            .0
            .iter()
            .rev()
            .find(|anchor| anchor.utterance.end_frame <= utterance.start_frame)
            .map(|a| a.line);
        let next = self
            .0
            .get(self.starting_before(utterance.end_frame))
            .map(|a| a.line);
        (previous, next)
    }
}

fn locally_ordered_repeats(
    dialogue: &[ScriptLine<'_>],
    projected: &[Utterance<'_>],
    main: &Bindings,
    matches: &[RepeatedScriptMatch],
    protected: &ProtectedScriptTexts,
    project_config: &ProjectConfig,
) -> Vec<RepeatedScriptMatch> {
    let order: HashMap<_, _> = dialogue
        .iter()
        .enumerate()
        .map(|(i, v)| (v.node_id.as_str(), i))
        .collect();
    let segments: HashMap<_, _> = projected.iter().map(|v| (v.observation_id, v)).collect();
    let declarations: Vec<_> = projected
        .iter()
        .filter(|v| is_strong_retake_declaration(v.text, protected, project_config))
        .collect();
    let anchors = AnchorIndex::new(projected, main, &order);
    matches
        .iter()
        .filter_map(|item| {
            let &line = order.get(item.script_node_id.as_str())?;
            let reads_line = |ids: &[String]| {
                let text: String = ids
                    .iter()
                    .filter_map(|id| segments.get(id.as_str()))
                    .map(|v| v.text)
                    .collect();
                observed_text_distance(dialogue[line].text, text.trim()) <= REPEAT_MAX_DISTANCE
            };
            let item = &without_other_line_observations(item, main, reads_line)?;
            let mut occurrences: Vec<_> = item.occurrence_observation_ids.iter().collect();
            occurrences.sort_by_key(|ids| {
                ids.iter()
                    .filter_map(|id| segments.get(id.as_str()))
                    .map(|v| v.start_frame)
                    .min()
            });
            let mut kept = Vec::new();
            let mut previous_end = None;
            for ids in occurrences {
                let occurrence: Vec<_> = ids
                    .iter()
                    .filter_map(|id| segments.get(id.as_str()).copied())
                    .collect();
                let Some(start) = occurrence.iter().map(|v| v.start_frame).min() else {
                    continue;
                };
                let Some(end) = occurrence.iter().map(|v| v.end_frame).max() else {
                    continue;
                };
                let immediately_declared = previous_end.is_some_and(|prior| {
                    declarations.iter().any(|v| {
                        v.start_frame >= prior
                            && v.end_frame <= start
                            && !anchors.crosses(v.end_frame, start)
                    })
                });
                let allow_far_declared_return = immediately_declared
                    && classify_sound(dialogue[line].text, project_config) == SoundKind::Words
                    && fold_text(dialogue[line].text).chars().count()
                        >= DECLARED_FAR_RETURN_MIN_CHARS;
                let accepted = ids.iter().all(|id| {
                    if main.contains_key(id) {
                        return true;
                    }
                    let Some(v) = segments.get(id.as_str()) else {
                        return false;
                    };
                    let (p, n) = anchors.surrounding_lines(v);
                    let back = p.map_or(0, |p| p.saturating_sub(line));
                    let ahead = n.map_or(0, |n| line.saturating_sub(n));
                    allow_far_declared_return || back.max(ahead) <= LOCAL_REREAD_LINES
                });
                if accepted {
                    kept.push(ids.clone());
                    previous_end = Some(end);
                }
            }
            (kept.len() >= 2).then(|| RepeatedScriptMatch {
                script_node_id: item.script_node_id.clone(),
                occurrence_observation_ids: kept,
            })
        })
        .collect()
}

fn without_other_line_observations(
    item: &RepeatedScriptMatch,
    bindings: &Bindings,
    reads_line: impl Fn(&[String]) -> bool,
) -> Option<RepeatedScriptMatch> {
    let occurrences: Vec<Vec<String>> = item
        .occurrence_observation_ids
        .iter()
        .map(|group| {
            (
                group,
                group
                    .iter()
                    .filter(|id| bindings.get(*id).is_none_or(|v| *v == item.script_node_id))
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        })
        .filter(|(group, own)| !own.is_empty() && (own.len() == group.len() || reads_line(own)))
        .map(|(_, own)| own)
        .collect();
    if occurrences == item.occurrence_observation_ids {
        return Some(item.clone());
    }
    if occurrences.len() < 2 {
        return None;
    }
    Some(RepeatedScriptMatch {
        script_node_id: item.script_node_id.clone(),
        occurrence_observation_ids: occurrences,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment<'a>(id: &'a str, time: i64, text: &'a str) -> Utterance<'a> {
        Utterance {
            observation_id: id,
            start_frame: time,
            end_frame: time + 1,
            text,
        }
    }
    fn script<'a>(texts: &[&'a str]) -> Vec<ScriptLine<'a>> {
        texts
            .iter()
            .enumerate()
            .map(|(i, &text)| ScriptLine {
                node_id: format!("L{i}"),
                text,
            })
            .collect()
    }
    fn alignment(bindings: &[(&str, &str)]) -> AlignmentResult {
        AlignmentResult {
            bindings: bindings
                .iter()
                .map(|&(id, line)| (id.into(), line.into()))
                .collect(),
            repeated_matches: vec![RepeatedScriptMatch {
                script_node_id: "L0".into(),

                occurrence_observation_ids: vec![vec!["original".into()], vec!["repeat".into()]],
            }],
        }
    }
    #[test]
    fn alignment_orders_equal_ranges_by_decimal_id() {
        let ids: Vec<_> = (0..11).map(|n| n.to_string()).collect();
        let script = script(&["きょうは", "あした"]);
        let mut observations: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| segment(id, i as i64, "無関係な長い文章です"))
            .collect();
        observations[2] = segment(&ids[2], 2, script[1].text);
        observations[10] = segment(&ids[10], 2, script[0].text);
        let result = align_with_retakes(&script, &observations, &Default::default());
        assert_eq!(
            result.bindings,
            vec![("10".into(), "L0".into()), ("2".into(), "L1".into())]
        );
    }

    #[test]
    fn alignment_excludes_a_declared_retake_and_keeps_an_undeclared_repeat() {
        let script = script(&["同じ台詞を読みます", "あああああ", "このまま資料を渡します"]);
        let observations = [
            segment("0", 0, script[0].text),
            segment("1", 1, "もう一回"),
            segment("2", 2, script[0].text),
            segment("3", 3, "あ"),
            segment("4", 4, "このまま"),
            segment("5", 5, "資料を渡します"),
            segment("6", 6, script[2].text),
        ];
        let result = align_with_retakes(&script, &observations, &Default::default());
        assert_eq!(
            result.bindings,
            vec![
                ("2".into(), "L0".into()),
                ("3".into(), "L1".into()),
                ("4".into(), "L2".into()),
                ("5".into(), "L2".into())
            ]
        );
        assert_eq!(result.repeated_matches.len(), 1);
        assert_eq!(result.repeated_matches[0].script_node_id, "L2");
        assert_eq!(
            result.repeated_matches[0].occurrence_observation_ids,
            vec![vec!["4", "5"], vec!["6"]]
        );
    }

    fn rejects_distant_repeat(old: &str, repeated: &str) {
        let mut texts = vec![old.to_string()];
        texts.extend((1..20).map(|i| format!("台本の{i}行目の台詞です")));
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment("repeat", 893, repeated),
            segment("original", 622, old),
            segment("before", 890, script[12].text),
            segment("after", 900, script[14].text),
        ];
        let adapter = alignment(&[("original", "L0"), ("before", "L12"), ("after", "L14")]);
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.is_empty());
    }

    #[test]
    fn distant_similar_sentence_does_not_bind_to_an_earlier_line() {
        rejects_distant_repeat(
            "今からは、もっと詳しく話してあげますっ……。",
            "もっと詳しく話してあげます…",
        );
    }

    #[test]
    fn distant_short_breath_does_not_bind_to_an_earlier_line() {
        rejects_distant_repeat("ふぅふぅ、ふぅ。", "ふぅ、ふぅ…");
    }

    #[test]
    fn declared_return_take_survives_local_order_filter() {
        let script = script(&[
            "同じ台詞を読みます",
            "次の台詞です",
            "ここまで進みました",
            "その次です",
        ]);
        let mut observations = vec![
            segment("original", 30, script[0].text),
            segment("before", 120, script[2].text),
            segment("declaration", 140, "もう一回"),
            segment("repeat", 146, script[0].text),
            segment("after", 150, script[3].text),
        ];
        let adapter = alignment(&[("original", "L0"), ("before", "L2"), ("after", "L3")]);
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.iter().any(|g| g
            .occurrence_observation_ids
            .iter()
            .flatten()
            .any(|id| id == "repeat")));
        observations[2] = segment("declaration", 147, "十五に戻って大丈夫ですか?");
        let adapter = alignment(&[
            ("original", "L0"),
            ("before", "L2"),
            ("repeat", "L0"),
            ("after", "L3"),
        ]);
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.iter().any(|g| g
            .occurrence_observation_ids
            .iter()
            .flatten()
            .any(|id| id == "repeat")));
    }

    #[test]
    fn undeclared_reread_of_the_last_lines_stays_a_retake() {
        let script = script(&[
            "一行目の台詞です",
            "二行目の台詞です",
            "三行目の台詞です",
            "四行目の台詞です",
        ]);
        let observations = vec![
            segment("original", 10, script[0].text),
            segment("second", 20, script[1].text),
            segment("third", 30, script[2].text),
            segment("repeat", 40, script[0].text),
            segment("again", 50, script[1].text),
            segment("after", 60, script[3].text),
        ];
        let adapter = alignment(&[
            ("original", "L0"),
            ("second", "L1"),
            ("third", "L2"),
            ("after", "L3"),
        ]);
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.iter().any(|g| g
            .occurrence_observation_ids
            .iter()
            .flatten()
            .any(|id| id == "repeat")));
    }

    #[test]
    fn split_take_reread_drops_the_next_line_absorbed_by_the_repeat() {
        let script = script(&[
            "前の台詞です",
            "このまま資料を渡しちゃいます、どうぞ",
            "次の台詞です",
        ]);
        let observations = vec![
            segment("before", 10, script[0].text),
            segment("a", 20, "このまま"),
            segment("b", 22, "資料を渡しちゃいます"),
            segment("c", 24, "どうぞ"),
            segment("again", 30, "このまま資料を渡しちゃいます"),
            segment("again2", 32, "どうぞ"),
            segment("next", 34, script[2].text),
        ];
        let main = [
            ("before", "L0"),
            ("a", "L1"),
            ("b", "L1"),
            ("c", "L1"),
            ("next", "L2"),
        ];
        let occurrences = vec![
            vec!["a".to_string(), "b".into(), "c".into()],
            vec!["again".into(), "again2".into(), "next".into()],
        ];
        let adapter = AlignmentResult {
            bindings: main
                .iter()
                .map(|&(id, line)| (id.into(), line.into()))
                .collect(),
            repeated_matches: vec![RepeatedScriptMatch {
                script_node_id: "L1".into(),

                occurrence_observation_ids: occurrences,
            }],
        };
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        let group = aligned
            .repeated_matches
            .iter()
            .find(|g| g.script_node_id == "L1")
            .expect("the re-read stays a retake");
        assert_eq!(
            group.occurrence_observation_ids,
            vec![
                vec!["a".to_string(), "b".into(), "c".into()],
                vec!["again".into(), "again2".into()]
            ]
        );
    }

    #[test]
    fn run_of_similar_sound_lines_makes_no_retake() {
        let script = script(&[
            "とん、とん、とん、とん…",
            "とん、とん、とん、とん…",
            "と～ん、とん、と～ん、とん…",
            "とん、とん、とん、とん…",
            "と～ん、とん、と～ん、とん…",
        ]);
        let observations = vec![
            segment("o0", 10, "とんとんとんとん…"),
            segment("o1", 20, "とんとんとん…"),
            segment("o2a", 22, "とーんとん…"),
            segment("o2b", 24, "とーんとん…"),
            segment("o3a", 26, "とんとん…"),
            segment("o3b", 28, "とんとん…"),
            segment("o4a", 30, "とーんとん…"),
            segment("o4b", 32, "とーんとん…"),
            segment("tail", 34, "とーんとん…"),
        ];
        let main = [
            ("o0", "L0"),
            ("o1", "L1"),
            ("o2a", "L2"),
            ("o2b", "L2"),
            ("o3a", "L3"),
            ("o3b", "L3"),
            ("o4a", "L4"),
            ("o4b", "L4"),
        ];
        let windows: Vec<Vec<String>> = [
            vec!["o0"],
            vec!["o1", "o2a"],
            vec!["o2b", "o3a"],
            vec!["o3b", "o4a"],
            vec!["o4b", "tail"],
        ]
        .iter()
        .map(|w| w.iter().map(|id| id.to_string()).collect())
        .collect();
        let adapter = AlignmentResult {
            bindings: main
                .iter()
                .map(|&(id, line)| (id.into(), line.into()))
                .collect(),
            repeated_matches: script
                .iter()
                .map(|line| RepeatedScriptMatch {
                    script_node_id: line.node_id.clone(),

                    occurrence_observation_ids: windows.clone(),
                })
                .collect(),
        };
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.is_empty(), "{aligned:?}");
    }

    #[test]
    fn unrelated_earlier_retake_declaration_does_not_enable_distant_repeat() {
        let mut texts = vec!["……ああ、これ。".to_string()];
        texts.extend((1..20).map(|i| format!("台本の{i}行目の台詞です")));
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment("original", 10, "ああ、これ"),
            segment("local_retake", 15, "ああ、これ"),
            segment("l4", 60, script[4].text),
            segment("declaration", 70, "もう一回"),
            segment("l5", 80, script[5].text),
            segment("before", 890, script[17].text),
            segment("distant", 893, "ああ、これ"),
            segment("after", 900, script[18].text),
        ];
        let adapter = AlignmentResult {
            bindings: [
                ("original", "L0"),
                ("l4", "L4"),
                ("l5", "L5"),
                ("before", "L17"),
                ("after", "L18"),
            ]
            .into_iter()
            .map(|(id, line)| (id.into(), line.into()))
            .collect(),
            repeated_matches: vec![RepeatedScriptMatch {
                script_node_id: "L0".into(),
                occurrence_observation_ids: vec![
                    vec!["original".into()],
                    vec!["local_retake".into()],
                    vec!["distant".into()],
                ],
            }],
        };
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert_eq!(aligned.repeated_matches.len(), 1);
        assert_eq!(
            aligned.repeated_matches[0].occurrence_observation_ids,
            vec![
                vec!["original".to_string()],
                vec!["local_retake".to_string()]
            ]
        );
    }

    #[test]
    fn immediate_retake_declaration_does_not_bind_distant_short_utterance() {
        for (line_text, repeat_text) in [("ふぅ……。", "ふぅ…"), ("……ああ、これ。", "あれ…これ…")]
        {
            let mut texts = vec![line_text.to_string()];
            texts.extend((1..20).map(|i| format!("台本の{i}行目の台詞です")));
            let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
            let observations = vec![
                segment("original", 30, repeat_text),
                segment("before", 880, script[17].text),
                segment("declaration", 890, "もう一回"),
                segment("repeat", 895, repeat_text),
                segment("after", 900, script[18].text),
            ];
            let adapter = alignment(&[("original", "L0"), ("before", "L17"), ("after", "L18")]);
            let aligned = projected_alignment(
                &script,
                &observations,
                |_, _| adapter.clone(),
                &Default::default(),
            );
            assert!(
                aligned.repeated_matches.is_empty(),
                "{line_text}: {aligned:?}"
            );
        }
    }

    #[test]
    fn immediate_retake_declaration_still_allows_far_lexical_return() {
        let mut texts = vec!["同じ台詞をもう一度読みます".to_string()];
        texts.extend((1..20).map(|i| format!("台本の{i}行目の台詞です")));
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment("original", 30, script[0].text),
            segment("before", 880, script[17].text),
            segment("declaration", 890, "もう一回"),
            segment("repeat", 895, script[0].text),
            segment("after", 900, script[18].text),
        ];
        let adapter = alignment(&[("original", "L0"), ("before", "L17"), ("after", "L18")]);
        let aligned = projected_alignment(
            &script,
            &observations,
            |_, _| adapter.clone(),
            &Default::default(),
        );
        assert!(aligned.repeated_matches.iter().any(|g| g
            .occurrence_observation_ids
            .iter()
            .flatten()
            .any(|id| id == "repeat")));
    }
}
