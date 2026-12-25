use crate::commands::util::InvalidResultExt;
use std::{collections::BTreeSet, io};

use otohane_dsp::fade::{envelope, FadeLaw};
use otohane_io::timeline;
use otohane_plan::{
    decisions::{BindingInput, SourceBinding},
    se::resampled_length,
    snapshot::ContentHash,
    time::{Clock as FrameClock, SampleRate},
};
use serde::Deserialize;
use serde_json::{json, Number, Value};

use super::{invalid, ProbeBuild};
use crate::pass::digest;

type Span = [i64; 2];

#[derive(Deserialize)]
pub(crate) struct Timeline {
    schema: String,
    snapshot_sha256: String,
    source: Clock,
    program: Clock,
    program_frames: i64,
    audio: Vec<Audio>,
    items: Vec<Item>,
    seams: Vec<Seam>,
    se: Vec<Effect>,
}

#[derive(Deserialize)]
struct Clock {
    id: u64,
    sample_rate: u32,
}

#[derive(Deserialize)]
struct Audio {
    role: String,
    media_id: String,
    sha256: String,
    frames: i64,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Item {
    Voice(Voice),
    Silence(Gap),
}

impl Item {
    fn program(&self) -> Span {
        match self {
            Self::Voice(voice) => voice.program,
            Self::Silence(gap) => gap.program,
        }
    }
}

#[derive(Deserialize)]
struct Voice {
    id: String,
    source: Span,
    program: Span,
    gain_db: Number,
}

#[derive(Deserialize)]
struct Gap {
    program: Span,
    purpose: String,
    reference_id: String,
}

#[derive(Deserialize)]
struct Seam {
    index: usize,
    frame: i64,
    transition: Transition,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Transition {
    None,
    Ramps {},
    Crossfade(Fade),
}

#[derive(Deserialize)]
struct Fade {
    program: Span,
    left_read: Span,
    right_read: Span,
    law: Law,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Law {
    Linear,
    EqualPower,
}

#[derive(Deserialize)]
struct Effect {
    id: String,
    asset_id: String,
    asset: Clock,
    asset_channels: u8,
    asset_frames: i64,
    source: Span,
    program: Span,
    period_frames: i64,
    /// Timelines sealed before loop rotation existed never rotate.
    #[serde(default)]
    loop_offset_frames: i64,
    gain_db: f64,
    pan: f64,
}

#[derive(Clone, Copy)]
struct Contribution<'a> {
    voice: &'a Voice,
    source_offset: i64,
}

enum Base<'a> {
    Voice(Contribution<'a>),
    Crossfade {
        fade: &'a Fade,
        seam_frame: i64,
        left: Contribution<'a>,
        right: Contribution<'a>,
    },
    Gap(&'a Gap),
}

pub(crate) struct SourceContext<'a>(Vec<(Span, Base<'a>)>);

impl SourceContext<'_> {
    pub(crate) fn project(&self, range: Span) -> Vec<Value> {
        let first = self
            .0
            .partition_point(|(program, _)| program[1] <= range[0]);
        self.0[first..]
            .iter()
            .take_while(|(program, _)| program[0] < range[1])
            .filter_map(|(program, base)| {
                let program = intersect(range, *program)?;
                let source = |voice: &Contribution<'_>| {
                    json!({"clip_id": voice.voice.id, "source_frames": shift(program, voice.source_offset)})
                };
                let sources = match base {
                    Base::Voice(voice) => vec![source(voice)],
                    Base::Crossfade { left, right, .. } => vec![source(left), source(right)],
                    Base::Gap(_) => Vec::new(),
                };
                Some(json!({"program_frames": program, "sources": sources}))
            })
            .collect()
    }
}

fn intersect(a: Span, b: Span) -> Option<Span> {
    let start = a[0].max(b[0]);
    let end = a[1].min(b[1]);
    (start < end).then_some([start, end])
}

fn shift([start, end]: Span, offset: i64) -> Span {
    [start + offset, end + offset]
}

fn within([start, end]: Span, frames: i64) -> bool {
    0 <= start && start < end && end <= frames
}

fn len([start, end]: Span) -> i64 {
    end - start
}

