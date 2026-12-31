use crate::util::{invalid, merge_intervals, InvalidResultExt};
use std::{collections::BTreeSet, io};

use otohane_dsp::fade;
use otohane_io::{
    snapshot::source_media_id,
    timeline::{self, Effect, Item, Span, TimelineDocument, Transition},
};
use otohane_plan::{
    snapshot::ContentHash,
    timeline::{FadeLaw, GapPurpose},
};
use serde_json::{json, Value};

use super::{Axis, ProbeBuild};

#[derive(Clone, Copy)]
struct Contribution<'a> {
    clip_id: &'a str,
    gain_db: f64,
    source_offset: i64,
}

#[derive(Clone, Copy)]
enum Base<'a> {
    Voice(Contribution<'a>),
    Crossfade {
        program: Span,
        law: FadeLaw,
        seam_frame: i64,
        left: Contribution<'a>,
        right: Contribution<'a>,
    },
    Gap {
        purpose: GapPurpose,
        reference_id: &'a str,
    },
}

impl<'a> Base<'a> {
    fn of(item: &'a Item<'_>) -> Self {
        match item {
            Item::Voice {
                id,
                source,
                program,
                gain_db,
            } => Self::Voice(Contribution {
                clip_id: id,
                gain_db: *gain_db,
                source_offset: source[0] - program[0],
            }),
            Item::Silence {
                purpose,
                reference_id,
                ..
            } => Self::Gap {
                purpose: *purpose,
                reference_id,
            },
        }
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

fn len([start, end]: Span) -> i64 {
    end - start
}

pub(super) fn decode(
    bytes: &[u8],
    schema: &str,
    report: &ProbeBuild,
    project: &str,
) -> io::Result<TimelineDocument<'static>> {
    if ContentHash::of(bytes) != report.timeline_sha256 {
        return Err(invalid(
            "timeline.json が build-report の SHA-256 と一致しません",
        ));
    }
    let foreign = || invalid("timeline.json が指定の build とトラックに一致しません");
    if schema != timeline::SCHEMA {
        return Err(foreign());
    }
    let timeline = timeline::decode(bytes)?;
    if timeline.snapshot_sha256 != report.snapshot_sha256
        || timeline.edit_audio()?.media_id != source_media_id(project, "edit")
    {
        return Err(foreign());
    }
    Ok(timeline)
}

pub(super) fn check_source(
    timeline: &TimelineDocument<'_>,
    sha: ContentHash,
    rate: u32,
    frames: i64,
) -> io::Result<()> {
    let edit = timeline.edit_audio()?;
    if edit.sha256 != sha || timeline.source.sample_rate != rate || edit.frames != frames {
        return Err(invalid("解析と比較 build の原音が一致しません"));
    }
    Ok(())
}

fn base_segments<'a>(timeline: &'a TimelineDocument<'_>) -> io::Result<Vec<(Span, Base<'a>)>> {
    let mut segments = Vec::new();
    let mut start = 0;
    for (index, item) in timeline.items.iter().enumerate() {
        let base = Base::of(item);
        let crossfade = timeline
            .seams
            .get(index)
            .and_then(|seam| match seam.transition {
                Transition::Crossfade { program, law, .. } => Some((seam.frame, program, law)),
                _ => None,
            });
        let end = crossfade.map_or(item.program()[1], |(_, program, _)| program[0]);
        if start < end {
            segments.push(([start, end], base));
        }
        start = end;
        if let Some((seam_frame, program, law)) = crossfade {
            let next = timeline.items.get(index + 1).map(Base::of);
            let (Base::Voice(left), Some(Base::Voice(right))) = (base, next) else {
                return Err(invalid("timeline crossfade has no adjacent voice items"));
            };
            segments.push((
                program,
                Base::Crossfade {
                    program,
                    law,
                    seam_frame,
                    left,
                    right,
                },
            ));
            start = program[1];
        }
    }
    Ok(segments)
}

