use crate::invalid;
use otohane_plan::{
    decisions::{BindingInput, Id, MarkerBinding, PointEdge, SourceBinding},
    edit_v3::{
        AcceptedFindingV3, BoundaryCatalog, BoundaryPoint, EditLedgerV3, HeardLineV3,
        OmittedLineV3, SeAnchorV3, SeamCrossfadeV3, SegmentAnnotationV3, SegmentV3, EDIT_V3_SCHEMA,
    },
    time::{Clock, SampleRate, Source},
};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, io};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document<'a, B> {
    schema: String,
    work_id: String,
    track_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
    source: SourceDocument,
    #[serde(skip_serializing_if = "Option::is_none")]
    marker: Option<MarkerDocument>,
    boundaries: Vec<B>,
    segments: Cow<'a, [SegmentV3]>,
    #[serde(default)]
    se_anchors: Vec<AnchorDocument>,
    #[serde(default, skip_serializing_if = "<[OmittedLineV3]>::is_empty")]
    omitted_lines: Cow<'a, [OmittedLineV3]>,
    #[serde(default, skip_serializing_if = "<[HeardLineV3]>::is_empty")]
    heard_lines: Cow<'a, [HeardLineV3]>,
    #[serde(default, skip_serializing_if = "<[AcceptedFindingV3]>::is_empty")]
    accepted_findings: Cow<'a, [AcceptedFindingV3]>,
    #[serde(default, skip_serializing_if = "<[SeamCrossfadeV3]>::is_empty")]
    seam_crossfades: Cow<'a, [SeamCrossfadeV3]>,
    #[serde(default, skip_serializing_if = "<[SegmentAnnotationV3]>::is_empty")]
    annotations: Cow<'a, [SegmentAnnotationV3]>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceDocument {
    source_id: String,
    sha256: String,
    clock_id: u64,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MarkerDocument {
    media_id: String,
    sha256: String,
    clock_id: u64,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceAnchorDocument {
    voice: String,
    segment: String,
    boundary: String,
    edge: AnchorEdge,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AnchorDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_anchor: Option<SourceAnchorDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan: Option<f64>,
    se_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boundary_id: Option<String>,
    role: otohane_plan::edit_v3::SeAnchorRole,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AnchorEdge {
    Start,
    End,
    Inside,
}

impl From<AnchorEdge> for PointEdge {
    fn from(value: AnchorEdge) -> Self {
        match value {
            AnchorEdge::Start => Self::Start,
            AnchorEdge::End => Self::End,
            AnchorEdge::Inside => Self::Inside,
        }
    }
}

impl From<PointEdge> for AnchorEdge {
    fn from(value: PointEdge) -> Self {
        match value {
            PointEdge::Start => Self::Start,
            PointEdge::End => Self::End,
            PointEdge::Inside => Self::Inside,
        }
    }
}

impl From<&SeAnchorV3> for AnchorDocument {
    fn from(value: &SeAnchorV3) -> Self {
        Self {
            se_key: value.se_key.as_str().into(),
            source_anchor: value.source.as_ref().map(|s| SourceAnchorDocument {
                voice: s.voice.as_str().into(),
                segment: s.segment.as_str().into(),
                boundary: value.boundary_id.as_str().into(),
                edge: s.edge.into(),
            }),
            boundary_id: value
                .source
                .is_none()
                .then(|| value.boundary_id.as_str().to_owned()),
            role: value.role,
            pan: value.pan.map(|p| p.value()),
        }
    }
}
impl TryFrom<AnchorDocument> for SeAnchorV3 {
    type Error = io::Error;
    fn try_from(value: AnchorDocument) -> io::Result<Self> {
        let (boundary, source) = match (value.boundary_id, value.source_anchor) {
            (Some(id), None) => (id, None),
            (None, Some(s)) => (
                s.boundary,
                Some(otohane_plan::edit_v3::SourceAnchor {
                    voice: parse_id(s.voice)?,
                    segment: parse_id(s.segment)?,
                    edge: s.edge.into(),
                }),
            ),
            _ => return Err(invalid("SE requires exactly one boundary binding")),
        };
        Ok(Self {
            se_key: parse_id(value.se_key)?,
            source,
            boundary_id: parse_id(boundary)?,
            role: value.role,
            pan: value
                .pan
                .map(otohane_plan::se::Pan::new)
                .transpose()
                .map_err(invalid)?,
        })
    }
}
fn parse_id(value: String) -> io::Result<Id> {
    Id::parse(value).map_err(|error| invalid(format!("{error:?}")))
}

pub fn encode_edit_v3(ledger: &EditLedgerV3) -> io::Result<String> {
    encode(ledger, ledger.accepted_findings())
}

pub fn encode_edit_v3_without_accepts(ledger: &EditLedgerV3) -> io::Result<String> {
    encode(ledger, &[])
}

fn encode(ledger: &EditLedgerV3, accepted: &[AcceptedFindingV3]) -> io::Result<String> {
    let mut json = serde_json::to_string_pretty(&document(ledger, accepted)).map_err(invalid)?;
    json.push('\n');
    Ok(json)
}

pub(crate) fn document<'a>(
    ledger: &'a EditLedgerV3,
    accepted: &'a [AcceptedFindingV3],
) -> Document<'a, &'a BoundaryPoint> {
    let binding = ledger.binding();
    let clock = binding.clock();
    Document {
        schema: EDIT_V3_SCHEMA.to_owned(),
        work_id: binding.work_id().as_str().to_owned(),
        track_id: binding.track_id().as_str().to_owned(),
        speaker: binding
            .voice()
            .speaker
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        source: SourceDocument {
            source_id: binding.source_id().as_str().to_owned(),
            sha256: binding.sha256().to_owned(),
            clock_id: clock.id(),
            sample_rate: clock.rate().hz(),
            frame_count: binding.frame_count(),
        },
        marker: ledger.marker().map(|marker| MarkerDocument {
            media_id: marker.media_id().as_str().to_owned(),
            sha256: marker.sha256().to_owned(),
            clock_id: clock.id(),
            sample_rate: clock.rate().hz(),
            frame_count: binding.frame_count(),
        }),
        boundaries: ledger.boundaries().points().collect(),
        segments: Cow::Borrowed(ledger.segments()),
        se_anchors: ledger.se_anchors().iter().map(Into::into).collect(),
        omitted_lines: Cow::Borrowed(ledger.omitted_lines()),
        heard_lines: Cow::Borrowed(ledger.heard_lines()),
        accepted_findings: Cow::Borrowed(accepted),
        seam_crossfades: Cow::Borrowed(ledger.seam_crossfades()),
        annotations: Cow::Borrowed(ledger.annotations()),
    }
}

pub fn decode_edit_v3(json: &str) -> io::Result<EditLedgerV3> {
    bind_document(serde_json::from_str(json).map_err(invalid)?)
}

pub(crate) fn bind_document(
    document: Document<'_, BoundaryPoint<i64>>,
) -> io::Result<EditLedgerV3> {
    if document.schema != EDIT_V3_SCHEMA {
        return Err(invalid("invalid edit schema"));
    }
    let source = document.source;
    let clock = source_clock(source.clock_id, source.sample_rate)?;
    let binding = SourceBinding::parse(BindingInput {
        work_id: document.work_id,
        track_id: document.track_id,
        source_id: source.source_id,
        sha256: source.sha256,
        clock,
        frame_count: source.frame_count,
    })
    .map_err(|error| invalid(format!("{error:?}")))?;
    let binding = match document.speaker {
        Some(name) => {
            let speaker = parse_id(name)?;
            if binding
                .voice()
                .speaker
                .as_ref()
                .is_some_and(|s| s != &speaker)
            {
                return Err(invalid("source id and speaker differ"));
            }
            binding.with_speaker(speaker)
        }
        None => binding,
    };
    let marker = document
        .marker
        .map(|raw| {
            MarkerBinding::parse(
                raw.media_id,
                raw.sha256,
                source_clock(raw.clock_id, raw.sample_rate)?,
                raw.frame_count,
                &binding,
            )
            .map_err(|error| invalid(format!("{error:?}")))
        })
        .transpose()?;
    let points = document
        .boundaries
        .into_iter()
        .map(|point| point.bind(clock).map_err(invalid))
        .collect::<io::Result<_>>()?;
    let boundaries = BoundaryCatalog::new(&binding, points).map_err(invalid)?;
    EditLedgerV3::new(
        binding,
        marker,
        boundaries,
        document.segments.into_owned(),
        document
            .se_anchors
            .into_iter()
            .map(SeAnchorV3::try_from)
            .collect::<io::Result<_>>()?,
    )
    .map(|ledger| ledger.with_omitted_lines(document.omitted_lines.into_owned()))
    .and_then(|ledger| ledger.with_heard_lines(document.heard_lines.into_owned()))
    .and_then(|ledger| ledger.with_accepted_findings(document.accepted_findings.into_owned()))
    .and_then(|ledger| ledger.with_seam_crossfades(document.seam_crossfades.into_owned()))
    .and_then(|ledger| ledger.with_annotations(document.annotations.into_owned()))
    .map_err(invalid)
}

fn source_clock(id: u64, sample_rate: u32) -> io::Result<Clock<Source>> {
    Clock::new(id, SampleRate::new(sample_rate).map_err(invalid)?).map_err(invalid)
}
