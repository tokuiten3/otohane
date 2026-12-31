use otohane_foundation::config::ProjectConfig;
use std::collections::HashMap;

use super::performed_sound::{classify_sound, SoundKind};
use super::retake::{
    fold_text, is_strong_retake_declaration, retake_exclusions, ProtectedScriptTexts,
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
    let protected = ProtectedScriptTexts::new(dialogue.iter().map(|v| v.text));
    let excluded = retake_exclusions(projected, &protected, project_config);
    let eligible: Vec<_> = projected
        .iter()
        .copied()
        .filter(|v| !excluded.contains(&v.index))
        .collect();
    let mut result = text_alignment::align(dialogue, &eligible, project_config);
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

type Bindings = HashMap<usize, String>;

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
                let line = *order.get(main.get(&utterance.index)?.as_str())?;
                Some(Anchor {
                    utterance,
                    line,
                    latest_end: utterance.end_frame,
                })
            })
            .collect();
        anchors.sort_by_cached_key(|a| a.utterance.order());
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
    let segments: HashMap<_, _> = projected.iter().map(|v| (v.index, v)).collect();
    let declarations: Vec<_> = projected
        .iter()
        .filter(|v| is_strong_retake_declaration(v.text, protected, project_config))
        .collect();
    let anchors = AnchorIndex::new(projected, main, &order);
    matches
        .iter()
        .filter_map(|item| {
            let &line = order.get(item.script_node_id.as_str())?;
            let reads_line = |ids: &[usize]| {
                let text: String = ids
                    .iter()
                    .filter_map(|id| segments.get(id))
                    .map(|v| v.text)
                    .collect();
                observed_text_distance(dialogue[line].text, text.trim()) <= REPEAT_MAX_DISTANCE
            };
            let item = &without_other_line_observations(item, main, reads_line)?;
            let mut occurrences: Vec<_> = item.occurrences.iter().collect();
            occurrences.sort_by_key(|ids| {
                ids.iter()
                    .filter_map(|id| segments.get(id))
                    .map(|v| v.start_frame)
                    .min()
            });
            let mut kept = Vec::new();
            let mut previous_end = None;
            for ids in occurrences {
                let occurrence: Vec<_> = ids
                    .iter()
                    .filter_map(|id| segments.get(id).copied())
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
                    let Some(v) = segments.get(id) else {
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
                occurrences: kept,
            })
        })
        .collect()
}

