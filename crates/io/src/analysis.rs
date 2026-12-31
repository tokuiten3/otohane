use crate::invalid;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_plan::{
    decisions::{Id, MarkerBinding, SourceBinding},
    discovery::{
        AnalysisSet, CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput,
        SpanGroupEvidence, ANALYSIS_SCHEMA as SCHEMA,
    },
    interval::SourceRange,
    observation::{MethodIdentity, ObservationKind, ObservationProvenance},
    snapshot::{AudioRole, ContentHash, InputSnapshot, VersionedContent},
    time::{Clock, Source},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod gap;
pub use gap::{from_observations, AnalysisRefinements, GapEvidence};
pub const FILE: &str = "analysis.json";

#[derive(Default)]
pub struct CandidateGeometry {
    pub edges: Vec<i64>,
    pub ranges: Vec<[i64; 2]>,
}

#[derive(Debug)]
pub struct AnalysisArtifact {
    pub bytes: Vec<u8>,
    pub input: AnalysisSet,
    pub analysis_id: ContentHash,
    pub dialogue_positions: BTreeMap<String, Vec<SourceRange>>,
    pub source_asr: Option<Vec<SourceAsrSegment>>,
}

pub fn decode(bytes: Vec<u8>, snapshot: &InputSnapshot) -> io::Result<AnalysisArtifact> {
    decode_document(&bytes)?.into_artifact(bytes, snapshot)
}

impl Document {
    fn into_artifact(
        self,
        bytes: Vec<u8>,
        snapshot: &InputSnapshot,
    ) -> io::Result<AnalysisArtifact> {
        let marker = snapshot.audio(AudioRole::Marker);
        let channels = self.marker_channels(marker)?;
        let (input, dialogue_positions, source_asr) =
            self.bind(snapshot.source_binding(), channels)?;
        let analysis_id = analysis_identity(snapshot.identity(), &bytes);
        Ok(AnalysisArtifact {
            bytes,
            input,
            analysis_id,
            dialogue_positions,
            source_asr,
        })
    }
}

pub struct ArchivedSource {
    pub source_id: String,
    pub sha256: ContentHash,
    pub sample_rate: u32,
    pub frames: i64,
}

impl ArchivedSource {
    pub fn require_edit_of(&self, project_id: &str) -> io::Result<()> {
        if self.source_id != crate::snapshot::source_media_id(project_id, "edit") {
            return Err(invalid("解析が指定トラックの原音を参照していません"));
        }
        Ok(())
    }
}

pub struct ArchivedAnalysis(Document);

impl ArchivedAnalysis {
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        decode_document(bytes).map(Self)
    }

    pub fn source(&self, work: &str, track: &str) -> io::Result<ArchivedSource> {
        let document = &self.0;
        let source = &document.source;
        if document.schema != SCHEMA
            || document.work_id != work
            || document.track_id != track
            || source.frame_count <= 0
            || source.sample_rate == 0
        {
            return Err(invalid(
                "analysis does not identify the selected track and source",
            ));
        }
        Ok(ArchivedSource {
            source_id: source.source_id.clone(),
            sha256: ContentHash::parse_hex(&source.sha256).map_err(invalid)?,
            sample_rate: source.sample_rate,
            frames: source.frame_count,
        })
    }

    pub fn script_revision(&self) -> &str {
        &self.0.provenance.script_revision
    }

    /// `None` when no observation carries a pulse record, even an empty one.
    pub fn marker_pulses(&self) -> Option<Vec<Pulse>> {
        self.0
            .observations
            .iter()
            .filter_map(|observation| observation.pulses.clone())
            .reduce(|mut all, pulses| {
                all.extend(pulses);
                all
            })
    }

    pub fn bind(
        self,
        source: &SourceBinding,
    ) -> io::Result<(AnalysisSet, DialoguePositions, Vec<SourceAsrSegment>)> {
        let document = self.0;
        let channels = document.marker.as_ref().map(|_| MarkerChannels::Archived);
        let (input, positions, asr) = document.bind(source, channels)?;
        Ok((input, positions, asr.unwrap_or_default()))
    }
}

