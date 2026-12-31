use std::{
    collections::BTreeMap,
    io,
    path::{Component, Path},
};

use crate::soundcraft::session::MediaRecord;
use otohane_dsp::loudness::{BlockLoudness, LoudnessMeter};
use otohane_io::audio::{with_verified_audio, AudioReader};
use otohane_plan::{
    se::{resampled_offset, SePlacement},
    snapshot::ContentHash,
};

use super::{
    invalid, range, MeasurementWindows, HOP, OUTPUT_CHANNELS, OUTPUT_RATE, WEIGHTS, WINDOW,
};

pub(super) struct PlacementSource<'a> {
    pub medium: Option<&'a MediaRecord>,
    pub windows: MeasurementWindows,
    pub levels: Result<SourceLevels, String>,
}

#[derive(Default)]
pub(super) struct SourceLevels {
    pub windows: Vec<SourceWindow>,
    pub mostly_silent: Option<String>,
}

pub(super) struct SourceWindow {
    pub span: [i64; 2],
    pub energy: f64,
}

const SLICE_FLOOR_DBFS: f64 = -65.0;
const SLICE_DROP_DB: f64 = 25.0;

#[derive(Clone, Copy, Default)]
struct RmsPowers {
    max_window: f64,
    sum_squares: f64,
    samples: usize,
}

impl RmsPowers {
    fn from_samples(samples: &[f64], channels: usize) -> Self {
        let mut powers = Self::default();
        for window in samples.chunks(HOP as usize * channels) {
            powers.add_window(window);
        }
        powers
    }

    fn add_window(&mut self, samples: &[f64]) {
        let sum_squares = samples.iter().map(|sample| sample * sample).sum::<f64>();
        self.max_window = self.max_window.max(sum_squares / samples.len() as f64);
        self.sum_squares += sum_squares;
        self.samples += samples.len();
    }

    fn rms_power(self) -> f64 {
        self.sum_squares / self.samples.max(1) as f64
    }
}

pub(super) fn measure_sources<'a>(
    placements: &[SePlacement],
    frames: i64,
    media: &'a [MediaRecord],
    soundcraft: &Path,
) -> Vec<PlacementSource<'a>> {
    let mut by_asset = BTreeMap::new();
    for medium in media {
        if let Some(asset) = medium.media_id.strip_prefix("se:") {
            by_asset.entry(asset).or_insert(medium);
        }
    }
    let mut groups: BTreeMap<_, Vec<usize>> = BTreeMap::new();
    let mut results = Vec::with_capacity(placements.len());
    for (index, placement) in placements.iter().enumerate() {
        let windows = MeasurementWindows::new(range(placement), frames);
        let medium = by_asset
            .get(
                super::super::pan::asset_key(
                    placement.asset().media().id().as_str(),
                    placement.pan().value(),
                )
                .as_str(),
            )
            .copied();
        let levels = if let Some(medium) = medium {
            groups
                .entry((medium.path.as_str(), medium.content_sha256.as_str()))
                .or_default()
                .push(index);
            Ok(SourceLevels::default())
        } else {
            Err("SoundCraft session lacks the SE source".into())
        };
        results.push(PlacementSource {
            medium,
            windows,
            levels,
        });
    }

    for ((path, hash), indices) in groups {
        let verified = with_source(soundcraft, path, hash, |reader| {
            let mut source_powers = BTreeMap::new();
            for &i in &indices {
                let result = &mut results[i];
                result.levels = measure_source(
                    reader,
                    &placements[i],
                    result.medium.ok_or_else(|| invalid("missing SE source"))?,
                    result.windows,
                    &mut source_powers,
                )
                .map_err(|error| error.to_string());
            }
            Ok(())
        });
        if let Err(error) = verified {
            for i in indices {
                if results[i].levels.is_ok() {
                    results[i].levels = Err(error.to_string());
                }
            }
        }
    }
    results
}

fn with_source(
    soundcraft: &Path,
    path: &str,
    hash: &str,
    read: impl FnOnce(&mut AudioReader) -> io::Result<()>,
) -> io::Result<()> {
    let media_path = Path::new(path);
    if !media_path
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(invalid(
            "expected SE media bundled in the SoundCraft session",
        ));
    }
    with_verified_audio(
        &soundcraft.join("session").join(media_path),
        ContentHash::parse_hex(hash).map_err(invalid)?,
        read,
    )
}

