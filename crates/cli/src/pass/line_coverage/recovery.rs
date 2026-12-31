use std::collections::BTreeMap;
use std::io;

use otohane_io::work::PreparedTrack;
use otohane_perception::dialogue::kana::reading_kana;
use otohane_perception::observation::check_line_reading;
use otohane_perception::observation::dialogue::{DialogueRead, MarkerRecoveryKind};
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{ObservationState, ObservationValue};

use super::ctc::ctc_reading_usable;
use super::reading::{clause_spans, spoken_clause};
use super::{MarkerRecoveryCoverage, Row, Status, Take};
use crate::pass::dialogue::{RecordedDialogue, RecordedWord};
use crate::pass::source_frames;
use crate::util::invalid;

fn kana_token_boundary(text: &str, word: &RecordedWord, offset: usize) -> Option<usize> {
    let surface: String = text
        .chars()
        .skip(word.start)
        .take(word.end - word.start)
        .collect();
    let kana = reading_kana(&surface)?;
    if kana != reading_kana(&word.pronunciation)? || surface.chars().count() != kana.chars().count()
    {
        return None;
    }
    let starts: Vec<_> = kana
        .chars()
        .enumerate()
        .filter_map(|(i, c)| (!"ゃゅょぁぃぅぇぉゎ".contains(c)).then_some(i))
        .collect();
    let mora = starts.iter().position(|i| *i == offset - word.start)?;
    let endings: Vec<_> = word
        .phones
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            matches!(
                p.as_str(),
                "a" | "i" | "u" | "e" | "o" | "A" | "I" | "U" | "E" | "O" | "N" | "cl"
            )
            .then_some(i + 1)
        })
        .collect();
    if endings.len() != starts.len() || endings.last() != Some(&word.phones.len()) {
        return None;
    }
    mora.checked_sub(1)
        .and_then(|previous| endings.get(previous).copied())
}

pub(super) fn cue_candidates(
    track: &PreparedTrack,
    rows: &[Row],
    local: Option<&RecordedDialogue>,
) -> io::Result<BTreeMap<String, Vec<i64>>> {
    let mut result = BTreeMap::new();
    for (utterance, cue, offset) in track.script.inline_cues() {
        let id = format!("{utterance}:cue:{cue}");
        let frames = result.entry(id.clone()).or_insert_with(Vec::new);
        let Some(local) = local else {
            continue;
        };
        let Some(row) = rows.iter().find(|r| r.line.line_id == utterance) else {
            continue;
        };
        let text = &row.line.expected_text;
        if !clause_spans(text).into_iter().any(|span @ (a, b)| {
            a <= offset && offset < b && spoken_clause(text, span, &track.project)
        }) {
            continue;
        }
        let Some(words) = local.line_words.get(&row.line.line_id) else {
            continue;
        };
        let mut matching = words
            .iter()
            .enumerate()
            .filter(|(_, w)| w.start <= offset && offset < w.end);
        let Some((index, word)) = matching.next() else {
            continue;
        };
        if matching.next().is_some() || word.phones.is_empty() {
            continue;
        }
        let labels: Vec<_> = words
            .iter()
            .flat_map(|w| w.phones.iter().map(String::as_str))
            .collect();
        let within = if word.start == offset {
            0
        } else {
            let Some(index) = kana_token_boundary(text, word, offset) else {
                continue;
            };
            index
        };
        let token_index = words[..index].iter().map(|w| w.phones.len()).sum::<usize>() + within;
        let ObservationState::Observed(ObservationValue::CtcEmissions(emissions)) =
            local.emissions.state()
        else {
            continue;
        };
        for take in row.takes.iter().filter(|t| t.status == Status::Covered) {
            let Some([a, b]) = take.source_frames else {
                continue;
            };
            let window =
                SourceRange::from_values(track.snapshot.bundle().clock(), a, b).map_err(invalid)?;
            if !ctc_reading_usable(&local.emissions, emissions, window, &labels) {
                continue;
            }
            let aligned = check_line_reading(
                &track.snapshot,
                &local.emissions,
                format!("cue-{id}-{a}"),
                window,
                &labels,
            )
            .map_err(invalid)?;
            if aligned.matched.is_some() {
                if let ObservationState::Observed(ObservationValue::CtcAlignment(value)) =
                    aligned.alignment.state()
                {
                    if let Some(token) = value
                        .tokens
                        .iter()
                        .filter(|t| t.label != "*")
                        .nth(token_index)
                    {
                        if token.log_probability.exp()
                            >= otohane_plan::observation::LINE_READING_MIN_CTC_SCORE
                        {
                            frames.push(token.range.start().value());
                        }
                    }
                }
            }
        }
        frames.sort_unstable();
        frames.dedup();
    }
    Ok(result)
}

