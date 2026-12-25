use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
pub(crate) fn hash(bytes: &[u8]) -> ContentHash {
    ContentHash::parse_hex(&format!("{:x}", Sha256::digest(bytes))).unwrap()
}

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
    let block = channels * 2;
    let size = frames * u32::from(block);
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(channels.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * u32::from(block)).to_le_bytes());
    wav.extend(block.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(size.to_le_bytes());
    for frame in 0..frames {
        for channel in 0..channels {
            let sample = sample_at(frame, channel);
            wav.extend(sample.to_le_bytes());
        }
    }
    fs::write(path, &wav).unwrap();
    hash(&wav)
}
