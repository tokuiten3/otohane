use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use otohane_io::{
    filesystem::{open_source, publish_file},
    snapshot::{hash_path, VerifiedSources},
};
use otohane_plan::{
    gain_plan::RetainedVoice, measurement::FiniteValue, observation::MethodIdentity,
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::voice_lanes::VoiceLane;

pub struct RetainedGainCache<'a> {
    pub root: &'a Path,
    pub editorial_binding: &'a BTreeMap<String, ContentHash>,
    pub publish: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Summary {
    key: String,
    pcm_sha256: String,
    integrated_lufs_bits: u64,
    sample_peak_dbfs_bits: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedSummary {
    summary: Summary,
    sha256: String,
}

#[derive(Debug, Clone)]
pub(super) struct Entry {
    key: String,
    path: PathBuf,
    publish: bool,
}

impl Entry {
    pub fn new(
        cache: &RetainedGainCache<'_>,
        track: &str,
        snapshot: ContentHash,
        ir: ContentHash,
        method: &MethodIdentity,
        lanes: &[VoiceLane<'_>],
    ) -> Option<Self> {
        let editorial = cache.editorial_binding.get(track)?;
        let mut digest = Sha256::new();
        digest.update(b"otohane.retained-gain-summary.v3\0");
        for hash in [snapshot, *editorial, ir, method.runtime.hash()] {
            digest.update(hash.as_bytes());
        }
        digest.update(otohane_foundation::product_code::current());
        for lane in lanes {
            digest.update([u8::from(lane.muted)]);
            digest.update(lane.role().as_bytes());
            digest.update(lane.audio.sha256().as_bytes());
            digest.update(lane.audio.media().id().as_str().as_bytes());
            digest.update(lane.audio.media().rate().hz().to_le_bytes());
            digest.update(lane.audio.media().frames().to_le_bytes());
        }
        let key = format!("{:x}", digest.finalize());
        Some(Self {
            path: cache.root.join(format!("{key}.json")),
            key,
            publish: cache.publish,
        })
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    pub(super) fn validate_sources<V: VerifiedSources + ?Sized>(
        &self,
        lanes: &[VoiceLane<'_>],
        verified: Option<&V>,
    ) -> io::Result<()> {
        for lane in lanes.iter().filter(|lane| !lane.muted) {
            let current = if let Some(registry) = verified {
                registry.verify(&lane.path, lane.audio.sha256())?;
                true
            } else {
                hash_path(&lane.path)? == lane.audio.sha256()
            };
            if !current {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "retained voice source hash differs from the snapshot",
                ));
            }
        }
        Ok(())
    }

    pub fn load_with_verified<V: VerifiedSources + ?Sized>(
        &self,
        lanes: &[VoiceLane<'_>],
        verified: Option<&V>,
    ) -> io::Result<Option<(ContentHash, RetainedVoice)>> {
        let Some((pcm, summary)) = self.read_summary() else {
            return Ok(None);
        };
        self.validate_sources(lanes, verified)?;
        Ok(Some((pcm, summary)))
    }

    fn read_summary(&self) -> Option<(ContentHash, RetainedVoice)> {
        let mut bytes = Vec::new();
        open_source(&self.path)
            .ok()?
            .take(4097)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 4096 {
            return None;
        }
        let stored: SealedSummary = serde_json::from_slice(&bytes).ok()?;
        let summary = stored.summary;
        if summary.key != self.key
            || crate::build_cache::sha256_json(&summary).ok()? != stored.sha256
        {
            return None;
        }
        Some((
            ContentHash::parse_hex(&summary.pcm_sha256).ok()?,
            RetainedVoice {
                integrated_lufs: FiniteValue::new(f64::from_bits(summary.integrated_lufs_bits))
                    .ok()?,
                sample_peak_dbfs: FiniteValue::new(f64::from_bits(summary.sample_peak_dbfs_bits))
                    .ok()?,
            },
        ))
    }

    pub fn save(&self, pcm: ContentHash, value: &RetainedVoice) {
        if !self.publish {
            return;
        }
        let summary = Summary {
            key: self.key.clone(),
            pcm_sha256: pcm.to_hex(),
            integrated_lufs_bits: value.integrated_lufs.value().to_bits(),
            sample_peak_dbfs_bits: value.sample_peak_dbfs.value().to_bits(),
        };
        let Ok(sha256) = crate::build_cache::sha256_json(&summary) else {
            return;
        };
        let Ok(bytes) = serde_json::to_vec(&SealedSummary { summary, sha256 }) else {
            return;
        };
        let Some(parent) = self.path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let write = |file: &mut fs::File| file.write_all(&bytes);
        if !self.path.exists() {
            let _ = publish_file(&self.path, write);
        } else if self.read_summary().is_none() {
            let _ = otohane_io::filesystem::replace_file(&self.path, parent, write);
        }
    }
}
