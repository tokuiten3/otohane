mod placement;
mod planning;
mod resources;
mod timing;

pub use planning::plan;

use crate::{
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
    pub anchor: Anchor,
    pub duration: Duration,
    pub layers: Vec<Layer>,
    pub word_gain: GainDb,
    pub spacing: Option<Spacing>,
    pub allow_nonverbal_overlap: bool,
    pub continuous_fades: [Option<i64>; 2],
}
#[derive(Debug, Clone, Copy)]
pub struct Spacing {
    pub next_voice: SourceFrame,
    pub minimum_gap: i64,
}
#[derive(Debug, Clone, Copy)]
pub struct CueTiming {
    pub previous_voice_end: Option<ProgramFrame>,
    pub following_voice_start: Option<ProgramFrame>,
    pub minimum_after_voice: i64,
    pub tail_after_se: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub single_cue: String,
    pub continuous_cue: String,
    pub basis: OverlapBasis,
}
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum OverlapBasis {
    StreamConflict { resources: Vec<String> },
    SameAsset,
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

struct Placed<'a> {
    placement: &'a SePlacement,
    cue: &'a Cue,
    content_hash: Option<ContentHash>,
}
