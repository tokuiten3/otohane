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
    let mut wave =
        otohane_audio::output::wav::pcm16_wave_header(frames as u64, RATE, channels).unwrap();
    for frame in 0..frames {
        let sample = sample(frame);
        for _ in 0..channels {
            wave.extend(sample.to_le_bytes());
        }
    }
    fs::write(path, wave).unwrap();
}

pub(crate) struct VerifiedPcm24 {
    pub info: otohane_io::audio::AudioInfo,
    pub samples: Vec<f64>,
}

pub(crate) fn verified_pcm(path: &Path) -> VerifiedPcm24 {
    verified_pcm_with_hash(path, otohane_io::snapshot::hash_path(path).unwrap())
}

pub(crate) fn verified_pcm_with_hash(
    path: &Path,
    sha: otohane_plan::snapshot::ContentHash,
) -> VerifiedPcm24 {
    let file = otohane_io::audio::Pcm24File::open(path, sha).unwrap();
    let samples = file.read(0..file.info.frames as usize).unwrap();
    VerifiedPcm24 {
        info: file.info,
        samples,
    }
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
