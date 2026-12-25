use crate::voice_lanes::VoiceLane;
use otohane_plan::{
    snapshot::{ContentHash, InputSnapshot},
    timeline::{
        Fade, FadeChoice, FadeDirection, FadeLaw, Seam, SeamKind, SeamTransition, TimelineIr,
        TimelineItem,
    },
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Item<'a> {
    Voice {
        id: &'a str,
        source_start: i64,
        source_end: i64,
        program_start: i64,
        program_end: i64,
        gain_db_bits: u64,
        edit_media: &'a str,
        delivery_media: Option<&'a str>,
        processed_media: Option<&'a str>,
    },
    Silence {
        program_start: i64,
        program_end: i64,
        length: i64,
        purpose: String,
        reference_id: &'a str,
    },
}
impl<'a> From<&'a TimelineItem> for Item<'a> {
    fn from(item: &'a TimelineItem) -> Self {
        let program_start = item.program().start().value();
        let program_end = item.program().end().value();
        match item {
            TimelineItem::Voice(clip) => {
                let media = clip.material().bundle();
                Self::Voice {
                    id: clip.id(),
                    source_start: clip.source().start().value(),
                    source_end: clip.source().end().value(),
                    program_start,
                    program_end,
                    gain_db_bits: clip.gain().db().to_bits(),
                    edit_media: media.edit().id().as_str(),
                    delivery_media: media.delivery().map(|m| m.id().as_str()),
                    processed_media: media.processed().map(|m| m.media().id().as_str()),
                }
            }
            TimelineItem::Silence { gap, .. } => Self::Silence {
                program_start,
                program_end,
                length: gap.length(),
                purpose: format!("{:?}", gap.purpose()),
                reference_id: gap.reference_id(),
            },
        }
    }
}

#[derive(Serialize)]
struct Ramp {
    start: i64,
    end: i64,
    direction: &'static str,
    law: FadeLaw,
}
impl From<Fade> for Ramp {
    fn from(fade: Fade) -> Self {
        Self {
            start: fade.range.start().value(),
            end: fade.range.end().value(),
            direction: match fade.direction {
                FadeDirection::In => "in",
                FadeDirection::Out => "out",
            },
            law: fade.law,
        }
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Transition {
    None,
    Crossfade {
        program_start: i64,
        program_end: i64,
        left_read_start: i64,
        left_read_end: i64,
        right_read_start: i64,
        right_read_end: i64,
        left_handle: Option<[i64; 2]>,
        right_handle: Option<[i64; 2]>,
        law: FadeLaw,
    },
    Ramps {
        left: Option<Ramp>,
        right: Option<Ramp>,
    },
}
impl From<SeamTransition> for Transition {
    fn from(transition: SeamTransition) -> Self {
        match transition {
            SeamTransition::None => Self::None,
            SeamTransition::Crossfade(fade) => {
                let handle =
                    |r: otohane_plan::interval::SourceRange| [r.start().value(), r.end().value()];
                Self::Crossfade {
                    program_start: fade.program.start().value(),
                    program_end: fade.program.end().value(),
                    left_read_start: fade.left_read.start().value(),
                    left_read_end: fade.left_read.end().value(),
                    right_read_start: fade.right_read.start().value(),
                    right_read_end: fade.right_read.end().value(),
                    left_handle: fade.left_handle.map(handle),
                    right_handle: fade.right_handle.map(handle),
                    law: fade.law,
                }
            }
            SeamTransition::Ramps { left, right } => Self::Ramps {
                left: left.map(Ramp::from),
                right: right.map(Ramp::from),
            },
        }
    }
}

#[derive(Serialize)]
struct Boundary {
    boundary_index: usize,
    at: i64,
    kind: SeamKind,
    explicit_crossfade: bool,
    transition: Transition,
    choice: Option<FadeChoice>,
}
impl From<&Seam> for Boundary {
    fn from(s: &Seam) -> Self {
        Self {
            boundary_index: s.boundary_index,
            at: s.at.value(),
            kind: s.kind,
            explicit_crossfade: s.explicit_crossfade,
            transition: s.transition.into(),
            choice: s.choice,
        }
    }
}

#[derive(Serialize)]
struct Lane<'a> {
    role: &'a str,
    media_id: &'a str,
    content_sha256: String,
    frames: i64,
    muted: bool,
}
#[derive(Serialize)]
struct Identity<'a> {
    schema: &'static str,
    snapshot_sha256: String,
    sample_rate: u32,
    program_frames: i64,
    items: Vec<Item<'a>>,
    seams: Vec<Boundary>,
    voice_lanes: Vec<Lane<'a>>,
    voice_settings_sha256: &'a str,
}

/// SE placements affect only the SE and Mix buses. The render key separately binds the
/// SoundCraft binary, and voice QC binds the rendered PCM.
pub(crate) fn voice_timeline_identity(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    lanes: &[VoiceLane<'_>],
    voice_settings_sha256: &str,
) -> io::Result<ContentHash> {
    let identity = Identity {
        schema: "otohane.voice-timeline-identity.v1",
        snapshot_sha256: snapshot.identity().to_hex(),
        sample_rate: ir.clock().rate().hz(),
        program_frames: ir.length(),
        items: ir.items().iter().map(Item::from).collect(),
        seams: ir.seams().iter().map(Boundary::from).collect(),
        voice_lanes: lanes
            .iter()
            .map(|lane| Lane {
                role: lane.role(),
                media_id: lane.audio.media().id().as_str(),
                content_sha256: lane.audio.sha256().to_hex(),
                frames: lane.audio.media().frames(),
                muted: lane.muted,
            })
            .collect(),
        voice_settings_sha256,
    };
    // The v1 digest uses JSON object key order.
    let document = serde_json::to_value(identity).map_err(io::Error::other)?;
    let bytes = serde_json::to_vec(&document).map_err(io::Error::other)?;
    Ok(ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes))))
}
