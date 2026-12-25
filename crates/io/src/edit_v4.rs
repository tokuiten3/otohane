use crate::{
    edit_v3::{self, AnchorEdge},
    invalid,
};
use otohane_plan::{
    decisions::{Id, PointEdge, VoiceKey},
    edit_v3::BoundaryPoint,
    edit_v4::{Anchor, SegmentAllocation, VoiceLedger, SCHEMA},
    interval::SourceRange,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document<'a, B> {
    schema: String,
    work_id: String,
    track: String,
    voices: BTreeMap<String, Lane<'a, B>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lane<'a, B> {
    edit: edit_v3::Document<'a, B>,
    allocations: Vec<Allocation>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    se_anchors: BTreeMap<String, Target>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Target {
    Source {
        voice: String,
        segment: String,
        boundary: String,
        edge: AnchorEdge,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "pan_value"
        )]
        pan: Option<f64>,
    },
    Program {
        block_id: String,
        edge: ProgramEdge,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "pan_value"
        )]
        pan: Option<f64>,
    },
}
fn pan_value<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<f64>, D::Error> {
    Option::<serde_json::Number>::deserialize(input)?
        .map(|number| {
            number
                .as_f64()
                .ok_or_else(|| serde::de::Error::custom("non-finite pan"))
        })
        .transpose()
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ProgramEdge {
    Start,
    End,
}
impl From<ProgramEdge> for PointEdge {
    fn from(value: ProgramEdge) -> Self {
        match value {
            ProgramEdge::Start => Self::Start,
            ProgramEdge::End => Self::End,
        }
    }
}
impl TryFrom<PointEdge> for ProgramEdge {
    type Error = io::Error;

    fn try_from(value: PointEdge) -> io::Result<Self> {
        match value {
            PointEdge::Start => Ok(Self::Start),
            PointEdge::End => Ok(Self::End),
            PointEdge::Inside => Err(invalid("invalid program anchor edge")),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Allocation {
    segment: String,
    utterance_id: String,
    src_start: i64,
    src_end: i64,
}

fn id(text: String) -> io::Result<Id> {
    Id::parse(text).map_err(|e| invalid(format!("{e:?}")))
}

pub fn decode(
    bytes: &[u8],
    slots: &BTreeMap<String, BTreeMap<Id, usize>>,
) -> io::Result<BTreeMap<String, VoiceLedger>> {
    let value = otohane_persistence::strict_json_loads(bytes).map_err(invalid)?;
    let doc: Document<BoundaryPoint<i64>> = serde_json::from_value(value).map_err(invalid)?;
    if doc.schema != SCHEMA || doc.voices.is_empty() || doc.voices.keys().ne(slots.keys()) {
        return Err(invalid("edit schema or script voice set mismatch"));
    }
    doc.voices
        .into_iter()
        .map(|(speaker, lane)| {
            let edit = edit_v3::bind_document(lane.edit)?;
            let source = edit.binding();
            if source.voice().speaker.as_ref().map(Id::as_str) != Some(speaker.as_str())
                || source.track_id().as_str() != doc.track
                || source.work_id().as_str() != doc.work_id
            {
                return Err(invalid("edit voice binding mismatch"));
            }
            let allocations = lane
                .allocations
                .into_iter()
                .map(|a| {
                    Ok(SegmentAllocation {
                        segment: id(a.segment)?,
                        utterance_id: id(a.utterance_id)?,
                        source: SourceRange::from_values(source.clock(), a.src_start, a.src_end)
                            .map_err(invalid)?,
                    })
                })
                .collect::<io::Result<_>>()?;
            let mut pans = BTreeMap::new();
            let anchors = lane
                .se_anchors
                .into_iter()
                .map(|(key, target)| {
                    if let Some(p) = match &target {
                        Target::Program { pan, .. } | Target::Source { pan, .. } => *pan,
                    } {
                        pans.insert(
                            id(key.clone())?,
                            otohane_plan::se::Pan::new(p).map_err(invalid)?,
                        );
                    }
                    let target = match target {
                        Target::Program {
                            block_id, edge: e, ..
                        } => Anchor::Program {
                            block_id: id(block_id)?,
                            edge: e.into(),
                        },
                        Target::Source {
                            voice,
                            segment,
                            boundary,
                            edge: e,
                            ..
                        } => Anchor::Source {
                            voice: VoiceKey {
                                track: source.track_id().clone(),
                                speaker: Some(id(voice)?),
                            },
                            segment: id(segment)?,
                            boundary: id(boundary)?,
                            edge: e.into(),
                        },
                    };
                    Ok((id(key)?, target))
                })
                .collect::<io::Result<_>>()?;
            let ledger = VoiceLedger::new(edit, allocations, &slots[&speaker], anchors, pans)
                .map_err(invalid)?;
            Ok((speaker, ledger))
        })
        .collect()
}

pub fn encode(voices: &BTreeMap<String, VoiceLedger>) -> io::Result<Vec<u8>> {
    let binding = voices
        .first_key_value()
        .ok_or_else(|| invalid("empty voice set"))?
        .1
        .edit()
        .binding();
    let mut doc = Document {
        schema: SCHEMA.into(),
        work_id: binding.work_id().as_str().into(),
        track: binding.track_id().as_str().into(),
        voices: BTreeMap::new(),
    };
    for (speaker, voice) in voices {
        let source = voice.edit().binding();
        if source.work_id() != binding.work_id()
            || source.track_id() != binding.track_id()
            || source.voice().speaker.as_ref().map(Id::as_str) != Some(speaker)
        {
            return Err(invalid("edit voice binding mismatch"));
        }
        let edit = voice.edit();
        let edit = edit_v3::document(edit, edit.accepted_findings());
        let allocations = voice
            .allocations()
            .iter()
            .map(|a| Allocation {
                segment: a.segment.as_str().into(),
                utterance_id: a.utterance_id.as_str().into(),
                src_start: a.source.start().value(),
                src_end: a.source.end().value(),
            })
            .collect();
        doc.voices.insert(
            speaker.clone(),
            Lane {
                edit,
                allocations,
                se_anchors: voice
                    .anchors()
                    .iter()
                    .map(|(key, a)| {
                        let pan = voice.pans().get(key).map(|p| p.value());
                        let target = match a {
                            Anchor::Program { block_id, edge } => Target::Program {
                                block_id: block_id.as_str().into(),
                                edge: (*edge).try_into()?,
                                pan,
                            },
                            Anchor::Source {
                                voice,
                                segment,
                                boundary,
                                edge,
                            } => Target::Source {
                                voice: voice
                                    .speaker
                                    .as_ref()
                                    .ok_or_else(|| invalid("source anchor requires a speaker"))?
                                    .as_str()
                                    .into(),
                                segment: segment.as_str().into(),
                                boundary: boundary.as_str().into(),
                                edge: (*edge).into(),
                                pan,
                            },
                        };
                        Ok((key.as_str().into(), target))
                    })
                    .collect::<io::Result<_>>()?,
            },
        );
    }
    serde_json::to_vec_pretty(&doc).map_err(invalid)
}
