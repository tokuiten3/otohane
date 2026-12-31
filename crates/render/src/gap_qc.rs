use std::{collections::BTreeMap, ops::Range};

#[cfg(test)]
mod tests;

use otohane_dsp::{seam_level::SEAM_FLOOR_QUANTILE, silence::DIGITAL_SILENCE_DBFS};
use otohane_plan::{
    decisions::Severity,
    edit_v3::{DropReasonV3, EditLedgerV3, SegmentKindV3},
    interval::{ProgramRange, SourceRange},
    measurement::{Finding, MeasurementResult, MeasurementState, RenderScope},
    snapshot::{ContentHash, InputSnapshot},
    timeline::{
        FadeFallback, GapPurpose, Seam, SeamTransition, TimelineIr, TimelineItem, VoiceClip,
    },
    Result,
};
use serde::Serialize;

use crate::{
    dialogue_qc::DialogueEvidence,
    physical_qc::{finding_with_id, method_identity, IdentifiedPcm, StereoVoice, OUTPUT_RATE},
};

const RATE: usize = OUTPUT_RATE as usize;
const SHORT_FADE: usize = RATE / 200;
const QUIET_WINDOW: usize = RATE / 20;
const ACTIVE_WINDOW: usize = RATE / 5;
const PAGE: usize = ACTIVE_WINDOW * 16;
const ADJACENT_ACTIVE_DB: f64 = -42.0;
const QUIET_DB: f64 = -48.0;
const MIN_SEAM_GAP: usize = RATE / 2;
const MIN_ZERO_RUN: usize = RATE / 10;
const MIN_RETAKE_USE: usize = RATE * 3 / 2;
const SILENT_USE_DB: f64 = -55.0;
const MIN_INTRA_TAKE_PAUSE: usize = RATE * 7 / 2;
const NOISE_MIN_DB: f64 = -46.0;
const NOISE_ABOVE_FLOOR_DB: f64 = 10.0;
const LISTEN_GAIN_DB: f64 = 12.0;
const MIN_TAIL: usize = RATE / 2;
const TAIL_FLOOR_DB: f64 = -50.0;

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum VoiceGapMetric {
    ProtectedShortFade {
        program_frame: usize,
        fallback_fade_ms: f64,
        adjacent_voice_db: f64,
        gap_ms: f64,
    },
    DigitalZeroHole {
        program_range: Range<usize>,
        duration_ms: f64,
    },
    SilentAfterRetake {
        segment_id: String,
        program_range: Range<usize>,
        rms_dbfs: f64,
        peak_200ms_rms_dbfs: f64,
    },
    IntraTakePauseNoise {
        program_range: Range<usize>,
        source_range: Range<i64>,
        duration_ms: f64,
        peak_200ms_program_range: Range<usize>,
        peak_200ms_rms_dbfs: f64,
        floor_dbfs: f64,
        listen_gain_db: f64,
    },
    TailNoiseFloor {
        program_range: Range<usize>,
        source_range: Range<i64>,
        duration_ms: f64,
        rms_dbfs: f64,
        floor_dbfs: f64,
        peak_200ms_rms_dbfs: f64,
        speech_200ms_p90_dbfs: f64,
        applied_gain_db: f64,
    },
}

pub const PROTECTED_FADE_CHECK: &str = "voice.seam.protected_short_fade";

pub(crate) fn check_voice_gaps(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_hash: ContentHash,
    voice: &IdentifiedPcm,
    ledger: Option<&EditLedgerV3>,
    dialogue: Option<&DialogueEvidence<'_>>,
) -> Result<Vec<MeasurementResult<VoiceGapMetric>>> {
    let Some(pcm) = voice.stereo_voice(ir) else {
        return Ok(vec![]);
    };
    let method = method_identity("voice-seam-gap")?;
    let report = GapMeasurements::new(snapshot, ir, ir_hash, voice.sha256(), method)?;
    let mut results = Vec::new();
    for &seam in ir.seams() {
        if let Some(value) = protected_short_fade(ir, pcm, seam)? {
            let index = seam.boundary_index;
            results.push(report.review(
                format!("voice.seam.{index}.protected_short_fade"),
                PROTECTED_FADE_CHECK,
                RenderScope::Seam(index),
                "a protected boundary uses a short fade beside active voice or a long quiet gap",
                value,
            )?);
        }
    }
    for range in digital_zero_holes(ir, pcm)? {
        results.push(report.review(
            format!("voice.gap.digital_zero_hole.{}-{}", range.start, range.end),
            "voice.gap.digital_zero_hole",
            RenderScope::Voice,
            "an exact digital-zero run touches an edit transition; check how the join sounds and whether the pause is intended",
            VoiceGapMetric::DigitalZeroHole {
                duration_ms: millis(range.len()),
                program_range: range,
            },
        )?);
    }
    if let Some(ledger) = ledger {
        results.extend(silent_after_retake(&report, pcm, ledger)?);
    }
    if let Some(dialogue) = dialogue {
        results.extend(intra_take_pause_noise(&report, pcm, dialogue)?);
        results.extend(tail_noise_floor(&report, pcm, dialogue)?);
    }
    Ok(results)
}

