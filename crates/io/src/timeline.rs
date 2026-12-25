use otohane_plan::{
    bundle::Channels,
    interval::Interval,
    se::{Playback, SePlacement},
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    time::{Clock, Coordinate},
    timeline::{
        Fade, FadeChoice, FadeLaw, GapPurpose, Seam, SeamKind, SeamTransition, TimelineIr,
        TimelineItem,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, io};

pub const SCHEMA: &str = "otohane.timeline.v2";

#[derive(Debug)]
pub struct TimelineArtifact {
    pub bytes: Vec<u8>,
    pub sha256: ContentHash,
}

pub fn encode(snapshot: &InputSnapshot, ir: &TimelineIr) -> io::Result<TimelineArtifact> {
    if ir
        .items()
        .iter()
        .filter_map(TimelineItem::voice)
        .any(|clip| clip.material().bundle() != snapshot.bundle())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "timeline belongs to another input bundle",
        ));
    }
    let audio: Vec<_> = [
        (AudioRole::Edit, "edit"),
        (AudioRole::Delivery, "delivery"),
        (AudioRole::Processed, "processed"),
    ]
    .into_iter()
    .filter_map(|(role, name)| {
        snapshot.audio(role).map(|audio| Audio {
            role: Cow::Borrowed(name),
            media_id: Cow::Borrowed(audio.media().id().as_str()),
            sha256: audio.sha256(),
            channels: channel_count(audio.media().channels()),
            frames: audio.media().frames(),
        })
    })
    .collect();
    let document = TimelineDocument {
        schema: Cow::Borrowed(SCHEMA),
        snapshot_sha256: snapshot.identity(),
        source: snapshot.source_binding().clock().into(),
        program: ir.clock().into(),
        program_frames: ir.length(),
        audio,
        items: ir.items().iter().map(item).collect(),
        seams: ir.seams().iter().copied().map(seam).collect(),
        se: ir.se().iter().map(effect).collect(),
    };
    let mut bytes = serde_json::to_vec(&document).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let sha256 = ContentHash::from(<[u8; 32]>::from(Sha256::digest(&bytes)));
    Ok(TimelineArtifact { bytes, sha256 })
}

fn channel_count(channels: Channels) -> u8 {
    match channels {
        Channels::Mono => 1,
        Channels::Stereo => 2,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TimelineDocument<'a> {
    pub schema: Cow<'a, str>,
    pub snapshot_sha256: ContentHash,
    pub source: WireClock,
    pub program: WireClock,
    pub program_frames: i64,
    pub audio: Vec<Audio<'a>>,
    pub items: Vec<Item<'a>>,
    pub seams: Vec<Boundary>,
    pub se: Vec<Effect<'a>>,
}

pub type Span = [i64; 2];

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WireClock {
    pub id: u64,
    pub sample_rate: u32,
}

impl<C: Coordinate> From<Clock<C>> for WireClock {
    fn from(value: Clock<C>) -> Self {
        Self {
            id: value.id(),
            sample_rate: value.rate().hz(),
        }
    }
}

fn span<C: Coordinate>(range: Interval<C>) -> Span {
    [range.start().value(), range.end().value()]
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Audio<'a> {
    pub role: Cow<'a, str>,
    pub media_id: Cow<'a, str>,
    pub sha256: ContentHash,
    pub channels: u8,
    pub frames: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item<'a> {
    Voice {
        id: Cow<'a, str>,
        source: Span,
        program: Span,
        #[serde(deserialize_with = "wire_gain")]
        gain_db: f64,
    },
    Silence {
        program: Span,
        #[serde(with = "GapPurposeWire")]
        purpose: GapPurpose,
        reference_id: Cow<'a, str>,
    },
}

fn wire_gain<'de, D: serde::Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    serde_json::Number::deserialize(input)?
        .as_f64()
        .ok_or_else(|| serde::de::Error::custom("non-finite voice gain"))
}

impl Item<'_> {
    pub fn program(&self) -> Span {
        match self {
            Self::Voice { program, .. } | Self::Silence { program, .. } => *program,
        }
    }
}

