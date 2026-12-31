use crate::util::InvalidResultExt;
use otohane_foundation::config::ProjectConfig;
use std::{collections::BTreeMap, io};

use otohane_io::{
    analysis::AnalysisArtifact,
    script::{LineKind, Script},
};
use otohane_perception::dialogue::{
    kana::kana_axes,
    retake::{
        fold_markers, fold_text, is_lexical, is_speechlike, retake_markers, strip_stage_notes,
    },
};
use otohane_plan::{
    decisions::ResolvedSpan,
    measurement::{MeasurementResult, MeasurementTarget},
    timeline::TimelineIr,
};
use otohane_render::cutcheck::script_review::{self, Input, Line, ScriptReview, Utterance};

use super::digest;

pub(super) fn measure(
    script: &Script,
    analysis: &AnalysisArtifact,
    ir: &TimelineIr,
    target: &MeasurementTarget,
    resolved: &[ResolvedSpan],
    project_config: &ProjectConfig,
) -> io::Result<MeasurementResult<Vec<ScriptReview>>> {
    let markers = retake_markers(project_config);
    let mut conditions = BTreeMap::from([
        (
            "source_analysis_sha256".into(),
            analysis.analysis_id.to_hex(),
        ),
        (
            "retake_markers_sha256".into(),
            digest(&serde_json::to_vec(&markers).or_invalid()?)?.to_hex(),
        ),
    ]);
    let Some(segments) = analysis.source_asr.as_deref() else {
        return script_review::measurement(target, ir, conditions, None, resolved).or_invalid();
    };
    let markers = fold_markers(markers.iter().map(String::as_str))
        .into_iter()
        .map(|(_, text)| text.chars().collect())
        .collect::<Vec<_>>();
    let dialogue: Vec<_> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line, text.as_str())),
            _ => None,
        })
        .collect();
    let texts = dialogue
        .iter()
        .map(|(_, text)| *text)
        .chain(segments.iter().map(|segment| segment.text.as_str()))
        .collect::<Vec<_>>();
    let readings = otohane_render::build_timing::measure(
        otohane_render::build_timing::TimingStage::JapaneseKana,
        || otohane_render::readings::hiragana(&texts),
    )?;
    conditions.insert(
        "normalization".into(),
        otohane_render::readings::VERSION.into(),
    );
    conditions.insert(
        "source_readings_sha256".into(),
        digest(&serde_json::to_vec(&readings).or_invalid()?)?.to_hex(),
    );
    let reading = |index: usize| kana_axes(&readings[index]).pronunciation.chars().collect();
    let ids: BTreeMap<_, _> = dialogue
        .iter()
        .enumerate()
        .map(|(index, (line, _))| (line.id.as_str(), index))
        .collect();
    let lines: Vec<_> = dialogue
        .iter()
        .enumerate()
        .map(|(index, (line, text))| Line {
            id: &line.id,
            text,
            kana: reading(index),
        })
        .collect();
    let utterances: Vec<_> = segments
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            let stripped = strip_stage_notes(&segment.text);
            Utterance {
                id: &segment.id,
                text: &segment.text,
                start: segment.range.start().value(),
                end: segment.range.end().value(),
                line: segment
                    .dialogue_id
                    .as_deref()
                    .and_then(|id| ids.get(id).copied()),
                kana: reading(lines.len() + index),
                lexical: is_lexical(&stripped, project_config),
                speechlike: is_speechlike(&stripped, project_config),
                folded_cue: fold_text(&segment.text.replace(['っ', 'ッ'], ""))
                    .chars()
                    .collect(),
            }
        })
        .collect();
    script_review::measurement(
        target,
        ir,
        conditions,
        Some(Input {
            lines: &lines,
            utterances: &utterances,
            markers: &markers,
        }),
        resolved,
    )
    .or_invalid()
}

