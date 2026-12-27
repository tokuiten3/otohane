use super::{
    FadeBranch, FadeChoice, FadeDirection, FadeFallback, FadeLaw, RequestedFade,
    SeamCrossfadeOverride, SeamRequest, SeamTransition, TimelineIr, TransitionRequest, VoiceClip,
};
use crate::{
    interval::{DisjointSpans, SourceRange},
    time::{Clock, SampleRate, Source},
    Error, Result,
};
use std::collections::BTreeMap;

const DECLICK_MS: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Cal10FadeConfig {
    pub cut_in_ms: f64,
    pub cut_out_ms: f64,
    pub quiet_crossfade_ms: f64,
    pub nondialogue_crossfade_ms: f64,
    pub sounding_crossfade_ms: f64,
}

impl Default for Cal10FadeConfig {
    fn default() -> Self {
        Self {
            cut_in_ms: 48.0,
            cut_out_ms: 68.0,
            quiet_crossfade_ms: 96.0,
            nondialogue_crossfade_ms: 181.0,
            sounding_crossfade_ms: 7.0,
        }
    }
}

impl Cal10FadeConfig {
    pub fn protection_radius_ms(&self) -> f64 {
        (self.nondialogue_crossfade_ms / 2.0).ceil()
    }

    pub fn validate(&self) -> Result<()> {
        for value in [
            self.cut_in_ms,
            self.cut_out_ms,
            self.quiet_crossfade_ms,
            self.nondialogue_crossfade_ms,
            self.sounding_crossfade_ms,
        ] {
            if !value.is_finite() || !(1.0..=5_000.0).contains(&value) {
                return Err(Error::Invalid(
                    "CAL-10 fade lengths must be finite and within [1, 5000] ms",
                ));
            }
        }
        Ok(())
    }
}

pub(super) fn choose_cal10_fades(
    ir: &TimelineIr,
    measured: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    overrides: &BTreeMap<usize, SeamCrossfadeOverride>,
    overlap: &std::collections::BTreeSet<String>,
) -> Result<Vec<SeamRequest>> {
    choose_cal10_fades_with_config(
        ir,
        measured,
        quiet,
        protected,
        overrides,
        overlap,
        &Cal10FadeConfig::default(),
    )
}

pub(super) fn choose_cal10_fades_with_config(
    ir: &TimelineIr,
    measured: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    overrides: &BTreeMap<usize, SeamCrossfadeOverride>,
    overlap: &std::collections::BTreeSet<String>,
    config: &Cal10FadeConfig,
) -> Result<Vec<SeamRequest>> {
    let evidence = Evidence::new(measured.clock(), measured, quiet, protected)?;
    let clock = evidence.measured.clock();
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
    let lengths = Lengths::for_rate_with_config(ir.clock().rate().hz(), config)?;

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

#[derive(Clone, Copy)]
struct Evidence<'a> {
    measured: &'a DisjointSpans<Source>,
    quiet: &'a DisjointSpans<Source>,
    protected: &'a DisjointSpans<Source>,
}

impl<'a> Evidence<'a> {
    fn new(
        clock: Clock<Source>,
        measured: &'a DisjointSpans<Source>,
        quiet: &'a DisjointSpans<Source>,
        protected: &'a DisjointSpans<Source>,
    ) -> Result<Self> {
        if measured.clock() != clock || quiet.clock() != clock || protected.clock() != clock {
            return Err(Error::ClockMismatch);
        }
        if !quiet.difference(measured)?.spans().is_empty() {
            return Err(Error::Invalid("quiet ranges lack an acoustic measurement"));
        }
        Ok(Self {
            measured,
            quiet,
            protected,
        })
    }
}

pub fn cal10_overlap_frames(rate: u32) -> Result<i64> {
    cal10_overlap_frames_with_config(rate, &Cal10FadeConfig::default())
}

pub fn cal10_overlap_frames_with_config(rate: u32, config: &Cal10FadeConfig) -> Result<i64> {
    Ok(Lengths::for_rate_with_config(rate, config)?.sounding)
}

pub fn cal10_edge_frames(
    source: SourceRange,
    direction: FadeDirection,
    available: i64,
    evidence: &[DisjointSpans<Source>; 3],
) -> Result<i64> {
    cal10_edge_frames_with_config(
        source,
        direction,
        available,
        evidence,
        &Cal10FadeConfig::default(),
    )
}

