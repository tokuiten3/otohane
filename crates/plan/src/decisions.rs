use crate::{
    interval::{DisjointSpans, SourceRange},
    time::{Clock, Source, SourceFrame},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

pub const ANALYSIS_SCHEMA: &str = "otohane.analysis.v3";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionError {
    Invalid(&'static str),
    UnknownId(String),
    DuplicateId(String),
    Geometry(crate::Error),
}
impl fmt::Display for DecisionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}
impl std::error::Error for DecisionError {}
impl From<crate::Error> for DecisionError {
    fn from(e: crate::Error) -> Self {
        Self::Geometry(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub struct Id(String);

impl<'de> serde::Deserialize<'de> for Id {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
impl Id {
    pub fn parse(text: String) -> Result<Self, DecisionError> {
        if text.is_empty() || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(DecisionError::Invalid("empty or whitespace-containing id"));
        }
        Ok(Self(text))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone)]
pub struct BindingInput {
    pub work_id: String,
    pub track_id: String,
    pub source_id: String,
    pub sha256: String,
    pub clock: Clock<Source>,
    pub frame_count: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct VoiceKey {
    pub track: Id,
    pub speaker: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBinding {
    work_id: Id,
    voice: VoiceKey,
    source_id: Id,
    sha256: String,
    clock: Clock<Source>,
    frame_count: i64,
}
impl SourceBinding {
    pub fn parse(raw: BindingInput) -> Result<Self, DecisionError> {
        if raw.frame_count <= 0
            || raw.sha256.len() != 64
            || !raw.sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(DecisionError::Invalid("source extent or sha256"));
        }
        let speaker = raw
            .source_id
            .strip_prefix(&format!("{}_{}:voice:", raw.work_id, raw.track_id))
            .and_then(|suffix| suffix.strip_suffix(":edit"))
            .map(|name| Id::parse(name.into()))
            .transpose()?;
        Ok(Self {
            work_id: Id::parse(raw.work_id)?,
            voice: VoiceKey {
                track: Id::parse(raw.track_id)?,
                speaker,
            },
            source_id: Id::parse(raw.source_id)?,
            sha256: raw.sha256.to_ascii_lowercase(),
            clock: raw.clock,
            frame_count: raw.frame_count,
        })
    }
    pub fn clock(&self) -> Clock<Source> {
        self.clock
    }
    pub fn frame_count(&self) -> i64 {
        self.frame_count
    }
    pub fn work_id(&self) -> &Id {
        &self.work_id
    }
    pub fn track_id(&self) -> &Id {
        &self.voice.track
    }
    pub fn with_speaker(mut self, speaker: Id) -> Self {
        self.voice.speaker = Some(speaker);
        self
    }
    pub fn clip_id(&self, kind: &str, index: usize) -> String {
        match &self.voice.speaker {
            Some(speaker) => format!("{kind}-{}-{:03}", speaker.as_str(), index + 1),
            None => format!("{kind}-{:03}", index + 1),
        }
    }
    pub fn voice(&self) -> &VoiceKey {
        &self.voice
    }
    pub fn source_id(&self) -> &Id {
        &self.source_id
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerBinding {
    media_id: Id,
    sha256: String,
    clock: Clock<Source>,
    frame_count: i64,
}
impl MarkerBinding {
    pub fn parse(
        media_id: String,
        sha256: String,
        clock: Clock<Source>,
        frame_count: i64,
        source: &SourceBinding,
    ) -> Result<Self, DecisionError> {
        if clock != source.clock
            || frame_count != source.frame_count
            || sha256.len() != 64
            || !sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(DecisionError::Invalid(
                "marker binding must match source clock and extent",
            ));
        }
        Ok(Self {
            media_id: Id::parse(media_id)?,
            sha256: sha256.to_ascii_lowercase(),
            clock,
            frame_count,
        })
    }
    pub fn media_id(&self) -> &Id {
        &self.media_id
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub(crate) fn matches_source(&self, source: &SourceBinding) -> bool {
        self.clock == source.clock && self.frame_count == source.frame_count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointEdge {
    Inside,
    Start,
    End,
}
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateInput {
    #[serde(rename = "candidate_id")]
    pub id: String,
    pub start: i64,
    pub end: i64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePoint {
    sample: SourceFrame,
    range_id: Id,
    range: SourceRange,
    edge: PointEdge,
}
impl SourcePoint {
    pub fn on_range(
        sample: SourceFrame,
        range_id: Id,
        range: SourceRange,
    ) -> Result<Self, DecisionError> {
        let edge = if sample == range.start() {
            PointEdge::Start
        } else if sample == range.end() {
            PointEdge::End
        } else if range.contains_point(sample)? {
            PointEdge::Inside
        } else {
            return Err(DecisionError::Invalid(
                "point does not match attached range",
            ));
        };
        Ok(Self {
            sample,
            range_id,
            range,
            edge,
        })
    }
    pub fn sample(&self) -> SourceFrame {
        self.sample
    }
    pub fn range(&self) -> SourceRange {
        self.range
    }
    pub fn range_id(&self) -> &Id {
        &self.range_id
    }
    pub fn edge(&self) -> PointEdge {
        self.edge
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct AsrSegmentRef<R = SourceRange> {
    pub index: usize,
    pub range: R,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct SpanGroupEvidence<R = SourceRange> {
    pub range: R,
    pub asr_id: Id,
    pub envelope_id: Id,
    pub left_asr: Option<AsrSegmentRef<R>>,
    pub right_asr: Option<AsrSegmentRef<R>>,
    pub marker: EvidenceState,
    pub alignment: EvidenceState,
    pub acoustic: EvidenceState,
}

impl<R> SpanGroupEvidence<R> {
    pub fn try_map_ranges<T, E>(
        self,
        mut map: impl FnMut(R, Option<usize>) -> Result<T, E>,
    ) -> Result<SpanGroupEvidence<T>, E> {
        let range = map(self.range, None)?;
        let mut segment = |reference: AsrSegmentRef<R>| {
            Ok(AsrSegmentRef {
                index: reference.index,
                range: map(reference.range, Some(reference.index))?,
            })
        };
        Ok(SpanGroupEvidence {
            range,
            asr_id: self.asr_id,
            envelope_id: self.envelope_id,
            left_asr: self.left_asr.map(&mut segment).transpose()?,
            right_asr: self.right_asr.map(segment).transpose()?,
            marker: self.marker,
            alignment: self.alignment,
            acoustic: self.acoustic,
        })
    }
}

mod single_candidate {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(id: &str, serializer: S) -> Result<S::Ok, S::Error> {
        [id].serialize(serializer)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(decoder: D) -> Result<String, D::Error> {
        let [id] = <[String; 1]>::deserialize(decoder)?;
        Ok(id)
    }
}

fn present_scope<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(decoder).map(Some)
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiscoveryGroupKindInput<E = SpanGroupEvidence> {
    Take {
        dialogue_id: String,
        candidate_ids: Vec<String>,
    },
    Span {
        #[serde(rename = "candidate_ids", with = "single_candidate")]
        candidate_id: String,
        #[serde(
            default,
            deserialize_with = "present_scope",
            skip_serializing_if = "Option::is_none"
        )]
        take_candidate_id: Option<String>,
    },
    SpanGroup {
        candidate_ids: Vec<String>,
        evidence: E,
    },
    DialogueKeep {
        dialogue_id: String,
        candidate_ids: Vec<String>,
    },
    MoveBefore {
        candidate_ids: Vec<String>,
        before_candidate_ids: Vec<String>,
    },
}

impl<E> DiscoveryGroupKindInput<E> {
    pub fn try_map_evidence<T, X>(
        self,
        map: impl FnOnce(E) -> Result<T, X>,
    ) -> Result<DiscoveryGroupKindInput<T>, X> {
        use DiscoveryGroupKindInput::*;
        Ok(match self {
            Take {
                dialogue_id,
                candidate_ids,
            } => Take {
                dialogue_id,
                candidate_ids,
            },
            Span {
                candidate_id,
                take_candidate_id,
            } => Span {
                candidate_id,
                take_candidate_id,
            },
            SpanGroup {
                candidate_ids,
                evidence,
            } => SpanGroup {
                candidate_ids,
                evidence: map(evidence)?,
            },
            DialogueKeep {
                dialogue_id,
                candidate_ids,
            } => DialogueKeep {
                dialogue_id,
                candidate_ids,
            },
            MoveBefore {
                candidate_ids,
                before_candidate_ids,
            } => MoveBefore {
                candidate_ids,
                before_candidate_ids,
            },
        })
    }
}
#[derive(Debug, Clone)]
pub struct DiscoveryGroupInput {
    pub id: String,
    pub kind: DiscoveryGroupKindInput,
}
#[derive(Debug, Clone)]
pub struct AnalysisSet {
    pub binding: SourceBinding,
    pub marker: Option<MarkerBinding>,
    pub candidates: Vec<CandidateInput>,
    pub candidate_groups: Vec<DiscoveryGroupInput>,
    pub candidate_edges: Vec<i64>,
    pub candidate_ranges: Vec<[i64; 2]>,
}
impl AnalysisSet {
    pub fn validate(&self) -> Result<(), DecisionError> {
        let binding = &self.binding;
        let mut candidates = BTreeMap::new();
        for CandidateInput { id, start, end } in &self.candidates {
            if *end > binding.frame_count {
                return Err(DecisionError::Invalid("range exceeds source"));
            }
            insert_unique(
                &mut candidates,
                Id::parse(id.clone())?,
                SourceRange::from_values(binding.clock, *start, *end)?,
            )?;
        }
        if self
            .candidate_edges
            .iter()
            .any(|&edge| !(0..=binding.frame_count).contains(&edge))
            || self
                .candidate_edges
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(DecisionError::Invalid("invalid candidate edges"));
        }
        if self
            .candidate_ranges
            .iter()
            .any(|&[start, end]| start < 0 || start >= end || end > binding.frame_count)
            || self
                .candidate_ranges
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(DecisionError::Invalid("invalid candidate ranges"));
        }
        use DiscoveryGroupKindInput::*;
        let mut groups = BTreeMap::new();
        let mut subjects = BTreeSet::new();
        let mut grouped_candidates = BTreeSet::new();
        let mut take_owners = BTreeMap::<Id, usize>::new();
        let mut take_ranges = BTreeMap::<(i64, i64), BTreeSet<Id>>::new();
        let mut scopes = Vec::new();
        for input in &self.candidate_groups {
            insert_unique(&mut groups, Id::parse(input.id.clone())?, ())?;
            let is_take = matches!(input.kind, Take { .. });
            match &input.kind {
                Take {
                    dialogue_id,
                    candidate_ids,
                }
                | DialogueKeep {
                    dialogue_id,
                    candidate_ids,
                } => {
                    if !subjects.insert((is_take, Id::parse(dialogue_id.clone())?)) {
                        return Err(DecisionError::Invalid(
                            "duplicate group for one semantic target",
                        ));
                    }
                    for id in candidate_set(&candidates, candidate_ids)? {
                        if is_take {
                            let range = candidates[&id];
                            *take_owners.entry(id.clone()).or_default() += 1;
                            take_ranges
                                .entry((range.start().value(), range.end().value()))
                                .or_default()
                                .insert(id);
                        }
                    }
                }
                Span {
                    candidate_id,
                    take_candidate_id: None,
                } => {
                    get_range(&candidates, &Id::parse(candidate_id.clone())?)?;
                }
                Span {
                    candidate_id,
                    take_candidate_id: Some(take_candidate_id),
                } => {
                    let span = get_range(&candidates, &Id::parse(candidate_id.clone())?)?;
                    let take = Id::parse(take_candidate_id.clone())?;
                    scopes.push((span, get_range(&candidates, &take)?, take));
                }
                SpanGroup {
                    candidate_ids,
                    evidence,
                } => {
                    let ids = candidate_set(&candidates, candidate_ids)?;
                    validate_span_group(binding, &candidates, &ids, evidence)?;
                    if ids.into_iter().any(|id| !grouped_candidates.insert(id)) {
                        return Err(DecisionError::Invalid(
                            "candidate belongs to multiple span groups",
                        ));
                    }
                }
                MoveBefore {
                    candidate_ids,
                    before_candidate_ids,
                } => {
                    candidate_set(&candidates, candidate_ids)?;
                    candidate_set(&candidates, before_candidate_ids)?;
                }
            }
        }
        for (span, range, take) in scopes {
            match take_owners.get(&take) {
                None => {
                    return Err(DecisionError::Invalid(
                        "span take scope is not a take candidate",
                    ))
                }
                Some(1) => (),
                _ => return Err(DecisionError::Invalid("span take scope is ambiguous")),
            }
            if span == range || !range.contains(span)? {
                return Err(DecisionError::Invalid(
                    "span within take must be strictly inside the take",
                ));
            }
            if take_ranges[&(range.start().value(), range.end().value())].len() > 1 {
                return Err(DecisionError::Invalid("span take scope range is ambiguous"));
            }
        }
        Ok(())
    }
}

fn validate_span_group(
    binding: &SourceBinding,
    candidates: &BTreeMap<Id, SourceRange>,
    group: &BTreeSet<Id>,
    evidence: &SpanGroupEvidence,
) -> Result<(), DecisionError> {
    let extent = SourceRange::from_values(binding.clock, 0, binding.frame_count)?;
    if !extent.contains(evidence.range)? {
        return Err(DecisionError::Invalid("span group evidence exceeds source"));
    }
    for reference in [&evidence.left_asr, &evidence.right_asr]
        .into_iter()
        .flatten()
    {
        if !extent.contains(reference.range)? {
            return Err(DecisionError::Invalid(
                "span group ASR reference exceeds source",
            ));
        }
    }
    if evidence
        .left_asr
        .as_ref()
        .is_some_and(|left| left.range.end().value() > evidence.range.start().value())
        || evidence
            .right_asr
            .as_ref()
            .is_some_and(|right| right.range.start().value() < evidence.range.end().value())
        || matches!((&evidence.left_asr, &evidence.right_asr), (Some(left), Some(right)) if left.index >= right.index)
    {
        return Err(DecisionError::Invalid(
            "span group ASR references must flank the gap in source order",
        ));
    }
    let mut spans = Vec::with_capacity(group.len());
    for id in group {
        let range = get_range(candidates, id)?;
        if !evidence.range.contains(range)? {
            return Err(DecisionError::Invalid(
                "span group candidate lies outside the gap",
            ));
        }
        spans.push(range);
    }
    DisjointSpans::new(binding.clock, spans)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanAction {
    Keep,
    Delete,
    Review,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceState {
    Agree,
    Disagree,
    Unavailable,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Review,
    Stop,
    Report,
}
#[derive(Debug, Clone)]
pub struct FindingInput {
    pub id: String,
    pub fingerprint: String,
    pub severity: Severity,
}
#[derive(Debug, Clone)]
pub struct FindingRegistry {
    entries: BTreeMap<Id, (String, Severity)>,
}
impl FindingRegistry {
    pub fn parse(findings: Vec<FindingInput>) -> Result<Self, DecisionError> {
        let mut entries = BTreeMap::new();
        for f in findings {
            nonempty(&f.fingerprint, "empty finding fingerprint")?;
            insert_unique(&mut entries, Id::parse(f.id)?, (f.fingerprint, f.severity))?;
        }
        Ok(Self { entries })
    }

    pub fn validate_acceptance(&self, id: &Id, fingerprint: &str) -> Result<(), DecisionError> {
        let (expected, severity) = self
            .entries
            .get(id)
            .ok_or_else(|| DecisionError::UnknownId(id.0.clone()))?;
        if expected != fingerprint || *severity != Severity::Review {
            return Err(DecisionError::Invalid(
                "accept requires exact review finding",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpan {
    pub range: SourceRange,
    pub action: SpanAction,
    pub borrowable_deletion: bool,
}
impl ResolvedSpan {
    pub fn new(range: SourceRange, action: SpanAction, borrowable_deletion: bool) -> Self {
        Self {
            range,
            action,
            borrowable_deletion,
        }
    }
}
fn nonempty(text: &str, error: &'static str) -> Result<(), DecisionError> {
    if text.trim().is_empty() {
        Err(DecisionError::Invalid(error))
    } else {
        Ok(())
    }
}
fn insert_unique<T>(map: &mut BTreeMap<Id, T>, id: Id, value: T) -> Result<(), DecisionError> {
    if map.contains_key(&id) {
        return Err(DecisionError::DuplicateId(id.0));
    }
    map.insert(id, value);
    Ok(())
}
fn get_range(
    candidates: &BTreeMap<Id, SourceRange>,
    id: &Id,
) -> Result<SourceRange, DecisionError> {
    candidates
        .get(id)
        .copied()
        .ok_or_else(|| DecisionError::UnknownId(id.0.clone()))
}
fn id_set(ids: &[String]) -> Result<BTreeSet<Id>, DecisionError> {
    let mut set = BTreeSet::new();
    for text in ids {
        let id = Id::parse(text.clone())?;
        if !set.insert(id.clone()) {
            return Err(DecisionError::DuplicateId(id.0));
        }
    }
    Ok(set)
}
fn candidate_set(
    candidates: &BTreeMap<Id, SourceRange>,
    ids: &[String],
) -> Result<BTreeSet<Id>, DecisionError> {
    let set = id_set(ids)?;
    if set.is_empty() {
        return Err(DecisionError::Invalid("empty discovery group"));
    }
    for id in &set {
        get_range(candidates, id)?;
    }
    Ok(set)
}
