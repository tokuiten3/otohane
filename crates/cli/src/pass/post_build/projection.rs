use std::collections::BTreeSet;

use otohane_plan::timeline::TimelineIr;

use super::{Finding, InspectionRow, ProjectedSpan, Recommendation, RowVoice, TakeProjection};
use crate::pass::line_coverage;
use crate::pass::line_coverage::{
    Reason, Row as CoverageRow, SpokenKind, Status as CoverageStatus,
};

struct VoiceClips(crate::util::IntervalIndex<(usize, i64)>);

impl VoiceClips {
    fn new(ir: &TimelineIr) -> Self {
        Self(crate::util::IntervalIndex::new(
            ir.items().iter().enumerate().filter_map(|(item, request)| {
                let clip = request.voice()?;
                Some((
                    crate::pass::source_frames(clip.source()),
                    (item, clip.program().start().value()),
                ))
            }),
        ))
    }

    fn project(&self, [start, end]: [i64; 2]) -> Vec<ProjectedSpan> {
        let mut hits = Vec::new();
        for &([a, b], (item, p)) in self.0.overlapping([start, end]) {
            let (lo, hi) = (a.max(start), b.min(end));
            if lo < hi {
                hits.push((
                    item,
                    ProjectedSpan {
                        source_frames: [lo, hi],
                        voice_frames: [p + (lo - a), p + (hi - a)],
                    },
                ));
            }
        }
        hits.sort_unstable_by_key(|(item, _)| *item);
        hits.into_iter().map(|(_, span)| span).collect()
    }
}

fn fully_adopted([start, end]: [i64; 2], spans: &[ProjectedSpan]) -> bool {
    spans
        .first()
        .zip(spans.last())
        .is_some_and(|(first, last)| {
            first.source_frames[0] == start
                && last.source_frames[1] == end
                && spans.windows(2).all(|w| {
                    w[0].source_frames[1] == w[1].source_frames[0]
                        && w[0].voice_frames[1] == w[1].voice_frames[0]
                })
        })
}

struct Mapping {
    editing_line_number: Option<usize>,
    editing_line_id: Option<String>,
}

fn archive_mappings(document: &line_coverage::Document) -> Vec<Mapping> {
    document
        .rows
        .iter()
        .map(|row| Mapping {
            editing_line_number: Some(row.line.line_number),
            editing_line_id: Some(row.line.line_id.clone()),
        })
        .collect()
}

fn line_finding(
    row: &InspectionRow,
    status: RowVoice,
    reason: &str,
    recommendation: Recommendation,
    alternatives: &[&str],
) -> Finding {
    Finding::Line {
        recording_line_number: row.recording_line_number,
        editing_line_number: row.editing_line_number,
        line_id: row.editing_line_id.clone(),
        status,
        reason: reason.to_owned(),
        recommendation,
        alternatives: alternatives
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
    }
}

type RowFinding = (
    RowVoice,
    &'static str,
    Recommendation,
    &'static [&'static str],
);