fn item(item: &TimelineItem) -> Item<'_> {
    match item {
        TimelineItem::Voice(clip) => Item::Voice {
            id: Cow::Borrowed(clip.id()),
            source: span(clip.source()),
            program: span(clip.program()),
            gain_db: clip.gain().db(),
        },
        TimelineItem::Silence { gap, program } => Item::Silence {
            program: span(*program),
            purpose: gap.purpose(),
            reference_id: Cow::Borrowed(gap.reference_id()),
        },
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Boundary {
    pub index: usize,
    pub frame: i64,
    #[serde(with = "SeamKindWire")]
    pub kind: SeamKind,
    pub transition: Transition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fade_choice: Option<RecordedFadeChoice>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RecordedFadeChoice(pub FadeChoice);

#[derive(Debug, Serialize, Deserialize)]
pub struct Ramp {
    pub program: Span,
    #[serde(with = "FadeLawWire")]
    pub law: FadeLaw,
}

impl From<Fade> for Ramp {
    fn from(value: Fade) -> Self {
        Self {
            program: span(value.range),
            law: value.law,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Transition {
    None,
    Crossfade {
        program: Span,
        #[serde(with = "FadeLawWire")]
        law: FadeLaw,
        #[serde(skip_serializing_if = "Option::is_none")]
        before: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        after: Option<i64>,
        left_read: Span,
        right_read: Span,
        left_handle: Option<Span>,
        right_handle: Option<Span>,
    },
    Ramps {
        fade_out: Option<Ramp>,
        fade_in: Option<Ramp>,
    },
}

fn seam(seam: Seam) -> Boundary {
    let transition = match seam.transition {
        SeamTransition::None => Transition::None,
        SeamTransition::Ramps { left, right } => Transition::Ramps {
            fade_out: left.map(Ramp::from),
            fade_in: right.map(Ramp::from),
        },
        SeamTransition::Crossfade(fade) => Transition::Crossfade {
            program: span(fade.program),
            law: fade.law,
            before: seam
                .explicit_crossfade
                .then(|| seam.at.value() - fade.program.start().value()),
            after: seam
                .explicit_crossfade
                .then(|| fade.program.end().value() - seam.at.value()),
            left_read: span(fade.left_read),
            right_read: span(fade.right_read),
            left_handle: fade.left_handle.map(span),
            right_handle: fade.right_handle.map(span),
        },
    };
    Boundary {
        index: seam.boundary_index,
        frame: seam.at.value(),
        kind: seam.kind,
        transition,
        fade_choice: seam.choice.map(RecordedFadeChoice),
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Effect<'a> {
    pub id: Cow<'a, str>,
    pub asset_id: Cow<'a, str>,
    pub asset: WireClock,
    pub asset_channels: u8,
    pub asset_frames: i64,
    pub source: Span,
    pub program: Span,
    #[serde(with = "PlaybackWire")]
    pub playback: Playback,
    pub period_frames: i64,
    #[serde(default)]
    pub loop_offset_frames: i64,
    pub fade_in_frames: i64,
    pub fade_out_frames: i64,
    pub gain_db: f64,
    pub pan: f64,
}

fn effect(placement: &SePlacement) -> Effect<'_> {
    let asset = placement.asset();
    Effect {
        id: Cow::Borrowed(placement.id().as_str()),
        asset_id: Cow::Borrowed(asset.media().id().as_str()),
        asset: asset.clock().into(),
        asset_channels: channel_count(asset.media().channels()),
        asset_frames: asset.media().frames(),
        source: span(placement.source()),
        program: span(placement.program()),
        playback: placement.playback(),
        period_frames: placement.period_frames(),
        loop_offset_frames: placement.loop_offset_frames(),
        fade_in_frames: placement.fade_in_frames(),
        fade_out_frames: placement.fade_out_frames(),
        gain_db: placement.gain().db(),
        pan: placement.pan().value(),
    }
}

pub fn decode(bytes: &[u8]) -> io::Result<TimelineDocument<'static>> {
    use otohane_plan::{
        se::{resampled_length, GainDb, Pan},
        time::SampleRate,
    };
    let timeline: TimelineDocument<'static> =
        serde_json::from_slice(bytes).map_err(crate::invalid)?;
    let geometry = || crate::invalid("invalid timeline geometry");
    let within = |[start, end]: Span, frames| 0 <= start && start < end && end <= frames;
    let len = |[start, end]: Span| end - start;
    let source = timeline
        .audio
        .iter()
        .find(|audio| audio.role == "edit")
        .ok_or_else(geometry)?;
    if timeline.schema != SCHEMA
        || timeline.source.id == 0
        || timeline.program.id == 0
        || timeline.source.sample_rate != timeline.program.sample_rate
        || source.frames <= 0
        || timeline.items.is_empty()
        || timeline.seams.len() + 1 != timeline.items.len()
    {
        return Err(geometry());
    }
    let rate = SampleRate::new(timeline.program.sample_rate).map_err(crate::invalid)?;
    let mut end = 0;
    for item in &timeline.items {
        let program = item.program();
        if program[0] != end || !within(program, timeline.program_frames) {
            return Err(geometry());
        }
        if let Item::Voice {
            source: range,
            gain_db,
            ..
        } = item
        {
            if !within(*range, source.frames) || len(*range) != len(program) {
                return Err(geometry());
            }
            GainDb::new(*gain_db).map_err(crate::invalid)?;
        }
        end = program[1];
    }
    if end != timeline.program_frames {
        return Err(geometry());
    }
    let mut previous_fade_end = 0;
    for (index, seam) in timeline.seams.iter().enumerate() {
        let (left, right) = (&timeline.items[index], &timeline.items[index + 1]);
        if seam.index != index || seam.frame != left.program()[1] {
            return Err(geometry());
        }
        if let Transition::Crossfade {
            program,
            left_read,
            right_read,
            ..
        } = &seam.transition
        {
            let (
                Item::Voice {
                    source: a,
                    program: pa,
                    ..
                },
                Item::Voice {
                    source: b,
                    program: pb,
                    ..
                },
            ) = (left, right)
            else {
                return Err(geometry());
            };
            if !within(*program, timeline.program_frames)
                || program[0] < pa[0].max(previous_fade_end)
                || program[1] > pb[1]
                || program[0] > seam.frame
                || program[1] < seam.frame
                || len(*program) < 2
                || !within(*left_read, source.frames)
                || !within(*right_read, source.frames)
                || len(*left_read) != len(*program)
                || len(*right_read) != len(*program)
                || left_read[0] - a[0] != program[0] - pa[0]
                || right_read[0] - b[0] != program[0] - pb[0]
            {
                return Err(geometry());
            }
            previous_fade_end = program[1];
        }
    }
    for effect in &timeline.se {
        if !within(effect.program, timeline.program_frames)
            || !within(effect.source, effect.asset_frames)
        {
            return Err(geometry());
        }
        let asset_rate = SampleRate::new(effect.asset.sample_rate).map_err(crate::invalid)?;
        if effect.period_frames
            != resampled_length(len(effect.source), asset_rate, rate).map_err(crate::invalid)?
            || !(0..effect.period_frames).contains(&effect.loop_offset_frames)
        {
            return Err(geometry());
        }
        GainDb::new(effect.gain_db).map_err(crate::invalid)?;
        Pan::new(effect.pan).map_err(crate::invalid)?;
    }
    Ok(timeline)
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "GapPurpose", rename_all = "snake_case")]
enum GapPurposeWire {
    InactiveSpeaker,
    SeSpacing,
    DeclaredPause,
    Tail,
    InPlaceDrop,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "SeamKind", rename_all = "snake_case")]
enum SeamKindWire {
    VoiceToVoice,
    VoiceToSilence,
    SilenceToVoice,
    SilenceToSilence,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "FadeLaw", rename_all = "snake_case")]
enum FadeLawWire {
    Linear,
    EqualPower,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Playback", rename_all = "snake_case")]
enum PlaybackWire {
    Once,
    Repeat,
}
