use crate::{digest::path_sha256, Error, Result};
use otohane_audio::media::audio_io::sound_info;
use otohane_dsp::numeric::pairwise_sum;
use otohane_foundation::digest::is_sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    time::Duration,
};

pub const PREPARATION_SCHEMA: &str = "otohane.asr-preparation.v2";
pub const FILTER_MONO: &str = "pan=mono|c0=c0,aresample=16000";
pub const FILTER_STEREO: &str = "pan=mono|c0=0.5*c0+0.5*c1,aresample=16000";
const RATE: usize = 16_000;
const MIN_SECONDS: usize = 12;
const MAX_SECONDS: usize = 24;
const RMS_WIN_MS: usize = 20;
const SMOOTH_MS: usize = 200;
const MIN_SAMPLES: usize = MIN_SECONDS * RATE;
const MAX_SAMPLES: usize = MAX_SECONDS * RATE;
const WIN: usize = RATE * RMS_WIN_MS / 1000;
const SMOOTH_FRAMES: usize = SMOOTH_MS / RMS_WIN_MS;
pub(crate) const PREPARED_PCM_FMT: [u8; 16] =
    [1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0];
const DEFAULT_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPolicy {
    pub min_s: f64,
    pub max_s: f64,
    pub rms_win_ms: u64,
    pub smooth_ms: u64,
}

