use otohane_plan::snapshot::ContentHash;
use std::{fs, path::Path};

pub(crate) fn wave(path: &Path, rate: u32, channels: u16, frames: u32) -> ContentHash {
    wave_with_level(path, rate, channels, frames, |_| 1)
}

pub(crate) fn wave_with_level(
    path: &Path,
    rate: u32,
    channels: u16,
    frames: u32,
    level: impl Fn(u32) -> i16,
) -> ContentHash {
    wave_samples(path, rate, channels, frames, |frame, channel| {
        (frame as i16 % 23 - 11) * (3 + channel as i16) * level(frame)
    })
}

pub(crate) fn wave_samples(
    path: &Path,
    rate: u32,
    channels: u16,
    frames: u32,
    sample_at: impl Fn(u32, u16) -> i16,
) -> ContentHash {
    let mut wav =
        otohane_audio::output::wav::pcm16_wave_header(u64::from(frames), rate, channels).unwrap();
    for frame in 0..frames {
        for channel in 0..channels {
            let sample = sample_at(frame, channel);
            wav.extend(sample.to_le_bytes());
        }
    }
    fs::write(path, &wav).unwrap();
    ContentHash::of(&wav)
}