pub(crate) fn protected_fade_reviews(
    results: &[MeasurementResult<VoiceGapMetric>],
) -> BTreeMap<usize, &Finding> {
    results
        .iter()
        .filter_map(|result| {
            let RenderScope::Seam(seam) = result.context().target().scope() else {
                return None;
            };
            let MeasurementState::Measured(VoiceGapMetric::ProtectedShortFade { .. }) =
                result.state()
            else {
                return None;
            };
            Some((*seam, result.findings().first()?))
        })
        .collect()
}

type GapMeasurements<'a> = crate::types::RenderMeasurement<'a>;

impl GapMeasurements<'_> {
    fn review(
        &self,
        id: String,
        check_id: &str,
        scope: RenderScope,
        reason: &str,
        value: VoiceGapMetric,
    ) -> Result<MeasurementResult<VoiceGapMetric>> {
        self.measurement(id, check_id, scope, Severity::Review, reason, value)
    }

    fn measurement(
        &self,
        id: String,
        check_id: &str,
        scope: RenderScope,
        severity: Severity,
        reason: impl Into<String>,
        value: VoiceGapMetric,
    ) -> Result<MeasurementResult<VoiceGapMetric>> {
        let context = self.context(scope, id.clone(), check_id, false, [])?;
        let observed = finding_with_id(&context, id, severity, reason.into())?;
        MeasurementResult::new(context, MeasurementState::Measured(value), vec![observed])
    }
}

fn millis(frames: usize) -> f64 {
    frames as f64 * 1000.0 / f64::from(OUTPUT_RATE)
}

fn program_frames(range: ProgramRange) -> Range<usize> {
    range.start().value() as usize..range.end().value() as usize
}

fn frame_energy([left, right]: [f64; 2]) -> f64 {
    (left * left + right * right) / 2.0
}

fn block_energy(pcm: &[[f64; 2]]) -> f64 {
    pcm.iter().copied().map(frame_energy).sum()
}

fn rms_db(energy: f64, frames: usize) -> f64 {
    if energy > 0.0 {
        10.0 * (energy / frames as f64).log10()
    } else {
        DIGITAL_SILENCE_DBFS
    }
}

fn peak_rms(pcm: &[[f64; 2]], window: usize) -> (usize, f64) {
    let window = window.min(pcm.len());
    let mut energy = block_energy(&pcm[..window]);
    let mut peak = energy;
    let mut start = 0;
    for (index, (&leaving, &entering)) in pcm.iter().zip(&pcm[window..]).enumerate() {
        energy += frame_energy(entering) - frame_energy(leaving);
        if energy > peak {
            peak = energy;
            start = index + 1;
        }
    }
    (start, rms_db(peak, window))
}

