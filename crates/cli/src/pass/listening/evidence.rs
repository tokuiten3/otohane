use std::io;

use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};

use super::super::invalid;

pub(super) fn normalized_hash(value: &str) -> io::Result<String> {
    ContentHash::parse_hex(value)
        .map(ContentHash::to_hex)
        .map_err(|_| invalid("SHA-256 must be 64 hexadecimal characters"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrameRange {
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl FrameRange {
    pub(crate) fn new(start: u64, end: u64, total_frames: u64) -> io::Result<Self> {
        if start >= end {
            return Err(invalid("frame range must be a nonempty half-open interval"));
        }
        if end > total_frames {
            return Err(invalid("frame range ends after the audio"));
        }
        Ok(Self { start, end })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixIdentity {
    pub(crate) mix_sha256: String,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u32,
    pub(crate) frames: u64,
}

impl MixIdentity {
    pub(crate) fn new(
        mix_sha256: ContentHash,
        sample_rate: u32,
        channels: u32,
        frames: u64,
    ) -> Self {
        Self {
            mix_sha256: mix_sha256.to_hex(),
            sample_rate,
            channels,
            frames,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewSubject {
    pub(crate) mix: MixIdentity,
}

impl ReviewSubject {
    pub(crate) fn whole_mix(mix: MixIdentity) -> Self {
        Self { mix }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_rejects_invalid_values() {
        for invalid in [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "z".repeat(64),
            format!("{}g", "a".repeat(63)),
        ] {
            assert!(normalized_hash(&invalid).is_err(), "{invalid}");
        }
        let upper = "A".repeat(64);
        assert_eq!(normalized_hash(&upper).unwrap(), "a".repeat(64));
    }

    #[test]
    fn frame_range_validates_half_open_bounds() {
        for (start, end, total, ok) in [
            (0, 48_000, 48_000, true),
            (1, 2, 2, true),
            (100, 100, 48_000, false),
            (200, 100, 48_000, false),
            (0, 48_001, 48_000, false),
        ] {
            assert_eq!(FrameRange::new(start, end, total).is_ok(), ok);
        }
    }
}
