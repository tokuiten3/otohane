use std::collections::{BTreeMap, BTreeSet};

use crate::{
    decisions::{Id, PointEdge, VoiceKey},
    edit_v3::{BoundaryOrigin, EditLedgerV3, SegmentKindV3},
    interval::SourceRange,
    Error, Result,
};

pub const SCHEMA: &str = "otohane.edit.v4";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Anchor {
    Source {
        voice: VoiceKey,
        segment: Id,
        boundary: Id,
        edge: PointEdge,
    },
    Program {
        block_id: Id,
        edge: PointEdge,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentAllocation {
    pub segment: Id,
    pub utterance_id: Id,
    pub source: SourceRange,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceLedger {
    edit: EditLedgerV3,
    allocations: Vec<SegmentAllocation>,
    anchors: BTreeMap<Id, Anchor>,
    pans: BTreeMap<Id, crate::se::Pan>,
}

impl VoiceLedger {
    /// Program slots include other speakers and standalone gaps. Concurrent
    /// utterances on different lanes may share a slot.
    pub fn new(
        edit: EditLedgerV3,
        mut allocations: Vec<SegmentAllocation>,
        slots: &BTreeMap<Id, usize>,
        anchors: BTreeMap<Id, Anchor>,
        pans: BTreeMap<Id, crate::se::Pan>,
    ) -> Result<Self> {
        if edit.binding().voice().speaker.is_none() {
            return Err(Error::Invalid("voice ledger requires a speaker"));
        }
        if !edit.se_anchors().is_empty() {
            return Err(Error::Invalid(
                "v4 SE anchors require a tagged source or program target",
            ));
        }
        let splits: BTreeSet<_> = edit
            .boundaries()
            .points()
            .filter(|p| {
                matches!(
                    p.origin,
                    BoundaryOrigin::QuietValley | BoundaryOrigin::Minted
                )
            })
            .map(|p| p.frame.value())
            .collect();
        allocations.sort_by_key(|a| a.source.start().value());
        let mut parts = allocations.iter().peekable();
        for (segment, range) in edit.resolved_segments() {
            let SegmentKindV3::Use {
                lines,
                performance_lines,
                ..
            } = &segment.kind
            else {
                continue;
            };
            let declared: BTreeSet<_> = lines.iter().chain(performance_lines).collect();
            let positions = declared
                .iter()
                .map(|id| {
                    slots
                        .get(id)
                        .copied()
                        .ok_or(Error::Invalid("foreign utterance"))
                })
                .collect::<Result<BTreeSet<_>>>()?;
            let interleaved = positions
                .iter()
                .zip(positions.iter().skip(1))
                .any(|(a, b)| b - a > 1);
            let mut cursor = range.start().value();
            let mut assigned = BTreeSet::new();
            let mut prev_slot: Option<usize> = None;
            while let Some(part) = parts.next_if(|a| a.segment == segment.id) {
                let slot = *slots
                    .get(&part.utterance_id)
                    .ok_or(Error::Invalid("foreign utterance"))?;
                if part.source.clock() != range.clock()
                    || part.source.start().value() != cursor
                    || part.source.end().value() > range.end().value()
                {
                    return Err(Error::Invalid("allocation coverage"));
                }
                if prev_slot.is_some_and(|prev| prev.abs_diff(slot) > 1)
                    && !splits.contains(&cursor)
                {
                    return Err(Error::Invalid("unsplit_interleaved_use"));
                }
                prev_slot = Some(slot);
                assigned.insert(&part.utterance_id);
                cursor = part.source.end().value();
            }
            if interleaved && !declared.is_subset(&assigned) {
                return Err(Error::Invalid("unsplit_interleaved_use"));
            }
            if cursor != range.end().value() || (!declared.is_empty() && declared != assigned) {
                return Err(Error::Invalid("allocation coverage"));
            }
        }
        if parts.next().is_some() {
            return Err(Error::Invalid("allocation outside use"));
        }
        let playback: BTreeMap<_, _> = edit
            .playback_segments()
            .enumerate()
            .map(|(index, (segment, _))| (&segment.id, index))
            .collect();
        let mut spoken: Vec<_> = allocations.iter().collect();
        spoken.sort_by_key(|part| playback[&part.segment]);
        let mut covered = BTreeSet::new();
        let mut previous = None;
        for part in spoken {
            let slot = slots[&part.utterance_id];
            if previous.is_some_and(|prev| prev > slot) {
                return Err(Error::Invalid("speaker utterance order reversed"));
            }
            previous = Some(slot);
            covered.insert(&part.utterance_id);
        }
        covered.extend(edit.omitted_lines().iter().map(|line| &line.line_id));
        if slots.keys().any(|id| !covered.contains(id)) {
            return Err(Error::Invalid("missing required speaker utterance"));
        }
        for (key, anchor) in &anchors {
            if !key
                .as_str()
                .strip_prefix("se")
                .is_some_and(|s| s.len() >= 4 && s.bytes().all(|b| b.is_ascii_digit()))
            {
                return Err(Error::Invalid("expected immutable SE id"));
            }
            match anchor {
                Anchor::Program { block_id, edge } => {
                    if !block_id
                        .as_str()
                        .strip_prefix('b')
                        .is_some_and(|s| s.len() >= 4 && s.bytes().all(|b| b.is_ascii_digit()))
                        || *edge == PointEdge::Inside
                    {
                        return Err(Error::Invalid("invalid program anchor"));
                    }
                }
                Anchor::Source {
                    voice,
                    segment,
                    boundary,
                    edge,
                } => {
                    if voice != edit.binding().voice() {
                        return Err(Error::Invalid("foreign anchor voice"));
                    }
                    let point = edit
                        .boundaries()
                        .get(boundary)
                        .ok_or(Error::Invalid("unknown anchor boundary"))?
                        .frame
                        .value();
                    if !edit.resolved_segments().any(|(s, r)| {
                        s.id == *segment
                            && matches!(s.kind, SegmentKindV3::Use { .. })
                            && match edge {
                                PointEdge::Start => point == r.start().value(),
                                PointEdge::End => point == r.end().value(),
                                PointEdge::Inside => {
                                    r.start().value() < point && point < r.end().value()
                                }
                            }
                    }) {
                        return Err(Error::Invalid("SE anchor outside retained segment"));
                    }
                }
            }
        }
        if pans.keys().any(|key| !anchors.contains_key(key)) {
            return Err(Error::Invalid("pan requires a bound anchor"));
        }
        Ok(Self {
            edit,
            allocations,
            anchors,
            pans,
        })
    }

    pub fn pans(&self) -> &BTreeMap<Id, crate::se::Pan> {
        &self.pans
    }
    pub fn anchors(&self) -> &BTreeMap<Id, Anchor> {
        &self.anchors
    }

    pub fn edit(&self) -> &EditLedgerV3 {
        &self.edit
    }
    pub fn allocations(&self) -> &[SegmentAllocation] {
        &self.allocations
    }
}