fn row_verdict(
    coverage: &CoverageRow,
    projections: &[Vec<ProjectedSpan>],
    trusted: bool,
) -> (RowVoice, Option<RowFinding>) {
    if !trusted {
        return (RowVoice::Unmeasured, None);
    }
    let finding = |status, reason, action, alternatives: &'static [&'static str]| {
        (status, Some((status, reason, action, alternatives)))
    };
    let mut adopted_matching = BTreeSet::new();
    let mut adopted_verified = BTreeSet::new();
    let mut matching = false;
    let mut matching_projected = false;
    let mut wrong_adopted = None;
    for (index, take) in coverage.takes.iter().enumerate() {
        let Some(range) = take.source_frames else {
            continue;
        };
        let spans = projections
            .get(index)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if take.status == CoverageStatus::Covered {
            matching = true;
            matching_projected |= !spans.is_empty();
        }
        if fully_adopted(range, spans) {
            match take.status {
                CoverageStatus::Covered => {
                    adopted_matching.insert(range);
                }
                CoverageStatus::Mismatch => wrong_adopted = Some(RowVoice::Mismatch),
                CoverageStatus::Partial => {
                    wrong_adopted.get_or_insert(RowVoice::Partial);
                }
                _ => continue,
            }
            adopted_verified.insert(range);
        }
    }
    if adopted_matching.len() == 1 && adopted_verified.len() == 1 {
        return (RowVoice::Covered, None);
    }
    if !adopted_matching.is_empty() {
        return finding(
            RowVoice::Uncertain,
            "multiple_adopted_takes",
            Recommendation::EditorFix,
            &[],
        );
    }
    if matching {
        let status = if matching_projected {
            RowVoice::Partial
        } else if wrong_adopted.is_some() {
            RowVoice::Mismatch
        } else {
            RowVoice::Missing
        };
        return finding(
            status,
            "matching_take_not_adopted",
            Recommendation::EditorFix,
            &["take_replacement", "move_before", "recut"],
        );
    }
    if coverage
        .takes
        .iter()
        .all(|take| take.status != CoverageStatus::Covered)
    {
        if let Some(status) = wrong_adopted {
            return finding(
                status,
                "unmatched_take_kept",
                Recommendation::ProducerReview,
                &[],
            );
        }
        if coverage.status == CoverageStatus::Missing
            && coverage.reason == Reason::AsrUnboundCtcNoMatch
            && coverage
                .ctc
                .as_ref()
                .is_some_and(|ctc| ctc.matched_source_frames.is_none())
        {
            return finding(
                RowVoice::Missing,
                "asr_unbound_ctc_no_match",
                Recommendation::Rerecord,
                &[],
            );
        }
    }
    let (recommendation, reason) = match (coverage.line.kind, coverage.reason) {
        (SpokenKind::Performance, _)
        | (
            SpokenKind::Dialogue,
            Reason::PerformedUnmeasured
            | Reason::PerformanceUnmeasured
            | Reason::ReadingUnavailable
            | Reason::CtcReadingFound,
        ) => (Recommendation::ProducerReview, "performance_or_reading"),
        (
            SpokenKind::Dialogue,
            Reason::NoUniqueAsrBinding
            | Reason::AmbiguousBinding
            | Reason::PositionUnverified
            | Reason::AsrWindowInconclusive
            | Reason::CtcReadingTooLong
            | Reason::CtcReadingTooShort
            | Reason::CtcReadingLengthUnavailable,
        ) => (Recommendation::Unknown, "no_unique_usable_binding"),
        (
            SpokenKind::Dialogue,
            Reason::MatchingTake
            | Reason::PartialTake
            | Reason::MisreadTake
            | Reason::MarkerCtcRecovered
            | Reason::AsrUnboundCtcNoMatch,
        ) => (Recommendation::ProducerReview, "insufficient_evidence"),
    };
    (
        RowVoice::Uncertain,
        Some((RowVoice::Uncertain, reason, recommendation, &[])),
    )
}

fn adopted_program(row: &InspectionRow) -> Option<[i64; 2]> {
    let take = row.takes.iter().find(|take| {
        take.take.status == CoverageStatus::Covered
            && take
                .take
                .source_frames
                .is_some_and(|range| fully_adopted(range, &take.projections))
    })?;
    let first = take.projections.first()?;
    let last = take.projections.last()?;
    Some([first.voice_frames[0], last.voice_frames[1]])
}

fn order_findings(rows: &[InspectionRow]) -> Vec<Finding> {
    let covered: Vec<&InspectionRow> = rows
        .iter()
        .filter(|row| row.final_voice == RowVoice::Covered)
        .collect();
    let mut findings = Vec::new();
    for pair in covered.windows(2) {
        let (left, right) = (pair[0], pair[1]);
        let (Some(a), Some(b)) = (adopted_program(left), adopted_program(right)) else {
            continue;
        };
        if a[0] > b[0] && b[1] <= a[0] {
            for row in [left, right] {
                findings.push(line_finding(
                    row,
                    row.final_voice,
                    "line_out_of_order",
                    Recommendation::EditorFix,
                    &["move_before"],
                ));
            }
        }
    }
    findings
}

