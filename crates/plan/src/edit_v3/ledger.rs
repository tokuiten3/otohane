use super::{
    segment_at, AcceptedFindingV3, BoundaryCatalog, BoundaryOrigin, EditLedgerV3, HeardLineV3,
    OmittedLineV3, SeAnchorRole, SeAnchorV3, SeamCrossfadeV3, SegmentAnnotationV3, SegmentKindV3,
    SegmentV3, SpliceEdge, SpliceEdgeDirection,
};
use crate::{
    decisions::{MarkerBinding, SourceBinding, SourcePoint},
    interval::{DisjointSpans, SourceRange},
    timeline::SeamCrossfadeOverride,
    Error, Result,
};
use std::collections::{BTreeMap, BTreeSet};

impl EditLedgerV3 {
    pub fn new(
        binding: SourceBinding,
        marker: Option<MarkerBinding>,
        boundaries: BoundaryCatalog,
        segments: Vec<SegmentV3>,
        se_anchors: Vec<SeAnchorV3>,
    ) -> Result<Self> {
        if boundaries.binding != binding {
            return Err(Error::Invalid("boundary catalog source binding mismatch"));
        }
        if marker.as_ref().is_some_and(|m| !m.matches_source(&binding)) {
            return Err(Error::Invalid(
                "marker binding must match source clock and extent",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut orders = BTreeSet::new();
        let mut implicit_order = false;
        let mut cursor = 0;
        let mut ranges = Vec::with_capacity(segments.len());
        for segment in &segments {
            if !ids.insert(&segment.id) {
                return Err(Error::DuplicateId);
            }
            let range = SourceRange::new(
                boundaries.resolve(&segment.start)?,
                boundaries.resolve(&segment.end)?,
            )?;
            match range.start().value().cmp(&cursor) {
                std::cmp::Ordering::Less => return Err(Error::Overlap),
                std::cmp::Ordering::Greater => {
                    return Err(Error::Invalid("gap in source coverage"))
                }
                std::cmp::Ordering::Equal => {}
            }
            cursor = range.end().value();
            ranges.push(range);
            if let SegmentKindV3::Use { order, .. } = segment.kind {
                match order {
                    Some(order) if !orders.insert(order) => {
                        return Err(Error::Invalid("duplicate use order"));
                    }
                    None => implicit_order = true,
                    Some(_) => {}
                }
            }
        }
        if cursor != binding.frame_count() {
            return Err(Error::Invalid("gap in source coverage"));
        }
        if implicit_order && !orders.is_empty() {
            return Err(Error::Invalid("mixed explicit and implicit use order"));
        }
        if !orders.is_empty()
            && segments
                .iter()
                .any(|segment| matches!(segment.kind, SegmentKindV3::Drop { in_place: true, .. }))
        {
            return Err(Error::Invalid(
                "in-place drop requires source playback order",
            ));
        }
        let mut anchor_roles: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for anchor in &se_anchors {
            boundaries.resolve(&anchor.boundary_id)?;
            let roles = anchor_roles.entry(&anchor.se_key).or_default();
            if !roles.insert(anchor.role) {
                return Err(Error::DuplicateId);
            }
            if roles.len() > 1 && roles.contains(&SeAnchorRole::Point) {
                return Err(Error::Invalid("mixed point and continuous SE anchor roles"));
            }
        }
        Ok(Self {
            binding,
            marker,
            boundaries,
            segments,
            ranges,
            se_anchors,
            accepted_findings: Vec::new(),
            omitted_lines: Vec::new(),
            heard_lines: Vec::new(),
            seam_crossfades: Vec::new(),
            crossfade_overrides: Vec::new(),
            annotations: Vec::new(),
        })
    }

    pub fn with_annotations(mut self, annotations: Vec<SegmentAnnotationV3>) -> Result<Self> {
        let segment_ids: BTreeSet<_> = self.segments.iter().map(|s| &s.id).collect();
        for ann in &annotations {
            if !segment_ids.contains(&ann.segment_id) {
                return Err(Error::Invalid("annotation references unknown segment"));
            }
            let [start, end] = ann.source_frames;
            if start < 0 || start >= end || end > self.binding.frame_count() {
                return Err(Error::Invalid("annotation source_frames out of bounds"));
            }
        }
        self.annotations = annotations;
        Ok(self)
    }

    pub fn annotations(&self) -> &[SegmentAnnotationV3] {
        &self.annotations
    }

    pub fn with_seam_crossfades(mut self, crossfades: Vec<SeamCrossfadeV3>) -> Result<Self> {
        self.crossfade_overrides = if crossfades.is_empty() {
            Vec::new()
        } else {
            self.resolve_seam_crossfades(&crossfades)?
        };
        self.seam_crossfades = crossfades;
        Ok(self)
    }

    pub fn seam_crossfades(&self) -> &[SeamCrossfadeV3] {
        &self.seam_crossfades
    }

    pub fn crossfade_overrides(&self) -> &[SeamCrossfadeOverride] {
        &self.crossfade_overrides
    }

    fn playback_indices(&self) -> impl Iterator<Item = usize> {
        let mut retained: Vec<_> = self
            .segments
            .iter()
            .enumerate()
            .filter_map(|(index, segment)| match segment.kind {
                SegmentKindV3::Use { order, .. } => Some((order, index)),
                _ => None,
            })
            .collect();
        if retained.first().is_some_and(|(order, _)| order.is_some()) {
            retained.sort_unstable();
        }
        retained.into_iter().map(|(_, index)| index)
    }

    pub(crate) fn playback_segments(&self) -> impl Iterator<Item = (&SegmentV3, SourceRange)> {
        self.playback_indices()
            .map(|index| (&self.segments[index], self.ranges[index]))
    }

    fn resolve_seam_crossfades(
        &self,
        crossfades: &[SeamCrossfadeV3],
    ) -> Result<Vec<SeamCrossfadeOverride>> {
        let clock = self.binding.clock();
        let retained: Vec<_> = self.playback_segments().collect();
        let use_segments: BTreeMap<_, _> = retained
            .iter()
            .enumerate()
            .map(|(index, (segment, range))| (&segment.id, (index, *range)))
            .collect();
        let bodies = DisjointSpans::new(clock, retained.iter().map(|(_, range)| *range).collect())?;
        let frames = |ms: f64| {
            if !ms.is_finite() || ms < 0.0 {
                return Err(Error::Invalid(
                    "seam_crossfades milliseconds must be finite and nonnegative",
                ));
            }
            let value = (f64::from(clock.rate().hz()) * ms / 1_000.0).round_ties_even();
            if value >= i64::MAX as f64 {
                return Err(Error::Invalid(
                    "seam_crossfades duration exceeds the frame range",
                ));
            }
            Ok(value as i64)
        };
        let mut pairs = BTreeSet::new();
        crossfades
            .iter()
            .map(|fade| {
                let use_segment = |id| {
                    use_segments.get(id).copied().ok_or(Error::Invalid(
                        "seam_crossfades must reference use segments",
                    ))
                };
                let (left_index, left) = use_segment(&fade.left_segment)?;
                let (right_index, right) = use_segment(&fade.right_segment)?;
                if left_index + 1 != right_index {
                    return Err(Error::Invalid(
                        "seam_crossfades use segments must be adjacent in playback order",
                    ));
                }
                if left.end() == right.start() {
                    return Err(Error::Invalid(
                        "seam_crossfades require a discontinuous source seam",
                    ));
                }
                if !pairs.insert(left_index) {
                    return Err(Error::Invalid("duplicate seam_crossfades pair"));
                }
                let before = frames(fade.before_ms)?;
                let after = frames(fade.after_ms)?;
                if before > left.len() || after > right.len() {
                    return Err(Error::Invalid(
                        "seam_crossfades duration exceeds a use segment",
                    ));
                }
                if before.checked_add(after).ok_or(Error::Overflow)? < 2 {
                    return Err(Error::Invalid(
                        "seam_crossfades require at least two frames",
                    ));
                }
                if before > right.start().value()
                    || after > self.binding.frame_count() - left.end().value()
                {
                    return Err(Error::Invalid(
                        "seam_crossfades handle exceeds source extent",
                    ));
                }
                let crossfade = SeamCrossfadeOverride {
                    left_end: left.end(),
                    right_start: right.start(),
                    before,
                    after,
                };
                for handle in crossfade.handles()?.into_iter().flatten() {
                    if bodies.intersects(handle)? {
                        return Err(Error::Invalid(
                            "seam_crossfades handle intersects a retained voice body",
                        ));
                    }
                }
                Ok(crossfade)
            })
            .collect()
    }

    pub fn with_accepted_findings(mut self, findings: Vec<AcceptedFindingV3>) -> Result<Self> {
        let mut ids = BTreeSet::new();
        for finding in &findings {
            if finding.fingerprint.trim().is_empty() {
                return Err(Error::Invalid("empty accepted finding fingerprint"));
            }
            if finding.reason.trim().is_empty() {
                return Err(Error::Invalid("empty accepted finding reason"));
            }
            if !ids.insert(&finding.finding_id) {
                return Err(Error::Invalid("duplicate accepted finding id"));
            }
        }
        self.accepted_findings = findings;
        Ok(self)
    }

    pub fn accepted_findings(&self) -> &[AcceptedFindingV3] {
        &self.accepted_findings
    }

    pub fn with_omitted_lines(mut self, omitted_lines: Vec<OmittedLineV3>) -> Self {
        self.omitted_lines = omitted_lines;
        self
    }

    pub fn omitted_lines(&self) -> &[OmittedLineV3] {
        &self.omitted_lines
    }

    pub fn with_heard_lines(mut self, heard_lines: Vec<HeardLineV3>) -> Result<Self> {
        let mut ids = BTreeSet::new();
        for entry in &heard_lines {
            if entry.note.trim().is_empty() {
                return Err(Error::Invalid("empty heard line note"));
            }
            if !ids.insert(&entry.line_id) {
                return Err(Error::Invalid("duplicate heard line id"));
            }
            let valid_use_line = self.segments.iter().any(|segment| {
                segment.id == entry.segment_id
                    && matches!(&segment.kind, SegmentKindV3::Use { lines, .. } if lines.contains(&entry.line_id))
            });
            if !valid_use_line {
                return Err(Error::Invalid(
                    "heard_lines must reference a dialogue line in a use segment",
                ));
            }
        }
        self.heard_lines = heard_lines;
        Ok(self)
    }

    pub fn heard_lines(&self) -> &[HeardLineV3] {
        &self.heard_lines
    }

    pub fn binding(&self) -> &SourceBinding {
        &self.binding
    }

    pub fn marker(&self) -> Option<&MarkerBinding> {
        self.marker.as_ref()
    }

    pub fn boundaries(&self) -> &BoundaryCatalog {
        &self.boundaries
    }

    pub fn segments(&self) -> &[SegmentV3] {
        &self.segments
    }

    pub fn resolved_segments(&self) -> impl ExactSizeIterator<Item = (&SegmentV3, SourceRange)> {
        self.segments.iter().zip(self.ranges.iter().copied())
    }

    pub fn splice_edges(&self) -> Vec<SpliceEdge> {
        let mut out = Vec::new();
        for use_index in self.playback_indices() {
            let use_segment = &self.segments[use_index];
            let use_range = self.ranges[use_index];
            for (drop_index, direction) in [
                (use_index.checked_sub(1), SpliceEdgeDirection::DropToUse),
                (Some(use_index + 1), SpliceEdgeDirection::UseToDrop),
            ] {
                let Some(drop_index) = drop_index.filter(|&index| index < self.segments.len())
                else {
                    continue;
                };
                let drop_segment = &self.segments[drop_index];
                let drop_range = self.ranges[drop_index];
                if !matches!(drop_segment.kind, SegmentKindV3::Drop { .. }) {
                    continue;
                }
                let (boundary_id, left_range, right_range) = match direction {
                    SpliceEdgeDirection::UseToDrop => (&use_segment.end, use_range, drop_range),
                    SpliceEdgeDirection::DropToUse => (&use_segment.start, drop_range, use_range),
                };
                let Some(boundary) = self.boundaries.get(boundary_id) else {
                    continue;
                };
                if !matches!(
                    boundary.origin,
                    BoundaryOrigin::ReadingEdge | BoundaryOrigin::CandidateEdge
                ) {
                    continue;
                }
                out.push(SpliceEdge {
                    boundary: boundary.clone(),
                    direction,
                    use_segment_id: use_segment.id.clone(),
                    drop_segment_id: drop_segment.id.clone(),
                    left_range,
                    right_range,
                });
            }
        }
        out
    }

    pub fn se_anchors(&self) -> &[SeAnchorV3] {
        &self.se_anchors
    }

    pub fn uses_for_line<'a>(
        &'a self,
        line: &'a str,
    ) -> impl Iterator<Item = (&'a SegmentV3, SourceRange)> + 'a {
        self.resolved_segments().filter(move |(segment,_)| {
            matches!(&segment.kind,SegmentKindV3::Use{lines,..} if lines.iter().any(|id|id.as_str()==line))
        })
    }
    /// Returns `None` unless exactly one frame lies inside a retained use of the utterance.
    pub fn cue_anchor(&self, utterance: &str, frames: &[i64]) -> Result<Option<SourcePoint>> {
        let mut selected = None;
        for (segment, range) in self.uses_for_line(utterance) {
            for &frame in frames
                .iter()
                .filter(|&&f| range.start().value() <= f && f < range.end().value())
            {
                if selected.is_some() {
                    return Ok(None);
                }
                let point =
                    SourcePoint::on_range(range.clock().at(frame)?, segment.id.clone(), range)
                        .map_err(|_| Error::Invalid("cue outside source segment"))?;
                selected = Some(point);
            }
        }
        Ok(selected)
    }
    pub(super) fn is_drop_clip(&self, index: usize, id: &str) -> bool {
        id == self.binding.clip_id("drop", index)
    }

    pub fn retained_anchor(&self, anchor: &SeAnchorV3) -> Option<SourcePoint> {
        let frame = self.boundaries.get(&anchor.boundary_id)?.frame;
        if let Some(source) = &anchor.source {
            if &source.voice != self.binding.source_id() {
                return None;
            }
            let (segment, range) = self.resolved_segments().find(|(s, _)| {
                s.id == source.segment && matches!(s.kind, SegmentKindV3::Use { .. })
            })?;
            return SourcePoint::on_range(frame, segment.id.clone(), range)
                .ok()
                .filter(|p| p.edge() == source.edge);
        }
        let index = segment_at(self, frame.value());
        let right = Some(index);
        let left = index.checked_sub(1);
        let sides = if anchor.role == SeAnchorRole::Stop {
            [left, right]
        } else {
            [right, left]
        };
        sides
            .into_iter()
            .flatten()
            .filter_map(|index| {
                let segment = self.segments.get(index)?;
                if !matches!(segment.kind, SegmentKindV3::Use { .. }) {
                    return None;
                }
                let exact =
                    segment.start == anchor.boundary_id || segment.end == anchor.boundary_id;
                let point =
                    SourcePoint::on_range(frame, segment.id.clone(), self.ranges[index]).ok()?;
                Some((!exact, point))
            })
            .min_by_key(|(fallback, _)| *fallback)
            .map(|(_, point)| point)
    }
}