pub fn decode_archived_with_dialogue_and_asr(
    bytes: &[u8],
    source: &SourceBinding,
) -> io::Result<(AnalysisSet, DialoguePositions, Vec<SourceAsrSegment>)> {
    ArchivedAnalysis::decode(bytes)?.bind(source)
}

pub fn archived_source(bytes: &[u8], work: &str, track: &str) -> io::Result<ArchivedSource> {
    ArchivedAnalysis::decode(bytes)?.source(work, track)
}

fn decode_document(bytes: &[u8]) -> io::Result<Document> {
    serde_json::from_slice(bytes).map_err(|error| {
        invalid(format!(
            "解析ファイルの形式が一致しません。analyze を再実行してください: {error}"
        ))
    })
}

pub fn analysis_identity(snapshot: ContentHash, bytes: &[u8]) -> ContentHash {
    let mut hash = Sha256::new();
    hash.update(b"otohane.analysis.v3\0");
    hash.update(snapshot.as_bytes());
    hash.update(bytes);
    hash.into()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: String,
    work_id: String,
    track_id: String,
    source: SourceFile,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    marker: Option<MarkerFile>,
    provenance: Revisions,
    dialogue: Vec<Dialogue>,
    observations: Vec<Observation>,
    candidates: Vec<Candidate>,
    candidate_groups: Vec<DiscoveryGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    candidate_edges: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    candidate_ranges: Vec<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    independent_gap_evidence: Vec<IndependentEvidence>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recovered_dialogue_positions: Vec<RecoveredDialoguePosition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerRecoveryKind {
    Prefix,
    EntireReading,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveredDialoguePosition {
    pub dialogue_id: String,
    pub kind: MarkerRecoveryKind,
    pub lexical: [i64; 2],
    pub retained: [i64; 2],
    pub missing: [i64; 2],
    pub original_coarse: Option<[i64; 2]>,
    pub original_asr_indices: Vec<usize>,
    pub emission_id: String,
    pub alignment_id: String,
    pub mean_probability_x10000: u32,
    pub supported_tokens: usize,
    pub total_tokens: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IndependentEvidence {
    observation_id: String,
    range: Frames,
    kind: String,
    reason: String,
    candidate_ids: Vec<String>,
    method: VersionedContent,
    origin: Origin,
    cache_key: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceFile {
    source_id: String,
    sha256: String,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MarkerFile {
    media_id: String,
    sha256: String,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Revisions {
    script_revision: String,
    observation_revision: String,
    rule_revision: String,
    profile_revision: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dialogue {
    dialogue_id: String,
    text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    observation_id: String,
    kind: ObservationKind,
    start: i64,
    end: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<MethodIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<Origin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provenance: Option<ObservationProvenance>,
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<Vec<Segment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pulses: Option<Vec<Pulse>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Observed,
    NotObserved,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    Live,
    Replay,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pulse {
    pub at: i64,
    pub start: i64,
    pub end: i64,
    channel: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    observation_id: String,
    start: i64,
    end: i64,
    text: String,
    classification: String,
    position_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    dialogue_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Candidate {
    Range(CandidateInput),
}

#[derive(Deserialize)]
struct DiscoveryGroup {
    group_id: String,
    #[serde(flatten)]
    kind: DiscoveryGroupKind,
    reason: String,
}

impl Serialize for Candidate {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let Self::Range(candidate) = self;
        let mut out = serializer.serialize_struct("Range", 4)?;
        out.serialize_field("candidate_id", &candidate.id)?;
        out.serialize_field("kind", "range")?;
        out.serialize_field("start", &candidate.start)?;
        out.serialize_field("end", &candidate.end)?;
        out.end()
    }
}

impl Serialize for DiscoveryGroup {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut out = serializer.serialize_map(None)?;
        if matches!(self.kind, DiscoveryGroupKind::Span { .. }) {
            out.serialize_entry("reason", &self.reason)?;
        }
        out.serialize_entry("group_id", &self.group_id)?;
        match &self.kind {
            DiscoveryGroupKind::Take {
                dialogue_id,
                candidate_ids,
            }
            | DiscoveryGroupKind::DialogueKeep {
                dialogue_id,
                candidate_ids,
            } => {
                let kind = if matches!(self.kind, DiscoveryGroupKind::Take { .. }) {
                    "take"
                } else {
                    "dialogue_keep"
                };
                out.serialize_entry("kind", kind)?;
                out.serialize_entry("dialogue_id", dialogue_id)?;
                out.serialize_entry("candidate_ids", candidate_ids)?;
                out.serialize_entry("reason", &self.reason)?;
            }
            DiscoveryGroupKind::Span {
                candidate_id,
                take_candidate_id,
            } => {
                out.serialize_entry("kind", "span")?;
                out.serialize_entry("candidate_ids", &[candidate_id])?;
                if let Some(id) = take_candidate_id {
                    out.serialize_entry("take_candidate_id", id)?;
                }
            }
            DiscoveryGroupKind::SpanGroup {
                candidate_ids,
                evidence,
            } => {
                out.serialize_entry("kind", "span_group")?;
                out.serialize_entry("candidate_ids", candidate_ids)?;
                out.serialize_entry("reason", &self.reason)?;
                out.serialize_entry("evidence", evidence)?;
            }
            DiscoveryGroupKind::MoveBefore {
                candidate_ids,
                before_candidate_ids,
            } => {
                out.serialize_entry("kind", "move_before")?;
                out.serialize_entry("candidate_ids", candidate_ids)?;
                out.serialize_entry("before_candidate_ids", before_candidate_ids)?;
                out.serialize_entry("reason", &self.reason)?;
            }
        }
        out.end()
    }
}

type DiscoveryGroupKind = DiscoveryGroupKindInput<GroupEvidence>;

type GroupEvidence = SpanGroupEvidence<Frames>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Frames {
    start: i64,
    end: i64,
}

#[derive(Debug)]
pub struct SourceAsrSegment {
    /// Ordinal in the archived transcript, including unpositioned segments.
    pub asr_index: usize,
    pub id: String,
    pub range: SourceRange,
    pub text: String,
    pub dialogue_id: Option<String>,
    pub raw_dialogue_id: Option<String>,
    pub position_verified: bool,
}

type DialoguePositions = BTreeMap<String, Vec<SourceRange>>;

impl Document {
    fn marker_channels(
        &self,
        marker: Option<&otohane_plan::snapshot::AudioIdentity>,
    ) -> io::Result<Option<MarkerChannels>> {
        match (&self.marker, marker) {
            (None, None) => Ok(None),
            (Some(raw), Some(media))
                if raw.media_id == media.media().id().as_str()
                    && ContentHash::parse_hex(&raw.sha256).map_err(invalid)? == media.sha256()
                    && raw.frame_count == media.media().frames() =>
            {
                Ok(Some(MarkerChannels::Known(
                    match media.media().channels() {
                        otohane_plan::bundle::Channels::Mono => 1,
                        otohane_plan::bundle::Channels::Stereo => 2,
                    },
                )))
            }
            _ => Err(invalid("analysis marker does not match the input snapshot")),
        }
    }

    fn bind(
        self,
        expected: &SourceBinding,
        marker_channels: Option<MarkerChannels>,
    ) -> io::Result<(
        AnalysisSet,
        DialoguePositions,
        Option<Vec<SourceAsrSegment>>,
    )> {
        let clock = expected.clock();
        let extent = SourceRange::from_values(clock, 0, expected.frame_count()).map_err(invalid)?;
        if self.schema != SCHEMA
            || self.work_id != expected.work_id().as_str()
            || self.track_id != expected.track_id().as_str()
            || self.source.source_id != expected.source_id().as_str()
            || self.source.sample_rate != clock.rate().hz()
            || self.source.frame_count != expected.frame_count()
            || ContentHash::parse_hex(&self.source.sha256).map_err(invalid)? != expected.sha256()
        {
            return Err(invalid("analysis source does not match the input snapshot"));
        }
        let marker = self
            .marker
            .map(|raw| {
                if raw.sample_rate != clock.rate().hz() {
                    return Err(invalid("analysis marker clock does not match the source"));
                }
                MarkerBinding::parse(raw.media_id, raw.sha256, clock, raw.frame_count, expected)
                    .map_err(invalid)
            })
            .transpose()?;
        for revision in [
            self.provenance.script_revision,
            self.provenance.observation_revision,
            self.provenance.rule_revision,
            self.provenance.profile_revision,
        ] {
            check_text(&revision, "analysis provenance")?;
        }
        let mut dialogue = BTreeSet::new();
        for line in &self.dialogue {
            check_id(&line.dialogue_id)?;
            check_text(&line.text, "dialogue text")?;
            if !dialogue.insert(line.dialogue_id.as_str()) {
                return Err(invalid("duplicate dialogue id"));
            }
        }
        let mut observations = BTreeMap::new();
        for observation in &self.observations {
            observation.validate(extent, &dialogue, marker_channels)?;
            if observations
                .insert(observation.observation_id.as_str(), observation)
                .is_some()
            {
                return Err(invalid("duplicate observation id"));
            }
        }
        let mut dialogue_positions: DialoguePositions = BTreeMap::new();
        let mut source_asr = None;
        let mut raw_asr_segments = Vec::new();
        for observation in &self.observations {
            let Some(segments) = &observation.segments else {
                continue;
            };
            let source = source_asr.get_or_insert_with(Vec::new);
            let offset = raw_asr_segments.len();
            raw_asr_segments.extend(segments);
            for (index, segment) in segments.iter().enumerate() {
                let dialogue_id = segment
                    .dialogue_id
                    .as_ref()
                    .filter(|_| segment.position_verified);
                let range = match SourceRange::from_values(clock, segment.start, segment.end) {
                    Ok(range) => range,
                    Err(error) if dialogue_id.is_some() => return Err(invalid(error)),
                    Err(_) => continue,
                };
                if let Some(id) = dialogue_id {
                    dialogue_positions
                        .entry(id.clone())
                        .or_default()
                        .push(range);
                }
                source.push(SourceAsrSegment {
                    asr_index: offset + index,
                    id: segment.observation_id.clone(),
                    range,
                    text: segment.text.clone(),
                    dialogue_id: dialogue_id.cloned(),
                    raw_dialogue_id: segment.dialogue_id.clone(),
                    position_verified: segment.position_verified,
                });
            }
        }
        for recovered in &self.recovered_dialogue_positions {
            check_id(&recovered.dialogue_id)?;
            if !dialogue.contains(recovered.dialogue_id.as_str())
                || recovered.mean_probability_x10000 > 10_000
                || recovered.supported_tokens > recovered.total_tokens
                || recovered.total_tokens == 0
            {
                return Err(invalid("invalid recovered dialogue position"));
            }
            let frames = |[start, end]: [i64; 2]| {
                SourceRange::from_values(clock, start, end).map_err(invalid)
            };
            let (lexical, retained, missing) = (
                frames(recovered.lexical)?,
                frames(recovered.retained)?,
                frames(recovered.missing)?,
            );
            let prefix = recovered.kind == MarkerRecoveryKind::Prefix;
            if !extent.contains(retained).map_err(invalid)?
                || !retained.contains(lexical).map_err(invalid)?
                || !lexical.contains(missing).map_err(invalid)?
                || prefix != recovered.original_coarse.is_some()
                || prefix == recovered.original_asr_indices.is_empty()
                || !recovered
                    .original_asr_indices
                    .windows(2)
                    .all(|indices| indices[0] < indices[1])
            {
                return Err(invalid("recovered dialogue range is outside the source"));
            }
            if let Some(coarse) = recovered.original_coarse {
                let coarse = frames(coarse)?;
                if !extent.contains(coarse).map_err(invalid)?
                    || !lexical.intersects(coarse).map_err(invalid)?
                    || lexical.start().value() >= coarse.start().value()
                    || missing.end().value() > coarse.end().value()
                {
                    return Err(invalid(
                        "recovered dialogue does not continue its ASR reading",
                    ));
                }
                for index in &recovered.original_asr_indices {
                    let segment = raw_asr_segments.get(*index).ok_or_else(|| {
                        invalid("recovered dialogue ASR reference does not exist")
                    })?;
                    let range = frames([segment.start, segment.end])?;
                    if !range.intersects(coarse).map_err(invalid)?
                        || segment
                            .dialogue_id
                            .as_deref()
                            .is_some_and(|id| id != recovered.dialogue_id)
                    {
                        return Err(invalid(
                            "recovered dialogue ASR reference differs from the original reading",
                        ));
                    }
                }
            }
            let emission = observed(
                &observations,
                &recovered.emission_id,
                ObservationKind::CtcEmissions,
            )?;
            let alignment = observed(
                &observations,
                &recovered.alignment_id,
                ObservationKind::CtcAlignment,
            )?;
            let emission_range = frames([emission.start, emission.end])?;
            let alignment_range = frames([alignment.start, alignment.end])?;
            if !emission_range.contains(alignment_range).map_err(invalid)?
                || !alignment_range.contains(lexical).map_err(invalid)?
            {
                return Err(invalid(
                    "recovered dialogue is outside its CTC observations",
                ));
            }
            dialogue_positions
                .entry(recovered.dialogue_id.clone())
                .or_default()
                .push(lexical);
        }
        let mut evidence_ids = BTreeSet::new();
        for item in self.independent_gap_evidence {
            check_id(&item.observation_id)?;
            check_text(&item.reason, "independent gap reason")?;
            validate_origin(
                Some(item.origin),
                item.cache_key.as_deref(),
                "invalid independent gap origin",
            )?;
            let range = item.range.bind(clock)?;
            if !extent.contains(range).map_err(invalid)?
                || !matches!(
                    item.kind.as_str(),
                    "non_performance" | "conflicting_alignment"
                )
                || item.candidate_ids.is_empty()
                || observations.contains_key(item.observation_id.as_str())
                || !evidence_ids.insert(item.observation_id)
            {
                return Err(invalid("invalid independent gap evidence"));
            }
            for id in item.candidate_ids {
                if !self.candidates.iter().any(|candidate| matches!(candidate,
                    Candidate::Range(CandidateInput { id: candidate_id, start, end })
                        if candidate_id == &id && *start < range.end().value() && range.start().value() < *end
                )) {
                    return Err(invalid("independent gap evidence names an unrelated candidate"));
                }
            }
        }
        let candidate_groups = self
            .candidate_groups
            .into_iter()
            .map(|group| group.bind(clock, &dialogue, &observations))
            .collect::<io::Result<_>>()?;
        let input = AnalysisSet {
            binding: expected.clone(),
            marker,
            candidates: self
                .candidates
                .into_iter()
                .map(|Candidate::Range(input)| input)
                .collect(),
            candidate_groups,
            candidate_edges: self.candidate_edges,
            candidate_ranges: self.candidate_ranges,
        };
        input.validate().map_err(invalid)?;
        Ok((input, dialogue_positions, source_asr))
    }
}

#[derive(Clone, Copy)]
enum MarkerChannels {
    Known(u32),
    Archived,
}

impl MarkerChannels {
    fn contains(self, channel: u32) -> bool {
        match self {
            Self::Known(count) => channel < count,
            Self::Archived => channel < 2,
        }
    }
}

impl Observation {
    fn validate(
        &self,
        extent: SourceRange,
        dialogue: &BTreeSet<&str>,
        marker_channels: Option<MarkerChannels>,
    ) -> io::Result<()> {
        check_id(&self.observation_id)?;
        let range =
            SourceRange::from_values(extent.clock(), self.start, self.end).map_err(invalid)?;
        if !extent.contains(range).map_err(invalid)? {
            return Err(invalid("observation lies outside the source"));
        }
        match self.state {
            State::Observed if self.reason.is_some() || self.code.is_some() => {
                return Err(invalid("observed record has failure details"))
            }
            State::NotObserved => {
                if self.method.is_some()
                    || self.origin.is_some()
                    || self.provenance.is_some()
                    || self.cache_key.is_some()
                    || self.code.is_some()
                {
                    return Err(invalid("unattempted observation has acquisition details"));
                }
            }
            State::Failed => {
                check_text(
                    self.code.as_deref().unwrap_or_default(),
                    "observation failure code",
                )?;
            }
            State::Observed => (),
        }
        if self.state != State::Observed {
            check_text(
                self.reason.as_deref().unwrap_or_default(),
                "observation absence reason",
            )?;
        }
        if self.state != State::NotObserved {
            let method = self
                .method
                .as_ref()
                .ok_or_else(|| invalid("missing observation method"))?;
            validate_method(method, self.kind)?;
            validate_origin(
                self.origin,
                self.cache_key.as_deref(),
                "invalid observation origin or replay key",
            )?;
        }
        if let Some(pulses) = &self.pulses {
            let channels =
                marker_channels.ok_or_else(|| invalid("pulse record has no Marker input"))?;
            if self.state != State::Observed || self.kind != ObservationKind::Marker {
                return Err(invalid("only observed Marker has pulses"));
            }
            let mut prior = None;
            for pulse in pulses {
                let covered = SourceRange::from_values(range.clock(), pulse.start, pulse.end)
                    .map_err(invalid)?;
                let at = range.clock().at(pulse.at).map_err(invalid)?;
                let key = (at.value(), pulse.channel);
                if !range.contains(covered).map_err(invalid)?
                    || !covered.contains_point(at).map_err(invalid)?
                    || !channels.contains(pulse.channel)
                    || prior.is_some_and(|prior| prior >= key)
                {
                    return Err(invalid(
                        "Marker pulse exceeds its observation range or channel",
                    ));
                }
                prior = Some(key);
            }
        }
        if let Some(segments) = &self.segments {
            if self.state != State::Observed || self.kind != ObservationKind::Asr {
                return Err(invalid("only observed ASR has segments"));
            }
            let mut ids = BTreeSet::new();
            let mut prior = self.start;
            for segment in segments {
                check_id(&segment.observation_id)?;
                check_text(&segment.text, "ASR segment text")?;
                check_text(&segment.classification, "ASR classification")?;
                if segment.position_verified {
                    SourceRange::from_values(range.clock(), segment.start, segment.end)
                        .map_err(invalid)?;
                }
                if segment.start < prior
                    || segment.start > self.end
                    || segment.end < self.start
                    || segment.end > self.end
                    || !ids.insert(&segment.observation_id)
                    || segment
                        .dialogue_id
                        .as_deref()
                        .is_some_and(|id| !dialogue.contains(id))
                {
                    return Err(invalid("invalid ASR segment identity or source order"));
                }
                prior = segment.start;
            }
        }
        Ok(())
    }
}

fn validate_origin(origin: Option<Origin>, key: Option<&str>, error: &str) -> io::Result<()> {
    match (origin, key) {
        (Some(Origin::Live), None) => Ok(()),
        (Some(Origin::Replay), Some(key)) => {
            ContentHash::parse_hex(key).map(|_| ()).map_err(invalid)
        }
        _ => Err(invalid(error)),
    }
}

fn validate_method(checked: &MethodIdentity, kind: ObservationKind) -> io::Result<()> {
    if kind == ObservationKind::Envelope {
        for name in ["window_samples", "hop_samples"] {
            if checked
                .parameters
                .get(name)
                .and_then(|value| value.parse::<u64>().ok())
                .is_none_or(|value| value == 0)
            {
                return Err(invalid(format!("envelope has no positive {name}")));
            }
        }
    }
    Ok(())
}

impl DiscoveryGroup {
    fn bind(
        self,
        clock: Clock<Source>,
        dialogue: &BTreeSet<&str>,
        observations: &BTreeMap<&str, &Observation>,
    ) -> io::Result<DiscoveryGroupInput> {
        check_text(&self.reason, "discovery group reason")?;
        if let DiscoveryGroupKind::Take { dialogue_id, .. }
        | DiscoveryGroupKind::DialogueKeep { dialogue_id, .. } = &self.kind
        {
            require_dialogue(dialogue_id, dialogue)?;
        }
        let kind = self
            .kind
            .try_map_evidence(|evidence| bind_evidence(evidence, clock, observations))?;
        Ok(DiscoveryGroupInput {
            id: self.group_id,
            kind,
        })
    }
}

fn bind_evidence(
    evidence: GroupEvidence,
    clock: Clock<Source>,
    observations: &BTreeMap<&str, &Observation>,
) -> io::Result<SpanGroupEvidence> {
    let asr = observed(observations, evidence.asr_id.as_str(), ObservationKind::Asr)?;
    observed(
        observations,
        evidence.envelope_id.as_str(),
        ObservationKind::Envelope,
    )?;
    evidence.try_map_ranges(|range, index| {
        if let Some(index) = index {
            let found = asr
                .segments
                .as_ref()
                .and_then(|segments| segments.get(index))
                .ok_or_else(|| invalid("span group ASR reference does not exist"))?;
            if !found.position_verified || (found.start, found.end) != (range.start, range.end) {
                return Err(invalid(
                    "span group ASR reference differs from the verified segment",
                ));
            }
        }
        range.bind(clock)
    })
}

impl Frames {
    fn bind(self, clock: Clock<Source>) -> io::Result<SourceRange> {
        SourceRange::from_values(clock, self.start, self.end).map_err(invalid)
    }
}

fn observed<'a>(
    observations: &BTreeMap<&str, &'a Observation>,
    id: &str,
    kind: ObservationKind,
) -> io::Result<&'a Observation> {
    observations
        .get(id)
        .copied()
        .filter(|record| record.state == State::Observed && record.kind == kind)
        .ok_or_else(|| invalid(format!("missing observed evidence {id}")))
}

fn require_dialogue(id: &str, known: &BTreeSet<&str>) -> io::Result<()> {
    if !known.contains(id) {
        return Err(invalid(format!("unknown dialogue {id}")));
    }
    Ok(())
}

fn check_id(id: &str) -> io::Result<Id> {
    Id::parse(id.into()).map_err(invalid)
}

fn check_text(text: &str, description: &str) -> io::Result<()> {
    if text.trim().is_empty() {
        return Err(invalid(format!("missing {description}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_group_roundtrips_optional_take_candidate() {
        let scoped = DiscoveryGroupKind::Span {
            candidate_id: "inside-cue-L1-1-2".into(),
            take_candidate_id: Some("take-L1-0-9".into()),
        };
        let json = serde_json::to_value(&scoped).unwrap();
        assert_eq!(json["take_candidate_id"], "take-L1-0-9");
        let back: DiscoveryGroupKind = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back,
            DiscoveryGroupKind::Span {
                take_candidate_id: Some(ref id),
                ..
            } if id == "take-L1-0-9"
        ));

        let plain = DiscoveryGroupKind::Span {
            candidate_id: "outside-L1-1-2".into(),
            take_candidate_id: None,
        };
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("take_candidate_id").is_none());
        let back: DiscoveryGroupKind = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back,
            DiscoveryGroupKind::Span {
                take_candidate_id: None,
                ..
            }
        ));
        assert!(
            serde_json::from_value::<DiscoveryGroupKind>(serde_json::json!({
                "kind": "span",
                "candidate_ids": ["c"],
                "take_candidate_id": null,
            }))
            .is_err()
        );
    }
}
