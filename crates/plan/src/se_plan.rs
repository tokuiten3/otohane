mod placement;
mod planning;
mod resources;
mod timing;

use planning::plan_spacing;

use crate::{
    bundle::MediaId,
    decisions::Id,
    gain_plan::GainPlan,
    interval::AssetRange,
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    snapshot::ContentHash,
    time::{ProgramFrame, SourceFrame},
    timeline::TimelineIr,
    Error, Result,
};
use std::collections::BTreeMap;

const UNSAFE_INSERTION: &str =
    "SE spacing can split continuous audio only in verified quiet outside protected audio; reselect the SE placement";

#[derive(Debug, Clone, Copy)]
pub enum Anchor {
    Program(ProgramFrame),
    Point(SourceFrame),
    End(SourceFrame),
}
impl Anchor {
    fn after_gap(self) -> bool {
        matches!(self, Self::Point(_) | Self::Program(_))
    }
    fn resolve(self, ir: &TimelineIr) -> Result<ProgramFrame> {
        match self {
            Self::Program(p) if p.clock() == ir.clock() && p.value() <= ir.length() => Some(p),
            Self::Program(_) => return Err(Error::OutOfBounds),
            Self::Point(p) => ir.map_source_point(p)?,
            Self::End(p) => ir.map_source_end(p)?,
        }
        .ok_or(Error::Invalid("SE anchor is not retained"))
    }
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub id: SePlacementId,
    pub asset: SeAsset,
    pub source: AssetRange,
    pub semantic_offset: i64,
    pub layer_offset: i64,
    pub gain: GainDb,
    pub pan: Pan,
    pub content_hash: Option<ContentHash>,
    pub vocabulary: Vec<VocabularyEntry>,
}
#[derive(Debug, Clone)]
pub struct VocabularyEntry {
    pub asset_id: MediaId,
    pub content_hash: ContentHash,
    pub range: AssetRange,
    pub thing: String,
    pub action: String,
}
#[derive(Debug, Clone, Copy)]
pub enum Duration {
    Once,
    Until { stop: Anchor, post_roll: i64 },
}
#[derive(Debug, Clone)]
pub struct Cue {
    pub physical: BTreeMap<String, String>,
    pub id: String,
    pub track_id: Id,
    pub anchor: Anchor,
    pub duration: Duration,
    pub layers: Vec<Layer>,
    pub word_gain: GainDb,
    pub spacing: Option<Spacing>,
    pub spans_performed_sound: bool,
    pub continuous_fades: [Option<i64>; 2],
}
#[derive(Debug, Clone, Copy)]
pub enum NextVoice {
    Start(SourceFrame),
    Point(SourceFrame),
}
impl NextVoice {
    fn resolve(self, ir: &TimelineIr) -> Result<ProgramFrame> {
        let point = match self {
            Self::Start(point) => {
                if !ir
                    .items()
                    .iter()
                    .filter_map(|item| item.voice())
                    .any(|voice| voice.source().start() == point)
                {
                    return Err(Error::Invalid(
                        "next voice start is not a retained clip boundary",
                    ));
                }
                point
            }
            Self::Point(point) => point,
        };
        Anchor::Point(point).resolve(ir)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct Spacing {
    pub next_voice: NextVoice,
    pub minimum_gap: i64,
    pub insertion_at: Option<ProgramFrame>,
}
#[derive(Debug, Clone, Copy)]
pub struct CueTiming {
    pub previous_voice_end: Option<ProgramFrame>,
    pub following_voice_start: Option<ProgramFrame>,
    pub minimum_after_voice: i64,
    pub tail_after_se: i64,
}

#[derive(Debug, Clone)]
pub struct ExistingPlacement {
    pub cue_id: String,
    pub content_hash: Option<ContentHash>,
    pub vocabulary: Vec<VocabularyEntry>,
    pub spans_performed_sound: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub single_cue: String,
    pub continuous_cue: String,
    pub basis: OverlapBasis,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum OverlapBasis {
    StreamConflict {
        resources: Vec<String>,
    },
    SameAsset,
    SameThing {
        thing: String,
        single_actions: Vec<String>,
        continuous_actions: Vec<String>,
    },
    Undetermined {
        reason: &'static str,
    },
}
#[derive(Debug, Clone)]
pub struct SePlan {
    pub ir: TimelineIr,
    pub overlaps: Vec<Overlap>,
    pub reviews: Vec<SpacingReview>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpacingReview {
    pub cue_id: String,
    pub reason: &'static str,
}

#[derive(Clone, Copy)]
struct ResolvedSpacing {
    next: i64,
    insertion_at: Option<ProgramFrame>,
    minimum_gap: i64,
}

#[derive(Clone, Copy)]
enum ResolvedDuration {
    Once,
    Until {
        end: i64,
        stop: Anchor,
        post_roll: i64,
    },
}

#[derive(Clone, Copy)]
enum BoundarySide {
    Before,
    After,
}

impl From<Anchor> for BoundarySide {
    fn from(anchor: Anchor) -> Self {
        if anchor.after_gap() {
            Self::After
        } else {
            Self::Before
        }
    }
}

#[derive(Clone, Copy)]
enum StartPosition {
    Boundary(BoundarySide),
    Inside(i64),
}

struct Resolved<'a> {
    cue: &'a Cue,
    layers: Vec<placement::ResolvedLayer<'a>>,
    start: i64,
    duration: ResolvedDuration,
    spacing: Option<ResolvedSpacing>,
    position: StartPosition,
    program_end: i64,
}

pub fn plan(
    ir: &TimelineIr,
    track_id: &Id,
    cues: &[Cue],
    existing_metadata: &BTreeMap<SePlacementId, ExistingPlacement>,
    gain_plan: &GainPlan,
) -> Result<SePlan> {
    plan_with_timing(
        ir,
        track_id,
        cues,
        existing_metadata,
        gain_plan,
        &BTreeMap::new(),
    )
}

pub fn plan_with_timing(
    ir: &TimelineIr,
    track_id: &Id,
    cues: &[Cue],
    existing_metadata: &BTreeMap<SePlacementId, ExistingPlacement>,
    gain_plan: &GainPlan,
    timing: &BTreeMap<String, CueTiming>,
) -> Result<SePlan> {
    plan_with_checked_spacing(
        ir,
        track_id,
        cues,
        existing_metadata,
        gain_plan,
        timing,
        |_| Ok(true),
    )
}

/// Checks whether new silence can be inserted at the proposed program frame.
/// The predicate also covers boundaries between contiguous retained clips.
pub fn plan_with_checked_spacing(
    ir: &TimelineIr,
    track_id: &Id,
    cues: &[Cue],
    existing_metadata: &BTreeMap<SePlacementId, ExistingPlacement>,
    gain_plan: &GainPlan,
    timing: &BTreeMap<String, CueTiming>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<SePlan> {
    if !gain_plan
        .tracks
        .iter()
        .any(|track| &track.track_id == track_id)
    {
        return Err(Error::Invalid("SE track is absent from gain plan"));
    }
    plan_spacing(
        ir,
        track_id,
        cues,
        existing_metadata,
        Some(gain_plan),
        timing,
        can_insert,
    )
}

pub fn plan_timing_only(
    ir: &TimelineIr,
    track_id: &Id,
    cues: &[Cue],
    timing: &BTreeMap<String, CueTiming>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<SePlan> {
    plan_spacing(
        ir,
        track_id,
        cues,
        &BTreeMap::new(),
        None,
        timing,
        can_insert,
    )
}
struct Placed<'a> {
    placement: &'a SePlacement,
    cue_id: &'a str,
    content_hash: Option<ContentHash>,
    vocabulary: &'a [VocabularyEntry],
    spans_performed_sound: bool,
    existing: bool,
}
