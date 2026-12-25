use crate::{
    decisions::{Id, Severity},
    interval::ProgramRange,
    observation::{MethodIdentity, ObservationSubject},
    snapshot::{id, nonempty, ContentHash, InputSnapshot},
    timeline::TimelineIr,
    Error, Result,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FiniteValue(f64);
impl FiniteValue {
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() {
            return Err(Error::Invalid("nonfinite measurement"));
        }
        Ok(Self(value))
    }
    pub fn value(self) -> f64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderScope {
    Mix,
    Voice,
    SePlacement(Id),
    Seam(usize),
    Program(ProgramRange),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeasurementScope {
    Analysis(ObservationSubject),
    Rendered(RenderScope),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementTarget {
    snapshot_id: ContentHash,
    identity: TargetIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TargetIdentity {
    Analysis(MeasurementScope),
    Rendered {
        scope: MeasurementScope,
        ir: ContentHash,
        pcm: ContentHash,
    },
}

pub struct RenderBinding<'a> {
    snapshot_id: ContentHash,
    ir: &'a TimelineIr,
    ir_hash: ContentHash,
    placements: BTreeSet<&'a str>,
}

impl<'a> RenderBinding<'a> {
    pub fn new(snapshot: &InputSnapshot, ir: &'a TimelineIr, ir_hash: ContentHash) -> Result<Self> {
        if ir
            .items()
            .iter()
            .filter_map(|item| item.voice())
            .any(|clip| clip.material().bundle() != snapshot.bundle())
        {
            return Err(Error::Invalid(
                "measurement IR belongs to another input bundle",
            ));
        }
        Ok(Self {
            snapshot_id: snapshot.identity(),
            ir,
            ir_hash,
            placements: ir
                .se()
                .iter()
                .map(|placement| placement.id().as_str())
                .collect(),
        })
    }

    pub fn target(&self, pcm: ContentHash, scope: RenderScope) -> Result<MeasurementTarget> {
        match &scope {
            RenderScope::SePlacement(id) if !self.placements.contains(id.as_str()) => {
                return Err(Error::Invalid("unknown measurement placement"));
            }
            RenderScope::Seam(index) if *index >= self.ir.seams().len() => {
                return Err(Error::OutOfBounds);
            }
            RenderScope::Program(range) => {
                if range.clock() != self.ir.clock() {
                    return Err(Error::ClockMismatch);
                }
                if range.end().value() > self.ir.length() {
                    return Err(Error::OutOfBounds);
                }
            }
            _ => {}
        }
        Ok(MeasurementTarget {
            snapshot_id: self.snapshot_id,
            identity: TargetIdentity::Rendered {
                scope: MeasurementScope::Rendered(scope),
                ir: self.ir_hash,
                pcm,
            },
        })
    }
}

impl MeasurementTarget {
    pub fn analysis(snapshot: &InputSnapshot, subject: ObservationSubject) -> Result<Self> {
        let audio = snapshot
            .audio(subject.role)
            .ok_or(Error::Invalid("measurement input is absent"))?;
        if subject.media_id.as_ref() != Some(audio.media().id()) {
            return Err(Error::Invalid("measurement media mismatch"));
        }
        if !snapshot.bundle().extent().contains(subject.range)? {
            return Err(Error::OutOfBounds);
        }
        Ok(Self {
            snapshot_id: snapshot.identity(),
            identity: TargetIdentity::Analysis(MeasurementScope::Analysis(subject)),
        })
    }
    pub fn rendered(
        snapshot: &InputSnapshot,
        ir: &TimelineIr,
        ir_hash: ContentHash,
        pcm_hash: ContentHash,
        scope: RenderScope,
    ) -> Result<Self> {
        RenderBinding::new(snapshot, ir, ir_hash)?.target(pcm_hash, scope)
    }
    pub fn snapshot_id(&self) -> ContentHash {
        self.snapshot_id
    }
    pub fn scope(&self) -> &MeasurementScope {
        match &self.identity {
            TargetIdentity::Analysis(scope) | TargetIdentity::Rendered { scope, .. } => scope,
        }
    }
    pub fn render_hashes(&self) -> Option<(ContentHash, ContentHash)> {
        match self.identity {
            TargetIdentity::Rendered { ir, pcm, .. } => Some((ir, pcm)),
            TargetIdentity::Analysis(_) => None,
        }
    }
    pub fn ir_hash(&self) -> Option<ContentHash> {
        self.render_hashes().map(|(ir, _)| ir)
    }
    pub fn pcm_hash(&self) -> Option<ContentHash> {
        self.render_hashes().map(|(_, pcm)| pcm)
    }
}

#[derive(Debug, Clone)]
pub struct MeasurementContextInput {
    pub id: String,
    pub check_id: String,
    pub target: MeasurementTarget,
    pub method: MethodIdentity,
    pub required: bool,
    pub conditions: BTreeMap<String, String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementContext {
    id: Id,
    check_id: Id,
    target: MeasurementTarget,
    method: MethodIdentity,
    required: bool,
    conditions: BTreeMap<String, String>,
}
impl MeasurementContext {
    pub fn new(raw: MeasurementContextInput) -> Result<Self> {
        for (key, value) in &raw.conditions {
            nonempty(key)?;
            nonempty(value)?;
        }
        Ok(Self {
            id: id(raw.id)?,
            check_id: id(raw.check_id)?,
            target: raw.target,
            method: raw.method,
            required: raw.required,
            conditions: raw.conditions,
        })
    }
    pub fn id(&self) -> &Id {
        &self.id
    }
    pub fn check_id(&self) -> &Id {
        &self.check_id
    }
    pub fn target(&self) -> &MeasurementTarget {
        &self.target
    }
    pub fn method(&self) -> &MethodIdentity {
        &self.method
    }
    pub fn required(&self) -> bool {
        self.required
    }
    pub fn conditions(&self) -> &BTreeMap<String, String> {
        &self.conditions
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum MeasurementState<T> {
    Measured(T),
    Unmeasured { reason: String },
    NotApplicable { reason: String },
}
#[derive(Debug, Clone)]
pub struct FindingInput {
    pub id: String,
    pub fingerprint: ContentHash,
    pub severity: Severity,
    pub reason: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    id: Id,
    fingerprint: ContentHash,
    severity: Severity,
    reason: String,
    context: MeasurementContext,
}
impl Finding {
    pub fn new(raw: FindingInput, context: &MeasurementContext) -> Result<Self> {
        nonempty(&raw.reason)?;
        if raw.severity == Severity::Unmeasured {
            return Err(Error::Invalid("unmeasured belongs to measurement state"));
        }
        Ok(Self {
            id: id(raw.id)?,
            fingerprint: raw.fingerprint,
            severity: raw.severity,
            reason: raw.reason,
            context: context.clone(),
        })
    }
    pub fn id(&self) -> &Id {
        &self.id
    }
    pub fn fingerprint(&self) -> ContentHash {
        self.fingerprint
    }
    pub fn severity(&self) -> Severity {
        self.severity
    }
    pub fn reason(&self) -> &str {
        &self.reason
    }
    pub fn context(&self) -> &MeasurementContext {
        &self.context
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeasurementResult<T> {
    context: MeasurementContext,
    state: MeasurementState<T>,
    findings: Vec<Finding>,
}
impl<T> MeasurementResult<T> {
    pub fn new(
        context: MeasurementContext,
        state: MeasurementState<T>,
        findings: Vec<Finding>,
    ) -> Result<Self> {
        if matches!(state, MeasurementState::NotApplicable { .. }) && !findings.is_empty() {
            return Err(Error::Invalid(
                "not-applicable measurement cannot have findings",
            ));
        }
        match &state {
            MeasurementState::Unmeasured { reason }
            | MeasurementState::NotApplicable { reason } => nonempty(reason)?,
            MeasurementState::Measured(_) => {}
        }
        let mut ids = std::collections::BTreeSet::new();
        for finding in &findings {
            if finding.context != context {
                return Err(Error::Invalid("finding measurement context mismatch"));
            }
            if !ids.insert(finding.id.clone()) {
                return Err(Error::DuplicateId);
            }
        }
        Ok(Self {
            context,
            state,
            findings,
        })
    }
    pub fn context(&self) -> &MeasurementContext {
        &self.context
    }
    pub fn state(&self) -> &MeasurementState<T> {
        &self.state
    }
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }
    pub fn blocks_completion(&self) -> bool {
        (self.context.required && matches!(self.state, MeasurementState::Unmeasured { .. }))
            || self.findings.iter().any(|f| f.severity == Severity::Stop)
    }
}