fn measure_source(
    reader: &mut AudioReader,
    placement: &SePlacement,
    medium: &MediaRecord,
    windows: MeasurementWindows,
    source_powers: &mut BTreeMap<(u64, u64), RmsPowers>,
) -> io::Result<SourceLevels> {
    let clock = placement.program().clock();
    let source_start = resampled_offset(
        placement.source().start().value(),
        placement.asset().clock().rate(),
        clock.rate(),
    )
    .map_err(invalid)?;
    let [start, end] = range(placement);
    let length = end - start;
    let period = placement.period_frames().min(length);
    let info = reader.info();
    let channels = info.channels as usize;
    if info.sample_rate != OUTPUT_RATE
        || i64::from(info.channels) != medium.channels
        || i64::try_from(info.frames).ok() != Some(medium.frame_count)
        || !(1..=OUTPUT_CHANNELS).contains(&channels)
        || source_start
            .checked_add(placement.period_frames())
            .is_none_or(|end| end > medium.frame_count)
    {
        return Err(invalid(
            "SE source playback geometry differs from the program",
        ));
    }
    let samples = usize::try_from(period)
        .ok()
        .and_then(|frames| frames.checked_mul(channels))
        .ok_or_else(|| invalid("SE source crop size overflow"))?;
    let mut crop = vec![0.0; samples];
    reader.seek_frame(source_start as u64)?;
    let frames = reader.read_frames(&mut crop)?;
    if frames != samples / channels {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short read of SE source crop",
        ));
    }
    let slice = (source_start as u64, placement.period_frames() as u64);
    if period == placement.period_frames() {
        source_powers
            .entry(slice)
            .or_insert_with(|| RmsPowers::from_samples(&crop, channels));
    }
    let mostly_silent = check_slice(reader, slice, source_powers)?;
    let origin = if windows.event {
        end - WINDOW
    } else {
        windows.first[0].min(start / HOP * HOP)
    };
    let meter = |meter: &mut LoudnessMeter<'_>| {
        let prefix = vec![0.0; (start - origin) as usize * channels];
        meter.consume(&prefix)?;
        for segment in placement.playback_segments() {
            let offset = segment.source_offset as usize * channels;
            let samples = segment.frames as usize * channels;
            meter.consume(&crop[offset..offset + samples])?;
        }
        let tail = ((windows.first[1] + windows.hops * HOP) - end).max(0);
        meter.consume(&vec![0.0; tail as usize * channels])
    };
    let mut loudness = LoudnessMeter::new(&WEIGHTS[..channels], OUTPUT_RATE).map_err(invalid)?;
    meter(&mut loudness).map_err(invalid)?;
    let BlockLoudness { blocks, .. } = loudness.finish().map_err(invalid)?;
    let windows = windows
        .iter()
        .map(|span| {
            let energy = if windows.event {
                blocks[0].weighted_energy * WINDOW as f64 / length as f64
            } else {
                blocks
                    .get(((span[0] - origin) / HOP) as usize)
                    .ok_or_else(|| invalid("source SE loudness window is missing"))?
                    .weighted_energy
            };
            Ok(SourceWindow { span, energy })
        })
        .collect::<io::Result<_>>()?;
    Ok(SourceLevels {
        windows,
        mostly_silent,
    })
}

fn check_slice(
    reader: &mut AudioReader,
    slice: (u64, u64),
    powers: &mut BTreeMap<(u64, u64), RmsPowers>,
) -> io::Result<Option<String>> {
    let whole = (0, reader.info().frames);
    if slice == whole {
        return Ok(None);
    }
    let slice_powers = cached_powers(reader, slice, powers)?;
    let slice_max_power = slice_powers.max_window;
    if slice_max_power >= 10_f64.powf(SLICE_FLOOR_DBFS / 10.0) {
        return Ok(None);
    }
    let slice_rms_power = slice_powers.rms_power();
    let whole_max_power = cached_powers(reader, whole, powers)?.max_window;
    Ok(slice_is_mostly_silent(slice_max_power, slice_rms_power, whole_max_power).then(|| {
        let level = |power: f64| {
            if power > 0.0 {
                format!("{:.1} dBFS", 10.0 * power.log10())
            } else {
                "デジタル無音".into()
            }
        };
        format!(
            "原素材の切り出しがほぼ無音です（切り出し全体 RMS {}、切り出し最大 100 ms 窓 RMS {}、素材全体最大 100 ms 窓 RMS {}）",
            level(slice_rms_power),
            level(slice_max_power),
            level(whole_max_power)
        )
    }))
}

fn slice_is_mostly_silent(
    slice_max_power: f64,
    slice_rms_power: f64,
    whole_max_power: f64,
) -> bool {
    let floor = 10_f64.powf(SLICE_FLOOR_DBFS / 10.0);
    whole_max_power >= floor
        && slice_max_power < floor
        && slice_rms_power <= whole_max_power * 10_f64.powf(-SLICE_DROP_DB / 10.0)
}

