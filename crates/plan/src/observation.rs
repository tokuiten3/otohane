use crate::{
    bundle::{Channels, MediaId},
    decisions::Id,
    interval::{DisjointSpans, SourceRange},
    snapshot::{id, nonempty, AudioRole, ContentHash, InputSnapshot, VersionedContent},
    time::{Source, SourceFrame},
    Error, Result,
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MethodIdentityInput {
    pub implementation: VersionedContent,
    #[serde(deserialize_with = "unique_map")]
    pub parameters: BTreeMap<String, String>,
    pub parameters_hash: ContentHash,
    #[serde(deserialize_with = "unique_map")]
    pub models: BTreeMap<String, ModelIdentity>,
    pub runtime: VersionedContent,
    pub provider: String,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "MethodIdentityInput")]
pub struct MethodIdentity(MethodIdentityInput);
impl std::ops::Deref for MethodIdentity {
    type Target = MethodIdentityInput;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelIdentity {
    Known { sha256: ContentHash },
    Unknown { reason: String },
}
impl TryFrom<MethodIdentityInput> for MethodIdentity {
    type Error = Error;
    fn try_from(raw: MethodIdentityInput) -> Result<Self> {
        Self::new(raw)
    }
}
impl MethodIdentity {
    pub fn new(raw: MethodIdentityInput) -> Result<Self> {
        nonempty(&raw.provider)?;
        for (key, value) in &raw.parameters {
            nonempty(key)?;
            nonempty(value)?;
        }
        for (name, model) in &raw.models {
            nonempty(name)?;
            match model {
                ModelIdentity::Known { sha256: hash } if hash.as_bytes() == &[0; 32] => {
                    return Err(Error::Invalid("zero model SHA sentinel"))
                }
                ModelIdentity::Unknown { reason } => nonempty(reason)?,
                ModelIdentity::Known { .. } => {}
            }
        }
        Ok(Self(raw))
    }
    pub fn models_are_known(&self) -> bool {
        self.models
            .values()
            .all(|m| matches!(m, ModelIdentity::Known { sha256: _ }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationKind {
    Asr,
    CtcEmissions,
    CtcAlignment,
    Envelope,
    Marker,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservationAbsence {
    NotRequested,
    NotApplicable { reason: String },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationFailure {
    pub kind: ObservationFailureKind,
    pub code: String,
    pub reason: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationFailureKind {
    Unavailable,
    ExecutionFailed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservationOrigin {
    Live,
    Replay { cache_key: ContentHash },
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationProvenanceInput {
    #[serde(deserialize_with = "unique_map")]
    pub environment: BTreeMap<String, String>,
    #[serde(deserialize_with = "unique_map")]
    pub output_hashes: BTreeMap<String, ContentHash>,
    pub raw_identity: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "ObservationProvenanceInput")]
pub struct ObservationProvenance(ObservationProvenanceInput);
impl std::ops::Deref for ObservationProvenance {
    type Target = ObservationProvenanceInput;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl TryFrom<ObservationProvenanceInput> for ObservationProvenance {
    type Error = Error;
    fn try_from(raw: ObservationProvenanceInput) -> Result<Self> {
        Self::new(raw)
    }
}
impl ObservationProvenance {
    pub fn new(raw: ObservationProvenanceInput) -> Result<Self> {
        for (key, value) in &raw.environment {
            nonempty(key)?;
            nonempty(value)?;
        }
        for key in raw.output_hashes.keys() {
            nonempty(key)?;
        }
        if let Some(raw_identity) = &raw.raw_identity {
            nonempty(raw_identity)?;
        }
        Ok(Self(raw))
    }
    pub fn raw_identity(&self) -> Option<&str> {
        self.raw_identity.as_deref()
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationState<T> {
    NotObserved {
        requested: ObservationKind,
        reason: ObservationAbsence,
    },
    Failed {
        requested: ObservationKind,
        failure: ObservationFailure,
    },
    Observed(T),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationSubject {
    pub role: AudioRole,
    pub media_id: Option<MediaId>,
    pub range: SourceRange,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrPositionEvidence {
    ProviderVerified,
    Unverified,
}
pub const ASR_MIN_CTC_SCORE: f64 = 0.20;
pub const LINE_READING_MIN_CTC_SCORE: f64 = 0.60;
pub const ASR_MAX_MORA_PER_SECOND: u32 = 14;

pub fn asr_position_from_metrics(score: f64, mora_per_s: Option<f64>) -> AsrPositionEvidence {
    if score.is_finite()
        && score >= ASR_MIN_CTC_SCORE
        && mora_per_s
            .is_some_and(|speed| (0.0..=f64::from(ASR_MAX_MORA_PER_SECOND)).contains(&speed))
    {
        AsrPositionEvidence::ProviderVerified
    } else {
        AsrPositionEvidence::Unverified
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct AsrSegment {
    pub text: String,
    pub range: SourceRange,
    pub position: AsrPositionEvidence,
}
#[derive(Debug, Clone, PartialEq)]
pub struct AsrTranscript {
    pub coverage: DisjointSpans<Source>,
    pub segments: Vec<AsrSegment>,
    pub unaligned: Vec<UnalignedText>,
    pub unplaced_ranges: Option<DisjointSpans<Source>>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnalignedText {
    pub text: String,
    pub window: SourceRange,
}
#[derive(Debug, Clone, PartialEq)]
pub struct CtcFrame {
    pub range: SourceRange,
    pub log_probs: Vec<f64>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct CtcEmissions {
    pub labels: Vec<String>,
    pub blank_index: usize,
    pub frames: Vec<CtcFrame>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct CtcToken {
    pub label: String,
    pub range: SourceRange,
    pub log_probability: f64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct CtcAlignment {
    pub tokens: Vec<CtcToken>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelEnvelope {
    pub rms: f64,
    pub peak: f64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct EnvelopeWindow {
    pub range: SourceRange,
    pub channels: Vec<ChannelEnvelope>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct AcousticEnvelope {
    pub windows: Vec<EnvelopeWindow>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkerPulse {
    pub at: SourceFrame,
    pub range: SourceRange,
    pub channel: u32,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerPulses {
    pub pulses: Vec<MarkerPulse>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum ObservationValue {
    Asr(AsrTranscript),
    CtcEmissions(CtcEmissions),
    CtcAlignment(CtcAlignment),
    Envelope(AcousticEnvelope),
    Marker(MarkerPulses),
}
impl ObservationValue {
    pub fn kind(&self) -> ObservationKind {
        match self {
            Self::Asr(_) => ObservationKind::Asr,
            Self::CtcEmissions(_) => ObservationKind::CtcEmissions,
            Self::CtcAlignment(_) => ObservationKind::CtcAlignment,
            Self::Envelope(_) => ObservationKind::Envelope,
            Self::Marker(_) => ObservationKind::Marker,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ObservationInput {
    pub id: String,
    pub snapshot_id: ContentHash,
    pub subject: ObservationSubject,
    pub method: Option<MethodIdentity>,
    pub origin: Option<ObservationOrigin>,
    pub state: ObservationState<ObservationValue>,
    pub provenance: Option<ObservationProvenance>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    id: Id,
    snapshot_id: ContentHash,
    subject: ObservationSubject,
    method: Option<MethodIdentity>,
    origin: Option<ObservationOrigin>,
    state: ObservationState<ObservationValue>,
    provenance: Option<ObservationProvenance>,
}
impl Observation {
    pub fn new(raw: ObservationInput, snapshot: &InputSnapshot) -> Result<Self> {
        if raw.snapshot_id != snapshot.identity() {
            return Err(Error::Invalid("observation snapshot mismatch"));
        }
        if !snapshot.bundle().extent().contains(raw.subject.range)? {
            return Err(Error::OutOfBounds);
        }
        let kind = match &raw.state {
            ObservationState::NotObserved { requested, reason } => {
                if let ObservationAbsence::NotApplicable { reason } = reason {
                    nonempty(reason)?;
                }
                *requested
            }
            ObservationState::Failed { requested, failure } => {
                nonempty(&failure.code)?;
                nonempty(&failure.reason)?;
                *requested
            }
            ObservationState::Observed(value) => value.kind(),
        };
        if kind == ObservationKind::Marker && raw.subject.role != AudioRole::Marker {
            return Err(Error::Invalid("marker observation needs marker input"));
        }
        if matches!(
            kind,
            ObservationKind::Asr | ObservationKind::CtcEmissions | ObservationKind::CtcAlignment
        ) && raw.subject.role != AudioRole::Edit
        {
            return Err(Error::Invalid(
                "speech observations must bind original edit audio",
            ));
        }
        let channels = match snapshot.audio(raw.subject.role) {
            Some(audio) => {
                if raw.subject.media_id.as_ref() != Some(audio.media().id()) {
                    return Err(Error::Invalid("observation media mismatch"));
                }
                if audio.media().channels() == Channels::Mono {
                    1
                } else {
                    2
                }
            }
            None => {
                if raw.subject.media_id.is_some()
                    || !matches!(
                        raw.state,
                        ObservationState::NotObserved {
                            reason: ObservationAbsence::NotRequested,
                            ..
                        }
                    )
                {
                    return Err(Error::Invalid("absent input is only unrequested"));
                }
                0
            }
        };
        if !matches!(raw.state, ObservationState::NotObserved { .. }) && raw.method.is_none() {
            return Err(Error::Invalid(
                "attempted observation requires method provenance",
            ));
        }
        if matches!(raw.state, ObservationState::NotObserved { .. }) && raw.method.is_some() {
            return Err(Error::Invalid(
                "unattempted observation cannot have method provenance",
            ));
        }
        if matches!(raw.state, ObservationState::NotObserved { .. }) != raw.origin.is_none() {
            return Err(Error::Invalid(
                "observation origin must describe an attempted acquisition",
            ));
        }
        if matches!(raw.state, ObservationState::NotObserved { .. }) && raw.provenance.is_some() {
            return Err(Error::Invalid(
                "unattempted observation cannot have acquisition provenance",
            ));
        }
        if let ObservationState::Observed(value) = &raw.state {
            let method = raw.method.as_ref().expect("checked method provenance");
            validate_payload(
                value,
                raw.subject.range,
                snapshot.bundle().extent().end(),
                channels,
                method,
            )?;
        }
        Ok(Self {
            id: id(raw.id)?,
            snapshot_id: raw.snapshot_id,
            subject: raw.subject,
            method: raw.method,
            origin: raw.origin,
            state: raw.state,
            provenance: raw.provenance,
        })
    }
    pub fn id(&self) -> &Id {
        &self.id
    }
    pub fn snapshot_id(&self) -> ContentHash {
        self.snapshot_id
    }
    pub fn subject(&self) -> &ObservationSubject {
        &self.subject
    }
    pub fn method(&self) -> Option<&MethodIdentity> {
        self.method.as_ref()
    }
    pub fn origin(&self) -> Option<ObservationOrigin> {
        self.origin
    }
    pub fn provenance(&self) -> Option<&ObservationProvenance> {
        self.provenance.as_ref()
    }
    pub fn can_reuse_cache(&self) -> bool {
        matches!(self.state, ObservationState::Observed(_))
            && self.method.as_ref().is_some_and(|m| m.models_are_known())
    }
    pub fn state(&self) -> &ObservationState<ObservationValue> {
        &self.state
    }
    pub fn asr(&self) -> Option<&AsrTranscript> {
        match &self.state {
            ObservationState::Observed(ObservationValue::Asr(value)) => Some(value),
            _ => None,
        }
    }
    pub fn ctc_emissions(&self) -> Option<&CtcEmissions> {
        match &self.state {
            ObservationState::Observed(ObservationValue::CtcEmissions(value)) => Some(value),
            _ => None,
        }
    }
    pub fn ctc_alignment(&self) -> Option<&CtcAlignment> {
        match &self.state {
            ObservationState::Observed(ObservationValue::CtcAlignment(value)) => Some(value),
            _ => None,
        }
    }
    pub fn envelope(&self) -> Option<&AcousticEnvelope> {
        match &self.state {
            ObservationState::Observed(ObservationValue::Envelope(value)) => Some(value),
            _ => None,
        }
    }
    pub fn marker(&self) -> Option<&MarkerPulses> {
        match &self.state {
            ObservationState::Observed(ObservationValue::Marker(value)) => Some(value),
            _ => None,
        }
    }
    pub fn kind(&self) -> ObservationKind {
        match &self.state {
            ObservationState::Observed(value) => value.kind(),
            ObservationState::NotObserved { requested, .. }
            | ObservationState::Failed { requested, .. } => *requested,
        }
    }
}

fn contained(outer: SourceRange, inner: SourceRange) -> Result<()> {
    if outer.contains(inner)? {
        Ok(())
    } else {
        Err(Error::OutOfBounds)
    }
}
fn log_probability(value: f64) -> Result<()> {
    if value.is_nan() || value > 0.0 {
        Err(Error::Invalid("invalid log probability"))
    } else {
        Ok(())
    }
}
fn ordered(
    ranges: impl IntoIterator<Item = SourceRange>,
    coverage: SourceRange,
    overlapping: bool,
) -> Result<()> {
    let mut previous: Option<SourceRange> = None;
    for range in ranges {
        contained(coverage, range)?;
        if let Some(prev) = previous {
            let limit = if overlapping {
                prev.start()
            } else {
                prev.end()
            };
            if range.start().value() < limit.value() {
                return Err(Error::Invalid("unordered observation ranges"));
            }
        }
        previous = Some(range);
    }
    Ok(())
}
fn validate_payload(
    value: &ObservationValue,
    coverage: SourceRange,
    source_end: SourceFrame,
    channels: usize,
    method: &MethodIdentity,
) -> Result<()> {
    match value {
        ObservationValue::Asr(transcript) => {
            if transcript.coverage.clock() != coverage.clock() {
                return Err(Error::ClockMismatch);
            }
            for span in transcript.coverage.spans() {
                contained(coverage, *span)?;
            }
            if let Some(ranges) = &transcript.unplaced_ranges {
                if ranges.clock() != coverage.clock() {
                    return Err(Error::ClockMismatch);
                }
                for &range in ranges.spans() {
                    if !transcript.coverage.contains(range)? {
                        return Err(Error::Invalid("unplaced range outside ASR coverage"));
                    }
                }
            }
            ordered(transcript.segments.iter().map(|s| s.range), coverage, true)?;
            ordered(
                transcript.unaligned.iter().map(|t| t.window),
                coverage,
                true,
            )?;
            for text in &transcript.unaligned {
                nonempty(&text.text)?;
                if !transcript.coverage.contains(text.window)? {
                    return Err(Error::Invalid("unaligned text outside ASR coverage"));
                }
            }
            for segment in &transcript.segments {
                if !transcript.coverage.contains(segment.range)? {
                    return Err(Error::Invalid("segment outside ASR coverage"));
                }
                nonempty(&segment.text)?;
            }
        }
        ObservationValue::CtcEmissions(emissions) => {
            if !method.parameters.contains_key("preprocessing") {
                return Err(Error::Invalid("CTC preprocessing is unrecorded"));
            }
            if emissions.labels.is_empty() || emissions.blank_index >= emissions.labels.len() {
                return Err(Error::Invalid("invalid CTC alphabet"));
            }
            let mut labels = std::collections::BTreeSet::new();
            for label in &emissions.labels {
                nonempty(label)?;
                if !labels.insert(label) {
                    return Err(Error::DuplicateId);
                }
            }
            ordered(emissions.frames.iter().map(|f| f.range), coverage, false)?;
            for frame in &emissions.frames {
                if frame.log_probs.len() != emissions.labels.len() {
                    return Err(Error::Invalid("CTC row width mismatch"));
                }
                for p in &frame.log_probs {
                    log_probability(*p)?;
                }
            }
        }
        ObservationValue::CtcAlignment(alignment) => {
            if !method.parameters.contains_key("preprocessing") {
                return Err(Error::Invalid("CTC preprocessing is unrecorded"));
            }
            ordered(alignment.tokens.iter().map(|t| t.range), coverage, false)?;
            for token in &alignment.tokens {
                nonempty(&token.label)?;
                log_probability(token.log_probability)?;
            }
        }
        ObservationValue::Envelope(envelope) => {
            let parameter = |key| {
                method
                    .parameters
                    .get(key)
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|n| *n > 0)
                    .ok_or(Error::Invalid("envelope window or hop is unrecorded"))
            };
            let window_samples = parameter("window_samples")?;
            let hop_samples = parameter("hop_samples")?;
            ordered(envelope.windows.iter().map(|w| w.range), coverage, true)?;
            for pair in envelope.windows.windows(2) {
                if pair[1].range.start().distance_from(pair[0].range.start())? as u64 != hop_samples
                {
                    return Err(Error::Invalid("envelope hop mismatch"));
                }
            }
            for (index, window) in envelope.windows.iter().enumerate() {
                let length = window.range.len() as u64;
                let clipped_tail = index + 1 == envelope.windows.len()
                    && window.range.end() == source_end
                    && length < window_samples;
                if length != window_samples && !clipped_tail {
                    return Err(Error::Invalid("envelope window length mismatch"));
                }
                if window.channels.len() != channels {
                    return Err(Error::Invalid("envelope channel count mismatch"));
                }
                for ch in &window.channels {
                    if !ch.rms.is_finite()
                        || !ch.peak.is_finite()
                        || ch.rms < 0.0
                        || ch.peak < 0.0
                        || ch.rms > ch.peak
                    {
                        return Err(Error::Invalid("invalid envelope value"));
                    }
                }
            }
        }
        ObservationValue::Marker(markers) => {
            if markers
                .pulses
                .windows(2)
                .any(|pair| pair[0].at.value() > pair[1].at.value())
            {
                return Err(Error::Invalid("unordered marker pulses"));
            }
            for pulse in &markers.pulses {
                contained(coverage, pulse.range)?;
                if !pulse.range.contains_point(pulse.at)? || pulse.channel as usize >= channels {
                    return Err(Error::Invalid("marker point or channel outside pulse"));
                }
            }
        }
    }
    Ok(())
}

fn unique_map<'de, D, T>(decoder: D) -> std::result::Result<BTreeMap<String, T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    use serde::de;
    struct Visitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: serde::Deserialize<'de>> de::Visitor<'de> for Visitor<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object with unique keys")
        }
        fn visit_map<M: de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate map key"));
                }
            }
            Ok(values)
        }
    }
    decoder.deserialize_map(Visitor(std::marker::PhantomData))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_position_needs_the_score_floor_and_a_plausible_rate() {
        use AsrPositionEvidence::{ProviderVerified, Unverified};
        for (score, speed, expected) in [
            (0.25, Some(8.0), ProviderVerified),
            (0.19, Some(8.0), Unverified),
            (0.20, Some(14.0), ProviderVerified),
            (0.1999, Some(10.0), Unverified),
            (0.8, Some(14.01), Unverified),
            (0.8, None, Unverified),
        ] {
            assert_eq!(asr_position_from_metrics(score, speed), expected);
        }
    }
}
