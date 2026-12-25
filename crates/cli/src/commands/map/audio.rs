use crate::commands::util::{intersects, InvalidResultExt};
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header};
use std::{fs::File, io, io::Write, path::Path};

use otohane_dsp::{
    excerpt::{window_frames, BandMeter},
    silence::{quiet_cutoff_db, PAUSE_SPIKE_MARGIN_DB},
};
use otohane_io::{
    audio::AudioReader,
    envelope_levels::{measure, read_verified_levels, EnvelopeKey, EnvelopeLevels, EnvelopeRole},
    observation_cache::ObservationCache,
};
use otohane_plan::{
    decisions::SourceBinding,
    edit_v3::SpliceEdgeLevels,
    interval::{DisjointSpans, SourceRange},
    snapshot::ContentHash,
    time::Source,
};

use serde::{Deserialize, Serialize};

use super::{invalid, Span};
use crate::commands::wav;

const LISTEN_PEAK_DBFS: f64 = -1.0;
// Calibrated against a -44.2 dBFS unvoiced splice and normal inhaled breaths
// of -63 to -57 dBFS (20 ms RMS). The existing quiet cutoff and a +20 dB noise-floor margin
// can only raise this source-RMS threshold.
pub(crate) const SPLICE_ABSOLUTE_DBFS: f32 = -48.0;
pub(crate) const SPLICE_FLOOR_MARGIN_DB: f32 = 20.0;
pub(crate) const SPLICE_VALLEY_SEARCH_MS: i64 = 1_000;

/// A cut needs three complete 20 ms windows. Single-window consonant dips are
/// not valleys, while a real pause remains discoverable at other sample rates.
const VALLEY_MIN_WINDOWS: usize = 3;
const VALLEY_CONTEXT_WINDOWS: usize = 25;
const VALLEY_LOCAL_DROP_DB: f32 = 18.0;
/// A single click must not become the local reference peak.
const VALLEY_PEAK_WINDOWS: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ValleyMethod {
    #[default]
    Legacy,
    LocalV2,
}

#[derive(Default)]
pub(super) struct ValleyContext<'a> {
    pub local_excluded: &'a [Span],
    pub reading_gaps: &'a [Span],
}

pub(crate) struct Envelope {
    frames: i64,
    window: i64,
    levels: Vec<f32>,
    floor: f32,
    quiet_below: f32,
    mint_quiet_below: f32,
    pub audible: Vec<Span>,
}

impl Envelope {
    pub(crate) fn load_or_measure(
        reader: &mut AudioReader,
        sha: ContentHash,
        frames: i64,
        cache: &ObservationCache,
    ) -> io::Result<(Self, Option<std::sync::Arc<EnvelopeLevels>>)> {
        let info = reader.info();
        let key = EnvelopeKey {
            source_sha256: sha,
            audio_role: EnvelopeRole::Edit,
            sample_rate: info.sample_rate,
            channels: info.channels,
            frames: info.frames,
            window_frames: window_frames(info.sample_rate) as u32,
            method_sha256: otohane_io::envelope_levels::method_identity(),
        };
        if let Some(levels) = cache.load_envelope(&key) {
            return Ok((Self::from_levels(&levels, frames)?, None));
        }
        let levels = measure(reader, key)?;
        Ok((
            Self::from_levels(&levels, frames)?,
            Some(std::sync::Arc::new(levels)),
        ))
    }

    pub(crate) fn read_source(path: &Path, source: &SourceBinding) -> io::Result<Self> {
        let sha = ContentHash::parse_hex(source.sha256()).or_invalid()?;
        let cache = ObservationCache::discover();
        let levels = read_verified_levels(path, sha, &cache)?;
        let key = levels.key();
        if key.sample_rate != source.clock().rate().hz()
            || key.frames != source.frame_count() as u64
            || !matches!(key.channels, 1 | 2)
        {
            return Err(invalid("原音の形式が編集台帳と一致しません"));
        }
        Self::from_levels(&levels, source.frame_count())
    }

    pub(crate) fn into_audible_spans(
        self,
        source: &SourceBinding,
    ) -> io::Result<DisjointSpans<Source>> {
        let clock = source.clock();
        let spans = self
            .audible
            .into_iter()
            .map(|[start, end]| SourceRange::from_values(clock, start, end))
            .collect::<otohane_plan::Result<_>>()
            .or_invalid()?;
        DisjointSpans::new(clock, spans).or_invalid()
    }

