use otohane_plan::edit_v3::{CheckFinding, PerformanceAttribution, SpliceEdgeDirection};
use serde_json::{json, Value};

use super::edit::AdjacentNonLexicalLine;

#[derive(Clone, Copy)]
pub(super) enum FindingFormat {
    Edit,
    VerifyPack,
}

impl FindingFormat {
    fn kind(self, edit: &'static str, verify_pack: &'static str) -> &'static str {
        match self {
            Self::Edit => edit,
            Self::VerifyPack => verify_pack,
        }
    }

    pub(super) fn attribution(self, value: &PerformanceAttribution) -> Value {
        match value {
            PerformanceAttribution::Use(id) => {
                json!({"kind": self.kind("use", "Use"), "segment_id": id})
            }
            PerformanceAttribution::Drop(id) => {
                json!({"kind": self.kind("drop", "Drop"), "segment_id": id})
            }
            PerformanceAttribution::Unassigned => {
                json!({"kind": self.kind("unassigned", "Unassigned")})
            }
        }
    }

    pub(super) fn finding(self, finding: &CheckFinding) -> Value {
        use CheckFinding::*;
        macro_rules! tags {
            ($($variant:ident($tag:literal $(, $field:ident)+)),+ ; $($other:tt)*) => {
                match finding {
                    $($variant { $($field),+ } => json!({
                        "kind": self.kind($tag, stringify!($variant)), $(stringify!($field): $field),+
                    }),)+
                    $($other)*
                }
            };
        }
        let frame_key = self.kind("frame", "source_frame");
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
                "kind": self.kind("unique_performance", "UniquePerformance"),
                "segment_id": segment_id,
                "replaced_by": replaced_by
            }),
            NonLexicalLineAdjacentDrop(drop) => AdjacentNonLexicalLine::from(drop).finding(drop.segment_id.as_str(), None),
            AudibleSpansClockMismatch => json!({"kind": self.kind("audible_spans_clock_mismatch", "AudibleSpansClockMismatch")}),
            DialogueRangeClockMismatch { line_id, range } => json!({
                "kind": self.kind("dialogue_range_clock_mismatch", "DialogueRangeClockMismatch"),
                "line_id": line_id, "clock_id": range.clock().id(),
                "source_frames": [range.start().value(), range.end().value()]
            }),
            SpliceEvidenceClockMismatch { boundary_id, point } => json!({
                "kind": self.kind("splice_evidence_clock_mismatch", "SpliceEvidenceClockMismatch"),
                "boundary_id": boundary_id, "clock_id": point.clock().id(), frame_key: point.value()
            }),
            OrphanShortUse { segment_id, range } => json!({
                "kind": self.kind("orphan_short_use", "OrphanShortUse"), "segment_id": segment_id,
                "duration_ms": range.len() as f64 * 1000.0 / f64::from(range.clock().rate().hz())
            }),
            ConflictingPerformanceLine { line_id, first, other } => json!({
                "kind": self.kind("conflicting_performance_line", "ConflictingPerformanceLine"),
                "line_id": line_id, "first": self.attribution(first), "other": self.attribution(other)
            }),
            MarkerPointClockMismatch { point } => {
                let mut row = json!({"kind": self.kind("marker_point_clock_mismatch", "MarkerPointClockMismatch"), frame_key: point.value()});
                if matches!(self, Self::VerifyPack) { row["clock_id"] = json!(point.clock().id()); }
                row
            }
            MarkerInsideUse { segment_id, point } => json!({
                "kind": self.kind("marker_inside_use", "MarkerInsideUse"), "segment_id": segment_id, frame_key: point.value()
            }),
            SeAnchorInsideDrop { anchor, nearest_retained_boundary } => {
                let role = format!("{:?}", anchor.role);
                json!({"kind": self.kind("se_anchor_inside_drop", "SeAnchorInsideDrop"),
                    "se_key": anchor.se_key, "boundary_id": anchor.boundary_id,
                    "role": match self { Self::Edit => role.to_ascii_lowercase(), Self::VerifyPack => role },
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
                    match self {
                        Self::Edit => json!({"source_frame": at, "offset_frames": at-frame, "offset_ms": (at-frame) as f64 * 1000.0 / rate, "rms_dbfs": rms}),
                        Self::VerifyPack => json!({"source_frame": at, "rms_dbfs": rms}),
                    }
                });
                let mut row = match self {
                    Self::Edit => json!({"kind": "loud_splice_edge", "boundary_id": edge.boundary.id,
                        "origin": edge.boundary.origin, "direction": direction,
                        "use_segment_id": edge.use_segment_id, "drop_segment_id": edge.drop_segment_id,
                        "source_frame": frame, "source_seconds": frame as f64 / rate}),
                    Self::VerifyPack => json!({"kind": "LoudSpliceEdge", "boundary_id": edge.boundary.id,
                        "source_frame": frame, "direction": direction}),
                };
                row["before_rms_dbfs"] = json!(db(levels.before_dbfs_centi));
                row["after_rms_dbfs"] = json!(db(levels.after_dbfs_centi));
                if matches!(self, Self::Edit) {
                    row["crossing_rms_dbfs"] = json!(levels.crossing_dbfs_centi.map(db));
                    row["quiet_floor_dbfs"] = json!(db(levels.floor_dbfs_centi));
                    row["quiet_below_dbfs"] = json!(db(levels.quiet_below_dbfs_centi));
                }
                row["threshold_dbfs"] = json!(db(levels.threshold_dbfs_centi));
                row["nearest_quiet_valley"] = json!(valley);
                row
            }
        }
    }
}