impl Timeline {
    pub(crate) fn decode(bytes: &[u8], report: &ProbeBuild, project: &str) -> io::Result<Self> {
        if digest(bytes)? != report.timeline_sha256 {
            return Err(invalid(
                "timeline.json が build-report の SHA-256 と一致しません",
            ));
        }
        let timeline: Self = serde_json::from_slice(bytes).or_invalid()?;
        let source = timeline.edit()?;
        if timeline.schema != timeline::SCHEMA
            || ContentHash::parse_hex(&timeline.snapshot_sha256).or_invalid()?
                != report.snapshot_sha256
            || source.media_id != format!("{project}:edit")
            || source.frames <= 0
            || timeline.source.sample_rate == 0
            || timeline.program.sample_rate != timeline.source.sample_rate
        {
            return Err(invalid(
                "timeline.json が指定の build とトラックに一致しません",
            ));
        }
        timeline.validate(source.frames)?;
        Ok(timeline)
    }

    fn edit(&self) -> io::Result<&Audio> {
        self.audio
            .iter()
            .find(|audio| audio.role == "edit")
            .ok_or_else(|| invalid("timeline に原音の参照がありません"))
    }

    pub(super) fn check_source(&self, sha: ContentHash, rate: u32, frames: i64) -> io::Result<()> {
        let edit = self.edit()?;
        if ContentHash::parse_hex(&edit.sha256).or_invalid()? != sha
            || self.source.sample_rate != rate
            || edit.frames != frames
        {
            return Err(invalid("解析と比較 build の原音が一致しません"));
        }
        Ok(())
    }

    pub(crate) fn program_geometry(&self) -> (u32, i64) {
        (self.program.sample_rate, self.program_frames)
    }

    pub(crate) fn source_binding(&self, work: &str, track: &str) -> io::Result<SourceBinding> {
        let edit = self.edit()?;
        let rate = SampleRate::new(self.source.sample_rate).or_invalid()?;
        SourceBinding::parse(BindingInput {
            work_id: work.into(),
            track_id: track.into(),
            source_id: edit.media_id.clone(),
            sha256: edit.sha256.clone(),
            clock: FrameClock::new(self.source.id, rate).or_invalid()?,
            frame_count: edit.frames,
        })
        .map_err(|error| invalid(format!("{error:?}")))
    }