    pub(crate) fn quiet_floor_dbfs(&self) -> f64 {
        f64::from(self.floor)
    }

    pub(crate) fn from_levels(raw: &EnvelopeLevels, frames: i64) -> io::Result<Self> {
        let key = raw.key();
        if frames < 0 || key.frames != frames as u64 || !raw.validate() {
            return Err(invalid("原音の形式が編集台帳と一致しません"));
        }
        Self::from_dbfs(raw.max_channel_dbfs(), key.window_frames as usize, frames)
    }

    pub(crate) fn from_dbfs(levels: Vec<f32>, window: usize, frames: i64) -> io::Result<Self> {
        let (floor, quiet_cutoff) =
            quiet_cutoff_db(&levels).ok_or_else(|| invalid("原音が空です"))?;
        let peak = levels.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let quiet_below = quiet_cutoff.min(peak);
        let mint_quiet_below = ((f64::from(floor) + PAUSE_SPIKE_MARGIN_DB) as f32).min(peak);
        let mut audible: Vec<Span> = Vec::new();
        for (index, &level) in levels.iter().enumerate() {
            if level > -200.0 && level >= quiet_below {
                let start = index as i64 * window as i64;
                let end = (start + window as i64).min(frames);
                match audible.last_mut() {
                    Some(previous) if previous[1] == start => previous[1] = end,
                    _ => audible.push([start, end]),
                }
            }
        }
        Ok(Self {
            frames,
            window: window as i64,
            levels,
            floor,
            quiet_below,
            mint_quiet_below,
            audible,
        })
    }

    #[cfg(test)]
    pub(super) fn synthetic(levels: Vec<f32>, window: i64) -> Self {
        let floor = -78.0;
        Self {
            frames: levels.len() as i64 * window,
            window,
            audible: Vec::new(),
            levels,
            floor,
            quiet_below: floor + otohane_dsp::silence::QUIET_MARGIN_DB as f32,
            mint_quiet_below: floor + PAUSE_SPIKE_MARGIN_DB as f32,
        }
    }

    pub(super) fn valley_with_method(
        &self,
        range: Span,
        method: ValleyMethod,
        context: &ValleyContext<'_>,
    ) -> Option<i64> {
        match method {
            ValleyMethod::Legacy => self.legacy_valley(range),
            ValleyMethod::LocalV2 => self
                .strict_valley(range)
                .or_else(|| self.local_valley(range, context)),
        }
    }

    /// Legacy preserves the original single-window search for issued catalogs.
    fn legacy_valley(&self, [start, end]: Span) -> Option<i64> {
        let middle = start + (end - start) / 2;
        self.quiet_windows([start, end])
            .map(|([from, to], level)| (level, from + (to - from) / 2))
            .min_by(|(a, x), (b, y)| {
                a.total_cmp(b)
                    .then_with(|| x.abs_diff(middle).cmp(&y.abs_diff(middle)))
                    .then_with(|| x.cmp(y))
            })
            .map(|(_, frame)| frame)
            .filter(|&frame| start < frame && frame < end)
    }

    fn strict_valley(&self, range: Span) -> Option<i64> {
        self.sustained_valley(range, |_, _| Some(self.quiet_below))
    }

    fn local_valley(&self, range: Span, context: &ValleyContext<'_>) -> Option<i64> {
        self.sustained_valley(range, |center, span| {
            if intersects(context.local_excluded, span) {
                return None;
            }
            let left = center.saturating_sub(VALLEY_CONTEXT_WINDOWS);
            let right =
                (center + VALLEY_MIN_WINDOWS + VALLEY_CONTEXT_WINDOWS).min(self.levels.len());
            let right_first = (center + VALLEY_MIN_WINDOWS).min(right);
            let left_peak = self.robust_local_peak(left, center);
            let right_peak = self.robust_local_peak(right_first, right);
            let peak = match (left_peak, right_peak) {
                (Some(left), Some(right)) => left.min(right),
                (Some(peak), None) | (None, Some(peak)) if contains(context.reading_gaps, span) => {
                    peak
                }
                _ => return None,
            };
            Some(self.mint_quiet_below.min(peak - VALLEY_LOCAL_DROP_DB))
        })
    }