pub fn cal10_edge_frames_with_config(
    source: SourceRange,
    direction: FadeDirection,
    available: i64,
    evidence: &[DisjointSpans<Source>; 3],
    config: &Cal10FadeConfig,
) -> Result<i64> {
    let [measured, quiet, protected] = evidence;
    let lengths = Lengths::for_rate_with_config(source.clock().rate().hz(), config)?;
    let evidence = Evidence::new(source.clock(), measured, quiet, protected)?;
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
    evidence: Evidence<'_>,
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
    fn for_rate_with_config(hz: u32, config: &Cal10FadeConfig) -> Result<Self> {
        config.validate()?;
        let rate = f64::from(hz);
        let frames = |ms: f64| (rate * ms / 1000.0_f64).round_ties_even() as i64;
        let lengths = Lengths {
            quiet: frames(config.quiet_crossfade_ms),
            outside: frames(config.nondialogue_crossfade_ms),
            protection_radius: frames(config.protection_radius_ms()),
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
) -> Result<DisjointSpans<Source>> {
    handle_windows_with_config(ir, clock, &Cal10FadeConfig::default())
}

pub(super) fn handle_windows_with_config(
    ir: &TimelineIr,
    clock: Clock<Source>,
    config: &Cal10FadeConfig,
) -> Result<DisjointSpans<Source>> {
    let lengths = Lengths::for_rate_with_config(ir.clock().rate().hz(), config)?;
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
    evidence: Evidence<'a>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
        se::GainDb,
        timeline::{ClipRequest, ItemRequest},
    };
    use std::{collections::BTreeSet, sync::Arc};

    fn preset_configs() -> [(&'static str, Cal10FadeConfig); 4] {
        [
            ("default", Cal10FadeConfig::default()),
            (
                "narration",
                Cal10FadeConfig {
                    quiet_crossfade_ms: 80.0,
                    ..Cal10FadeConfig::default()
                },
            ),
            (
                "dialogue",
                Cal10FadeConfig {
                    cut_in_ms: 35.0,
                    cut_out_ms: 50.0,
                    ..Cal10FadeConfig::default()
                },
            ),
            (
                "asmr",
                Cal10FadeConfig {
                    nondialogue_crossfade_ms: 200.0,
                    ..Cal10FadeConfig::default()
                },
            ),
        ]
    }

    struct TwoClipFixture {
        source: Clock<Source>,
        voice: TimelineIr,
        known: DisjointSpans<Source>,
        gap: DisjointSpans<Source>,
    }

    fn make_two_clip_timeline() -> Result<TwoClipFixture> {
        let rate = SampleRate::new(48_000)?;
        let source = Clock::new(1, rate)?;
        let program = Clock::new(2, rate)?;
        let raw = MediaAsset::new(MediaId::new("edit")?, rate, 60_000, Channels::Stereo)?;
        let bundle = ChannelBundle::new(source, raw, None, None)?;
        let span = |(start, end)| SourceRange::from_values(source, start, end);
        let gap = DisjointSpans::new(source, vec![span((20_000, 30_000))?])?;
        let known = DisjointSpans::new(source, vec![span((0, 60_000))?])?;
        let material = Arc::new(SourceMaterial::new_with_borrowable_deletions(
            bundle,
            gap.clone(),
            gap.clone(),
            gap.clone(),
        )?);
        let left = ItemRequest::Voice(ClipRequest::new(
            "left",
            material.clone(),
            span((10_000, 20_000))?,
            GainDb::unity(),
        )?);
        let right = ItemRequest::Voice(ClipRequest::new(
            "right",
            material,
            span((30_000, 40_000))?,
            GainDb::unity(),
        )?);
        let voice = TimelineIr::new(program, vec![left, right], vec![], vec![])?;
        Ok(TwoClipFixture {
            source,
            voice,
            known,
            gap,
        })
    }

    #[test]
    fn presets_produce_distinct_crossfade_lengths_protection_radii_and_ramps() {
        let TwoClipFixture {
            source,
            voice,
            known,
            gap,
        } = make_two_clip_timeline().expect("synthetic two-clip timeline");
        let empty = DisjointSpans::empty(source);
        let presets = preset_configs();
        let default_cfg = presets[0].1;
        let narration_cfg = presets[1].1;
        let dialogue_cfg = presets[2].1;
        let asmr_cfg = presets[3].1;

        assert_eq!(default_cfg.protection_radius_ms(), 91.0);
        assert_eq!(asmr_cfg.protection_radius_ms(), 100.0);

        let default_out = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &empty,
                &[],
                &BTreeSet::new(),
                &default_cfg,
            )
            .expect("default fades");
        let legacy_out = voice
            .with_cal10_script_joins(&known, &gap, &empty, &[], &BTreeSet::new())
            .expect("legacy default fades");
        assert_eq!(default_out.seams(), legacy_out.seams());

        let asmr_out = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &empty,
                &[],
                &BTreeSet::new(),
                &asmr_cfg,
            )
            .expect("asmr fades");
        assert_eq!(
            default_out.seams()[0]
                .choice
                .map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::OutsideDialogue,
                RequestedFade::Crossfade { frames: 8_688 },
            ))
        );
        assert_eq!(
            asmr_out.seams()[0].choice.map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::OutsideDialogue,
                RequestedFade::Crossfade { frames: 9_600 },
            ))
        );
        assert_ne!(
            voice
                .cal10_handle_windows_with_config(source, &default_cfg)
                .expect("default handle windows"),
            voice
                .cal10_handle_windows_with_config(source, &asmr_cfg)
                .expect("asmr handle windows")
        );

        let between_radii = DisjointSpans::new(
            source,
            vec![SourceRange::from_values(source, 24_500, 24_600).expect("radius span")],
        )
        .expect("radius spans");
        let default_radius = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &between_radii,
                &[],
                &BTreeSet::new(),
                &default_cfg,
            )
            .expect("default radius fades");
        let asmr_radius = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &between_radii,
                &[],
                &BTreeSet::new(),
                &asmr_cfg,
            )
            .expect("asmr radius fades");
        assert_eq!(
            default_radius.seams()[0]
                .choice
                .map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::OutsideDialogue,
                RequestedFade::Crossfade { frames: 8_688 },
            ))
        );
        assert_eq!(
            asmr_radius.seams()[0]
                .choice
                .map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::QuietHandles,
                RequestedFade::Crossfade { frames: 4_608 },
            ))
        );

        let blocks_outside = DisjointSpans::new(
            source,
            vec![SourceRange::from_values(source, 23_000, 23_100).expect("quiet span")],
        )
        .expect("quiet spans");
        let default_quiet = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &blocks_outside,
                &[],
                &BTreeSet::new(),
                &default_cfg,
            )
            .expect("default quiet fades");
        let narration_quiet = voice
            .with_cal10_script_joins_and_config(
                &known,
                &gap,
                &blocks_outside,
                &[],
                &BTreeSet::new(),
                &narration_cfg,
            )
            .expect("narration quiet fades");
        assert_eq!(
            default_quiet.seams()[0]
                .choice
                .map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::QuietHandles,
                RequestedFade::Crossfade { frames: 4_608 },
            ))
        );
        assert_eq!(
            narration_quiet.seams()[0]
                .choice
                .map(|c| (c.branch, c.requested)),
            Some((
                FadeBranch::QuietHandles,
                RequestedFade::Crossfade { frames: 3_840 },
            ))
        );

        let blocked_handle = DisjointSpans::new(
            source,
            vec![SourceRange::from_values(source, 29_999, 30_000).expect("handle span")],
        )
        .expect("handle spans");
        let default_ramps = voice
            .with_cal10_script_joins_and_config(
                &known,
                &known,
                &blocked_handle,
                &[],
                &BTreeSet::new(),
                &default_cfg,
            )
            .expect("default ramps");
        let dialogue_ramps = voice
            .with_cal10_script_joins_and_config(
                &known,
                &known,
                &blocked_handle,
                &[],
                &BTreeSet::new(),
                &dialogue_cfg,
            )
            .expect("dialogue ramps");
        let ramp_lengths = |ir: &TimelineIr| match ir.seams()[0].transition {
            SeamTransition::Ramps {
                left: Some(left),
                right: Some(right),
            } => Some((left.range.len(), right.range.len())),
            _ => None,
        };
        assert_eq!(ramp_lengths(&default_ramps), Some((3_264, 2_304)));
        assert_eq!(ramp_lengths(&dialogue_ramps), Some((2_400, 1_680)));

        let clip = SourceRange::from_values(source, 10_000, 20_000).expect("clip span");
        let evidence = [known, empty.clone(), empty];
        assert_eq!(
            cal10_edge_frames(clip, FadeDirection::Out, 10_000, &evidence)
                .expect("default out ramp"),
            3_264
        );
        assert_eq!(
            cal10_edge_frames_with_config(
                clip,
                FadeDirection::Out,
                10_000,
                &evidence,
                &dialogue_cfg,
            )
            .expect("dialogue out ramp"),
            2_400
        );
        assert_eq!(
            cal10_edge_frames(clip, FadeDirection::In, 10_000, &evidence).expect("default in ramp"),
            2_304
        );
        assert_eq!(
            cal10_edge_frames_with_config(
                clip,
                FadeDirection::In,
                10_000,
                &evidence,
                &dialogue_cfg,
            )
            .expect("dialogue in ramp"),
            1_680
        );

        assert_eq!(cal10_overlap_frames(48_000).expect("default overlap"), 336);
        assert_eq!(
            cal10_overlap_frames_with_config(
                48_000,
                &Cal10FadeConfig {
                    sounding_crossfade_ms: 10.0,
                    ..default_cfg
                },
            )
            .expect("custom overlap"),
            480
        );
    }

    #[test]
    fn invalid_fade_configs_are_rejected() {
        let bad_configs = [
            Cal10FadeConfig {
                cut_in_ms: f64::NAN,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                cut_out_ms: -1.0,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                nondialogue_crossfade_ms: 5_001.0,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                sounding_crossfade_ms: 0.01,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                quiet_crossfade_ms: 0.01,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                cut_in_ms: 0.0,
                ..Cal10FadeConfig::default()
            },
            Cal10FadeConfig {
                cut_out_ms: 0.99,
                ..Cal10FadeConfig::default()
            },
        ];
        for cfg in bad_configs {
            assert!(cfg.validate().is_err());
            assert!(Lengths::for_rate_with_config(48_000, &cfg).is_err());
        }
        let min_valid = Cal10FadeConfig {
            cut_in_ms: 1.0,
            cut_out_ms: 1.0,
            quiet_crossfade_ms: 1.0,
            nondialogue_crossfade_ms: 1.0,
            sounding_crossfade_ms: 1.0,
        };
        assert!(min_valid.validate().is_ok());
        assert!(Lengths::for_rate_with_config(48_000, &min_valid).is_ok());
    }
}