pub(super) fn build_rows(
    document: &line_coverage::Document,
    ir: Option<&TimelineIr>,
    trusted: bool,
) -> (Vec<InspectionRow>, Vec<Finding>) {
    let mappings = archive_mappings(document);
    let mut rows: Vec<InspectionRow> = Vec::with_capacity(document.rows.len());
    let mut findings = Vec::new();
    let voice = ir.map(VoiceClips::new);
    for (coverage, mapping) in document.rows.iter().zip(mappings) {
        let projections: Vec<Vec<ProjectedSpan>> = coverage
            .takes
            .iter()
            .map(|take| {
                voice
                    .as_ref()
                    .zip(take.source_frames)
                    .map(|(voice, range)| voice.project(range))
                    .unwrap_or_default()
            })
            .collect();
        let (status, verdict) = row_verdict(coverage, &projections, trusted && ir.is_some());
        let takes = coverage
            .takes
            .iter()
            .zip(projections)
            .map(|(take, projections)| TakeProjection {
                projections,
                take: take.clone(),
            })
            .collect();
        let row = InspectionRow {
            recording_line_number: None,
            editing_line_number: mapping.editing_line_number,
            editing_line_id: mapping.editing_line_id,
            line: coverage.line.clone(),
            status: coverage.status,
            reason: coverage.reason,
            takes,
            adopted_source_frames: coverage.adopted_source_frames,
            final_voice: status,
            observations: coverage.observations.clone(),
            ctc: coverage.ctc.clone(),
        };
        if let Some((status, reason, recommendation, alternatives)) = verdict {
            findings.push(line_finding(
                &row,
                status,
                reason,
                recommendation,
                alternatives,
            ));
        }
        rows.push(row);
    }
    if ir.is_some() && trusted {
        findings.extend(order_findings(&rows));
    }
    (rows, findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage_row(line: usize, text: &str) -> CoverageRow {
        let mut row = CoverageRow::new(line, &format!("L{line}"), SpokenKind::Dialogue, text, 1);
        row.status = CoverageStatus::Covered;
        row.reason = Reason::MatchingTake;
        row
    }

    fn take(range: [i64; 2], status: CoverageStatus) -> line_coverage::Take {
        line_coverage::Take {
            asr_indices: vec![0],
            source_frames: Some(range),
            observed_text: "観測".into(),
            expected_kana: None,
            observed_kana: None,
            status,
            difference: None,
            marker_recovery: None,
            asr_status: None,
        }
    }

    fn span(source: [i64; 2], voice: [i64; 2]) -> ProjectedSpan {
        ProjectedSpan {
            source_frames: source,
            voice_frames: voice,
        }
    }

    #[test]
    fn regression_performed_dialogue_needs_performance_review() {
        let row = CoverageRow::new(1, "L1", SpokenKind::Dialogue, "ふふふ", 1);
        let (_, reason, recommendation, _) = row_verdict(&row, &[], true).1.unwrap();
        assert_eq!(reason, "performance_or_reading");
        assert_eq!(recommendation, Recommendation::ProducerReview);
    }

    #[test]
    fn source_present_but_dropped_by_final_ir_is_editor_fix() {
        let mut row = coverage_row(1, "収録済み");
        row.takes = vec![take([100, 200], CoverageStatus::Covered)];
        let (status, verdict) = row_verdict(&row, &[vec![]], true);
        assert_eq!(status, RowVoice::Missing);
        let (_, reason, recommendation, alternatives) = verdict.unwrap();
        assert_eq!(reason, "matching_take_not_adopted");
        assert_eq!(recommendation, Recommendation::EditorFix);
        assert_eq!(
            alternatives,
            &["take_replacement", "move_before", "recut"],
            "edit-loss alternatives must not collapse into a rerecord"
        );
        assert_ne!(recommendation, Recommendation::Rerecord);

        let partial = row_verdict(&row, &[vec![span([100, 150], [0, 50])]], true);
        assert_eq!(partial.0, RowVoice::Partial);
        assert_eq!(partial.1.unwrap().2, Recommendation::EditorFix);

        let adopted = row_verdict(&row, &[vec![span([100, 200], [0, 100])]], true);
        assert_eq!(adopted, (RowVoice::Covered, None));
    }

    #[test]
    fn retained_wrong_take_is_mismatch_with_editor_fix() {
        let mut row = coverage_row(1, "収録済み");
        row.takes = vec![
            take([0, 50], CoverageStatus::Mismatch),
            take([100, 200], CoverageStatus::Covered),
        ];
        let projections = vec![vec![span([0, 50], [0, 50])], vec![]];
        let (status, verdict) = row_verdict(&row, &projections, true);
        assert_eq!(status, RowVoice::Mismatch);
        let (_, reason, recommendation, _) = verdict.unwrap();
        assert_eq!(reason, "matching_take_not_adopted");
        assert_eq!(recommendation, Recommendation::EditorFix);
    }

    fn missing_reading(row: &mut CoverageRow, matched: Option<[i64; 2]>) {
        row.status = CoverageStatus::Missing;
        row.reason = Reason::AsrUnboundCtcNoMatch;
        row.ctc = Some(line_coverage::CtcEvidence {
            emission_id: "ctc".into(),
            window_source_frames: [0, 100],
            matched_source_frames: matched,
            rejected_source_frames: None,
            mean_probability: None,
            supported_tokens: None,
            total_tokens: None,
        });
    }

    #[test]
    fn rerecord_requires_raw_missing_evidence_not_edit_loss() {
        let mut row = coverage_row(1, "未収録");
        missing_reading(&mut row, None);
        let (status, verdict) = row_verdict(&row, &[], true);
        assert_eq!(status, RowVoice::Missing);
        assert_eq!(verdict.unwrap().2, Recommendation::Rerecord);

        row.ctc = None;
        let (_, verdict) = row_verdict(&row, &[], true);
        assert_ne!(
            verdict.map(|(_, _, recommendation, _)| recommendation),
            Some(Recommendation::Rerecord),
            "a missing CTC receipt can never yield rerecord"
        );

        row.takes = vec![take([100, 200], CoverageStatus::Covered)];
        row.reason = Reason::MatchingTake;
        let (_, verdict) = row_verdict(&row, &[vec![]], true);
        assert_eq!(verdict.unwrap().2, Recommendation::EditorFix);
    }

    fn document(rows: Vec<CoverageRow>) -> line_coverage::Document {
        line_coverage::Document {
            cue_candidates: Default::default(),
            schema: line_coverage::SCHEMA.into(),
            g2p_dictionary_sha256: None,
            snapshot_sha256: "a".repeat(64),
            script_sha256: "b".repeat(64),
            source_sha256: "c".repeat(64),
            sample_rate: 48_000,
            rows,
        }
    }

    #[test]
    fn archive_rows_keep_their_editing_lines() {
        let document = document(vec![coverage_row(7, "既存")]);
        let mappings = archive_mappings(&document);
        assert_eq!(mappings[0].editing_line_number, Some(7));
        assert_eq!(mappings[0].editing_line_id.as_deref(), Some("L7"));
    }

    #[test]
    fn ctc_matched_range_does_not_yield_rerecord() {
        let mut ctc_row = coverage_row(1, "未収録");
        missing_reading(&mut ctc_row, Some([10, 90]));
        let (status, verdict) = row_verdict(&ctc_row, &[], true);
        assert_ne!(
            verdict.map(|(_, _, recommendation, _)| recommendation),
            Some(Recommendation::Rerecord)
        );
        assert_ne!(status, RowVoice::Missing);
    }
}
