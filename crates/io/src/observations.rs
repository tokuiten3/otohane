use crate::invalid;
use std::{collections::BTreeMap, io, path::Path};

use otohane_dsp::marker::PulseDetector;
use otohane_dsp::silence::{
    levels_db, pause_quiet_channels_mask, quiet_cutoff_db, window_downmix_rms, FLOOR_QUANTILE,
    PAUSE_WINDOW_SECONDS, QUIET_MARGIN_DB, WINDOW_SECONDS,
};
use otohane_plan::{
    bundle::Channels,
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, ChannelEnvelope, EnvelopeWindow, MarkerPulse, MarkerPulses,
        MethodIdentity, MethodIdentityInput, Observation, ObservationAbsence, ObservationInput,
        ObservationKind, ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
    },
    snapshot::{AudioIdentity, AudioRole, ContentHash, InputSnapshot, VersionedContent},
    time::Source,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::audio::{with_verified_audio, AudioReader};
use crate::envelope_levels::read_verified_levels_with_window;
use crate::observation_cache::ObservationCache;

pub fn method_document(value: &MethodIdentity) -> Value {
    serde_json::to_value(value).expect("method identity is serializable")
}

#[derive(Debug, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct MarkerSettings {
    threshold: f64,
    min_gap_frames: usize,
}

impl MarkerSettings {
    pub(crate) fn validate(self) -> io::Result<()> {
        if !self.threshold.is_finite() || self.threshold <= 0.0 {
            return Err(invalid("invalid Marker pulse threshold"));
        }
        Ok(())
    }
}

pub fn observe_edit_envelope(
    snapshot: &InputSnapshot,
    path: &Path,
) -> io::Result<(Observation, DisjointSpans<Source>)> {
    let audio = snapshot
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("edit audio is absent"))?;
    let window = edit_window_size(audio)?;
    let mut windows = Vec::new();
    let mut rms = Vec::new();
    let mut float_samples = Vec::new();
    read_edit_windows(audio, path, window, |range, samples, channels| {
        float_samples.clear();
        float_samples.extend(samples.iter().map(|&sample| sample as f32));
        rms.extend(window_downmix_rms(&float_samples, channels, window));
        let channels = channel_envelopes(samples, channels).collect();
        windows.push(EnvelopeWindow { range, channels });
    })?;
    let levels = levels_db(rms);
    if levels.iter().any(|level| !level.is_finite()) {
        return Err(invalid("non-finite source envelope level"));
    }
    let (floor, cutoff) =
        quiet_cutoff_db(&levels).ok_or_else(|| invalid("edit envelope contains no windows"))?;
    let audible = DisjointSpans::new(
        audio.clock(),
        windows
            .iter()
            .zip(levels)
            .filter_map(|(window, level)| (level >= cutoff).then_some(window.range))
            .collect(),
    )
    .map_err(invalid)?;
    let method = method(
        "source-envelope",
        BTreeMap::from([
            ("window_samples".into(), window.to_string()),
            ("hop_samples".into(), window.to_string()),
            ("activity".into(), "legacy_mono_rms_relative_floor".into()),
            ("calibration_status".into(), "legacy-unvalidated".into()),
            (
                "editing_profile_id".into(),
                snapshot.profile().id().as_str().into(),
            ),
            (
                "editing_profile_sha256".into(),
                snapshot.profile().hash().to_hex(),
            ),
            ("floor_quantile".into(), FLOOR_QUANTILE.to_string()),
            ("floor_dbfs".into(), floor.to_string()),
            ("quiet_margin_db".into(), QUIET_MARGIN_DB.to_string()),
            ("threshold_dbfs".into(), cutoff.to_string()),
        ]),
    )?;
    let observation = acquired(
        snapshot,
        audio,
        "envelope-pcm",
        method,
        ObservationValue::Envelope(AcousticEnvelope { windows }),
    )?;
    Ok((observation, audible))
}

pub fn pause_quiet_source(
    audio: &AudioIdentity,
    path: &Path,
    extent: SourceRange,
) -> io::Result<DisjointSpans<Source>> {
    let window_frames = u32::try_from(edit_window_size(audio)?).map_err(crate::invalid)?;
    let cache = ObservationCache::discover();
    let levels =
        read_verified_levels_with_window(path, audio.sha256(), &cache, |_| Ok(window_frames))?;
    pause_quiet_from_levels(audio, extent, &levels)
}

