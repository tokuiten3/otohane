use super::{
    FadeBranch, FadeChoice, FadeDirection, FadeFallback, FadeLaw, RequestedFade,
    SeamCrossfadeOverride, SeamRequest, SeamTransition, TimelineIr, TransitionRequest, VoiceClip,
};
use crate::{
    interval::{DisjointSpans, SourceRange},
    time::{Clock, SampleRate, Source},
    Error, Result,
};
use otohane_foundation::config::FadeParams;
use std::collections::{BTreeMap, BTreeSet};

const DECLICK_MS: f64 = 3.0;

pub(super) fn choose_cal10_fades(
    ir: &TimelineIr,
    evidence: Cal10Evidence<'_>,
    overrides: &BTreeMap<usize, SeamCrossfadeOverride>,
    overlap: &BTreeSet<String>,
    config: &FadeParams,
) -> Result<Vec<SeamRequest>> {
    let clock = evidence.measured.clock();
    evidence.check(clock)?;
    if ir
        .seams()
        .iter()
        .any(|seam| seam.transition != SeamTransition::None || seam.choice.is_some())
    {
        return Err(Error::Invalid(
            "CAL-10 requires a timeline without existing fades",
        ));
    }
    let bodies = DisjointSpans::new(
        clock,
        ir.items()
            .iter()
            .filter_map(|item| item.voice().map(VoiceClip::source))
            .filter(|source| source.clock() == clock)
            .collect(),
    )?;
    let lengths = Lengths::for_rate(ir.clock().rate().hz(), config)?;

    let mut requests = Vec::new();
    let mut occupied_end = 0;
    for seam in ir.seams() {
        let index = seam.boundary_index;
        let available_left = seam.at.value() - occupied_end;
        if let Some(fade) = overrides.get(&index) {
            if fade.before > available_left {
                return Err(Error::Invalid("seam_crossfades overlap an adjacent fade"));
            }
            occupied_end = seam.at.checked_add(fade.after)?.value();
            requests.push(fade.request(index));
            continue;
        }
        let reserved_right = overrides.get(&(index + 1)).map_or(0, |fade| fade.before);
        let (transition, choice) = match (ir.items()[index].voice(), ir.items()[index + 1].voice())
        {
            (Some(clip), None) if clip.source().clock() == clock => single_ramp(
                clip.source(),
                FadeDirection::Out,
                available_left,
                &lengths,
                evidence,
            )?,
            (None, Some(clip)) if clip.source().clock() == clock => single_ramp(
                clip.source(),
                FadeDirection::In,
                clip.program().len() - reserved_right,
                &lengths,
                evidence,
            )?,
            _ => {
                let Some((left, right)) = voice_pair(ir, index, clock) else {
                    continue;
                };
                Search {
                    left,
                    right,
                    bodies: &bodies,
                    evidence,
                    available_left: left.program().len().min(available_left),
                    available_right: right.program().len() - reserved_right,
                }
                .select(&lengths, overlap.contains(right.id()))?
            }
        };
        let after = match transition {
            Some(TransitionRequest::Crossfade { after, .. }) => after,
            Some(TransitionRequest::Ramps { right_in, .. }) => right_in,
            None => 0,
        };
        occupied_end = seam.at.checked_add(after)?.value();
        requests.push(SeamRequest::cal10(index, transition, choice));
    }
    Ok(requests)
}

#[derive(Debug, Clone, Copy)]
pub struct Cal10Evidence<'a> {
    pub measured: &'a DisjointSpans<Source>,
    pub quiet: &'a DisjointSpans<Source>,
    pub protected: &'a DisjointSpans<Source>,
}

impl Cal10Evidence<'_> {
    fn check(&self, clock: Clock<Source>) -> Result<()> {
        if [self.measured, self.quiet, self.protected]
            .iter()
            .any(|spans| spans.clock() != clock)
        {
            return Err(Error::ClockMismatch);
        }
        if !self.quiet.difference(self.measured)?.spans().is_empty() {
            return Err(Error::Invalid("quiet ranges lack an acoustic measurement"));
        }
        Ok(())
    }
}