    fn sustained_valley(
        &self,
        [start, end]: Span,
        mut threshold: impl FnMut(usize, Span) -> Option<f32>,
    ) -> Option<i64> {
        if start < 0 || end > self.frames || start >= end || self.window <= 0 {
            return None;
        }
        let first = (start as u64).div_ceil(self.window as u64) as usize;
        let last = end.div_euclid(self.window).min(self.levels.len() as i64) as usize;
        let middle = start + (end - start) / 2;
        (first..last.saturating_sub(VALLEY_MIN_WINDOWS - 1))
            .filter_map(|center| {
                let stop = center + VALLEY_MIN_WINDOWS;
                let span = [center as i64 * self.window, stop as i64 * self.window];
                let levels = self.levels.get(center..stop)?;
                let threshold = threshold(center, span)?;
                let level = levels[VALLEY_MIN_WINDOWS / 2];
                let valid = levels
                    .iter()
                    .all(|&level| level < threshold || level == -200.0);
                let frame = span[0] + (span[1] - span[0]) / 2;
                (valid && start < frame && frame < end).then_some((level, frame))
            })
            .min_by(|(a, x), (b, y)| {
                a.total_cmp(b)
                    .then_with(|| x.abs_diff(middle).cmp(&y.abs_diff(middle)))
                    .then_with(|| x.cmp(y))
            })
            .map(|(_, frame)| frame)
    }

    fn robust_local_peak(&self, first: usize, last: usize) -> Option<f32> {
        (first..last.saturating_sub(VALLEY_PEAK_WINDOWS - 1))
            .filter_map(|start| {
                let levels = self.levels.get(start..start + VALLEY_PEAK_WINDOWS)?;
                let mut values = [levels[0], levels[1], levels[2]];
                values.sort_unstable_by(f32::total_cmp);
                Some(values[VALLEY_PEAK_WINDOWS / 2])
            })
            .filter(|level| level.is_finite() && *level > -200.0)
            .fold(None, |peak, level| {
                Some(peak.map_or(level, |peak: f32| peak.max(level)))
            })
    }

    pub(crate) fn quiet_windows(&self, range: Span) -> impl Iterator<Item = (Span, f32)> + '_ {
        self.windows_below(range, self.quiet_below)
    }

    pub(crate) fn mint_quiet_windows(&self, range: Span) -> impl Iterator<Item = (Span, f32)> + '_ {
        self.windows_below(range, self.mint_quiet_below)
    }

    pub(crate) fn loud_splice_at(&self, frame: i64, adjacent: Span) -> Option<SpliceEdgeLevels> {
        let [start, end] = adjacent;
        if start < 0 || end > self.frames || frame <= start || frame >= end {
            return None;
        }
        let before = self.complete_window_level(frame / self.window - 1, [start, frame])?;
        let after = self.complete_window_level(
            frame / self.window + i64::from(frame % self.window != 0),
            [frame, end],
        )?;
        let crossing = if frame % self.window != 0 {
            Some(self.complete_window_level(frame / self.window, adjacent)?)
        } else {
            None
        };
        let centi = |db: f32| (db * 100.0).round() as i32;
        let floor = centi(self.floor);
        let quiet_below = centi(self.quiet_below);
        let threshold = quiet_below
            .max(floor + centi(SPLICE_FLOOR_MARGIN_DB))
            .max(centi(SPLICE_ABSOLUTE_DBFS));
        let before = centi(before);
        let after = centi(after);
        let crossing = crossing.map(centi);
        if before < threshold || after < threshold || crossing.is_some_and(|db| db < threshold) {
            return None;
        }
        Some(SpliceEdgeLevels {
            before_dbfs_centi: before,
            after_dbfs_centi: after,
            crossing_dbfs_centi: crossing,
            floor_dbfs_centi: floor,
            quiet_below_dbfs_centi: quiet_below,
            threshold_dbfs_centi: threshold,
        })
    }

    pub(crate) fn nearest_mintable_quiet_valley(
        &self,
        frame: i64,
        search_bounds: Span,
        radius_frames: i64,
        loud_threshold_dbfs_centi: i32,
    ) -> Option<(i64, i32)> {
        let [left, right] = search_bounds;
        let start = left.max(frame.saturating_sub(radius_frames)).max(0);
        let end = right
            .min(frame.saturating_add(radius_frames))
            .min(self.frames);
        if start >= end {
            return None;
        }
        self.mint_quiet_windows([start, end])
            .filter(|([from, to], _)| to - from == self.window)
            .map(|([from, to], level)| {
                let candidate = from + (to - from) / 2;
                (candidate, (level * 100.0).round() as i32)
            })
            .filter(|&(candidate, db)| {
                left < candidate
                    && candidate < right
                    && candidate != frame
                    && db < loud_threshold_dbfs_centi
            })
            .min_by_key(|&(candidate, db)| (candidate.abs_diff(frame), db, candidate))
    }

    fn complete_window_level(&self, index: i64, bounds: Span) -> Option<f32> {
        let [start, end] = bounds;
        if index < 0 || start < 0 || end > self.frames || start > end {
            return None;
        }
        let from = index.checked_mul(self.window)?;
        let to = from.checked_add(self.window)?;
        if from < start || to > end || to > self.frames || to - from != self.window {
            return None;
        }
        self.levels.get(index as usize).copied()
    }

    fn windows_below(
        &self,
        [start, end]: Span,
        threshold: f32,
    ) -> impl Iterator<Item = (Span, f32)> + '_ {
        let first = (start as u64).div_ceil(self.window as u64) as i64;
        let last = if end == self.frames {
            self.levels.len() as i64
        } else {
            end / self.window
        };
        (first..last)
            .map(|index| {
                let from = index * self.window;
                let to = (from + self.window).min(self.frames);
                ([from, to], self.levels[index as usize])
            })
            .filter(move |&(_, level)| level < threshold || level == -200.0)
    }

    pub(super) fn mint_quiet_at(&self, frame: i64) -> bool {
        let level = self.levels[(frame / self.window) as usize];
        level < self.mint_quiet_below || level == -200.0
    }

    pub(super) fn wait_quiet(&self, [start, end]: Span) -> bool {
        let first = (start / self.window) as usize;
        let last = (end as u64).div_ceil(self.window as u64) as usize;
        self.levels[first..last]
            .iter()
            .all(|&level| level <= -200.0 || level < self.floor + 3.0)
    }
}