pub fn pause_quiet_from_levels(
    audio: &AudioIdentity,
    extent: SourceRange,
    levels: &crate::envelope_levels::EnvelopeLevels,
) -> io::Result<DisjointSpans<Source>> {
    let window_frames = levels.key().window_frames;
    if window_frames != u32::try_from(edit_window_size(audio)?).map_err(crate::invalid)? {
        return Err(invalid(
            "pause envelope window differs from the source clock",
        ));
    }
    let channels = match audio.media().channels() {
        Channels::Mono => 1usize,
        Channels::Stereo => 2usize,
    };
    let key = levels.key();
    if key.channels as usize != channels
        || key.sample_rate != audio.clock().rate().hz()
        || key.frames != audio.media().frames() as u64
        || key.window_frames != window_frames
    {
        return Err(invalid(
            "observation source geometry differs from the snapshot",
        ));
    }
    let mut ranges = Vec::with_capacity(levels.windows().len());
    for index in 0..levels.windows().len() as u64 {
        let start = index
            .checked_mul(u64::from(window_frames))
            .ok_or_else(|| invalid("pause window offset overflow"))?;
        let end = start
            .checked_add(u64::from(window_frames))
            .map_or(key.frames, |end| end.min(key.frames));
        ranges.push(
            SourceRange::from_values(
                audio.clock(),
                i64::try_from(start).map_err(invalid)?,
                i64::try_from(end).map_err(invalid)?,
            )
            .map_err(invalid)?,
        );
    }
    let mut rms_by_channel = [Vec::new(), Vec::new()];
    for (channel, rms) in rms_by_channel.iter_mut().enumerate().take(channels) {
        *rms = levels.channel_rms(channel)?;
    }
    if ranges.is_empty() {
        return Err(invalid("edit audio contains no windows"));
    }

    // Evaluate each channel against its own floor so a quiet downmix cannot hide sound.
    let group = ((PAUSE_WINDOW_SECONDS / WINDOW_SECONDS).round() as usize).max(1);
    let slices: Vec<&[f32]> = rms_by_channel
        .iter()
        .filter(|rms| !rms.is_empty())
        .map(Vec::as_slice)
        .collect();
    if slices
        .iter()
        .copied()
        .flatten()
        .any(|value| !value.is_finite())
    {
        return Err(invalid("non-finite source pause RMS"));
    }
    let mask = pause_quiet_channels_mask(&slices, group)
        .ok_or_else(|| invalid("invalid edit audio pause RMS windows"))?;
    let spans = ranges
        .into_iter()
        .zip(mask)
        .filter(|&(_, quiet)| quiet)
        .filter_map(|(range, _)| range.intersection(extent).transpose())
        .collect::<otohane_plan::Result<_>>()
        .map_err(invalid)?;
    DisjointSpans::new(audio.clock(), spans).map_err(invalid)
}

pub fn pause_window_frames(rate: u32) -> io::Result<u32> {
    let window = (f64::from(rate) * WINDOW_SECONDS).round_ties_even() as usize;
    if window == 0 {
        return Err(invalid("envelope window is empty at this sample rate"));
    }
    u32::try_from(window).map_err(crate::invalid)
}

fn edit_window_size(audio: &AudioIdentity) -> io::Result<usize> {
    Ok(pause_window_frames(audio.clock().rate().hz())? as usize)
}

fn channel_envelopes(samples: &[f64], channels: usize) -> impl Iterator<Item = ChannelEnvelope> {
    let mut energy = [0.0; 2];
    let mut peaks = [0.0_f64; 2];
    for frame in samples.chunks_exact(channels) {
        for (channel, sample) in frame.iter().enumerate() {
            energy[channel] += sample * sample;
            peaks[channel] = peaks[channel].max(sample.abs());
        }
    }
    let frames = samples.len() / channels;
    (0..channels).map(move |channel| ChannelEnvelope {
        rms: (energy[channel] / frames as f64).sqrt().min(peaks[channel]),
        peak: peaks[channel],
    })
}

fn read_edit_windows(
    audio: &AudioIdentity,
    path: &Path,
    window: usize,
    mut observe: impl FnMut(SourceRange, &[f64], usize),
) -> io::Result<()> {
    read_bound(audio, path, |reader, channels| {
        let mut frames = 0;
        let mut buffer = vec![0.0; channels * window];
        while frames < reader.info().frames {
            let count = reader.read_frames(&mut buffer)?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "edit audio ended before the declared envelope extent",
                ));
            }
            let end = frames + count as u64;
            let range = SourceRange::from_values(audio.clock(), frames as i64, end as i64)
                .map_err(invalid)?;
            observe(range, &buffer[..count * channels], channels);
            frames = end;
        }
        Ok(())
    })
}