fn protected_short_fade(
    ir: &TimelineIr,
    pcm: StereoVoice<'_>,
    seam: Seam,
) -> Result<Option<VoiceGapMetric>> {
    if seam.choice.and_then(|c| c.fallback) != Some(FadeFallback::ProtectedAudio) {
        return Ok(None);
    }
    let frames = match seam.transition {
        SeamTransition::Ramps { left, right } => [left, right]
            .into_iter()
            .flatten()
            .map(|fade| fade.range.len() as usize)
            .min()
            .unwrap_or(usize::MAX),
        SeamTransition::Crossfade(fade) => fade.program.len() as usize,
        SeamTransition::None => return Ok(None),
    };
    if frames > SHORT_FADE {
        return Ok(None);
    }
    let index = seam.boundary_index;
    let center = seam.at.value() as usize;
    let before = adjacent_quiet(ir.items()[..=index].iter().rev(), pcm, true)?;
    let after = adjacent_quiet(ir.items()[index + 1..].iter(), pcm, false)?;
    let active = [
        pcm.stereo(center.saturating_sub(ACTIVE_WINDOW)..center)?,
        pcm.stereo(center..(center + ACTIVE_WINDOW).min(pcm.len()))?,
    ]
    .into_iter()
    .map(|side| peak_rms(&side, QUIET_WINDOW).1)
    .fold(DIGITAL_SILENCE_DBFS, f64::max);
    let gap = before + after;
    Ok(
        (active > ADJACENT_ACTIVE_DB || gap >= MIN_SEAM_GAP).then_some({
            VoiceGapMetric::ProtectedShortFade {
                program_frame: center,
                fallback_fade_ms: millis(frames),
                adjacent_voice_db: active,
                gap_ms: millis(gap),
            }
        }),
    )
}

fn adjacent_quiet<'a>(
    mut items: impl Iterator<Item = &'a TimelineItem>,
    pcm: StereoVoice<'_>,
    backwards: bool,
) -> Result<usize> {
    let Some(item) = items.next() else {
        return Ok(0);
    };
    let (voice, pause) = match item {
        TimelineItem::Voice(clip) => (Some(clip), 0),
        TimelineItem::Silence { gap, .. } if gap.purpose() == GapPurpose::DeclaredPause => (
            items.next().and_then(TimelineItem::voice),
            gap.length() as usize,
        ),
        TimelineItem::Silence { .. } => (None, 0),
    };
    let mut total = pause;
    if let Some(clip) = voice {
        let mut r = program_frames(clip.program());
        while !r.is_empty() {
            let n = r.len().min(QUIET_WINDOW * 64);
            let data = if backwards {
                r.end -= n;
                pcm.stereo(r.end..r.end + n)?
            } else {
                r.start += n;
                pcm.stereo(r.start - n..r.start)?
            };
            let quiet = |block: &&[[f64; 2]]| rms_db(block_energy(block), block.len()) < QUIET_DB;
            let count: usize = if backwards {
                data.rchunks(QUIET_WINDOW)
                    .take_while(quiet)
                    .map(<[_]>::len)
                    .sum()
            } else {
                data.chunks(QUIET_WINDOW)
                    .take_while(quiet)
                    .map(<[_]>::len)
                    .sum()
            };
            total += count;
            if count < n {
                break;
            }
        }
    }
    Ok(total)
}

fn continuous(left: &VoiceClip, right: &VoiceClip, seam: Seam) -> bool {
    seam.transition == SeamTransition::None && contiguous_voice(left, right)
}

fn contiguous_voice(left: &VoiceClip, right: &VoiceClip) -> bool {
    left.source().end() == right.source().start() && left.gain() == right.gain()
}

fn digital_zero_holes(ir: &TimelineIr, pcm: StereoVoice<'_>) -> Result<Vec<Range<usize>>> {
    let mut clips = ir
        .items()
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.voice().map(|clip| (index, clip)));
    let Some((mut left_index, mut left)) = clips.next() else {
        return Ok(vec![]);
    };
    let first_frame = left.program().start().value() as usize;
    let last_frame = clips.clone().next_back().map_or(first_frame, |(_, clip)| {
        clip.program().end().value() as usize
    });
    let inactive:Vec<_>=ir.items().iter().filter(|item|matches!(item, TimelineItem::Silence {gap,..} if matches!(gap.purpose(), GapPurpose::InactiveSpeaker | GapPurpose::InPlaceDrop))).map(|item|program_frames(item.program())).collect();
    let mut cache = Vec::new();
    let mut base = 0;
    let mut zero = |i: usize| -> Result<bool> {
        if i < base || i >= base + cache.len() {
            base = i / 65536 * 65536;
            cache = pcm.stereo(base..(base + 65536).min(pcm.len()))?;
        }
        Ok(cache[i - base] == [0., 0.]
            && !inactive
                .get(inactive.partition_point(|r| r.end <= i))
                .is_some_and(|r| r.contains(&i)))
    };
    let mut holes = Vec::new();
    let mut scanned_through = first_frame;
    for (right_index, right) in clips {
        let intervening = &ir.items()[left_index + 1..right_index];
        let voice_continues = if intervening.is_empty() {
            continuous(left, right, ir.seams()[left_index])
        } else {
            contiguous_voice(left, right)
                && intervening.iter().all(|item| {
                    matches!(item, TimelineItem::Silence { gap, .. } if gap.purpose() == GapPurpose::SeSpacing)
                })
        };
        if !voice_continues {
            let end = right.program().start().value() as usize + 1;
            let mut start = (left.program().end().value() as usize - 1).max(scanned_through);
            while start < end {
                if !zero(start)? {
                    start += 1;
                    continue;
                }
                let mut run_start = start;
                while run_start > first_frame && zero(run_start - 1)? {
                    run_start -= 1;
                }
                let mut run_end = start + 1;
                while run_end < last_frame && zero(run_end)? {
                    run_end += 1;
                }
                if run_end - run_start >= MIN_ZERO_RUN {
                    holes.push(run_start..run_end);
                }
                scanned_through = run_end;
                start = run_end;
            }
        }
        (left_index, left) = (right_index, right);
    }
    Ok(holes)
}

