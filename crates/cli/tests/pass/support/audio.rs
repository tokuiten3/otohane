use std::fs;
use std::path::Path;

pub(crate) const FRAMES: i64 = 384_000;
pub(crate) const RATE: u32 = 48_000;

fn one_khz(frame: i64) -> f64 {
    ((frame % 48) as f64 / 48.0 * std::f64::consts::TAU).sin()
}

pub(crate) fn write_wav(path: &Path, amplitude: f64, audible_head: i64) {
    write_wav_with_carrier(path, amplitude, audible_head, one_khz);
}

pub(crate) fn write_stepped_wav(path: &Path, audible_head: i64) {
    write_wav_with_carrier(path, 1.0, audible_head, |frame| {
        let level = match frame {
            144_000..146_400 => 24_000.0,
            47_040..48_960 | 335_040..336_960 => 800.0,
            _ => 20.0,
        };
        one_khz(frame) * level
    });
}

pub(crate) fn write_wav_with_carrier(
    path: &Path,
    amplitude: f64,
    audible_head: i64,
    carrier: impl Fn(i64) -> f64,
) {
    write_wav_samples(path, |frame| {
        if [(0..audible_head), (144_000..146_400), (335_040..FRAMES)]
            .iter()
            .any(|range| range.contains(&frame))
        {
            (carrier(frame) * amplitude) as i16
        } else {
            0
        }
    });
}

pub(crate) fn write_wav_samples(path: &Path, sample: impl Fn(i64) -> i16) {
    write_stereo_frames(path, FRAMES, sample);
}

pub(crate) fn write_continuous_wav(path: &Path) {
    write_wav_samples(path, |frame| {
        let seconds = frame as f64 / f64::from(RATE);
        let duration = FRAMES as f64 / f64::from(RATE);
        let edge = (seconds.min(duration - seconds) / 0.006).min(1.0);
        let phase = std::f64::consts::TAU * (400.0 * seconds + 143.0 * seconds.powi(2));
        let level = 0.25 + 0.75 * ((seconds - 1.5) / 0.05).clamp(0.0, 1.0);
        (phase.cos() * edge * level * 1_800.0) as i16
    });
}

pub(crate) fn write_stereo_frames(path: &Path, frames: i64, sample: impl FnMut(i64) -> i16) {
    write_frames(path, 2, frames, sample);
}

pub(crate) fn write_frames(
    path: &Path,
    channels: u16,
    frames: i64,
    mut sample: impl FnMut(i64) -> i16,
) {
    let bytes_per_frame = channels * 2;
    let data_size = frames as u32 * u32::from(bytes_per_frame);
    let mut wave = b"RIFF".to_vec();
    wave.extend((36 + data_size).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16u32.to_le_bytes());
    wave.extend(1u16.to_le_bytes());
    wave.extend(channels.to_le_bytes());
    wave.extend(RATE.to_le_bytes());
    wave.extend((RATE * u32::from(bytes_per_frame)).to_le_bytes());
    wave.extend(bytes_per_frame.to_le_bytes());
    wave.extend(16u16.to_le_bytes());
    wave.extend(b"data");
    wave.extend(data_size.to_le_bytes());
    for frame in 0..frames {
        let sample = sample(frame);
        for _ in 0..channels {
            wave.extend(sample.to_le_bytes());
        }
    }
    fs::write(path, wave).unwrap();
}

pub(crate) fn verified_pcm(path: &Path) -> otohane_io::audio::VerifiedPcm24 {
    let sha = otohane_io::snapshot::hash_path(path).unwrap();
    otohane_io::audio::read_verified_pcm24(path, sha).unwrap()
}

pub(crate) fn set_right_channel(path: &Path, right: impl Fn(usize, i16) -> i16) {
    let mut wave = fs::read(path).unwrap();
    for (index, stereo) in wave[44..].as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let left = i16::from_le_bytes([stereo[0], stereo[1]]);
        stereo[2..].copy_from_slice(&right(index, left).to_le_bytes());
    }
    fs::write(path, wave).unwrap();
}

pub(crate) fn sweep(frame: i64) -> f64 {
    let seconds = frame as f64 / f64::from(RATE);
    (std::f64::consts::TAU * (350.0 * seconds + 108.0 * seconds * seconds)).sin()
}
