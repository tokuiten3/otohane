use super::SoundcraftError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WavReadback {
    pub filename: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bit_depth: u32,
    pub frame_count: i64,
    pub wav_sha256: String,
    pub pcm_sha256: String,
}

pub fn verify_soundcraft_wav(path: &Path, frame_count: i64) -> Result<WavReadback, String> {
    verify_soundcraft_wav_typed(path, frame_count).map_err(|e| e.to_string())
}
pub(super) fn verify_soundcraft_wav_typed(
    path: &Path,
    frame_count: i64,
) -> Result<WavReadback, SoundcraftError> {
    scan_soundcraft_wav(path, frame_count, |_| Ok(()))
}

pub(super) fn scan_soundcraft_wav(
    path: &Path,
    frame_count: i64,
    mut consume: impl FnMut(&[u8]) -> std::io::Result<()>,
) -> Result<WavReadback, SoundcraftError> {
    let mut file = std::fs::File::open(path).map_err(|e| SoundcraftError::io_path(e, path))?;
    let (fmt, (offset, size)) = otohane_audio::program::wav_readback::inspect_riff_wave(&mut file)
        .map_err(|e| e.message)?;
    let u16le = |i| u16::from_le_bytes([fmt[i], fmt[i + 1]]);
    let u32le = |i| u32::from_le_bytes([fmt[i], fmt[i + 1], fmt[i + 2], fmt[i + 3]]);
    if ![1, 0xfffe].contains(&u16le(0))
        || (u16le(2), u32le(4), u32le(8), u16le(12), u16le(14)) != (2, 48000, 288000, 6, 24)
    {
        return Err("WAV independent PCM format mismatch".into());
    }
    if u64::try_from(frame_count)
        .ok()
        .and_then(|n| n.checked_mul(6))
        != Some(size)
    {
        return Err("WAV PCM data length mismatch".into());
    }
    let info = otohane_audio::media::audio_io::sound_info(path).map_err(|e| e.detail)?;
    if (
        info.samplerate,
        info.channels,
        info.frames,
        info.subtype.as_str(),
    ) != (48000, 2, frame_count, "PCM_24")
    {
        return Err(format!(
            "SoundCraft WAV geometry/format mismatch: {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
        .into());
    }
    if u16le(0) == 0xfffe
        && (fmt.len() < 40
            || fmt[24..40] != [1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113])
    {
        return Err("unknown extended format".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(SoundcraftError::io)?;
    let mut whole = Sha256::new();
    let mut digest = Sha256::new();
    if std::io::copy(&mut (&mut file).take(offset), &mut whole).map_err(SoundcraftError::io)?
        != offset
    {
        return Err("WAV header truncated".into());
    }
    let mut buf = [0u8; 4096 * 6];
    let mut remaining = size;
    while remaining > 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])
            .map_err(SoundcraftError::io)?;
        whole.update(&buf[..n]);
        digest.update(&buf[..n]);
        consume(&buf[..n]).map_err(SoundcraftError::io)?;
        remaining -= n as u64;
    }
    std::io::copy(&mut file, &mut whole).map_err(SoundcraftError::io)?;
    Ok(WavReadback {
        filename: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        sample_rate: 48000,
        channels: 2,
        bit_depth: 24,
        frame_count,
        wav_sha256: format!("{:x}", whole.finalize()),
        pcm_sha256: format!("{:x}", digest.finalize()),
    })
}

pub fn verify_bus_sum(bus: &Path, stems: &[PathBuf]) -> Result<(), SoundcraftError> {
    use otohane_io::audio::AudioReader;
    let mut output = AudioReader::open(bus).map_err(SoundcraftError::io)?;
    let mut readers = stems
        .iter()
        .map(|path| AudioReader::open(path))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(SoundcraftError::io)?;
    if output.info().channels != 2
        || readers.iter().any(|r| {
            r.info().frames != output.info().frames
                || r.info().channels != 2
                || r.info().sample_rate != output.info().sample_rate
        })
    {
        return Err("bus sum geometry mismatch".into());
    }
    let mut frame = 0;
    let mut block = vec![0.; 8192];
    let mut stem = vec![0.; 8192];
    let mut sum = vec![0.; 8192];
    // Each independently quantized PCM24 input and output can round by half an LSB.
    let tolerance = (1 + readers.len()) as f64 / (2. * 8388608.) + f64::from(f32::EPSILON);
    loop {
        let n = output
            .read_frames(&mut block)
            .map_err(SoundcraftError::io)?;
        if n == 0 {
            break;
        }
        sum.fill(0.);
        for reader in &mut readers {
            if reader
                .read_frames(&mut stem[..2 * n])
                .map_err(SoundcraftError::io)?
                != n
            {
                return Err("short bus stem".into());
            }
            for (acc, sample) in sum.iter_mut().zip(&stem).take(2 * n) {
                *acc += sample;
            }
        }
        if let Some(i) = (0..2 * n).find(|&i| (sum[i] - block[i]).abs() > tolerance) {
            return Err(format!(
                "bus_sum_mismatch {} frame {} channel {}",
                bus.display(),
                frame + i / 2,
                i % 2
            )
            .into());
        }
        frame += n;
    }
    Ok(())
}

pub(super) fn restore_verified_wav<T>(
    cache: &crate::build_cache::BuildCache,
    hit: &crate::build_cache::CacheHit<T>,
    name: &str,
    output: &Path,
    frames: i64,
) -> Result<WavReadback, SoundcraftError> {
    let expected = hit
        .payloads
        .get(name)
        .ok_or("cached WAV has no payload identity")?;
    cache
        .restore_file(&hit.directory.join(name), output)
        .map_err(SoundcraftError::io)?;
    let verified = verify_soundcraft_wav_typed(output, frames).and_then(|wave| {
        if wave.wav_sha256 != expected.sha256 {
            return Err("restored WAV differs from cache payload identity".into());
        }
        Ok(wave)
    });
    if verified.is_err() {
        let _ = std::fs::remove_file(output);
    }
    verified
}