fn contains(ranges: &[Span], with: Span) -> bool {
    ranges
        .get(ranges.partition_point(|&[_, end]| end <= with[0]))
        .is_some_and(|&range| range[0] <= with[0] && with[1] <= range[1])
}

use crate::commands::util::dbfs;

fn blocks(
    reader: &mut AudioReader,
    range: Span,
    window: usize,
    mut apply: impl FnMut(&[f64], usize) -> io::Result<()>,
) -> io::Result<()> {
    let mut left = wav::seek_range(reader, range)?;
    let channels = reader.info().channels as usize;
    let capacity = window * 16;
    let mut buffer = vec![0.0; capacity * channels];
    while left > 0 {
        let count = left.min(capacity as i64);
        let samples = &mut buffer[..count as usize * channels];
        wav::read_exact_frames(reader, samples)?;
        apply(samples, channels)?;
        left -= count;
    }
    Ok(())
}

pub(super) struct Rendered {
    pub frames: i64,
    pub gain_db: f64,
    pub low_band_ratio: Option<f64>,
    pub l_minus_r_db: f64,
    pub transients: Vec<Transient>,
}

// A desk or microphone impact has a 10 ms RMS within 6 dB of full scale that
// rises 12 dB over the previous 100 ms; speech does not meet both conditions.
const IMPULSE_RMS_DBFS: f64 = -6.0;
const IMPULSE_RISE_DB: f64 = 12.0;
const OVERLOAD_DBFS: f64 = -0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TransientKind {
    Impulse,
    Overload,
}

// A flat struct: serde_json's arbitrary_precision cannot read numbers inside
// internally tagged enums.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transient {
    pub kind: TransientKind,
    pub source_frame: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame: Option<i64>,
    pub peak_dbfs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_source_frame: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rms_10ms_dbfs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rise_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<usize>,
}

