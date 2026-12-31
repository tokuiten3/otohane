use std::collections::BTreeMap;
use std::path::Path;
use std::{fs, io};

use otohane_plan::decisions::SourceBinding;
use otohane_plan::interval::SourceRange;

use super::planning::{Boundary, Plan};
use super::{
    audio::{self, ClipMeter},
    planning, Chapter, ShortClip, Span, Take, TakeBoundaries,
};
use crate::pass::ClipFrameRanges;
use crate::util::{invalid, InvalidResultExt};

pub(super) fn planned_clip_ranges(plan: &Plan, source: &SourceBinding) -> ClipFrameRanges {
    let takes =
        plan.takes.iter().enumerate().map(|(index, (_, ranges))| {
            (clip_id("take", index), padded_take_ranges(ranges, source))
        });
    let short = plan.short.iter().enumerate().map(|(index, clip)| {
        (
            source.clip_id("short", index),
            vec![planning::frames(clip.range)],
        )
    });
    takes
        .chain(short)
        .chain(chapter_clip_ranges(source))
        .collect()
}

pub(crate) fn chapter_clip_ranges(source: &SourceBinding) -> ClipFrameRanges {
    chapter_ranges(source.frame_count(), i64::from(source.clock().rate().hz()))
        .enumerate()
        .map(|(index, range)| (clip_id("chapter", index), vec![range]))
        .collect()
}

pub(crate) fn bind_clip_ranges(
    clips: ClipFrameRanges,
    source: &SourceBinding,
) -> io::Result<BTreeMap<String, Vec<SourceRange>>> {
    clips
        .into_iter()
        .map(|(id, ranges)| {
            let spans = ranges
                .into_iter()
                .map(|[start, end]| {
                    if end > source.frame_count() {
                        return Err(invalid("聴取クリップが原音の範囲外です"));
                    }
                    SourceRange::from_values(source.clock(), start, end).or_invalid()
                })
                .collect::<io::Result<_>>()?;
            Ok((id, spans))
        })
        .collect()
}

fn clip_id(kind: &str, index: usize) -> String {
    format!("{kind}-{:03}", index + 1)
}

fn padded_take_ranges(ranges: &[SourceRange], source: &SourceBinding) -> Vec<Span> {
    let frames = source.frame_count();
    let rate = i64::from(source.clock().rate().hz());
    ranges
        .iter()
        .map(|range| {
            [
                (range.start().value() - rate).max(0),
                range.end().value().saturating_add(rate).min(frames),
            ]
        })
        .collect()
}

fn clip_files<T, R>(
    out: &Path,
    directory: &str,
    clip_id: impl Fn(usize) -> String,
    requests: impl IntoIterator<Item = T>,
    mut render: impl FnMut(T, String, String) -> io::Result<R>,
) -> io::Result<Vec<R>> {
    fs::create_dir(out.join(directory))?;
    requests
        .into_iter()
        .enumerate()
        .map(|(index, request)| {
            let id = clip_id(index);
            let wav = format!("{directory}/{id}.wav");
            render(request, id, wav)
        })
        .collect()
}

pub(super) fn render_takes(
    reader: &mut otohane_io::audio::AudioReader,
    out: &Path,
    groups: Vec<(String, Vec<SourceRange>)>,
    boundaries: &[Boundary],
    source: &SourceBinding,
) -> io::Result<Vec<Take>> {
    let padding = i64::from(source.clock().rate().hz()) / 4;
    clip_files(
        out,
        "takes",
        |index| clip_id("take", index),
        groups,
        |(dialogue_id, ranges), id, wav| {
            let at = |frame| {
                boundaries_in(boundaries, [frame, frame])
                    .last()
                    .map(|point| point.id.clone())
                    .ok_or_else(|| invalid(format!("テイク端 {frame} に境界 ID がありません")))
            };
            let take_boundaries = ranges
                .iter()
                .map(|range| {
                    Ok(TakeBoundaries {
                        start_boundary_id: at(range.start().value())?,
                        end_boundary_id: at(range.end().value())?,
                    })
                })
                .collect::<io::Result<_>>()?;
            let source_ranges = padded_take_ranges(&ranges, source);
            let rendered = audio::render(reader, &out.join(&wav), &source_ranges, padding, |_| ())?;
            let mut cursor = 0;
            let clip_ranges = source_ranges
                .iter()
                .map(|&[start, end]| {
                    let range = [cursor, cursor + end - start];
                    cursor = range[1] + padding;
                    range
                })
                .collect();
            Ok(Take {
                id,
                wav,
                dialogue_id,
                take_boundaries,
                source_ranges,
                clip_ranges,
                frames: rendered.frames,
                gain_db: rendered.gain_db,
            })
        },
    )
}