#[cfg(test)]
mod tests {
    use super::measure;
    use crate::pass::test_support::{edit_with_cues, hash, voice_plan, DialogueFixture};
    use otohane_plan::{
        edit_v3::{plan_voice_v3, DropReasonV3},
        gap_discovery::GapReasonKind,
        measurement::{MeasurementState, MeasurementTarget, RenderScope},
        observation::AsrPositionEvidence::{ProviderVerified as V, Unverified as U},
    };
    use std::collections::BTreeSet;

    #[test]
    fn analyze_unbound_candidates_eliminate_all_script_unbound_findings() {
        const FRAMES: i64 = 600_000;
        let segment_specs = [
            (0, 48_000, V, "あしたはいいてんきですね"),
            (60_000, 80_000, U, "リテク…"),
            (100_000, 120_000, U, "いてく…"),
            (140_000, 188_000, U, "あしたはいいてんきですね"),
            (220_000, 290_000, U, "読み方なんでしたっけ…"),
            (310_000, 325_000, U, "はぁ…"),
            (340_000, 375_000, U, "かたかたかたかた"),
            (540_000, FRAMES, V, "それではまたあいましょう"),
        ];
        let active: Vec<_> = segment_specs.iter().map(|&(a, b, _, _)| (a, b)).collect();
        let input = DialogueFixture::new(
            FRAMES,
            &[segment_specs[0].3, segment_specs[7].3],
            &segment_specs,
            &active,
            &["-", "a", "*"],
            |_| 0,
            None,
            &[("L1", &[0]), ("L2", &[7])],
        );
        let refined = input.refine();
        let unbound_candidates: BTreeSet<_> = refined
            .gaps
            .reasons
            .iter()
            .flat_map(|reason| &reason.candidates)
            .filter(|candidate| candidate.kind == GapReasonKind::UnboundSpeech)
            .map(|candidate| candidate.candidate_id.clone())
            .collect();
        assert_eq!(unbound_candidates.len(), 4, "{unbound_candidates:?}");
        assert!(
            unbound_candidates
                .iter()
                .all(|id| id.starts_with("gap-unbound-")),
            "{unbound_candidates:?}"
        );

        let artifact = input.artifact(refined);
        let track = &input.track;
        let snapshot = &track.snapshot;
        let run_measure = |delete_unbound: bool| {
            let mut drops: Vec<_> = artifact
                .input
                .candidates
                .iter()
                .filter(|candidate| delete_unbound && unbound_candidates.contains(&candidate.id))
                .map(|candidate| (candidate.start, candidate.end))
                .collect();
            drops.sort_unstable();
            let mut parts = Vec::new();
            let mut cursor = 0;
            for (start, end) in drops {
                if cursor < start {
                    parts.push((cursor, start, None, None));
                }
                parts.push((start, end, Some(DropReasonV3::Noise), None));
                cursor = end;
            }
            if cursor < FRAMES {
                parts.push((cursor, FRAMES, None, None));
            }
            let ready = edit_with_cues(snapshot, &parts, &[]);
            let ir =
                plan_voice_v3(snapshot, &ready, voice_plan(snapshot.bundle().clock())).unwrap();
            let hash = hash('f');
            let target =
                MeasurementTarget::rendered(snapshot, &ir, hash, hash, RenderScope::Voice).unwrap();
            measure(
                &track.script,
                &artifact,
                &ir,
                &target,
                &crate::pass::edit::ledger_spans(ready.ledger()).unwrap(),
                &Default::default(),
            )
            .unwrap()
        };

        for (delete, expected) in [
            (false, &["リテク…", "いてく…", "読み方なんでしたっけ…"][..]),
            (true, &[]),
        ] {
            let result = run_measure(delete);
            let MeasurementState::Measured(reviews) = result.state() else {
                panic!("expected measured script review")
            };
            let unbound: Vec<_> = reviews
                .iter()
                .filter(|r| r.kind == otohane_render::cutcheck::script_review::ReviewKind::Unbound)
                .flat_map(|r| r.utterances.iter().map(|u| u.text.as_str()))
                .collect();
            assert_eq!(unbound, expected);
            if delete {
                assert!(result
                    .findings()
                    .iter()
                    .all(|f| !f.id().as_str().starts_with("script_unbound")));
            }
        }
    }
}