pub fn cal10_overlap_frames(rate: u32, config: &FadeParams) -> Result<i64> {
    Ok(Lengths::for_rate(rate, config)?.sounding)
}

pub fn cal10_edge_frames(
    source: SourceRange,
    direction: FadeDirection,
    available: i64,
    evidence: Cal10Evidence<'_>,
    config: &FadeParams,
) -> Result<i64> {
    let lengths = Lengths::for_rate(source.clock().rate().hz(), config)?;
    evidence.check(source.clock())?;
    let (ramp, _) = single_ramp(source, direction, available, &lengths, evidence)?;
    Ok(match ramp {
        Some(TransitionRequest::Ramps {
            left_out, right_in, ..
        }) => left_out + right_in,
        _ => 0,
    })
}
fn single_ramp(
    source: SourceRange,
    direction: FadeDirection,
    available: i64,
    lengths: &Lengths,
    evidence: Cal10Evidence<'_>,
) -> Result<(Option<TransitionRequest>, FadeChoice)> {
    let sides = |width| match direction {
        FadeDirection::Out => (width, 0),
        FadeDirection::In => (0, width),
    };
    let (width, edge) = match direction {
        FadeDirection::Out => (
            lengths.left_ramp,
            SourceRange::new(
                source
                    .end()
                    .checked_add(-lengths.left_ramp.min(source.len()))?,
                source.end(),
            )?,
        ),
        FadeDirection::In => (
            lengths.right_ramp,
            SourceRange::new(
                source.start(),
                source
                    .start()
                    .checked_add(lengths.right_ramp.min(source.len()))?,
            )?,
        ),
    };
    let (left_out, right_in) = sides(width);
    let requested = RequestedFade::Ramps { left_out, right_in };
    if !evidence.measured.contains(edge)? {
        return choice(
            None,
            FadeBranch::NoFade,
            requested,
            Some(FadeFallback::Unmeasured),
            true,
        );
    }
    let quiet = evidence.quiet.contains(edge)?;
    let ramp = RetainedRamp::new(
        direction,
        edge,
        available,
        quiet,
        lengths,
        evidence.protected,
    );
    let fallback = if ramp.blocked {
        Some(FadeFallback::ProtectedAudio)
    } else if ramp.frames < width {
        Some(if available < edge.len() {
            FadeFallback::AdjacentFade
        } else {
            FadeFallback::ShortBody
        })
    } else {
        None
    };
    let (left_out, right_in) = sides(ramp.frames);
    ramp_choice(
        left_out,
        right_in,
        quiet,
        requested,
        fallback,
        ramp.review || (ramp.frames == 0 && !quiet),
    )
}

struct RetainedRamp {
    frames: i64,
    blocked: bool,
    review: bool,
}

impl RetainedRamp {
    fn new(
        direction: FadeDirection,
        edge: SourceRange,
        available: i64,
        quiet: bool,
        lengths: &Lengths,
        protected: &DisjointSpans<Source>,
    ) -> Self {
        let usable = |frames| if frames >= 2 { frames } else { 0 };
        let quantize_ms = |frames| usable(lengths.rate.floor_to_exact_milliseconds(frames));
        let requested = usable(edge.len().min(available));
        let start = edge.start().value();
        let end = edge.end().value();
        let spans = protected.spans();
        let free = match direction {
            FadeDirection::Out => spans[..spans.partition_point(|s| s.start().value() < end)]
                .last()
                .map_or(requested, |s| requested.min((end - s.end().value()).max(0))),
            FadeDirection::In => spans
                .get(spans.partition_point(|s| s.end().value() <= start))
                .map_or(requested, |s| {
                    requested.min((s.start().value() - start).max(0))
                }),
        };
        let blocked = free < requested;
        let free = quantize_ms(free);
        let review = blocked && free == 0 && !quiet;
        let frames = if review {
            quantize_ms(lengths.declick.min(requested))
        } else {
            free
        };
        Self {
            frames,
            blocked,
            review,
        }
    }
}

