use crate::{
    interval::SourceRange,
    snapshot::ContentHash,
    time::{Clock, Source, SourceFrame},
};
use std::{collections::BTreeMap, fmt};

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
    sha256: ContentHash,
    clock: Clock<Source>,
    frame_count: i64,
}
impl SourceBinding {
    pub fn parse(raw: BindingInput) -> Result<Self, DecisionError> {
        let sha256 = ContentHash::parse_hex(&raw.sha256)
            .ok()
            .filter(|_| raw.frame_count > 0)
            .ok_or(DecisionError::Invalid("source extent or sha256"))?;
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
            sha256,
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
    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerBinding {
    media_id: Id,
    sha256: ContentHash,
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
        let sha256 = ContentHash::parse_hex(&sha256)
            .ok()
            .filter(|_| clock == source.clock && frame_count == source.frame_count)
            .ok_or(DecisionError::Invalid(
                "marker binding must match source clock and extent",
            ))?;
        Ok(Self {
            media_id: Id::parse(media_id)?,
            sha256,
            clock,
            frame_count,
        })
    }
    pub fn media_id(&self) -> &Id {
        &self.media_id
    }
    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
    pub(crate) fn matches_source(&self, source: &SourceBinding) -> bool {
        self.clock == source.clock && self.frame_count == source.frame_count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PointEdge {
    Start,
    End,
    Inside,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanAction {
    Keep,
    Delete,
    Review,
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
pub(crate) fn insert_unique<T>(
    map: &mut BTreeMap<Id, T>,
    id: Id,
    value: T,
) -> Result<(), DecisionError> {
    if map.contains_key(&id) {
        return Err(DecisionError::DuplicateId(id.0));
    }
    map.insert(id, value);
    Ok(())
}