pub fn observe_marker(
    snapshot: &InputSnapshot,
    work: &crate::work::Work,
    path: Option<&Path>,
) -> io::Result<Observation> {
    if work.config_sha256 != snapshot.config().to_hex() {
        return Err(invalid("Marker detector settings differ from the snapshot"));
    }
    let bound = snapshot.audio(AudioRole::Marker);
    let (audio, path) = match (bound, path) {
        (Some(audio), Some(path)) => (audio, path),
        (None, None) => {
            return Observation::new(
                ObservationInput {
                    id: "marker-pcm".into(),
                    snapshot_id: snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Marker,
                        media_id: None,
                        range: snapshot.bundle().extent(),
                    },
                    method: None,
                    origin: None,
                    state: ObservationState::NotObserved {
                        requested: ObservationKind::Marker,
                        reason: ObservationAbsence::NotRequested,
                    },
                    provenance: None,
                },
                snapshot,
            )
            .map_err(invalid);
        }
        _ => return Err(invalid("Marker audio must match the snapshot")),
    };
    let settings = work
        .marker_detection
        .ok_or_else(|| invalid("audio.marker requires explicit marker_detection settings"))?;
    let clock = audio.clock();
    let pulses = read_bound(audio, path, |reader, channels| {
        let mut detectors: Vec<_> = (0..channels)
            .map(|_| PulseDetector::new(settings.min_gap_frames))
            .collect();
        let mut samples = vec![0.0; 16_384 * channels];
        let mut start = 0;
        loop {
            let count = reader.read_frames(&mut samples)?;
            if count == 0 {
                break;
            }
            for (offset, frame) in samples[..count * channels]
                .chunks_exact(channels)
                .enumerate()
            {
                for (channel, &sample) in frame.iter().enumerate() {
                    if sample.abs() >= settings.threshold {
                        detectors[channel].observe_active(start + offset);
                    }
                }
            }
            start += count;
        }
        let mut pulses = Vec::new();
        for (channel, detector) in detectors.into_iter().enumerate() {
            for (start, end) in detector.finish() {
                let range =
                    SourceRange::from_values(clock, start as i64, end as i64).map_err(invalid)?;
                pulses.push(MarkerPulse {
                    at: range.start(),
                    range,
                    channel: channel as u32,
                });
            }
        }
        pulses.sort_by_key(|pulse| (pulse.at.value(), pulse.channel));
        Ok(pulses)
    })?;
    let method = method(
        "source-marker",
        BTreeMap::from([
            ("threshold".into(), settings.threshold.to_string()),
            ("min_gap_frames".into(), settings.min_gap_frames.to_string()),
            (
                "settings_source".into(),
                "otohane.yaml:marker_detection".into(),
            ),
            ("work_config_sha256".into(), snapshot.config().to_hex()),
        ]),
    )?;
    acquired(
        snapshot,
        audio,
        "marker-pcm",
        method,
        ObservationValue::Marker(MarkerPulses { pulses }),
    )
}

fn read_bound<T>(
    audio: &AudioIdentity,
    path: &Path,
    read: impl FnOnce(&mut AudioReader, usize) -> io::Result<T>,
) -> io::Result<T> {
    let channels = match audio.media().channels() {
        Channels::Mono => 1,
        Channels::Stereo => 2,
    };
    with_verified_audio(path, audio.sha256(), |reader| {
        let info = reader.info();
        if info.channels != channels as u32
            || info.sample_rate != audio.clock().rate().hz()
            || info.frames != audio.media().frames() as u64
        {
            return Err(invalid(
                "observation source geometry differs from the snapshot",
            ));
        }
        read(reader, channels)
    })
}

fn acquired(
    snapshot: &InputSnapshot,
    audio: &AudioIdentity,
    id: &str,
    method: MethodIdentity,
    payload: ObservationValue,
) -> io::Result<Observation> {
    Observation::new(
        ObservationInput {
            id: id.into(),
            snapshot_id: snapshot.identity(),
            subject: ObservationSubject {
                role: audio.role(),
                media_id: Some(audio.media().id().clone()),
                range: snapshot.bundle().extent(),
            },
            method: Some(method),
            origin: Some(ObservationOrigin::Live),
            state: ObservationState::Observed(payload),
            provenance: None,
        },
        snapshot,
    )
    .map_err(invalid)
}

fn method(name: &str, parameters: BTreeMap<String, String>) -> io::Result<MethodIdentity> {
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let parameters_hash = ContentHash::from(<[u8; 32]>::from(Sha256::digest(
        serde_json::to_vec(&parameters).map_err(invalid)?,
    )));
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::contract(name, "v1").map_err(invalid)?,
        runtime: VersionedContent::contract("native", &platform).map_err(invalid)?,
        parameters,
        parameters_hash,
        models: BTreeMap::new(),
        provider: "otohane-io".into(),
    })
    .map_err(invalid)
}