fn transients(frames: &[[f64; 2]], channels: u32, rate: usize, start: i64) -> Vec<Transient> {
    let limit = 10_f64.powf(OVERLOAD_DBFS / 20.0);
    let window = (rate / 100).max(1);
    let mut found = Vec::new();
    let mut over = frames
        .iter()
        .enumerate()
        .filter_map(|(index, [l, r])| {
            let count =
                usize::from(l.abs() >= limit) + usize::from(channels == 2 && r.abs() >= limit);
            (count > 0).then(|| (index, count, l.abs().max(r.abs())))
        })
        .peekable();
    while let Some((first, mut samples, mut peak)) = over.next() {
        let mut last = first;
        let mut peak_at = first;
        while let Some((index, count, amplitude)) =
            over.next_if(|(index, _, _)| *index - last < window)
        {
            last = index;
            samples += count;
            if amplitude > peak {
                peak = amplitude;
                peak_at = index;
            }
        }
        found.push(Transient {
            kind: TransientKind::Overload,
            source_frame: start + first as i64,
            last_frame: Some(start + last as i64),
            peak_dbfs: 20.0 * peak.log10(),
            peak_source_frame: Some(start + peak_at as i64),
            rms_10ms_dbfs: None,
            rise_db: None,
            samples: Some(samples),
        });
    }
    let context = rate / 10;
    if frames.len() <= window {
        return found;
    }
    let mut energy = vec![0.0; frames.len() + 1];
    for (index, [l, r]) in frames.iter().enumerate() {
        energy[index + 1] = energy[index] + (l * l + r * r) / 2.0;
    }
    let rms = |from: usize, to: usize| dbfs((energy[to] - energy[from]) / (to - from) as f64);
    let loudest = (0..=frames.len() - window)
        .max_by(|&a, &b| {
            (energy[a + window] - energy[a]).total_cmp(&(energy[b + window] - energy[b]))
        })
        .unwrap_or_default();
    let rms_10ms_dbfs = rms(loudest, loudest + window);
    let rise_db = rms_10ms_dbfs - rms(loudest.saturating_sub(context), loudest.max(1));
    if rms_10ms_dbfs >= IMPULSE_RMS_DBFS && rise_db >= IMPULSE_RISE_DB {
        let body = &frames[loudest..loudest + window];
        let at = body
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1[0]
                    .abs()
                    .max(a.1[1].abs())
                    .total_cmp(&b.1[0].abs().max(b.1[1].abs()))
            })
            .map_or(0, |(index, _)| index);
        found.push(Transient {
            kind: TransientKind::Impulse,
            source_frame: start + (loudest + at) as i64,
            last_frame: None,
            peak_dbfs: 20.0 * body[at][0].abs().max(body[at][1].abs()).log10(),
            peak_source_frame: None,
            rms_10ms_dbfs: Some(rms_10ms_dbfs),
            rise_db: Some(rise_db),
            samples: None,
        });
    }
    found
}