pub(super) fn project(
    timeline: &TimelineDocument<'_>,
    range: Span,
    axis: Axis<'_>,
    report: &ProbeBuild,
) -> io::Result<Value> {
    let from_source = matches!(axis, Axis::Source { .. });
    let mut covered = Vec::new();
    let mut segments = Vec::new();
    for (program, base) in base_segments(timeline)? {
        let hits: Vec<_> = if from_source {
            let contributions = match base {
                Base::Voice(voice) => [Some(voice), None],
                Base::Crossfade { left, right, .. } => [Some(left), Some(right)],
                Base::Gap { .. } => [None, None],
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
            split_with_effects(timeline, hit, &base, report, &mut segments)?;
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
    let edit = timeline.edit_audio()?;
    Ok(json!({
        "source_clock": {"id": timeline.source.id, "sample_rate": timeline.source.sample_rate, "sha256": edit.sha256, "frames": edit.frames},
        "build_clock": {"id": timeline.program.id, "sample_rate": timeline.program.sample_rate, "frames": timeline.program_frames},
        "segments": segments,
        "unmapped_source": unmapped,
    }))
}

fn split_with_effects(
    timeline: &TimelineDocument<'_>,
    hit: Span,
    base: &Base<'_>,
    report: &ProbeBuild,
    out: &mut Vec<Value>,
) -> io::Result<()> {
    let mut boundaries = BTreeSet::from(hit);
    let mut effects = Vec::new();
    for effect in &timeline.se {
        let Some([start, end]) = intersect(hit, effect.program) else {
            continue;
        };
        boundaries.extend([start, end]);
        let period = effect.period_frames;
        let origin = loop_origin(effect);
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
            .map(|effect| project_effect(effect, program, timeline.program.sample_rate, report))
            .collect();
        let sources = match base {
            Base::Voice(voice) => json!({
                "kind": "voice", "source": shift(program, voice.source_offset), "clip_id": voice.clip_id,
                "gain_db": voice.gain_db,
            }),
            Base::Crossfade {
                program: fade,
                law,
                seam_frame,
                left,
                right,
            } => json!({
                "kind": "crossfade", "program": fade, "seam_frame": seam_frame,
                "law": law,
                "left": crossfade_contribution(*fade, *law, *left, program, true)?,
                "right": crossfade_contribution(*fade, *law, *right, program, false)?,
            }),
            Base::Gap {
                purpose,
                reference_id,
            } => json!({
                "kind": "silence", "source": null, "gap_purpose": purpose, "reference_id": reference_id,
            }),
        };
        out.push(json!({"program": program, "voice": sources, "se": se}));
    }
    Ok(())
}

fn crossfade_contribution(
    fade: Span,
    law: FadeLaw,
    voice: Contribution<'_>,
    program: Span,
    outgoing: bool,
) -> io::Result<Value> {
    let frames = len(fade) as usize;
    let (fade_in, fade_out) = if outgoing { (0, frames) } else { (frames, 0) };
    let law = match law {
        FadeLaw::Linear => fade::FadeLaw::Linear,
        FadeLaw::EqualPower => fade::FadeLaw::EqualPower,
    };
    let weight = |frame: i64| -> io::Result<f64> {
        let offset = (frame - fade[0]) as usize;
        Ok(fade::envelope(frames, fade_in, fade_out, offset, 1, law).or_invalid()?[0])
    };
    Ok(json!({
        "clip_id": voice.clip_id, "source": shift(program, voice.source_offset), "gain_db": voice.gain_db,
        "weight_first": weight(program[0])?, "weight_last": weight(program[1] - 1)?,
    }))
}

fn loop_origin(effect: &Effect<'_>) -> i64 {
    effect.program[0] - effect.loop_offset_frames
}

fn project_effect(
    effect: &Effect<'_>,
    program: Span,
    program_rate: u32,
    report: &ProbeBuild,
) -> Value {
    let iteration = (program[0] - loop_origin(effect)) / effect.period_frames;
    let origin = loop_origin(effect) + iteration * effect.period_frames;
    let offset = |frame: i64| i128::from(frame - origin) * i128::from(effect.asset.sample_rate);
    let rate = i128::from(program_rate);
    let source_frame = |delta: i128| {
        (i128::from(effect.source[0]) + delta).min(i128::from(effect.source[1])) as i64
    };
    let source = [
        source_frame(offset(program[0]) / rate),
        source_frame((offset(program[1]) + rate - 1) / rate),
    ];
    json!({
        "placement_id": effect.id, "asset_id": effect.asset_id,
        "asset_clock_id": effect.asset.id, "asset_sample_rate": effect.asset.sample_rate,
        "source": source, "iteration": iteration, "gain_db": effect.gain_db, "pan": effect.pan,
        "asset_channels": effect.asset_channels, "measured_levels": report.se_levels.get(&*effect.id),
    })
}
