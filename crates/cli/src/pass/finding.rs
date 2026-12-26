use otohane_plan::edit_v3::{CheckFinding, PerformanceAttribution, SpliceEdgeDirection};
use serde_json::{json, Value};

use super::edit::AdjacentNonLexicalLine;

#[derive(Clone, Copy)]
pub(super) enum FindingFormat {
    Edit,
}

impl FindingFormat {
    pub(super) fn attribution(self, value: &PerformanceAttribution) -> Value {
        match value {
            PerformanceAttribution::Use(id) => json!({"kind": "use", "segment_id": id}),
            PerformanceAttribution::Drop(id) => json!({"kind": "drop", "segment_id": id}),
            PerformanceAttribution::Unassigned => json!({"kind": "unassigned"}),
        }
    }

    pub(super) fn finding(self, finding: &CheckFinding) -> Value {
        use CheckFinding::*;
        macro_rules! tags {
            ($($variant:ident($tag:literal $(, $field:ident)+)),+ ; $($other:tt)*) => {
                match finding {
                    $($variant { $($field),+ } => json!({
                        "kind": $tag, $(stringify!($field): $field),+
                    }),)+
                    $($other)*
                }
            };
        }
        tags! {
            Unreviewed("unreviewed", segment_id),
            UnknownDialogueLine("unknown_dialogue_line", line_id, segment_id),
            DialogueLineOutsideUse("dialogue_line_outside_use", line_id, segment_id),
            MissingDialogueLine("missing_dialogue_line", line_id),
            DuplicateDialogueLine("duplicate_dialogue_line", line_id, count),
            MissingOmittedLineNote("missing_omitted_line_note", line_id),
            UnknownPerformanceLine("unknown_performance_line", line_id, segment_id),
            UnassignedPerformanceLine("unassigned_performance_line", line_id),
            MissingHeard("missing_heard", segment_id),
            UnverifiedHeard("unverified_heard", segment_id, heard),
            InvalidHeardReference("invalid_heard_reference", segment_id, heard),
            MissingPerformanceDropNote("missing_performance_drop_note", segment_id),
            MissingDirectorCutNote("missing_director_cut_note", segment_id);
            InadequateHeardClip { segment_id, heard, expected_short_clips } => json!({
                "kind": "inadequate_heard_clip", "segment_id": segment_id, "heard": heard, "expected_short_clips": expected_short_clips
            }),
            MissingDropContent { segment_id } => json!({"kind": "missing_drop_content", "segment_id": segment_id}),
            PerformanceDroppedAsWaitOrNoise { segment_id } => json!({"kind": "performance_dropped_as_wait_or_noise", "segment_id": segment_id}),
            UniquePerformance { segment_id, replaced_by } => json!({
                "kind": "unique_performance",
                "segment_id": segment_id,
                "replaced_by": replaced_by
            }),
            NonLexicalLineAdjacentDrop(drop) => AdjacentNonLexicalLine::from(drop).finding(drop.segment_id.as_str(), None),
            AudibleSpansClockMismatch => json!({"kind": "audible_spans_clock_mismatch"}),
            DialogueRangeClockMismatch { line_id, range } => json!({
                "kind": "dialogue_range_clock_mismatch",
                "line_id": line_id, "clock_id": range.clock().id(),
                "source_frames": [range.start().value(), range.end().value()]
            }),
            SpliceEvidenceClockMismatch { boundary_id, point } => json!({
                "kind": "splice_evidence_clock_mismatch",
                "boundary_id": boundary_id, "clock_id": point.clock().id(), "frame": point.value()
            }),
            OrphanShortUse { segment_id, range } => json!({
                "kind": "orphan_short_use", "segment_id": segment_id,
                "duration_ms": range.len() as f64 * 1000.0 / f64::from(range.clock().rate().hz())
            }),
            ConflictingPerformanceLine { line_id, first, other } => json!({
                "kind": "conflicting_performance_line",
                "line_id": line_id, "first": self.attribution(first), "other": self.attribution(other)
            }),
            MarkerPointClockMismatch { point } => {
                json!({"kind": "marker_point_clock_mismatch", "frame": point.value()})
            }
            MarkerInsideUse { segment_id, point } => json!({
                "kind": "marker_inside_use", "segment_id": segment_id, "frame": point.value()
            }),
            SeAnchorInsideDrop { anchor, nearest_retained_boundary } => {
                let role = format!("{:?}", anchor.role);
                json!({"kind": "se_anchor_inside_drop",
                    "se_key": anchor.se_key, "boundary_id": anchor.boundary_id,
                    "role": role.to_ascii_lowercase(),
                    "nearest_retained_boundary": nearest_retained_boundary})
            }
            LoudSpliceEdge { edge, acoustics } => {
                let levels = &acoustics.levels;
                let db = |centi: i32| f64::from(centi) / 100.0;
                let frame = edge.boundary.frame.value();
                let rate = f64::from(edge.boundary.frame.clock().rate().hz());
                let direction = match edge.direction {
                    SpliceEdgeDirection::UseToDrop => "use_to_drop", SpliceEdgeDirection::DropToUse => "drop_to_use",
                };
                let valley = acoustics.nearest_quiet_valley.as_ref().map(|valley| {
                    let at = valley.point.value();
                    let rms = db(valley.rms_dbfs_centi);
                    json!({"source_frame": at, "offset_frames": at-frame, "offset_ms": (at-frame) as f64 * 1000.0 / rate, "rms_dbfs": rms})
                });
                json!({
                    "kind": "loud_splice_edge",
                    "boundary_id": edge.boundary.id,
                    "origin": edge.boundary.origin,
                    "direction": direction,
                    "use_segment_id": edge.use_segment_id,
                    "drop_segment_id": edge.drop_segment_id,
                    "source_frame": frame,
                    "source_seconds": frame as f64 / rate,
                    "before_rms_dbfs": db(levels.before_dbfs_centi),
                    "after_rms_dbfs": db(levels.after_dbfs_centi),
                    "crossing_rms_dbfs": levels.crossing_dbfs_centi.map(db),
                    "quiet_floor_dbfs": db(levels.floor_dbfs_centi),
                    "quiet_below_dbfs": db(levels.quiet_below_dbfs_centi),
                    "threshold_dbfs": db(levels.threshold_dbfs_centi),
                    "nearest_quiet_valley": valley,
                })
            }
        }
    }
}