pub(super) fn apply_marker_recoveries(
    rows: &mut [Row],
    refined: &[DialogueRead],
    expected: &BTreeMap<&str, Option<String>>,
) {
    for read in refined {
        let Some(recovery) = &read.marker_recovery else {
            continue;
        };
        let Some(row) = rows
            .iter_mut()
            .find(|row| row.line.line_id == read.dialogue_id)
        else {
            continue;
        };
        let evidence = MarkerRecoveryCoverage {
            kind: match recovery.kind {
                MarkerRecoveryKind::Prefix => "prefix".into(),
                MarkerRecoveryKind::EntireReading => "entire_reading".into(),
            },
            emission_id: recovery.emission_id.clone(),
            alignment_id: recovery.alignment_id.clone(),
            marker_frame: recovery.marker_frame,
            lexical_source_frames: source_frames(recovery.recovered_lexical),
            missing_source_frames: source_frames(recovery.missing_lexical),
            original_asr_source_frames: recovery.original_coarse.map(source_frames),
            mean_probability_x10000: recovery.mean_probability_x10000,
            missing_mean_probability_x10000: recovery.missing_mean_probability_x10000,
            supported_tokens: recovery.supported_tokens,
            total_tokens: recovery.total_tokens,
        };
        let original = recovery
            .original_coarse
            .map(source_frames)
            .unwrap_or_else(|| source_frames(read.coarse));
        let take = row.takes.iter_mut().find(|take| {
            take.asr_indices == read.segments
                && take
                    .source_frames
                    .is_some_and(|frames| frames[0] <= original[1] && original[0] <= frames[1])
        });
        if let Some(take) = take {
            take.asr_status = Some(take.status);
            if !matches!(take.status, Status::Covered | Status::Mismatch) {
                take.status = Status::Uncertain;
            }
            take.marker_recovery = Some(evidence);
        } else {
            row.takes.push(Take {
                asr_indices: read.segments.clone(),
                source_frames: Some(source_frames(recovery.recovered_lexical)),
                observed_text: String::new(),
                expected_kana: expected.get(row.line.line_id.as_str()).cloned().flatten(),
                observed_kana: None,
                status: Status::Uncertain,
                difference: None,
                marker_recovery: Some(evidence),
                asr_status: None,
            });
        }
        row.status = if row.takes.iter().any(|take| take.status == Status::Covered) {
            Status::Covered
        } else if row.takes.iter().any(|take| take.status == Status::Mismatch) {
            Status::Mismatch
        } else {
            Status::Uncertain
        };
        if row.status == Status::Uncertain {
            row.reason = "marker_ctc_recovered".into();
        }
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::pass::line_coverage::Document;
    use otohane_perception::observation::dialogue::{
        DialogueRead, MarkerRecoveryEvidence, MarkerRecoveryKind,
    };
    use otohane_plan::time::{Clock, SampleRate, Source};
    use serde_json::json;

    fn evidence(
        kind: MarkerRecoveryKind,
        segments: Vec<usize>,
    ) -> (DialogueRead, MarkerRecoveryEvidence) {
        let clock = Clock::<Source>::new(7, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let lexical = range(336_000, 504_000);
        let original = range(408_000, 504_000);
        let proof = MarkerRecoveryEvidence {
            kind,
            marker_frame: 432_000,
            marker_channel: 0,
            search_window: lexical,
            recovered_lexical: lexical,
            missing_lexical: range(336_000, 408_000),
            original_coarse: (!segments.is_empty()).then_some(original),
            original_asr_indices: segments.clone(),
            emission_id: "ctc-emissions".into(),
            alignment_id: "marker-ctc-L2-432000-278400".into(),
            total_tokens: 12,
            supported_tokens: 12,
            mean_probability_x10000: 9_000,
            missing_total_tokens: 6,
            missing_supported_tokens: 6,
            missing_mean_probability_x10000: 9_000,
        };
        let coarse = if segments.is_empty() {
            lexical
        } else {
            original
        };
        let read = DialogueRead::ctc_recovered(
            "L2".into(),
            segments,
            coarse,
            lexical,
            range(324_000, 513_600),
            Some(2),
            proof.clone(),
        );
        (read, proof)
    }

    fn row(status: Status, segments: Vec<usize>) -> Row {
        let mut row = Row::new(2, "L2", "dialogue", "押しても無駄です", 1);
        row.status = status;
        row.reason = "partial_take".into();
        row.takes.push(Take {
            asr_indices: segments,
            source_frames: Some([408_000, 504_000]),
            observed_text: "も無駄です".into(),
            expected_kana: None,
            observed_kana: Some("もむだです".into()),
            status,
            difference: None,
            marker_recovery: None,
            asr_status: None,
        });
        row
    }

    #[test]
    fn marker_recovery_preserves_the_original_asr_verdict() {
        for (before, after) in [
            (Status::Partial, Status::Uncertain),
            (Status::Mismatch, Status::Mismatch),
            (Status::Covered, Status::Covered),
        ] {
            let (read, proof) = evidence(MarkerRecoveryKind::Prefix, vec![2]);
            let mut rows = [row(before, vec![2])];
            apply_marker_recoveries(&mut rows, &[read], &BTreeMap::new());
            let take = &rows[0].takes[0];
            assert_eq!(
                (rows[0].status, take.status, take.asr_status),
                (after, after, Some(before))
            );
            assert_eq!(take.observed_text, "も無駄です");
            assert_eq!(
                take.marker_recovery.as_ref().unwrap().alignment_id,
                proof.alignment_id
            );
            if after == Status::Uncertain {
                assert_eq!(rows[0].reason, "marker_ctc_recovered");
            }
        }
    }

    #[test]
    fn ctc_only_reading_adds_a_take_without_fabricated_asr() {
        let (read, _) = evidence(MarkerRecoveryKind::EntireReading, Vec::new());
        let mut rows = [row(Status::Uncertain, vec![0])];
        apply_marker_recoveries(&mut rows, &[read], &BTreeMap::new());
        assert_eq!(rows[0].takes.len(), 2);
        let recovered = &rows[0].takes[1];
        assert!(recovered.asr_indices.is_empty());
        assert!(recovered.observed_text.is_empty());
        assert_eq!(recovered.status, Status::Uncertain);
        assert!(recovered.marker_recovery.is_some());
    }

    #[test]
    fn a_wholly_dropped_line_gets_its_script_reading_on_the_recovered_take() {
        let (read, _) = evidence(MarkerRecoveryKind::EntireReading, Vec::new());
        let mut empty = row(Status::Uncertain, Vec::new());
        empty.takes.clear();
        empty.reason = "no_unique_asr_binding".into();
        let mut rows = [empty];
        let expected = BTreeMap::from([("L2", Some("おしてもむだです".to_owned()))]);
        apply_marker_recoveries(&mut rows, &[read], &expected);
        assert_eq!(rows[0].takes.len(), 1);
        let take = &rows[0].takes[0];
        assert_eq!(take.expected_kana.as_deref(), Some("おしてもむだです"));
        assert!(take.observed_kana.is_none() && take.observed_text.is_empty());
        assert_eq!(take.status, Status::Uncertain);
        assert_eq!(rows[0].reason, "marker_ctc_recovered");
    }

    #[test]
    fn legacy_line_coverage_without_recovery_fields_still_deserializes() {
        let legacy = json!({
            "schema": "otohane.line-coverage.v1",
            "snapshot_sha256": "a",
            "script_sha256": "b",
            "source_sha256": "c",
            "sample_rate": 48_000,
            "rows": [{
                "line_number": 1,
                "line_id": "L1",
                "kind": "dialogue",
                "expected_text": "台詞",
                "text_occurrence": 1,
                "status": "covered",
                "reason": "matching_take",
                "takes": [{
                    "asr_indices": [0],
                    "source_frames": [0, 100],
                    "observed_text": "台詞",
                    "expected_kana": "だいせりふ",
                    "observed_kana": "だいせりふ",
                    "status": "covered",
                    "difference": null
                }],
                "adopted_source_frames": null,
                "final_voice": "cue",
                "observations": [],
                "ctc": null
            }]
        });
        let document: Document = serde_json::from_value(legacy).unwrap();
        assert!(document.rows[0].takes[0].marker_recovery.is_none());
        assert!(document.rows[0].takes[0].asr_status.is_none());
    }
}
