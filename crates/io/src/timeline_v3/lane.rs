use super::{add, frames, Clip, Crossfade, Lane, LaneInput, Span};
use crate::invalid;
use otohane_foundation::config::FadeParams;
use std::io;

impl Lane {
    pub(super) fn apply_fades(
        &mut self,
        input: &LaneInput<'_>,
        rate: u32,
        fade: &FadeParams,
    ) -> io::Result<()> {
        for request in input.ledger.edit().seam_crossfades() {
            let (index, pair) = self
                .clips
                .windows(2)
                .enumerate()
                .find(|(_, pair)| {
                    pair[0].segment == request.left_segment.as_str()
                        && pair[1].segment == request.right_segment.as_str()
                })
                .ok_or_else(|| invalid("missing lane crossfade seam"))?;
            let (left, right) = (&pair[0], &pair[1]);
            let before = frames(request.before_ms / 1000., rate)?;
            let after = frames(request.after_ms / 1000., rate)?;
            let window = |at| -> io::Result<Span> { Ok([add(at, -before)?, add(at, after)?]) };
            let fade = Crossfade {
                program: window(left.program[1])?,
                left_read: window(left.source[1])?,
                right_read: window(right.source[0])?,
            };
            if left.program[1] != right.program[0]
                || fade.program[0] < left.program[0]
                || fade.program[1] > right.program[1]
            {
                return Err(invalid("crossfade outside adjacent allocations"));
            }
            self.crossfades.insert(index, fade);
        }
        if let Some(ir) = &input.ir {
            for seam in ir.seams() {
                let otohane_plan::timeline::SeamTransition::Crossfade(f) = seam.transition else {
                    continue;
                };
                let left = ir.items()[seam.boundary_index]
                    .voice()
                    .ok_or_else(|| invalid("crossfade requires voice"))?;
                let right = ir.items()[seam.boundary_index + 1]
                    .voice()
                    .ok_or_else(|| invalid("crossfade requires voice"))?;
                if let Some((i, pair)) = self.clips.windows(2).enumerate().find(|(_, c)| {
                    c[0].source[1] == left.source().end().value()
                        && c[1].source[0] == right.source().start().value()
                        && c[0].program[1] == c[1].program[0]
                }) {
                    let at = pair[0].program[1];
                    self.crossfades.insert(
                        i,
                        Crossfade {
                            program: [
                                add(at, f.program.start().value() - seam.at.value())?,
                                add(at, f.program.end().value() - seam.at.value())?,
                            ],
                            left_read: [f.left_read.start().value(), f.left_read.end().value()],
                            right_read: [f.right_read.start().value(), f.right_read.end().value()],
                        },
                    );
                }
            }
        }
        if let Some([measured, quiet, protected]) = &input.edges {
            use otohane_plan::{
                interval::SourceRange,
                timeline::{cal10_edge_frames, Cal10Evidence, FadeDirection},
            };
            let evidence = Cal10Evidence {
                measured,
                quiet,
                protected,
            };
            for index in 0..self.clips.len() {
                let start = self.clips[index].program[0];
                let end = self.clips[index].program[1];
                let exposed_start = index == 0 || self.clips[index - 1].program[1] < start;
                let exposed_end = self
                    .clips
                    .get(index + 1)
                    .is_none_or(|next| end < next.program[0]);
                let prev_reserved = index
                    .checked_sub(1)
                    .and_then(|i| self.crossfades.get(&i))
                    .map_or(0, |f| f.program[1] - start);
                let next_reserved = self
                    .crossfades
                    .get(&index)
                    .map_or(0, |f| end - f.program[0]);
                let c = &mut self.clips[index];
                let source = SourceRange::from_values(measured.clock(), c.source[0], c.source[1])
                    .map_err(invalid)?;
                if exposed_start {
                    c.fade_in = cal10_edge_frames(
                        source,
                        FadeDirection::In,
                        source.len() - c.fade_out - next_reserved,
                        evidence,
                        fade,
                    )
                    .map_err(invalid)?;
                }
                if exposed_end {
                    c.fade_out = cal10_edge_frames(
                        source,
                        FadeDirection::Out,
                        source.len() - c.fade_in - prev_reserved,
                        evidence,
                        fade,
                    )
                    .map_err(invalid)?;
                }
            }
        }
        for index in 0..self.clips.len() {
            let c = &self.clips[index];
            if c.role != "overlay"
                || c.block_id != c.utterance_id
                || self
                    .clips
                    .get(index + 1)
                    .is_some_and(|next| next.utterance_id == c.utterance_id)
            {
                continue;
            }
            let start = index
                .checked_sub(1)
                .and_then(|i| self.crossfades.get(&i))
                .map_or(c.program[0] + c.fade_in, |f| {
                    f.program[1].max(c.program[0] + c.fade_in)
                });
            self.clips[index].fade_out = frames(0.35, rate)?.min(c.program[1] - start);
        }
        self.validate_fades()
    }
    pub fn utterances(&self) -> impl Iterator<Item = &[Clip]> {
        self.clips.chunk_by(|a, b| a.utterance_id == b.utterance_id)
    }
    pub(super) fn quiet_split(&self, at: i64, quiet: &[Span]) -> io::Result<Option<(usize, i64)>> {
        if self
            .crossfades
            .values()
            .any(|f| f.program[0] <= at && at <= f.program[1])
        {
            return Err(invalid("SpacingUnavailable"));
        }
        let edge_safe = |c: &Clip, w: Span| {
            quiet.iter().any(|q| q[0] <= w[0] && w[1] <= q[1])
                && !c.protected_ranges().any(|r| r[0] < w[1] && w[0] < r[1])
        };
        for pair in self.clips.windows(2) {
            if pair[0].program[1] == at && pair[1].program[0] == at {
                let left_edge = [pair[0].source[1] - 1, pair[0].source[1]];
                let right_edge = [pair[1].source[0], pair[1].source[0] + 1];
                if !edge_safe(&pair[0], left_edge) || !edge_safe(&pair[1], right_edge) {
                    return Err(invalid("SpacingUnavailable"));
                }
            }
        }
        let mut split = None;
        for (index, c) in self
            .clips
            .iter()
            .enumerate()
            .filter(|(_, c)| c.program[0] < at && at < c.program[1])
        {
            let source = c.source[0] + (at - c.program[0]);
            let window = [
                (source - 1).max(c.source[0]),
                source.saturating_add(1).min(c.source[1]),
            ];
            let safe = edge_safe(c, window)
                && !(c.fade_in > 0 && at <= c.program[0] + c.fade_in)
                && !(c.fade_out > 0 && at >= c.program[1] - c.fade_out);
            if !safe {
                return Err(invalid("SpacingUnavailable"));
            }
            split = Some((index, source));
        }
        Ok(split)
    }
    pub(super) fn split_quiet(&mut self, at: i64, quiet: &[Span]) -> io::Result<()> {
        if let Some((index, source)) = self.quiet_split(at, quiet)? {
            let declick = (3 * i64::from(self.sample_rate) + 500) / 1000;
            let ramp = |len: i64| {
                let frames = declick.min(len.max(0));
                if frames >= 2 {
                    frames
                } else {
                    0
                }
            };
            let prev_reserved = index
                .checked_sub(1)
                .and_then(|i| self.crossfades.get(&i))
                .map_or(0, |f| f.program[1] - self.clips[index].program[0]);
            let next_reserved = self
                .crossfades
                .get(&index)
                .map_or(0, |f| self.clips[index].program[1] - f.program[0]);
            let left = &mut self.clips[index];
            let mut right = left.clone();
            left.source[1] = source;
            left.program[1] = at;
            left.fade_out = ramp(left.source[1] - left.source[0] - left.fade_in - prev_reserved);
            left.speech.retain(|r| r[1] <= source);
            if let Some(ranges) = &mut left.acoustic {
                ranges.retain(|r| r[1] <= source);
            }
            right.source[0] = source;
            right.program[0] = at;
            right.fade_in =
                ramp(right.source[1] - right.source[0] - right.fade_out - next_reserved);
            right.speech.retain(|r| r[0] >= source);
            if let Some(ranges) = &mut right.acoustic {
                ranges.retain(|r| r[0] >= source);
            }
            self.clips.insert(index + 1, right);
            let later = self.crossfades.split_off(&index);
            self.crossfades
                .extend(later.into_iter().map(|(i, f)| (i + 1, f)));
        }
        Ok(())
    }

    pub(super) fn validate_fades(&self) -> io::Result<()> {
        let mut previous_end = 0;
        for (&index, f) in &self.crossfades {
            let pair = self
                .clips
                .get(index..)
                .and_then(|c| c.get(..2))
                .ok_or_else(|| invalid("unknown crossfade seam"))?;
            let (left, right) = (&pair[0], &pair[1]);
            let seam = left.program[1];
            if seam != right.program[0]
                || f.program[0] < previous_end
                || f.program[0] < left.program[0]
                || f.program[1] > right.program[1]
                || f.program[0] > seam
                || seam > f.program[1]
                || f.program[1].checked_sub(f.program[0]).is_none_or(|n| n < 2)
            {
                return Err(invalid("invalid lane crossfade window"));
            }
            for (read, source) in [
                (f.left_read, left.source[1]),
                (f.right_read, right.source[0]),
            ] {
                if read[0] < 0
                    || read[1] > self.frames
                    || read[0].checked_sub(source) != f.program[0].checked_sub(seam)
                    || read[1].checked_sub(source) != f.program[1].checked_sub(seam)
                {
                    return Err(invalid("invalid lane crossfade read"));
                }
            }
            previous_end = f.program[1];
        }
        Ok(())
    }
}