fn silent_after_retake(
    report: &GapMeasurements<'_>,
    pcm: StereoVoice<'_>,
    ledger: &EditLedgerV3,
) -> Result<Vec<MeasurementResult<VoiceGapMetric>>> {
    let segments = ledger.segments();
    let is_cleanup_drop = |index: usize| {
        segments.get(index).is_some_and(|segment| {
            matches!(
                segment.kind,
                SegmentKindV3::Drop {
                    reason: DropReasonV3::Retake
                        | DropReasonV3::DirectorCut
                        | DropReasonV3::Cue
                        | DropReasonV3::Noise
                        | DropReasonV3::Staff,
                    ..
                }
            )
        })
    };
    let mut clips: Vec<_> = report
        .ir
        .items()
        .iter()
        .filter_map(TimelineItem::voice)
        .filter(|clip| clip.source().clock() == ledger.binding().clock())
        .collect();
    clips.sort_unstable_by_key(|clip| clip.source().start().value());
    let mut results = Vec::new();
    for (index, (segment, source)) in ledger.resolved_segments().enumerate() {
        if !matches!(&segment.kind, SegmentKindV3::Use { lines, .. } if lines.is_empty())
            || source.len() < MIN_RETAKE_USE as i64
            || !(index.checked_sub(1).is_some_and(is_cleanup_drop) || is_cleanup_drop(index + 1))
        {
            continue;
        }
        let mut ranges: Vec<Range<usize>> = Vec::new();
        let first =
            clips.partition_point(|clip| clip.source().end().value() <= source.start().value());
        for clip in clips[first..]
            .iter()
            .take_while(|clip| clip.source().start().value() < source.end().value())
        {
            let Some(retained) = clip.source().intersection(source)? else {
                continue;
            };
            let lo = clip.program().start().value() + retained.start().value()
                - clip.source().start().value();
            let range = lo as usize..(lo + retained.len()) as usize;
            if let Some(last) = ranges.last_mut().filter(|last| last.end == range.start) {
                last.end = range.end;
            } else {
                ranges.push(range);
            }
        }
        if let Some((rms_dbfs, peak_rms_dbfs)) = silent_use_levels(pcm, &ranges)? {
            let Some(program_range) = ranges
                .iter()
                .cloned()
                .reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
            else {
                continue;
            };
            results.push(report.review(
                format!("voice.segment.silent_after_retake.{}", segment.id.as_str()),
                "voice.segment.silent_after_retake",
                RenderScope::Voice,
                "a retained segment with no dialogue is near the silence floor next to a cut for a retake, cue, noise, or staff audio",
                VoiceGapMetric::SilentAfterRetake {
                    segment_id: segment.id.as_str().into(),
                    program_range,
                    rms_dbfs,
                    peak_200ms_rms_dbfs: peak_rms_dbfs,
                },
            )?);
        }
    }
    Ok(results)
}