    pub(crate) fn seam_frames(&self) -> impl Iterator<Item = i64> + '_ {
        self.seams.iter().map(|seam| seam.frame)
    }

    pub(crate) fn retained_sources(&self) -> impl Iterator<Item = Span> + '_ {
        self.retained_ranges().map(|(source, _)| source)
    }

    pub(crate) fn retained_ranges(&self) -> impl Iterator<Item = (Span, Span)> + '_ {
        self.items.iter().filter_map(|item| match item {
            Item::Voice(voice) => Some((voice.source, voice.program)),
            Item::Silence(_) => None,
        })
    }

    fn validate(&self, source_frames: i64) -> io::Result<()> {
        let geometry = || invalid("timeline のフレーム範囲が不正です");
        let mut end = 0;
        if self.items.is_empty() || self.seams.len() != self.items.len() - 1 {
            return Err(geometry());
        }
        for item in &self.items {
            let program = item.program();
            if program[0] != end || !within(program, self.program_frames) {
                return Err(geometry());
            }
            if let Item::Voice(voice) = item {
                if !within(voice.source, source_frames) || len(voice.source) != len(program) {
                    return Err(geometry());
                }
            }
            end = program[1];
        }
        if end != self.program_frames {
            return Err(geometry());
        }
        let mut previous_fade_end = 0;
        for (index, seam) in self.seams.iter().enumerate() {
            let (left, right) = (&self.items[index], &self.items[index + 1]);
            if seam.index != index || seam.frame != left.program()[1] {
                return Err(geometry());
            }
            if let Transition::Crossfade(fade) = &seam.transition {
                let (Item::Voice(left), Item::Voice(right)) = (left, right) else {
                    return Err(geometry());
                };
                if !within(fade.program, self.program_frames)
                    || fade.program[0] < left.program[0].max(previous_fade_end)
                    || fade.program[1] > right.program[1]
                    || fade.program[0] > seam.frame
                    || fade.program[1] < seam.frame
                    || len(fade.program) < 2
                    || !within(fade.left_read, source_frames)
                    || !within(fade.right_read, source_frames)
                    || !matches_read(fade.left_read, fade.program, left)
                    || !matches_read(fade.right_read, fade.program, right)
                {
                    return Err(geometry());
                }
                previous_fade_end = fade.program[1];
            }
        }
        let rate = SampleRate::new(self.program.sample_rate).or_invalid()?;
        for effect in &self.se {
            if !within(effect.program, self.program_frames)
                || !within(effect.source, effect.asset_frames)
                || effect.period_frames
                    != resampled_length(
                        len(effect.source),
                        SampleRate::new(effect.asset.sample_rate).or_invalid()?,
                        rate,
                    )
                    .or_invalid()?
                || !(0..effect.period_frames).contains(&effect.loop_offset_frames)
            {
                return Err(geometry());
            }
        }
        Ok(())
    }

    fn base_segments(&self) -> io::Result<Vec<(Span, Base<'_>)>> {
        let mut segments = Vec::new();
        let mut start = 0;
        for (index, item) in self.items.iter().enumerate() {
            let mut end = item.program()[1];
            let crossfade = self
                .seams
                .get(index)
                .and_then(|seam| match &seam.transition {
                    Transition::Crossfade(fade) => Some((seam.frame, fade)),
                    _ => None,
                });
            if let Some((_, fade)) = crossfade {
                end = fade.program[0];
            }
            if start < end {
                let base = match item {
                    Item::Voice(voice) => Base::Voice(Contribution {
                        voice,
                        source_offset: voice.source[0] - voice.program[0],
                    }),
                    Item::Silence(gap) => Base::Gap(gap),
                };
                segments.push(([start, end], base));
            }
            start = end;
            if let Some((seam_frame, fade)) = crossfade {
                let (Item::Voice(left), Some(Item::Voice(right))) =
                    (item, self.items.get(index + 1))
                else {
                    return Err(invalid("timeline crossfade has no adjacent voice items"));
                };
                segments.push((
                    fade.program,
                    Base::Crossfade {
                        fade,
                        seam_frame,
                        left: Contribution {
                            voice: left,
                            source_offset: fade.left_read[0] - fade.program[0],
                        },
                        right: Contribution {
                            voice: right,
                            source_offset: fade.right_read[0] - fade.program[0],
                        },
                    },
                ));
                start = fade.program[1];
            }
        }
        Ok(segments)
    }

    pub(crate) fn source_context(&self) -> io::Result<SourceContext<'_>> {
        Ok(SourceContext(self.base_segments()?))
    }

    pub(super) fn project(
        &self,
        range: Span,
        from_source: bool,
        report: &ProbeBuild,
    ) -> io::Result<Value> {
        let mut covered = Vec::new();
        let mut segments = Vec::new();
        for (program, base) in self.base_segments()? {
            let hits: Vec<_> = if from_source {
                let contributions = match base {
                    Base::Voice(voice) => [Some(voice), None],
                    Base::Crossfade { left, right, .. } => [Some(left), Some(right)],
                    Base::Gap(_) => [None, None],
                };
                contributions
                    .into_iter()
                    .flatten()
                    .filter_map(|voice| {
                        let source = intersect(range, shift(program, voice.source_offset))?;
                        covered.push(source);
                        Some(shift(source, -voice.source_offset))
                    })
                    .collect()
            } else {
                intersect(program, range).into_iter().collect()
            };
            for hit in merge_intervals(hits) {
                self.split_with_effects(hit, &base, report, &mut segments)?;
            }
        }
        let mut unmapped = Vec::new();
        if from_source {
            let mut start = range[0];
            for [lo, hi] in merge_intervals(covered)
                .into_iter()
                .chain([[range[1], range[1]]])
            {
                if start < lo {
                    unmapped.push([start, lo]);
                }
                start = hi;
            }
        }
        let edit = self.edit()?;
        Ok(json!({
            "source_clock": {"id": self.source.id, "sample_rate": self.source.sample_rate, "sha256": edit.sha256, "frames": edit.frames},
            "build_clock": {"id": self.program.id, "sample_rate": self.program.sample_rate, "frames": self.program_frames},
            "segments": segments,
            "unmapped_source": unmapped,
        }))
    }

    fn split_with_effects(
        &self,
        hit: Span,
        base: &Base<'_>,
        report: &ProbeBuild,
        out: &mut Vec<Value>,
    ) -> io::Result<()> {
        let mut boundaries = BTreeSet::from(hit);
        let mut effects = Vec::new();
        for effect in &self.se {
            let Some([start, end]) = intersect(hit, effect.program) else {
                continue;
            };
            boundaries.extend([start, end]);
            let period = effect.period_frames;
            let origin = effect.loop_origin();
            let mut wrap = origin + (start - origin) / period * period;
            while let Some(next) = wrap.checked_add(period).filter(|&next| next < end) {
                boundaries.insert(next);
                wrap = next;
            }
            effects.push(effect);
        }
        let boundaries: Vec<_> = boundaries.into_iter().collect();
        for pair in boundaries.windows(2) {
            let program = [pair[0], pair[1]];
            let se: Vec<_> = effects
                .iter()
                .filter(|effect| intersect(program, effect.program).is_some())
                .map(|effect| effect.project(program, self.program.sample_rate, report))
                .collect();
            let sources = match base {
                Base::Voice(voice) => json!({
                    "kind": "voice", "source": shift(program, voice.source_offset), "clip_id": voice.voice.id,
                    "gain_db": voice.voice.gain_db,
                }),
                Base::Crossfade {
                    fade,
                    seam_frame,
                    left,
                    right,
                } => json!({
                    "kind": "crossfade", "program": fade.program, "seam_frame": seam_frame,
                    "law": match fade.law { Law::Linear => "linear", Law::EqualPower => "equal_power" },
                    "left": fade.contribution(*left, program, true)?,
                    "right": fade.contribution(*right, program, false)?,
                }),
                Base::Gap(gap) => json!({
                    "kind": "silence", "source": null, "gap_purpose": gap.purpose, "reference_id": gap.reference_id,
                }),
            };
            out.push(json!({"program": program, "voice": sources, "se": se}));
        }
        Ok(())
    }
}