fn without_other_line_observations(
    item: &RepeatedScriptMatch,
    bindings: &Bindings,
    reads_line: impl Fn(&[usize]) -> bool,
) -> Option<RepeatedScriptMatch> {
    let occurrences: Vec<Vec<usize>> = item
        .occurrences
        .iter()
        .map(|group| {
            (
                group,
                group
                    .iter()
                    .filter(|id| bindings.get(*id).is_none_or(|v| *v == item.script_node_id))
                    .copied()
                    .collect::<Vec<_>>(),
            )
        })
        .filter(|(group, own)| !own.is_empty() && (own.len() == group.len() || reads_line(own)))
        .map(|(_, own)| own)
        .collect();
    if occurrences == item.occurrences {
        return Some(item.clone());
    }
    if occurrences.len() < 2 {
        return None;
    }
    Some(RepeatedScriptMatch {
        script_node_id: item.script_node_id.clone(),
        occurrences,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: usize = 0;
    const REPEAT: usize = 1;
    const BEFORE: usize = 2;
    const AFTER: usize = 3;
    const DECLARATION: usize = 4;

    fn segment(index: usize, time: i64, text: &str) -> Utterance<'_> {
        Utterance {
            index,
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
    fn aligned(
        bindings: &[(usize, &str)],
        repeated_matches: Vec<RepeatedScriptMatch>,
    ) -> AlignmentResult {
        AlignmentResult {
            bindings: bindings
                .iter()
                .map(|&(index, line)| (index, line.into()))
                .collect(),
            repeated_matches,
        }
    }

    fn alignment(bindings: &[(usize, &str)]) -> AlignmentResult {
        aligned(
            bindings,
            vec![RepeatedScriptMatch {
                script_node_id: "L0".into(),
                occurrences: vec![vec![ORIGINAL], vec![REPEAT]],
            }],
        )
    }

    fn kept_repeats(
        script: &[ScriptLine<'_>],
        observations: &[Utterance<'_>],
        given: &AlignmentResult,
    ) -> Vec<RepeatedScriptMatch> {
        let protected = ProtectedScriptTexts::new(script.iter().map(|line| line.text));
        let bindings = given.bindings.iter().cloned().collect();
        locally_ordered_repeats(
            script,
            observations,
            &bindings,
            &given.repeated_matches,
            &protected,
            &Default::default(),
        )
    }

    fn keeps_repeat(matches: &[RepeatedScriptMatch]) -> bool {
        matches
            .iter()
            .flat_map(|g| &g.occurrences)
            .flatten()
            .any(|&id| id == REPEAT)
    }

    fn numbered_script(first: &str) -> Vec<String> {
        let mut lines = vec![first.to_owned()];
        lines.extend((1..20).map(|i| format!("台本の{i}行目の台詞です")));
        lines
    }

    #[test]
    fn alignment_orders_equal_ranges_by_decimal_id() {
        let script = script(&["きょうは", "あした"]);
        let mut observations: Vec<_> = (0..11)
            .map(|i| segment(i, i as i64, "無関係な長い文章です"))
            .collect();
        observations[2] = segment(2, 2, script[1].text);
        observations[10] = segment(10, 2, script[0].text);
        let result = align_with_retakes(&script, &observations, &Default::default());
        assert_eq!(result.bindings, vec![(10, "L0".into()), (2, "L1".into())]);
    }

    #[test]
    fn alignment_excludes_a_declared_retake_and_keeps_an_undeclared_repeat() {
        let script = script(&["同じ台詞を読みます", "あああああ", "このまま資料を渡します"]);
        let observations = [
            segment(0, 0, script[0].text),
            segment(1, 1, "もう一回"),
            segment(2, 2, script[0].text),
            segment(3, 3, "あ"),
            segment(4, 4, "このまま"),
            segment(5, 5, "資料を渡します"),
            segment(6, 6, script[2].text),
        ];
        let result = align_with_retakes(&script, &observations, &Default::default());
        assert_eq!(
            result.bindings,
            vec![
                (2, "L0".into()),
                (3, "L1".into()),
                (4, "L2".into()),
                (5, "L2".into())
            ]
        );
        assert_eq!(result.repeated_matches.len(), 1);
        assert_eq!(result.repeated_matches[0].script_node_id, "L2");
        assert_eq!(
            result.repeated_matches[0].occurrences,
            vec![vec![4, 5], vec![6]]
        );
    }

    fn rejects_distant_repeat(old: &str, repeated: &str) {
        let texts = numbered_script(old);
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment(REPEAT, 893, repeated),
            segment(ORIGINAL, 622, old),
            segment(BEFORE, 890, script[12].text),
            segment(AFTER, 900, script[14].text),
        ];
        let adapter = alignment(&[(ORIGINAL, "L0"), (BEFORE, "L12"), (AFTER, "L14")]);
        let kept = kept_repeats(&script, &observations, &adapter);
        assert!(kept.is_empty());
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
        for (case, declaration, bound) in [
            (
                "before repeat",
                segment(DECLARATION, 140, "もう一回"),
                false,
            ),
            (
                "after bound repeat",
                segment(DECLARATION, 147, "十五に戻って大丈夫ですか?"),
                true,
            ),
        ] {
            let observations = [
                segment(ORIGINAL, 30, script[0].text),
                segment(BEFORE, 120, script[2].text),
                declaration,
                segment(REPEAT, 146, script[0].text),
                segment(AFTER, 150, script[3].text),
            ];
            let mut bindings = vec![(ORIGINAL, "L0"), (BEFORE, "L2")];
            if bound {
                bindings.push((REPEAT, "L0"));
            }
            bindings.push((AFTER, "L3"));
            let kept = kept_repeats(&script, &observations, &alignment(&bindings));
            assert!(keeps_repeat(&kept), "{case}: {kept:?}");
        }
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
            segment(ORIGINAL, 10, script[0].text),
            segment(5, 20, script[1].text),
            segment(6, 30, script[2].text),
            segment(REPEAT, 40, script[0].text),
            segment(7, 50, script[1].text),
            segment(AFTER, 60, script[3].text),
        ];
        let adapter = alignment(&[(ORIGINAL, "L0"), (5, "L1"), (6, "L2"), (AFTER, "L3")]);
        let kept = kept_repeats(&script, &observations, &adapter);
        assert!(keeps_repeat(&kept));
    }

    #[test]
    fn split_take_reread_drops_the_next_line_absorbed_by_the_repeat() {
        let script = script(&[
            "前の台詞です",
            "このまま資料を渡しちゃいます、どうぞ",
            "次の台詞です",
        ]);
        let observations = vec![
            segment(0, 10, script[0].text),
            segment(1, 20, "このまま"),
            segment(2, 22, "資料を渡しちゃいます"),
            segment(3, 24, "どうぞ"),
            segment(4, 30, "このまま資料を渡しちゃいます"),
            segment(5, 32, "どうぞ"),
            segment(6, 34, script[2].text),
        ];
        let main = [(0, "L0"), (1, "L1"), (2, "L1"), (3, "L1"), (6, "L2")];
        let occurrences = vec![vec![1, 2, 3], vec![4, 5, 6]];
        let adapter = aligned(
            &main,
            vec![RepeatedScriptMatch {
                script_node_id: "L1".into(),
                occurrences,
            }],
        );
        let kept = kept_repeats(&script, &observations, &adapter);
        let group = kept
            .iter()
            .find(|g| g.script_node_id == "L1")
            .expect("the re-read stays a retake");
        assert_eq!(group.occurrences, vec![vec![1, 2, 3], vec![4, 5]]);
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
            segment(0, 10, "とんとんとんとん…"),
            segment(1, 20, "とんとんとん…"),
            segment(2, 22, "とーんとん…"),
            segment(3, 24, "とーんとん…"),
            segment(4, 26, "とんとん…"),
            segment(5, 28, "とんとん…"),
            segment(6, 30, "とーんとん…"),
            segment(7, 32, "とーんとん…"),
            segment(8, 34, "とーんとん…"),
        ];
        let main = [
            (0, "L0"),
            (1, "L1"),
            (2, "L2"),
            (3, "L2"),
            (4, "L3"),
            (5, "L3"),
            (6, "L4"),
            (7, "L4"),
        ];
        let windows = vec![vec![0], vec![1, 2], vec![3, 4], vec![5, 6], vec![7, 8]];
        let adapter = aligned(
            &main,
            script
                .iter()
                .map(|line| RepeatedScriptMatch {
                    script_node_id: line.node_id.clone(),
                    occurrences: windows.clone(),
                })
                .collect(),
        );
        let kept = kept_repeats(&script, &observations, &adapter);
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn unrelated_earlier_retake_declaration_does_not_enable_distant_repeat() {
        let texts = numbered_script("……ああ、これ。");
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment(ORIGINAL, 10, "ああ、これ"),
            segment(8, 15, "ああ、これ"),
            segment(5, 60, script[4].text),
            segment(DECLARATION, 70, "もう一回"),
            segment(6, 80, script[5].text),
            segment(BEFORE, 890, script[17].text),
            segment(7, 893, "ああ、これ"),
            segment(AFTER, 900, script[18].text),
        ];
        let adapter = aligned(
            &[
                (ORIGINAL, "L0"),
                (5, "L4"),
                (6, "L5"),
                (BEFORE, "L17"),
                (AFTER, "L18"),
            ],
            vec![RepeatedScriptMatch {
                script_node_id: "L0".into(),
                occurrences: vec![vec![ORIGINAL], vec![8], vec![7]],
            }],
        );
        let kept = kept_repeats(&script, &observations, &adapter);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].occurrences, vec![vec![ORIGINAL], vec![8]]);
    }

    #[test]
    fn immediate_retake_declaration_does_not_bind_distant_short_utterance() {
        for (line_text, repeat_text) in [("ふぅ……。", "ふぅ…"), ("……ああ、これ。", "あれ…これ…")]
        {
            let texts = numbered_script(line_text);
            let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
            let observations = vec![
                segment(ORIGINAL, 30, repeat_text),
                segment(BEFORE, 880, script[17].text),
                segment(DECLARATION, 890, "もう一回"),
                segment(REPEAT, 895, repeat_text),
                segment(AFTER, 900, script[18].text),
            ];
            let adapter = alignment(&[(ORIGINAL, "L0"), (BEFORE, "L17"), (AFTER, "L18")]);
            let kept = kept_repeats(&script, &observations, &adapter);
            assert!(kept.is_empty(), "{line_text}: {kept:?}");
        }
    }

    #[test]
    fn immediate_retake_declaration_still_allows_far_lexical_return() {
        let texts = numbered_script("同じ台詞をもう一度読みます");
        let script = script(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let observations = vec![
            segment(ORIGINAL, 30, script[0].text),
            segment(BEFORE, 880, script[17].text),
            segment(DECLARATION, 890, "もう一回"),
            segment(REPEAT, 895, script[0].text),
            segment(AFTER, 900, script[18].text),
        ];
        let adapter = alignment(&[(ORIGINAL, "L0"), (BEFORE, "L17"), (AFTER, "L18")]);
        let kept = kept_repeats(&script, &observations, &adapter);
        assert!(keeps_repeat(&kept));
    }
}