pub const WINDOW_POLICY: WindowPolicy = WindowPolicy {
    min_s: MIN_SECONDS as f64,
    max_s: MAX_SECONDS as f64,
    rms_win_ms: RMS_WIN_MS as u64,
    smooth_ms: SMOOTH_MS as u64,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationPreparation {
    pub schema: String,
    pub source_frames: u64,
    pub source_sample_rate: u64,
    pub samples_16k: u64,
    pub prepared_pcm_sha256: String,
    pub ffmpeg_sha256: String,
    pub filter: String,
    pub windows_16k: Vec<(u64, u64)>,
    pub windows_source: Vec<(u64, u64)>,
    pub window_policy: WindowPolicy,
}

impl ObservationPreparation {
    pub(crate) fn matches_audio_prep(&self, prep: &Value) -> Result<bool> {
        Ok(prep["ffmpeg_sha256"] == self.ffmpeg_sha256
            && prep["filter"] == self.filter
            && prep["samples_16k"].as_u64() == Some(self.samples_16k)
            && prep["window_policy"] == serde_json::to_value(&self.window_policy)?
            && prep["prepared_pcm_sha256"] == self.prepared_pcm_sha256
            && prep["input16k_sha256"].as_str().is_some_and(is_sha256_hex))
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema != PREPARATION_SCHEMA
            || self.source_frames == 0
            || self.source_sample_rate == 0
            || self.samples_16k == 0
            || !is_sha256_hex(&self.prepared_pcm_sha256)
            || !is_sha256_hex(&self.ffmpeg_sha256)
            || self.window_policy != WINDOW_POLICY
            || (self.filter != FILTER_MONO && self.filter != FILTER_STEREO)
        {
            return Err(Error::value("invalid observation preparation"));
        }
        let windows_16k = &self.windows_16k;
        let windows_source = &self.windows_source;
        if windows_16k.is_empty() || windows_16k.len() != windows_source.len() {
            return Err(Error::value("preparation windows are incomplete"));
        }
        let mut previous_16k = 0u64;
        let mut previous_source = 0u64;
        let last = windows_16k.len() - 1;
        for (index, (&(start_16k, end_16k), &(start_source, end_source))) in
            windows_16k.iter().zip(windows_source).enumerate()
        {
            if start_16k != previous_16k
                || start_source != previous_source
                || start_16k >= end_16k
                || start_source >= end_source
            {
                return Err(Error::value("preparation windows are not contiguous"));
            }
            if index == last {
                if end_16k != self.samples_16k || end_source != self.source_frames {
                    return Err(Error::value("preparation windows do not cover the audio"));
                }
            } else {
                let left = end_16k
                    .checked_mul(self.source_sample_rate)
                    .ok_or_else(|| Error::value("window boundary overflow"))?;
                let right = end_source
                    .checked_mul(RATE as u64)
                    .ok_or_else(|| Error::value("window boundary overflow"))?;
                if left != right {
                    return Err(Error::value(
                        "internal window boundary is off the 16 kHz grid",
                    ));
                }
            }
            previous_16k = end_16k;
            previous_source = end_source;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationInput {
    pub blob_sha256: String,
    pub prepared_blob_sha256: String,
    pub preparation: ObservationPreparation,
}

impl ObservationInput {
    pub fn audio_prep(&self) -> Value {
        let prep = &self.preparation;
        serde_json::json!({
            "input16k_sha256":self.prepared_blob_sha256,
            "filter":prep.filter,
            "ffmpeg_sha256":prep.ffmpeg_sha256,
            "prepared_pcm_sha256":prep.prepared_pcm_sha256,
            "samples_16k":prep.samples_16k,
            "window_policy":prep.window_policy
        })
    }

    pub fn validate(&self) -> Result<()> {
        if !is_sha256_hex(&self.blob_sha256) || !is_sha256_hex(&self.prepared_blob_sha256) {
            return Err(Error::value("invalid observation input digests"));
        }
        self.preparation.validate()
    }
}

#[derive(Debug)]
pub struct PreparedObservationInput {
    _directory: tempfile::TempDir,
    pub wav_path: PathBuf,
    pub input: ObservationInput,
}

impl PreparedObservationInput {
    pub fn check_document(&self, document: &Value) -> Result<()> {
        let preparation: ObservationPreparation =
            serde_json::from_value(document["preparation"].clone())
                .map_err(|error| Error::value(format!("invalid recorded preparation: {error}")))?;
        if preparation != self.input.preparation {
            return Err(Error::value("document preparation differs from the input"));
        }
        if document["audio_prep"]["input16k_sha256"] != self.input.prepared_blob_sha256 {
            return Err(Error::value("document prepared WAV digest differs"));
        }
        Ok(())
    }
}

pub(crate) fn prepared_pcm_range<R: Read + Seek>(reader: &mut R) -> Result<(u64, u64)> {
    let wave = otohane_audio::program::wav_readback::inspect_riff_wave(reader)
        .map_err(|error| Error::runtime(error.to_string()))?;
    if !wave.fmt.starts_with(&PREPARED_PCM_FMT) || wave.data_bytes == 0 || wave.data_bytes % 2 != 0
    {
        return Err(Error::runtime("invalid prepared 16 kHz PCM WAV"));
    }
    Ok((wave.data_offset, wave.data_bytes))
}

pub fn prepare_observation_input(
    source: &Path,
    source_sha256: &str,
    sample_rate: u64,
    source_frames: u64,
    ffmpeg: &Path,
    work_root: &Path,
) -> Result<PreparedObservationInput> {
    prepare_with_timeout(
        source,
        source_sha256,
        sample_rate,
        source_frames,
        ffmpeg,
        work_root,
        DEFAULT_OBSERVATION_TIMEOUT,
    )
}

fn prepare_with_timeout(
    source: &Path,
    source_sha256: &str,
    sample_rate: u64,
    source_frames: u64,
    ffmpeg: &Path,
    work_root: &Path,
    timeout: Duration,
) -> Result<PreparedObservationInput> {
    if !is_sha256_hex(source_sha256) || path_sha256(source)? != source_sha256 {
        return Err(Error::runtime("source audio changed or digest mismatches"));
    }
    let info = sound_info(source).map_err(|e| Error::runtime(e.to_string()))?;
    if info.samplerate as u64 != sample_rate || info.frames as u64 != source_frames {
        return Err(Error::runtime("source audio geometry changed"));
    }
    let ffmpeg_sha256 = path_sha256(ffmpeg)?;
    std::fs::create_dir_all(work_root)?;
    let temp = tempfile::Builder::new()
        .prefix("perception-prep-")
        .tempdir_in(work_root)?;
    let wav = temp.path().join("input16k.wav");
    let filter = if info.channels == 1 {
        FILTER_MONO
    } else {
        FILTER_STEREO
    };
    let mut args: Vec<std::ffi::OsString> = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-protocol_whitelist",
        "file",
        "-i",
    ]
    .iter()
    .map(std::ffi::OsString::from)
    .collect();
    let mut file_input = std::ffi::OsString::from("file:");
    file_input.push(source);
    args.push(file_input);
    args.extend(
        [
            "-af",
            filter,
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
        ]
        .iter()
        .map(std::ffi::OsString::from),
    );
    args.push(wav.as_os_str().to_os_string());
    let spec = crate::stage::StageCommand {
        program: ffmpeg.as_os_str().to_os_string(),
        args,
        environment: crate::stage::media_environment(temp.path()),
        stdout: None,
    };
    crate::stage::run(
        "prepare",
        &spec,
        timeout,
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    let mut file = File::open(&wav)?;
    let (data_offset, data_size) = prepared_pcm_range(&mut file)?;
    let samples_16k = (data_size / 2) as usize;
    let readback = sound_info(&wav).map_err(|e| Error::runtime(e.to_string()))?;
    if readback.samplerate as usize != RATE
        || readback.channels as usize != 1
        || readback.frames as usize != samples_16k
    {
        return Err(Error::runtime("invalid prepared audio"));
    }
    let mut blob = Sha256::new();
    file.rewind()?;
    io::copy(&mut (&mut file).take(data_offset), &mut blob)?;
    let mut pcm = Sha256::new();
    let mut levels = Vec::new();
    let mut block = [0u8; 64 * WIN * 2];
    let mut remaining = samples_16k * 2;
    while remaining > 0 {
        let size = remaining.min(block.len());
        file.read_exact(&mut block[..size])?;
        let bytes = &block[..size];
        blob.update(bytes);
        pcm.update(bytes);
        if samples_16k > MAX_SAMPLES {
            for frame in bytes.as_chunks::<2>().0.as_chunks::<WIN>().0 {
                let samples = frame.map(|pair| f32::from(i16::from_le_bytes(pair)) / 32768.0);
                levels.push(frame_level(&samples));
            }
        }
        remaining -= size;
    }
    io::copy(&mut file, &mut blob)?;
    let prepared_blob_sha256 = format!("{:x}", blob.finalize());
    let prepared_pcm_sha256 = format!("{:x}", pcm.finalize());
    let windows_16k: Vec<(u64, u64)> = windows_from_levels(samples_16k, &levels)
        .into_iter()
        .map(|(start, end)| (start as u64, end as u64))
        .collect();
    let windows_source = windows_16k
        .iter()
        .map(|&(start, end)| {
            let map = |sample: u64| -> Result<u64> {
                let scaled = sample
                    .checked_mul(sample_rate)
                    .ok_or_else(|| Error::value("source frame overflow"))?;
                if scaled % RATE as u64 != 0 {
                    return Err(Error::value(
                        "source rate cannot represent 16 kHz window boundaries",
                    ));
                }
                Ok(scaled / RATE as u64)
            };
            let a = map(start)?;
            let b = if end == samples_16k as u64 {
                source_frames
            } else {
                map(end)?
            };
            if a >= b || b > source_frames {
                return Err(Error::value("window outside source"));
            }
            Ok((a, b))
        })
        .collect::<Result<Vec<_>>>()?;
    let preparation = ObservationPreparation {
        schema: PREPARATION_SCHEMA.into(),
        source_frames,
        source_sample_rate: sample_rate,
        samples_16k: samples_16k as u64,
        prepared_pcm_sha256,
        ffmpeg_sha256,
        filter: filter.into(),
        windows_16k,
        windows_source,
        window_policy: WINDOW_POLICY,
    };
    preparation.validate()?;
    Ok(PreparedObservationInput {
        _directory: temp,
        wav_path: wav,
        input: ObservationInput {
            blob_sha256: source_sha256.to_owned(),
            prepared_blob_sha256,
            preparation,
        },
    })
}

fn frame_level(samples: &[f32; WIN]) -> f64 {
    let squared = samples.map(|sample| sample * sample);
    let rms = (pairwise_sum(&squared) / WIN as f32).sqrt().max(1e-10f32);
    f64::from(20.0f32 * rms.log10())
}

fn windows_from_levels(n: usize, db: &[f64]) -> Vec<(usize, usize)> {
    let mut smooth = vec![0f64; db.len()];
    for (i, slot) in smooth.iter_mut().enumerate() {
        let first = i.saturating_sub(SMOOTH_FRAMES / 2);
        let end = (i + SMOOTH_FRAMES / 2).min(db.len());
        *slot = db[first..end]
            .iter()
            .map(|x| x * (1.0 / SMOOTH_FRAMES as f64))
            .sum();
    }
    let mut result = Vec::new();
    let mut start = 0;
    while start < n {
        if n - start <= MAX_SAMPLES {
            result.push((start, n));
            break;
        }
        let lo = (start + MIN_SAMPLES) / WIN;
        let hi = (start + MAX_SAMPLES) / WIN;
        let mut quiet = lo;
        for i in lo + 1..hi {
            if smooth[i] < smooth[quiet] {
                quiet = i;
            }
        }
        let end = quiet * WIN;
        result.push((start, end));
        start = end;
    }
    result
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    fn write_wav_s16(path: &Path, rate: u32, frames: &[i16]) {
        let mut bytes = Vec::new();
        let data = (frames.len() * 2) as u32;
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for sample in frames {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }
    #[test]
    fn preparation_timeout_never_returns_windows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let frames = 16_000usize;
        let source = root.join("source.wav");
        write_wav_s16(&source, 16_000, &vec![0i16; frames]);
        let pidfile = root.join("ffmpeg.pid");
        let ffmpeg = root.join("fake-ffmpeg");
        std::fs::write(
            &ffmpeg,
            format!(
                "#!/bin/sh\necho $$ > \"{}\"\nexec /bin/sleep 30\n",
                pidfile.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
        let work = root.join("work");
        let source_sha256 = path_sha256(&source).unwrap();
        let error = prepare_with_timeout(
            &source,
            &source_sha256,
            16_000,
            frames as u64,
            &ffmpeg,
            &work,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::StageTimeout);
        let ffmpeg_pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: kill takes only integers; signal 0 probes for existence and delivers nothing.
        assert_eq!(unsafe { libc::kill(ffmpeg_pid, 0) }, -1, "ffmpeg remains");
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert!(std::fs::read_dir(&work).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("perception-prep-")));
    }
    #[test]
    fn preparing_random_pcm_matches_frozen_numpy_windows_and_both_hashes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.wav");
        let n = 70 * RATE + 1;
        let mut state = 1u32;
        let samples: Vec<i16> = (0..n)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((state >> 16) as i32 - 32768) as i16
            })
            .collect();
        write_wav_s16(&source, RATE as u32, &samples);
        let mut bytes = std::fs::read(&source).unwrap();
        let pcm_digest = format!("{:x}", Sha256::digest(&bytes[44..]));
        bytes.extend_from_slice(b"JUNK\x03\x00\x00\x00abc\x00");
        let riff_size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(&source, &bytes).unwrap();
        let wav_digest = format!("{:x}", Sha256::digest(&bytes));
        let converter = dir.path().join("copy-wav");
        std::fs::write(
            &converter,
            "#!/bin/sh\nfor out do :; done\n[ \"$6\" = -protocol_whitelist ] && [ \"$7\" = file ] && [ \"$8\" = -i ] || exit 2\nexec cp \"${9#file:}\" \"$out\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&converter, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prepared = prepare_observation_input(
            &source,
            &wav_digest,
            RATE as u64,
            n as u64,
            &converter,
            dir.path(),
        )
        .unwrap();
        assert_eq!(prepared.input.prepared_blob_sha256, wav_digest);
        assert_eq!(prepared.input.preparation.prepared_pcm_sha256, pcm_digest);
        assert_eq!(
            prepared.input.preparation.windows_16k,
            [
                (0, 215680),
                (215680, 597120),
                (597120, 791040),
                (791040, n as u64)
            ]
        );
    }
    #[test]
    fn covers_audio_and_uses_first_equal_minimum() {
        assert_eq!(
            windows_from_levels(50 * RATE, &[-200.0; 50 * RATE / WIN]),
            vec![
                (0, 12 * RATE),
                (12 * RATE, 24 * RATE),
                (24 * RATE, 36 * RATE),
                (36 * RATE, 50 * RATE)
            ]
        );
    }
}