fn cached_powers(
    reader: &mut AudioReader,
    (start, length): (u64, u64),
    cache: &mut BTreeMap<(u64, u64), RmsPowers>,
) -> io::Result<RmsPowers> {
    if let Some(&powers) = cache.get(&(start, length)) {
        return Ok(powers);
    }
    reader.seek_frame(start)?;
    let channels = reader.info().channels as usize;
    let mut buffer = vec![0.0; HOP as usize * channels];
    let mut powers = RmsPowers::default();
    let mut left = length;
    while left > 0 {
        let frames = left.min(HOP as u64) as usize;
        let samples = &mut buffer[..frames * channels];
        if reader.read_frames(samples)? != frames {
            return Err(invalid("SE source RMS window is incomplete"));
        }
        powers.add_window(samples);
        left -= frames as u64;
    }
    cache.insert((start, length), powers);
    Ok(powers)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use otohane_audio::output::wav::float_wave_header;

    use super::*;

    #[test]
    fn truncated_source_crop_returns_an_error_instead_of_zero_padding() {
        use otohane_plan::{
            bundle::{Channels, MediaAsset, MediaId},
            se::{GainDb, Pan, SeAsset, SePlacementId},
            time::{Clock, SampleRate},
        };

        let mut wav = tempfile::NamedTempFile::new().unwrap();
        let frames = 48_000;
        wav.write_all(&float_wave_header(1, OUTPUT_RATE, frames).unwrap())
            .unwrap();
        let header_len = wav.as_file().metadata().unwrap().len();
        wav.write_all(&vec![0; frames as usize * 4]).unwrap();
        let mut reader = otohane_io::audio::open_audio(wav.path()).unwrap();
        wav.as_file().set_len(header_len + 512 * 4).unwrap();
        let rate = SampleRate::new(OUTPUT_RATE).unwrap();
        let media = MediaAsset::new(
            MediaId::new("source").unwrap(),
            rate,
            frames,
            Channels::Mono,
        )
        .unwrap();
        let asset = SeAsset::new(Clock::new(1, rate).unwrap(), media).unwrap();
        let crop = asset.extent();
        let clock = Clock::new(2, rate).unwrap();
        let placement = SePlacement::once(
            SePlacementId::new("se").unwrap(),
            asset,
            crop,
            clock.at(0).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap();
        let medium = MediaRecord {
            media_id: "source".into(),
            path: String::new(),
            content_sha256: String::new(),
            sample_rate: i64::from(OUTPUT_RATE),
            channels: 1,
            frame_count: frames,
            source_id: "source".into(),
            id: 1,
        };
        assert!(matches!(
            measure_source(&mut reader, &placement, &medium,
                MeasurementWindows::new([0, frames], frames), &mut BTreeMap::new()),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof
        ));
    }

    #[test]
    fn quiet_slice_with_a_small_click_is_reported() {
        let amplitude = |db: f32| 10_f32.powf(db / 20.0);
        let window = HOP as usize;
        let slice_frames = 30 * window;
        let mut samples = vec![amplitude(-82.6); slice_frames];
        samples[..window].fill(amplitude(-71.0));
        samples.resize(slice_frames + window, amplitude(-50.0));

        let check = |samples: &[f32]| {
            let mut wav = tempfile::NamedTempFile::new().unwrap();
            wav.write_all(&float_wave_header(1, OUTPUT_RATE, samples.len() as i64).unwrap())
                .unwrap();
            let pcm: Vec<_> = samples
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            wav.write_all(&pcm).unwrap();
            let mut reader = otohane_io::audio::open_audio(wav.path()).unwrap();
            check_slice(&mut reader, (0, slice_frames as u64), &mut BTreeMap::new()).unwrap()
        };

        assert_eq!(
            check(&samples).as_deref(),
            Some("原素材の切り出しがほぼ無音です（切り出し全体 RMS -81.0 dBFS、切り出し最大 100 ms 窓 RMS -71.0 dBFS、素材全体最大 100 ms 窓 RMS -50.0 dBFS）")
        );
        samples.fill(amplitude(-70.0));
        assert!(check(&samples).is_none());
    }

    #[test]
    fn quiet_slice_requires_an_absolute_floor_and_a_drop_from_the_asset() {
        let power = |db: f64| 10_f64.powf(db / 10.0);
        assert!(slice_is_mostly_silent(0.0, 0.0, power(-20.0)));
        assert!(slice_is_mostly_silent(0.0, 0.0, power(-65.0)));
        assert!(!slice_is_mostly_silent(0.0, 0.0, power(-70.0)));
        assert!(!slice_is_mostly_silent(0.0, 0.0, 0.0));
        assert!(!slice_is_mostly_silent(
            power(-65.0),
            power(-82.0),
            power(-20.0)
        ));
        let whole = power(-45.0);
        let boundary = whole * power(-25.0);
        assert!(slice_is_mostly_silent(boundary, boundary, whole));
        assert!(!slice_is_mostly_silent(power(-69.9), power(-69.9), whole));
        let mut slice = vec![0.0; 3 * HOP as usize];
        slice.extend([0.02; 480]);
        let powers = RmsPowers::from_samples(&slice, 1);
        assert!(!slice_is_mostly_silent(
            powers.max_window,
            powers.rms_power(),
            power(-20.0)
        ));
    }
}
