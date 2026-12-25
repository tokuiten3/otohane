mod checks;
mod ledger;
mod non_lexical;
mod voice;

pub use checks::{
    check_ledger, CheckEvidence, CheckFinding, CheckReport, DropProof, NonLexicalDrop,
    PerformanceAttribution, ScriptLineCheck,
};
pub use non_lexical::non_lexical_drops;
pub use voice::{plan_voice_v3, ReadyEditLedgerV3, VoicePlanInput};

use crate::{
    decisions::{Id, MarkerBinding, SourceBinding, SourcePoint},
    interval::SourceRange,
    time::{Clock, Source, SourceFrame},
    timeline::SeamCrossfadeOverride,
    Error, Result,
};
use std::collections::BTreeMap;

pub const EDIT_V3_SCHEMA: &str = "otohane.edit.v3";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoundaryOrigin {
    SourceEdge,
    QuietValley,
    ReadingEdge,
    Marker,
    CandidateEdge,
    Minted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpliceEdgeDirection {
    UseToDrop,
    DropToUse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceEdge {
    pub boundary: BoundaryPoint,
    pub direction: SpliceEdgeDirection,
    pub use_segment_id: Id,
    pub drop_segment_id: Id,
    /// Source-adjacent ranges, not playback-adjacent ranges.
    pub left_range: SourceRange,
    pub right_range: SourceRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceEdgeLevels {
    pub before_dbfs_centi: i32,
    pub after_dbfs_centi: i32,
    pub crossing_dbfs_centi: Option<i32>,
    pub floor_dbfs_centi: i32,
    pub quiet_below_dbfs_centi: i32,
    pub threshold_dbfs_centi: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceValleyCandidate {
    pub point: SourceFrame,
    pub rms_dbfs_centi: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoudSpliceEvidence {
    pub point: SourceFrame,
    pub levels: SpliceEdgeLevels,
    pub nearest_quiet_valley: Option<SpliceValleyCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundaryPoint<F = SourceFrame> {
    pub id: Id,
    pub frame: F,
    pub origin: BoundaryOrigin,
}

impl BoundaryPoint<i64> {
    pub fn bind(self, clock: Clock<Source>) -> Result<BoundaryPoint> {
        Ok(BoundaryPoint {
            id: self.id,
            frame: clock.at(self.frame)?,
            origin: self.origin,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryCatalog {
    binding: SourceBinding,
    points: BTreeMap<Id, BoundaryPoint>,
}

impl BoundaryCatalog {
    pub fn new(binding: &SourceBinding, points: Vec<BoundaryPoint>) -> Result<Self> {
        let mut catalog = BTreeMap::new();
        for point in points {
            validate_point(binding, point.frame)?;
            let boundary_id = point.id.as_str();
            if point.origin == BoundaryOrigin::Minted {
                if boundary_id != format!("mint:{}:{}", binding.sha256(), point.frame.value()) {
                    return Err(Error::Invalid("invalid minted boundary id"));
                }
            } else if boundary_id.starts_with("mint:") {
                return Err(Error::Invalid("mint prefix requires a minted boundary"));
            }
            if catalog.insert(point.id.clone(), point).is_some() {
                return Err(Error::DuplicateId);
            }
        }
        Ok(Self {
            binding: binding.clone(),
            points: catalog,
        })
    }

    pub fn get(&self, id: &Id) -> Option<&BoundaryPoint> {
        self.points.get(id)
    }

    pub fn points(&self) -> impl ExactSizeIterator<Item = &BoundaryPoint> {
        self.points.values()
    }

    fn resolve(&self, id: &Id) -> Result<SourceFrame> {
        self.get(id)
            .map(|point| point.frame)
            .ok_or(Error::Invalid("unknown boundary id"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReasonV3 {
    Retake,
    DirectorCut,
    Cue,
    Staff,
    Noise,
    Wait,
}

impl DropReasonV3 {
    pub fn is_wait_or_noise(self) -> bool {
        matches!(self, Self::Wait | Self::Noise)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropContent {
    Silence,
    Breath,
    Performance,
    Noise,
    Staff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(into = "f64")]
pub struct AttenuationDb(u16);

// serde_json arbitrary_precision buffers numbers in internally tagged enums.
impl<'de> serde::Deserialize<'de> for AttenuationDb {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let number = <serde_json::Number as serde::Deserialize>::deserialize(deserializer)?;
        let db = number
            .as_f64()
            .ok_or_else(|| serde::de::Error::custom("attenuation_db must be a finite number"))?;
        Self::try_from(db).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<f64> for AttenuationDb {
    type Error = Error;

    fn try_from(db: f64) -> Result<Self> {
        let tenths = (db * 10.0).round_ties_even();
        if !(0.1..=30.0).contains(&db) || tenths / 10.0 != db {
            return Err(Error::Invalid(
                "attenuation_db must be between 0.1 and 30.0 dB in 0.1 dB steps",
            ));
        }
        Ok(Self(tenths as u16))
    }
}

impl From<AttenuationDb> for f64 {
    fn from(value: AttenuationDb) -> Self {
        f64::from(value.0) / 10.0
    }
}

macro_rules! segment_kinds {
    ($($variant:ident { $($(#[$attr:meta])* $field:ident: $ty:ty),* $(,)? }),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum SegmentKindV3 { $($variant { $($field: $ty),* }),* }

        #[derive(serde::Serialize, serde::Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
        enum WireSegment {
            $($variant { id: Id, start: Id, end: Id, $($(#[$attr])* $field: $ty),* }),*
        }

        impl From<WireSegment> for SegmentV3 {
            fn from(value: WireSegment) -> Self {
                match value { $(WireSegment::$variant { id, start, end, $($field),* } =>
                    Self { id, start, end, kind: SegmentKindV3::$variant { $($field),* } }),* }
            }
        }

        impl From<SegmentV3> for WireSegment {
            fn from(SegmentV3 { id, start, end, kind }: SegmentV3) -> Self {
                match kind { $(SegmentKindV3::$variant { $($field),* } =>
                    Self::$variant { id, start, end, $($field),* }),* }
            }
        }
    };
}

segment_kinds! {
    Use {
        #[serde(skip_serializing_if = "Option::is_none")]
        order: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        attenuation_db: Option<AttenuationDb>,
        #[serde(default)]
        lines: Vec<Id>,
        #[serde(default)]
        performance_lines: Vec<Id>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Drop {
        reason: DropReasonV3,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<DropContent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        heard: Option<Id>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced_by: Option<Id>,
        /// Silences the range in place instead of removing its time.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        in_place: bool,
        #[serde(default)]
        lines: Vec<Id>,
        #[serde(default)]
        performance_lines: Vec<Id>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Unreviewed {
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(from = "WireSegment", into = "WireSegment")]
pub struct SegmentV3 {
    pub id: Id,
    pub start: Id,
    pub end: Id,
    pub kind: SegmentKindV3,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SeAnchorRole {
    Point,
    Start,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CueAnchor {
    Resolved(SourcePoint),
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAnchor {
    pub voice: Id,
    pub segment: Id,
    pub edge: crate::decisions::PointEdge,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeAnchorV3 {
    pub source: Option<SourceAnchor>,
    pub pan: Option<crate::se::Pan>,
    pub se_key: Id,
    pub boundary_id: Id,
    pub role: SeAnchorRole,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptedFindingV3 {
    pub finding_id: Id,
    pub fingerprint: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmittedReasonV3 {
    NotRecorded,
    DirectorCut,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OmittedLineV3 {
    pub line_id: Id,
    pub reason: OmittedReasonV3,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeardLineV3 {
    pub line_id: Id,
    pub segment_id: Id,
    pub heard: Id,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeamCrossfadeV3 {
    pub left_segment: Id,
    pub right_segment: Id,
    pub before_ms: f64,
    pub after_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentAnnotationV3 {
    pub line_id: Id,
    pub segment_id: Id,
    pub source_frames: [i64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditLedgerV3 {
    binding: SourceBinding,
    marker: Option<MarkerBinding>,
    boundaries: BoundaryCatalog,
    segments: Vec<SegmentV3>,
    ranges: Vec<SourceRange>,
    se_anchors: Vec<SeAnchorV3>,
    accepted_findings: Vec<AcceptedFindingV3>,
    omitted_lines: Vec<OmittedLineV3>,
    heard_lines: Vec<HeardLineV3>,
    seam_crossfades: Vec<SeamCrossfadeV3>,
    crossfade_overrides: Vec<SeamCrossfadeOverride>,
    annotations: Vec<SegmentAnnotationV3>,
}

// The ledger stores only validated, finite durations.
impl Eq for EditLedgerV3 {}

fn clip_covers(clips: &BTreeMap<String, Vec<SourceRange>>, id: &str, range: SourceRange) -> bool {
    clips.get(id).is_some_and(|spans| covers(spans, range))
}

fn clip_intersects(
    clips: &BTreeMap<String, Vec<SourceRange>>,
    id: &str,
    range: SourceRange,
) -> bool {
    clips
        .get(id)
        .is_some_and(|spans| spans.iter().any(|span| span.intersects(range) == Ok(true)))
}

fn covers(ranges: &[SourceRange], segment: SourceRange) -> bool {
    let mut ranges: Vec<_> = ranges
        .iter()
        .filter(|span| span.clock() == segment.clock())
        .collect();
    ranges.sort_by_key(|span| span.start().value());
    let mut covered = segment.start().value();
    for span in ranges {
        if span.start().value() > covered {
            break;
        }
        covered = covered.max(span.end().value());
        if covered >= segment.end().value() {
            return true;
        }
    }
    false
}

fn segment_at(ledger: &EditLedgerV3, frame: i64) -> usize {
    ledger
        .ranges
        .partition_point(|range| range.end().value() <= frame)
}
fn validate_point(binding: &SourceBinding, point: SourceFrame) -> Result<()> {
    if point.clock() != binding.clock() {
        return Err(Error::ClockMismatch);
    }
    if point.value() > binding.frame_count() {
        return Err(Error::OutOfBounds);
    }
    Ok(())
}
