use super::{
    check_ledger, validate_point, CheckEvidence, CheckReport, DropProof, DropReasonV3,
    EditLedgerV3, SegmentKindV3,
};
use crate::{
    bundle::SourceMaterial,
    decisions::{Id, MarkerBinding},
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    snapshot::{AudioRole, InputSnapshot},
    time::{Clock, Program, Source, SourceFrame},
    timeline::{ClipRequest, GapPurpose, ItemRequest, SeamRequest, SilentGap, TimelineIr},
    Error, Result,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::Excluded,
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum PlaybackItem {
    Voice {
        range: SourceRange,
        attenuation_db: Option<super::AttenuationDb>,
    },
    Silence {
        range: SourceRange,
        id: Id,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanAction {
    Keep,
    Delete { borrowable: bool },
}

impl SpanAction {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Delete { .. } => "delete",
        }
    }

    pub fn borrowable(self) -> bool {
        matches!(self, Self::Delete { borrowable: true })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpan {
    pub range: SourceRange,
    pub action: SpanAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlaybackPlan {
    items: Vec<PlaybackItem>,
    spans: Vec<ResolvedSpan>,
}

impl PlaybackPlan {
    fn from_ledger(ledger: &EditLedgerV3) -> Result<Self> {
        let mut voice = Vec::new();
        let mut in_place = Vec::new();
        let mut spans = Vec::new();
        let mut has_in_place = false;
        let mut has_order = false;
        for (segment, range) in ledger.resolved_segments() {
            let action = match segment.kind {
                SegmentKindV3::Use {
                    order,
                    attenuation_db,
                    ..
                } => {
                    let item = PlaybackItem::Voice {
                        range,
                        attenuation_db,
                    };
                    in_place.push(item.clone());
                    voice.push((order, item));
                    has_order |= order.is_some();
                    SpanAction::Keep
                }
                SegmentKindV3::Drop {
                    reason,
                    in_place: stays,
                    ..
                } => {
                    if stays {
                        has_in_place = true;
                        in_place.push(PlaybackItem::Silence {
                            range,
                            id: segment.id.clone(),
                        });
                    }
                    SpanAction::Delete {
                        borrowable: !stays && reason == DropReasonV3::Wait,
                    }
                }
                SegmentKindV3::Unreviewed { .. } => {
                    return Err(Error::Invalid("unreviewed edit segment"))
                }
            };
            spans.push(ResolvedSpan { range, action });
        }
        let items = if has_in_place {
            if has_order {
                return Err(Error::Invalid("in-place drops cannot be reordered"));
            }
            in_place
        } else {
            if has_order {
                voice.sort_by_key(|(order, _)| *order);
            }
            voice.into_iter().map(|(_, item)| item).collect()
        };
        Ok(Self { items, spans })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyEditLedgerV3 {
    ledger: EditLedgerV3,
    playback: PlaybackPlan,
    known_clips: Option<BTreeMap<String, Vec<SourceRange>>>,
    drop_proofs: BTreeMap<Id, DropProof>,
}

impl ReadyEditLedgerV3 {
    pub fn resolved_spans(&self) -> &[ResolvedSpan] {
        &self.playback.spans
    }

    pub fn ledger(&self) -> &EditLedgerV3 {
        &self.ledger
    }

    pub fn check(
        ledger: EditLedgerV3,
        evidence: CheckEvidence,
    ) -> crate::Result<(CheckReport, Option<Self>)> {
        let report = check_ledger(&ledger, &evidence)?;
        let ready = if report.is_blocking() {
            None
        } else {
            PlaybackPlan::from_ledger(&ledger)
                .ok()
                .map(|playback| Self {
                    ledger,
                    playback,
                    known_clips: evidence.known_clips,
                    drop_proofs: evidence.drop_proofs,
                })
        };
        Ok((report, ready))
    }

    pub fn known_clips(&self) -> Option<&BTreeMap<String, Vec<SourceRange>>> {
        self.known_clips.as_ref()
    }

    pub fn drop_proofs(&self) -> &BTreeMap<Id, DropProof> {
        &self.drop_proofs
    }
}

impl TryFrom<EditLedgerV3> for ReadyEditLedgerV3 {
    type Error = Error;

    fn try_from(ledger: EditLedgerV3) -> Result<Self> {
        let playback = PlaybackPlan::from_ledger(&ledger)?;
        Ok(Self {
            ledger,
            playback,
            known_clips: None,
            drop_proofs: BTreeMap::new(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct VoicePlanInput {
    pub program_clock: Clock<Program>,
    pub clean: DisjointSpans<Source>,
    pub split_points: Vec<SourceFrame>,
    pub gain: GainDb,
    pub seam_requests: Vec<SeamRequest>,
}

pub fn plan_voice_v3(
    snapshot: &InputSnapshot,
    ready: &ReadyEditLedgerV3,
    input: VoicePlanInput,
) -> Result<TimelineIr> {
    let ledger = ready.ledger();
    if ledger.binding() != snapshot.source_binding() {
        return Err(Error::Invalid("edit snapshot binding mismatch"));
    }
    check_marker_binding(snapshot, ledger.marker())?;
    let clock = ledger.binding.clock();
    let deleted = ready
        .resolved_spans()
        .iter()
        .filter(|span| matches!(span.action, SpanAction::Delete { .. }));
    let borrowable = deleted.clone().filter(|span| span.action.borrowable());
    let material = Arc::new(SourceMaterial::new_with_borrowable_deletions(
        snapshot.bundle().clone(),
        DisjointSpans::new(clock, deleted.map(|span| span.range).collect())?,
        DisjointSpans::new(clock, borrowable.map(|span| span.range).collect())?,
        input.clean,
    )?);
    let mut splits = BTreeSet::new();
    for point in input.split_points {
        validate_point(&ledger.binding, point)?;
        splits.insert(point.value());
    }
    let mut requests = Vec::new();
    for item in &ready.playback.items {
        let (range, attenuation_db) = match item {
            PlaybackItem::Voice {
                range,
                attenuation_db,
            } => (*range, *attenuation_db),
            PlaybackItem::Silence { range, id } => {
                requests.push(ItemRequest::Silence(SilentGap::new(
                    range.len(),
                    GapPurpose::InPlaceDrop,
                    id.as_str(),
                )?));
                continue;
            }
        };
        let gain = if let Some(db) = attenuation_db {
            let net = ((input.gain.db() - f64::from(db)) * 10.0).round_ties_even() / 10.0;
            if net < -30.0 {
                return Err(Error::Invalid(
                    "attenuation_db would lower native region gain below -30 dB",
                ));
            }
            GainDb::new(net)?
        } else {
            input.gain
        };
        let mut start = range.start().value();
        let end = range.end().value();
        for end in splits
            .range((Excluded(start), Excluded(end)))
            .copied()
            .chain([end])
        {
            requests.push(ItemRequest::Voice(ClipRequest::new(
                format!("voice-{start}-{end}"),
                material.clone(),
                SourceRange::from_values(clock, start, end)?,
                gain,
            )?));
            start = end;
        }
    }
    TimelineIr::new(input.program_clock, requests, input.seam_requests, vec![])
}
fn check_marker_binding(snapshot: &InputSnapshot, marker: Option<&MarkerBinding>) -> Result<()> {
    match (marker, snapshot.audio(AudioRole::Marker)) {
        (None, None) => Ok(()),
        (Some(bound), Some(audio))
            if bound.media_id().as_str() == audio.media().id().as_str()
                && bound.sha256() == audio.sha256() =>
        {
            Ok(())
        }
        _ => Err(Error::Invalid("marker snapshot binding mismatch")),
    }
}