fn matches_read(read: Span, program: Span, voice: &Voice) -> bool {
    len(read) == len(program) && read[0] - program[0] == voice.source[0] - voice.program[0]
}

use crate::commands::util::merge_intervals;

impl Fade {
    fn contribution(
        &self,
        voice: Contribution<'_>,
        program: Span,
        outgoing: bool,
    ) -> io::Result<Value> {
        let frames = len(self.program) as usize;
        let (fade_in, fade_out) = if outgoing { (0, frames) } else { (frames, 0) };
        let law = match self.law {
            Law::Linear => FadeLaw::Linear,
            Law::EqualPower => FadeLaw::EqualPower,
        };
        let weight = |frame: i64| -> io::Result<f64> {
            let offset = (frame - self.program[0]) as usize;
            Ok(envelope(frames, fade_in, fade_out, offset, 1, law).or_invalid()?[0])
        };
        Ok(json!({
            "clip_id": voice.voice.id, "source": shift(program, voice.source_offset), "gain_db": voice.voice.gain_db,
            "weight_first": weight(program[0])?, "weight_last": weight(program[1] - 1)?,
        }))
    }
}

impl Effect {
    fn loop_origin(&self) -> i64 {
        self.program[0] - self.loop_offset_frames
    }

    fn project(&self, program: Span, program_rate: u32, report: &ProbeBuild) -> Value {
        let iteration = (program[0] - self.loop_origin()) / self.period_frames;
        let origin = self.loop_origin() + iteration * self.period_frames;
        let offset = |frame: i64| i128::from(frame - origin) * i128::from(self.asset.sample_rate);
        let rate = i128::from(program_rate);
        let source_frame = |delta: i128| {
            (i128::from(self.source[0]) + delta).min(i128::from(self.source[1])) as i64
        };
        let source = [
            source_frame(offset(program[0]) / rate),
            source_frame((offset(program[1]) + rate - 1) / rate),
        ];
        json!({
            "placement_id": self.id, "asset_id": self.asset_id,
            "asset_clock_id": self.asset.id, "asset_sample_rate": self.asset.sample_rate,
            "source": source, "iteration": iteration, "gain_db": self.gain_db, "pan": self.pan,
            "asset_channels": self.asset_channels, "measured_levels": report.se_levels.get(&self.id),
        })
    }
}