pub(super) fn render_short(
    reader: &mut otohane_io::audio::AudioReader,
    out: &Path,
    requests: Vec<planning::ShortRequest>,
    boundaries: &[Boundary],
    source: &SourceBinding,
) -> io::Result<Vec<ShortClip>> {
    clip_files(
        out,
        "short",
        |index| source.clip_id("short", index),
        requests,
        |request, id, wav| {
            let range = planning::frames(request.range);
            let info = reader.info();
            let mut meter = ClipMeter::new(info.sample_rate, info.channels as usize);
            let rendered = audio::render(reader, &out.join(&wav), &[range], 0, |samples| {
                meter.push(samples);
            })?;
            let measures = meter.finish(range[0]);
            Ok(ShortClip {
                id,
                wav,
                range,
                boundary_ids: boundary_ids(boundaries, range),
                reasons: request.reasons,
                gain_db: rendered.gain_db,
                low_band_ratio: measures.low_band_ratio,
                l_minus_r_db: measures.l_minus_r_db,
                transients: measures.transients,
            })
        },
    )
}

pub(super) fn render_chapters(
    reader: &mut otohane_io::audio::AudioReader,
    out: &Path,
    boundaries: &[Boundary],
    source: &SourceBinding,
) -> io::Result<Vec<Chapter>> {
    clip_files(
        out,
        "chapters",
        |index| clip_id("chapter", index),
        chapter_ranges(source.frame_count(), i64::from(source.clock().rate().hz())),
        |range, id, wav| {
            let rendered = audio::render(reader, &out.join(&wav), &[range], 0, |_| ())?;
            Ok(Chapter {
                id,
                wav,
                range,
                boundary_ids: boundary_ids(boundaries, range),
                gain_db: rendered.gain_db,
            })
        },
    )
}

fn boundaries_in(boundaries: &[Boundary], [start, end]: Span) -> &[Boundary] {
    let first = boundaries.partition_point(|point| point.frame < start);
    let last = boundaries.partition_point(|point| point.frame <= end);
    &boundaries[first..last]
}

fn boundary_ids(boundaries: &[Boundary], range: Span) -> Vec<String> {
    boundaries_in(boundaries, range)
        .iter()
        .map(|point| point.id.clone())
        .collect()
}

fn chapter_ranges(frames: i64, rate: i64) -> impl Iterator<Item = Span> {
    let normal_overlap = 8 * rate;
    let normal_step = 75 * rate - normal_overlap;
    let count = if frames <= 90 * rate {
        1
    } else {
        let length = frames - normal_overlap;
        let max_step = 90 * rate - normal_overlap;
        let minimum = (length as u64).div_ceil(max_step as u64) as i64;
        let nearest = length.saturating_add(normal_step / 2) / normal_step;
        minimum.max(nearest).max(2)
    };
    let overlap = match count {
        1 => 0,
        2 => normal_overlap.max(120 * rate - frames),
        _ => normal_overlap,
    };
    let step = (frames - overlap) / count;
    let remainder = (frames - overlap) % count;
    (0..count).map(move |index| {
        let start = index * step + index.min(remainder);
        let end = start + step + i64::from(index < remainder) + overlap;
        [start, end]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_rounding_keeps_the_ninety_second_limit_around_175_seconds() {
        let rate = 48_000;
        for seconds in 174..=176 {
            let ranges: Vec<_> = chapter_ranges(seconds * rate, rate).collect();
            assert_eq!(ranges.first().unwrap()[0], 0);
            assert_eq!(ranges.last().unwrap()[1], seconds * rate);
            assert!(ranges
                .iter()
                .all(|[start, end]| (60 * rate..=90 * rate).contains(&(end - start))));
            assert!(ranges
                .windows(2)
                .all(|pair| pair[0][1] - pair[1][0] == 8 * rate));
        }
    }
}