fn silent_use_levels(pcm: StereoVoice<'_>, ranges: &[Range<usize>]) -> Result<Option<(f64, f64)>> {
    let frames: usize = ranges.iter().map(Range::len).sum();
    if frames == 0 {
        return Ok(None);
    }
    let mut energy = 0.;
    let mut peak = DIGITAL_SILENCE_DBFS;
    for range in ranges {
        let stats = range_levels(pcm, range.clone())?;
        energy += stats.energy;
        peak = peak.max(stats.peak);
    }
    let rms = rms_db(energy, frames);
    Ok((rms < SILENT_USE_DB && peak <= ADJACENT_ACTIVE_DB).then_some((rms, peak)))
}

fn intra_take_pause_noise(
    report: &GapMeasurements<'_>,
    pcm: StereoVoice<'_>,
    dialogue: &DialogueEvidence<'_>,
) -> Result<Vec<MeasurementResult<VoiceGapMetric>>> {
    let speech = if dialogue.pairs.is_empty() {
        dialogue.vocal
    } else {
        dialogue.readings
    };
    let protected = speech.union(dialogue.nonlexical)?;
    let pauses = dialogue.coverage.difference(&protected)?;
    let mut results = Vec::new();
    let items = report.ir.items();
    let seams = report.ir.seams();
    let mut index = 0;
    while index < items.len() {
        let first = index;
        index += 1;
        let Some(left) = items[first].voice() else {
            continue;
        };
        let mut right = left;
        while let Some(next) = items.get(index).and_then(TimelineItem::voice) {
            if !continuous(right, next, seams[index - 1]) {
                break;
            }
            right = next;
            index += 1;
        }
        if left.source().clock() != pauses.clock() {
            continue;
        }
        let mut program = left.program().start().value()..right.program().end().value();
        let shift = program.start - left.source().start().value();
        if let Some(fade) = first.checked_sub(1).and_then(|i| seams[i].affected()) {
            program.start = program.start.max(fade.end().value());
        }
        if let Some(fade) = seams.get(index - 1).and_then(|seam| seam.affected()) {
            program.end = program.end.min(fade.start().value());
        }
        if program.end - program.start < MIN_INTRA_TAKE_PAUSE as i64 {
            continue;
        }
        let body =
            SourceRange::from_values(pauses.clock(), program.start - shift, program.end - shift)?;
        let spans = pauses.spans();
        let first = spans.partition_point(|pause| pause.end().value() <= body.start().value());
        for pause in spans[first..]
            .iter()
            .take_while(|pause| pause.start().value() < body.end().value())
        {
            let Some(pause) = body.intersection(*pause)? else {
                continue;
            };
            if pause.len() < MIN_INTRA_TAKE_PAUSE as i64 {
                continue;
            }
            let start = (pause.start().value() + shift) as usize;
            let end = (pause.end().value() + shift) as usize;
            let stats = range_levels(pcm, start..end)?;
            let (peak_offset, peak_db, floor_db) = (stats.offset, stats.peak, stats.floor);
            if peak_db >= NOISE_MIN_DB && peak_db - floor_db >= NOISE_ABOVE_FLOOR_DB {
                let peak_start = start + peak_offset;
                let peak_end = peak_start + ACTIVE_WINDOW;
                results.push(report.measurement(
                    format!("voice.gap.intra_take_pause_noise.{start}-{end}"),
                    "voice.gap.intra_take_pause_noise",
                    RenderScope::Voice,
                    Severity::Report,
                    format!("possible non-speech noise at program frames {peak_start}..{peak_end} (listen at +{LISTEN_GAIN_DB} dB)"),
                    VoiceGapMetric::IntraTakePauseNoise {
                        program_range: start..end,
                        source_range: pause.start().value()..pause.end().value(),
                        duration_ms: millis(end - start),
                        peak_200ms_program_range: peak_start..peak_end,
                        peak_200ms_rms_dbfs: peak_db,
                        floor_dbfs: floor_db,
                        listen_gain_db: LISTEN_GAIN_DB,
                    },
                )?);
            }
        }
    }
    Ok(results)
}