struct Lengths {
    quiet: i64,
    outside: i64,
    protection_radius: i64,
    left_ramp: i64,
    right_ramp: i64,
    sounding: i64,
    declick: i64,
    rate: SampleRate,
}

impl Lengths {
    fn for_rate(hz: u32, config: &FadeParams) -> Result<Self> {
        config.validate().map_err(|_| {
            Error::Invalid("CAL-10 fade lengths must be finite and within [1, 5000] ms")
        })?;
        let rate = f64::from(hz);
        let frames = |ms: f64| (rate * ms / 1000.0_f64).round_ties_even() as i64;
        let lengths = Lengths {
            quiet: frames(config.quiet_crossfade_ms),
            outside: frames(config.nondialogue_crossfade_ms),
            protection_radius: frames((config.nondialogue_crossfade_ms / 2.0).ceil()),
            left_ramp: frames(config.cut_out_ms),
            right_ramp: frames(config.cut_in_ms),
            sounding: frames(config.sounding_crossfade_ms),
            declick: frames(DECLICK_MS),
            rate: SampleRate::new(hz)?,
        };
        if lengths.sounding < 2 {
            return Err(Error::Invalid(
                "sample rate cannot represent the CAL-10 sounding fade",
            ));
        }
        if lengths.quiet < 2
            || lengths.outside < 2
            || lengths.left_ramp < 2
            || lengths.right_ramp < 2
        {
            return Err(Error::Invalid(
                "sample rate cannot represent the configured CAL-10 fade lengths",
            ));
        }
        Ok(lengths)
    }
}

fn voice_pair(
    ir: &TimelineIr,
    index: usize,
    clock: Clock<Source>,
) -> Option<(&VoiceClip, &VoiceClip)> {
    let (left, right) = ir.items()[index]
        .voice()
        .zip(ir.items()[index + 1].voice())?;
    (left.source().clock() == clock
        && right.source().clock() == clock
        && left.material().bundle() == right.material().bundle()
        && left.source().end() != right.source().start())
    .then_some((left, right))
}

#[derive(Clone, Copy)]
struct CrossfadeCandidate {
    branch: FadeBranch,
    before: i64,
    after: i64,
}

impl CrossfadeCandidate {
    fn requested(self) -> RequestedFade {
        RequestedFade::Crossfade {
            frames: self.before + self.after,
        }
    }
}

impl Lengths {
    fn long_candidates(&self) -> [CrossfadeCandidate; 2] {
        [
            (FadeBranch::OutsideDialogue, self.outside),
            (FadeBranch::QuietHandles, self.quiet),
        ]
        .map(|(branch, length)| CrossfadeCandidate {
            branch,
            before: (length + 1) / 2,
            after: length / 2,
        })
    }

    fn sounding_candidate(&self) -> CrossfadeCandidate {
        CrossfadeCandidate {
            branch: FadeBranch::SoundingHandle,
            before: self.sounding,
            after: 0,
        }
    }
}

pub(super) fn handle_windows(
    ir: &TimelineIr,
    clock: Clock<Source>,
    config: &FadeParams,
) -> Result<DisjointSpans<Source>> {
    let lengths = Lengths::for_rate(ir.clock().rate().hz(), config)?;
    let mut windows = vec![];
    for seam in ir.seams() {
        let Some((left, right)) = voice_pair(ir, seam.boundary_index, clock) else {
            continue;
        };
        let left_end = left.source().end().value();
        let right_start = right.source().start().value();
        let end = left.material().bundle().extent().end().value();
        for CrossfadeCandidate { before, after, .. } in lengths
            .long_candidates()
            .into_iter()
            .chain([lengths.sounding_candidate()])
        {
            if right_start >= before {
                windows.push(SourceRange::from_values(
                    clock,
                    right_start - before,
                    right_start,
                )?);
            }
            if after > 0 && after <= end - left_end {
                windows.push(SourceRange::from_values(clock, left_end, left_end + after)?);
            }
        }
    }
    DisjointSpans::covering(clock, windows)
}