pub(super) fn render(
    reader: &mut AudioReader,
    path: &Path,
    ranges: &[Span],
    padding: i64,
    measure_band: bool,
) -> io::Result<Rendered> {
    let rate = reader.info().sample_rate;
    let window = window_frames(rate);
    let frames = ranges.iter().try_fold(0_i64, |sum, [start, end]| {
        sum.checked_add(end - start + padding)
            .ok_or_else(|| invalid("聴取クリップが長すぎます"))
    })? - padding;
    let header = pcm24_wave_header(frames as u64, rate, 2)?;
    let mut peak = 0.0_f64;
    let mut energy = 0.0;
    let mut low_energy = 0.0;
    let mut stereo_energy = [0.0; 2];
    let mut meter = measure_band.then(|| BandMeter::new(rate));
    let mut stereo = Vec::new();
    for &range in ranges {
        blocks(reader, range, window, |samples, channels| {
            peak = samples
                .iter()
                .fold(peak, |peak, sample| peak.max(sample.abs()));
            if measure_band {
                stereo.extend(
                    samples
                        .chunks_exact(channels)
                        .map(|f| [f[0], f[channels - 1]]),
                );
            }
            if let Some(meter) = &mut meter {
                for slice in samples.chunks(window * channels) {
                    let count = (slice.len() / channels) as f64;
                    let measured = meter.measure(slice, channels);
                    energy += measured.energy;
                    low_energy += measured.low_energy;
                    stereo_energy[0] += measured.mean_square[0] * count;
                    stereo_energy[1] += measured.mean_square[channels - 1] * count;
                }
            }
            Ok(())
        })?;
    }
    let gain_db = if peak > 0.0 {
        LISTEN_PEAK_DBFS - 20.0 * peak.log10()
    } else {
        0.0
    };
    let multiplier = 10.0_f64.powf(gain_db / 20.0);
    let mut file = File::create(path)?;
    file.write_all(&header)?;
    let silence = vec![0_u8; padding as usize * 6];
    let mut scaled = Vec::new();
    let mut pcm = Vec::new();
    for (index, &range) in ranges.iter().enumerate() {
        if index > 0 {
            file.write_all(&silence)?;
        }
        blocks(reader, range, window, |samples, channels| {
            scaled.clear();
            for frame in samples.chunks_exact(channels) {
                scaled.extend([frame[0] * multiplier, frame[channels - 1] * multiplier]);
            }
            pcm.clear();
            append_pcm24(&scaled, &mut pcm);
            file.write_all(&pcm)
        })?;
    }
    Ok(Rendered {
        frames,
        gain_db,
        low_band_ratio: (energy > 0.0).then(|| (low_energy / energy).clamp(0.0, 1.0)),
        l_minus_r_db: dbfs(stereo_energy[0] / frames as f64)
            - dbfs(stereo_energy[1] / frames as f64),
        transients: match ranges {
            [[start, _]] if measure_band => {
                transients(&stereo, reader.info().channels, rate as usize, *start)
            }
            _ => Vec::new(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: i64 = 20;

    fn envelope(levels: Vec<f32>) -> Envelope {
        Envelope::synthetic(levels, WINDOW)
    }

    fn local_valley(source: &Envelope, range: Span) -> Option<i64> {
        source.valley_with_method(range, ValleyMethod::LocalV2, &ValleyContext::default())
    }

    fn splice_envelope(
        levels: Vec<f32>,
        floor: f32,
        quiet_below: f32,
        mint_below: f32,
    ) -> Envelope {
        let frames = levels.len() as i64 * 100;
        Envelope {
            frames,
            window: 100,
            levels,
            floor,
            quiet_below,
            mint_quiet_below: mint_below,
            audible: vec![],
        }
    }

    #[test]
    fn legacy_valley_keeps_the_single_window_contract() {
        let levels = vec![-35.0, -36.0, -38.0, -90.0, -37.0, -36.0];
        let source = envelope(levels);
        assert_eq!(source.legacy_valley([0, 120]), Some(70));
        assert!(local_valley(&source, [0, 120]).is_none());
        assert!(matches!(
            serde_json::from_str::<ValleyMethod>("\"legacy\"").unwrap(),
            ValleyMethod::Legacy
        ));
        assert!(matches!(
            serde_json::from_str::<ValleyMethod>("\"local_v2\"").unwrap(),
            ValleyMethod::LocalV2
        ));
        assert!(serde_json::from_str::<ValleyMethod>("\"unknown\"").is_err());
    }

    #[test]
    fn strict_absolute_quiet_has_priority_over_a_closer_local_valley() {
        let levels = vec![
            -35.0, -35.0, -35.0, -64.0, -64.0, -64.0, -35.0, -35.0, -35.0, -200.0, -200.0, -200.0,
            -35.0, -35.0, -35.0,
        ];
        let source = envelope(levels);
        assert_eq!(local_valley(&source, [0, 300]), Some(210));
    }

    #[test]
    fn local_valley_recovers_a_close_whisper_pause() {
        let levels = vec![
            -35.0, -37.0, -40.0, -63.0, -66.0, -68.6, -65.0, -64.0, -62.5, -38.0, -36.0, -39.0,
        ];
        let source = envelope(levels);
        assert_eq!(source.legacy_valley([0, 240]), None);
        let frame = local_valley(&source, [0, 240]).unwrap();
        assert!((60..180).contains(&frame), "{frame}");
        assert!(source.audible.is_empty());
    }

    #[test]
    fn local_valley_rejects_twenty_and_forty_millisecond_dips() {
        for quiet in [1, 2] {
            let mut levels = vec![-35.0, -36.0, -38.0];
            levels.extend(std::iter::repeat_n(-200.0, quiet));
            levels.extend([-37.0, -36.0, -35.0]);
            let source = envelope(levels);
            assert!(
                local_valley(&source, [0, source.frames]).is_none(),
                "{quiet} window dip"
            );
        }
    }

    #[test]
    fn local_valley_requires_drop_and_respects_the_mint_ceiling() {
        for levels in [
            vec![-45.0; 12],
            vec![
                -35.0, -35.0, -35.0, -59.0, -59.0, -59.0, -35.0, -35.0, -35.0,
            ],
        ] {
            let source = envelope(levels);
            assert!(local_valley(&source, [0, source.frames]).is_none());
        }
    }

    #[test]
    fn local_context_spans_twenty_five_windows_after_the_candidate() {
        let right = |offset: usize| {
            let mut levels = vec![-35.0; 3];
            levels.extend([-64.0; 3]);
            levels.extend(std::iter::repeat_n(-64.0, offset));
            levels.extend([-35.0; 3]);
            levels.extend([-64.0; 3]);
            envelope(levels)
        };
        let only_candidate = [3 * WINDOW, 6 * WINDOW];
        assert_eq!(local_valley(&right(22), only_candidate), Some(90));
        assert!(local_valley(&right(24), only_candidate).is_none());
        let mut levels = vec![-35.0; 3];
        levels.extend(std::iter::repeat_n(-64.0, 22));
        levels.extend([-64.0; 3]);
        levels.extend([-35.0; 3]);
        let left = envelope(levels);
        assert_eq!(local_valley(&left, [25 * WINDOW, 28 * WINDOW]), Some(530));
    }

    #[test]
    fn robust_local_peak_does_not_use_an_isolated_click() {
        let source = envelope(vec![
            -45.0, -10.0, -45.0, -45.0, -45.0, -45.0, -45.0, -45.0, -45.0,
        ]);
        assert_eq!(source.robust_local_peak(0, 3), Some(-45.0));
        assert!(local_valley(&source, [0, 180]).is_none());
    }

    #[test]
    fn local_valley_allows_a_known_one_sided_gap_but_not_unknown_edges() {
        let levels = vec![-35.0, -37.0, -40.0, -64.0, -66.0, -68.0];
        let source = envelope(levels);
        let gap = [[60, 120]];
        assert_eq!(
            source.valley_with_method(
                [0, 120],
                ValleyMethod::LocalV2,
                &ValleyContext {
                    reading_gaps: &gap,
                    ..ValleyContext::default()
                },
            ),
            Some(90)
        );
        assert!(local_valley(&source, [0, 120]).is_none());
    }

    #[test]
    fn local_valley_rejects_lexical_and_performance_overlap() {
        let levels = vec![
            -35.0, -37.0, -40.0, -63.0, -66.0, -68.6, -65.0, -64.0, -62.5, -38.0, -36.0, -39.0,
        ];
        let source = envelope(levels);
        for excluded in [[[60, 180]], [[61, 179]]] {
            assert!(source
                .valley_with_method(
                    [0, 240],
                    ValleyMethod::LocalV2,
                    &ValleyContext {
                        local_excluded: &excluded,
                        ..ValleyContext::default()
                    },
                )
                .is_none());
        }
    }

    #[test]
    fn valley_accepts_digital_zero_and_half_open_complete_windows() {
        let source = envelope(
            vec![-35.0; 3]
                .into_iter()
                .chain([-200.0; 3])
                .chain([-35.0; 3])
                .collect(),
        );
        assert_eq!(local_valley(&source, [60, 120]), Some(90));
        assert!(local_valley(&source, [-1, 120]).is_none());
        assert!(local_valley(&source, [60, 61]).is_none());
        let partial = envelope(vec![-200.0, -200.0]);
        let mut levels = partial.levels.clone();
        levels.push(-200.0);
        let source = Envelope {
            frames: 49,
            levels,
            ..partial
        };
        assert!(local_valley(&source, [0, 49]).is_none());
    }

    #[test]
    fn valley_ties_use_center_distance_then_earliest_frame() {
        let source = envelope(vec![-200.0; 12]);
        assert_eq!(local_valley(&source, [0, 240]), Some(110));
        assert_eq!(source.quiet_floor_dbfs(), -78.0);
        assert_eq!(source.mint_quiet_below, -60.0);
        assert!(source.wait_quiet([0, 240]));
    }

    #[test]
    fn loud_splice_requires_both_complete_sides_and_any_crossing_window() {
        let loud = splice_envelope(vec![-30.0; 6], -78.0, -62.0, -60.0);
        assert!(loud.loud_splice_at(300, [0, 600]).is_some());
        for (before, after) in [(-70.0, -30.0), (-30.0, -70.0), (-200.0, -200.0)] {
            let mut levels = vec![-30.0; 6];
            levels[2] = before;
            levels[3] = after;
            assert!(splice_envelope(levels, -78.0, -62.0, -60.0)
                .loud_splice_at(300, [0, 600])
                .is_none());
        }
        let mut crossing = vec![-30.0; 6];
        crossing[3] = -70.0;
        assert!(splice_envelope(crossing, -78.0, -62.0, -60.0)
            .loud_splice_at(350, [0, 600])
            .is_none());

        let mut levels = vec![-30.0; 6];
        levels[2] = -44.2;
        levels[3] = -44.2;
        assert!(splice_envelope(levels, -77.61, -62.0, -60.0)
            .loud_splice_at(300, [0, 600])
            .is_some());
        for level in [-57.0, -48.01, -200.0] {
            let levels = splice_envelope(vec![level; 6], -78.0, -62.0, -60.0);
            assert!(levels.loud_splice_at(300, [0, 600]).is_none());
        }
        let exact = splice_envelope(vec![-48.0; 6], -78.0, -62.0, -60.0)
            .loud_splice_at(300, [0, 600])
            .unwrap();
        assert_eq!(exact.threshold_dbfs_centi, -4_800);
        assert_eq!(exact.before_dbfs_centi, -4_800);
    }

    #[test]
    fn loud_splice_threshold_never_falls_below_quiet_or_noise_floor_margin() {
        let high_floor = splice_envelope(vec![-45.0; 6], -55.0, -40.0, -35.0);
        assert!(high_floor.loud_splice_at(300, [0, 600]).is_none());
        let high_floor_loud = splice_envelope(vec![-30.0; 6], -55.0, -40.0, -35.0)
            .loud_splice_at(300, [0, 600])
            .unwrap();
        assert_eq!(high_floor_loud.threshold_dbfs_centi, -3_500);
        let high_quiet = splice_envelope(vec![-29.0; 6], -78.0, -30.0, -60.0)
            .loud_splice_at(300, [0, 600])
            .unwrap();
        assert_eq!(high_quiet.threshold_dbfs_centi, -3_000);
    }

    #[test]
    fn loud_splice_rejects_unmeasurable_edges_without_panicking() {
        let levels = Envelope {
            frames: 750,
            window: 100,
            levels: vec![-30.0; 8],
            floor: -78.0,
            quiet_below: -62.0,
            mint_quiet_below: -60.0,
            audible: vec![],
        };
        for (frame, bounds) in [
            (0, [0, 750]),
            (750, [0, 750]),
            (300, [250, 750]),
            (700, [0, 750]),
            (300, [0, 250]),
        ] {
            assert!(levels.loud_splice_at(frame, bounds).is_none());
        }
    }

    #[test]
    fn loud_splice_window_grid_is_time_based() {
        for rate in [44_100, 48_000, 96_000] {
            let window = window_frames(rate) as i64;
            let levels = Envelope {
                frames: window * 8,
                window,
                levels: vec![-30.0; 8],
                floor: -78.0,
                quiet_below: -62.0,
                mint_quiet_below: -60.0,
                audible: vec![],
            };
            assert!(levels.loud_splice_at(window * 4, [0, window * 8]).is_some());
        }
    }

    #[test]
    fn nearest_mintable_valley_prefers_distance_then_level_then_frame() {
        let sample = |level, edit: Option<(usize, f32)>| {
            let mut levels = vec![level; 6];
            if let Some((index, level)) = edit {
                levels[index] = level;
            }
            splice_envelope(levels, -78.0, -62.0, -60.0)
        };
        let bounds = [0, 600];
        let quiet = sample(-30.0, Some((3, -65.0)));
        assert!(quiet.mint_quiet_at(350));
        for (source, frame, bounds, rate, expected) in [
            (quiet, 360, bounds, 1_000, Some((350, -6_500))),
            (
                sample(-80.0, Some((4, -65.0))),
                300,
                bounds,
                1_000,
                Some((250, -8_000)),
            ),
            (sample(-30.0, None), 300, bounds, 1_000, None),
            (sample(-30.0, Some((0, -80.0))), 300, bounds, 100, None),
            (
                sample(-30.0, Some((1, -80.0))),
                300,
                [160, 600],
                1_000,
                None,
            ),
            (sample(-55.0, None), 300, bounds, 1_000, None),
        ] {
            assert_eq!(
                source.nearest_mintable_quiet_valley(frame, bounds, rate, -4_800),
                expected
            );
        }
    }

    #[test]
    fn nearest_mintable_valley_can_find_a_four_hundred_millisecond_offset() {
        let window = 960;
        let mut levels = vec![-30.0; 30];
        levels[25] = -70.0;
        let quiet = Envelope {
            frames: window * 30,
            window,
            levels,
            floor: -78.0,
            quiet_below: -62.0,
            mint_quiet_below: -60.0,
            audible: vec![],
        };
        let frame = window * 5 + window / 2;
        let candidate = quiet
            .nearest_mintable_quiet_valley(frame, [0, quiet.frames], 48_000, -4_800)
            .unwrap();
        assert_eq!(candidate.0 - frame, 19_200);
        assert!(quiet.mint_quiet_at(candidate.0));
    }
}