fn tail_noise_floor(
    report: &GapMeasurements<'_>,
    pcm: StereoVoice<'_>,
    dialogue: &DialogueEvidence<'_>,
) -> Result<Option<MeasurementResult<VoiceGapMetric>>> {
    let Some(clip) = report.ir.items().iter().rev().find_map(TimelineItem::voice) else {
        return Ok(None);
    };
    let protected = dialogue
        .vocal
        .union(dialogue.readings)?
        .union(dialogue.nonlexical)?;
    let Some(tail) = dialogue
        .coverage
        .difference(&protected)?
        .spans()
        .last()
        .copied()
    else {
        return Ok(None);
    };
    if tail.clock() != clip.source().clock() {
        return Ok(None);
    }
    let Some(tail) = tail.intersection(clip.source())? else {
        return Ok(None);
    };
    if tail.end() != clip.source().end() {
        return Ok(None);
    }
    let shift = clip.program().start().value() - clip.source().start().value();
    let start = (tail.start().value() + shift) as usize;
    let mut end = (tail.end().value() + shift) as usize;
    if let Some(fade) = report.ir.seams().last().and_then(|seam| seam.affected()) {
        if fade.end().value() as usize >= end {
            end = end.min(fade.start().value() as usize);
        }
    }
    if end > pcm.len() || end.saturating_sub(start) < MIN_TAIL {
        return Ok(None);
    }
    let stats = range_levels(pcm, start..end)?;
    let (peak_db, floor_db) = (stats.peak, stats.floor);
    let speech_db = speech_level(pcm, end)?;
    if floor_db <= TAIL_FLOOR_DB || floor_db > speech_db - NOISE_ABOVE_FLOOR_DB {
        return Ok(None);
    }
    let rms = rms_db(stats.energy, end - start);
    report
        .review(
            format!("voice.gap.tail_noise_floor.{start}-{end}"),
            "voice.gap.tail_noise_floor",
            RenderScope::Voice,
            &format!(
                "a steady {floor_db:.1} dBFS floor remains after gain in the unspoken tail at program frames {start}..{end}; listen and trim or denoise it"
            ),
            VoiceGapMetric::TailNoiseFloor {
                program_range: start..end,
                source_range: tail.start().value()..tail.end().value(),
                duration_ms: millis(end - start),
                rms_dbfs: rms,
                floor_dbfs: floor_db,
                peak_200ms_rms_dbfs: peak_db,
                speech_200ms_p90_dbfs: speech_db,
                applied_gain_db: clip.gain().db(),
            },
        )
        .map(Some)
}

fn speech_level(pcm: StereoVoice<'_>, end: usize) -> Result<f64> {
    let mut levels = Vec::new();
    for start in (0..end).step_by(PAGE) {
        let data = pcm.stereo(start..(start + PAGE).min(end))?;
        levels.extend(window_levels(&data));
    }
    levels.sort_by(f64::total_cmp);
    Ok(levels.get(levels.len() * 9 / 10).copied().unwrap_or(-200.))
}

fn window_levels(frames: &[[f64; 2]]) -> impl Iterator<Item = f64> + '_ {
    frames
        .as_chunks::<ACTIVE_WINDOW>()
        .0
        .iter()
        .map(|block| rms_db(block_energy(block), ACTIVE_WINDOW))
}

struct RangeLevels {
    energy: f64,
    offset: usize,
    peak: f64,
    floor: f64,
}

fn range_levels(pcm: StereoVoice<'_>, range: Range<usize>) -> Result<RangeLevels> {
    let window = ACTIVE_WINDOW.min(range.len());
    let mut ring = vec![0.; window];
    let mut energy = 0.;
    let mut rolling = 0.;
    let mut peak = 0.;
    let mut offset = 0;
    let mut levels = Vec::new();
    for start in range.clone().step_by(PAGE) {
        let data = pcm.stereo(start..(start + PAGE).min(range.end))?;
        levels.extend(window_levels(&data));
        for (index, frame) in data.into_iter().enumerate() {
            let i = start - range.start + index;
            let v = frame_energy(frame);
            energy += v;
            rolling += v - ring[i % window];
            ring[i % window] = v;
            if i + 1 >= window && rolling > peak {
                peak = rolling;
                offset = i + 1 - window;
            }
        }
    }
    levels.sort_by(f64::total_cmp);
    let floor = if levels.is_empty() {
        -200.
    } else {
        levels[((levels.len() - 1) as f64 * SEAM_FLOOR_QUANTILE) as usize]
    };
    Ok(RangeLevels {
        energy,
        offset,
        peak: rms_db(peak, window),
        floor,
    })
}