struct Search<'a> {
    left: &'a VoiceClip,
    right: &'a VoiceClip,
    bodies: &'a DisjointSpans<Source>,
    evidence: Cal10Evidence<'a>,
    available_left: i64,
    available_right: i64,
}

impl Search<'_> {
    fn select(
        &self,
        length: &Lengths,
        overlap: bool,
    ) -> Result<(Option<TransitionRequest>, FadeChoice)> {
        let left = self.left.source().end().value();
        let right = self.right.source().start().value();
        let left_edge = self.end_range(left, length.left_ramp.min(self.left.source().len()))?;
        let right_edge =
            self.start_range(right, length.right_ramp.min(self.right.source().len()))?;
        let ramps = RequestedFade::Ramps {
            left_out: length.left_ramp,
            right_in: length.right_ramp,
        };
        if !self.evidence.measured.contains(left_edge)?
            || !self.evidence.measured.contains(right_edge)?
        {
            return choice(
                None,
                FadeBranch::NoFade,
                ramps,
                Some(FadeFallback::Unmeasured),
                true,
            );
        }
        let sounding = length.sounding_candidate();
        if overlap {
            if let Ok(fade) = self.crossfade(sounding.before, sounding.after, false)? {
                return choice(
                    Some(fade),
                    sounding.branch,
                    sounding.requested(),
                    None,
                    false,
                );
            }
        }
        let mut failed_long = None;
        if left < right {
            let outside = self.outside_dialogue(left, length.protection_radius)?
                && self.outside_dialogue(right, length.protection_radius)?;
            for candidate in length.long_candidates() {
                if candidate.branch == FadeBranch::OutsideDialogue && !outside {
                    continue;
                }
                let requested = candidate.requested();
                match self.crossfade(candidate.before, candidate.after, true)? {
                    Ok(fade) => {
                        let (requested, reason) = failed_long
                            .map_or((requested, None), |(fallback, reason)| {
                                (fallback, Some(reason))
                            });
                        return choice(Some(fade), candidate.branch, requested, reason, false);
                    }
                    Err(reason) => {
                        failed_long.get_or_insert((requested, reason));
                    }
                }
            }
        }

        let quiet =
            self.evidence.quiet.contains(left_edge)? && self.evidence.quiet.contains(right_edge)?;
        let (requested, fallback) = if quiet {
            failed_long.map_or((ramps, None), |(requested, reason)| {
                (requested, Some(reason))
            })
        } else {
            let requested = sounding.requested();
            match self.crossfade(sounding.before, sounding.after, false)? {
                Ok(fade) => {
                    return choice(
                        Some(fade),
                        FadeBranch::SoundingHandle,
                        requested,
                        None,
                        false,
                    )
                }
                Err(reason) => (requested, Some(reason)),
            }
        };

        let left_ramp = RetainedRamp::new(
            FadeDirection::Out,
            left_edge,
            self.available_left,
            self.evidence.quiet.contains(left_edge)?,
            length,
            self.evidence.protected,
        );
        let right_ramp = RetainedRamp::new(
            FadeDirection::In,
            right_edge,
            self.available_right,
            self.evidence.quiet.contains(right_edge)?,
            length,
            self.evidence.protected,
        );
        let left_out = left_ramp.frames;
        let right_in = right_ramp.frames;
        let limited = if left_ramp.blocked || right_ramp.blocked {
            Some(FadeFallback::ProtectedAudio)
        } else if (self.available_left < self.left.source().len() && left_out < length.left_ramp)
            || (self.available_right < self.right.source().len() && right_in < length.right_ramp)
        {
            Some(FadeFallback::AdjacentFade)
        } else if left_out < length.left_ramp || right_in < length.right_ramp {
            Some(FadeFallback::ShortBody)
        } else {
            None
        };
        ramp_choice(
            left_out,
            right_in,
            quiet,
            requested,
            limited.or(fallback),
            left_ramp.review || right_ramp.review,
        )
    }

    fn crossfade(
        &self,
        before: i64,
        after: i64,
        quiet: bool,
    ) -> Result<std::result::Result<TransitionRequest, FadeFallback>> {
        if before > self.left.source().len() || after >= self.right.source().len() {
            return Ok(Err(FadeFallback::ShortBody));
        }
        if before > self.available_left || after > self.available_right {
            return Ok(Err(FadeFallback::AdjacentFade));
        }
        let left = self.left.source().end().value();
        let right = self.right.source().start().value();
        if self
            .evidence
            .protected
            .intersects(self.end_range(left, before)?)?
            || (after > 0
                && self
                    .evidence
                    .protected
                    .intersects(self.start_range(right, after)?)?)
        {
            return Ok(Err(FadeFallback::ProtectedAudio));
        }
        let extent = self.left.material().bundle().extent().end().value();
        if right < before || after > extent - left {
            return Ok(Err(FadeFallback::UnconfirmedHandle));
        }
        let geometry = SeamCrossfadeOverride {
            left_end: self.left.source().end(),
            right_start: self.right.source().start(),
            before,
            after,
        };
        let [left_handle, right_handle] = geometry.handles()?;
        for handle in [right_handle, left_handle].into_iter().flatten() {
            if self.evidence.protected.intersects(handle)? {
                return Ok(Err(FadeFallback::ProtectedAudio));
            }
            if self.bodies.intersects(handle)?
                || !self.evidence.measured.contains(handle)?
                || (quiet && !self.evidence.quiet.contains(handle)?)
                || self.left.material().handle(handle).is_err()
            {
                return Ok(Err(FadeFallback::UnconfirmedHandle));
            }
        }
        Ok(Ok(TransitionRequest::Crossfade {
            before,
            after,
            law: FadeLaw::EqualPower,
        }))
    }

    fn outside_dialogue(&self, center: i64, radius: i64) -> Result<bool> {
        let extent = self.left.material().bundle().extent().end().value();
        if center < radius || radius > extent - center {
            return Ok(false);
        }
        let range = SourceRange::from_values(
            self.evidence.measured.clock(),
            center - radius,
            center + radius,
        )?;
        Ok(
            self.evidence.measured.contains(range)?
                && !self.evidence.protected.intersects(range)?,
        )
    }

    fn end_range(&self, end: i64, width: i64) -> Result<SourceRange> {
        SourceRange::from_values(self.evidence.measured.clock(), end - width, end)
    }

    fn start_range(&self, start: i64, width: i64) -> Result<SourceRange> {
        SourceRange::from_values(self.evidence.measured.clock(), start, start + width)
    }
}

fn ramp_choice(
    left_out: i64,
    right_in: i64,
    quiet: bool,
    requested: RequestedFade,
    fallback: Option<FadeFallback>,
    review: bool,
) -> Result<(Option<TransitionRequest>, FadeChoice)> {
    let fade = (left_out > 0 || right_in > 0).then_some(TransitionRequest::Ramps {
        left_out,
        right_in,
        law: FadeLaw::Linear,
    });
    let branch = match (fade.is_some(), quiet) {
        (false, _) => FadeBranch::NoFade,
        (true, true) => FadeBranch::QuietRamps,
        (true, false) => FadeBranch::RetainedRamps,
    };
    choice(fade, branch, requested, fallback, review)
}

fn choice(
    transition: Option<TransitionRequest>,
    branch: FadeBranch,
    requested: RequestedFade,
    reason: Option<FadeFallback>,
    review: bool,
) -> Result<(Option<TransitionRequest>, FadeChoice)> {
    Ok((
        transition,
        FadeChoice::new(branch, requested, reason, review)?,
    ))
}
