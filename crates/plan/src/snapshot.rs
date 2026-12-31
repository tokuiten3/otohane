use crate::{
    bundle::{ChannelBundle, MediaAsset},
    decisions::{Id, SourceBinding},
    time::{Clock, Source},
    Error, Result,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; 32]);
impl serde::Serialize for ContentHash {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}
impl<'de> serde::Deserialize<'de> for ContentHash {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Self::parse_hex(&String::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
impl From<[u8; 32]> for ContentHash {
    fn from(digest: [u8; 32]) -> Self {
        Self(digest)
    }
}
impl From<Sha256> for ContentHash {
    fn from(hasher: Sha256) -> Self {
        Self(hasher.finalize().into())
    }
}
impl ContentHash {
    pub fn of(bytes: impl AsRef<[u8]>) -> Self {
        Self(Sha256::digest(bytes).into())
    }
    pub fn parse_hex(value: &str) -> Result<Self> {
        if value.len() != 64 {
            return Err(Error::Invalid("invalid SHA256"));
        }
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(value.as_bytes().as_chunks::<2>().0) {
            let high = char::from(pair[0])
                .to_digit(16)
                .ok_or(Error::Invalid("invalid SHA256"))?;
            let low = char::from(pair[1])
                .to_digit(16)
                .ok_or(Error::Invalid("invalid SHA256"))?;
            *byte = (high * 16 + low) as u8;
        }
        Ok(Self(bytes))
    }
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
    pub fn to_hex(self) -> String {
        use std::fmt::Write;
        let mut text = String::with_capacity(64);
        for byte in self.0 {
            write!(text, "{byte:02x}").expect("String write");
        }
        text
    }
}

pub(crate) fn id(value: String) -> Result<Id> {
    Id::parse(value).map_err(|_| Error::Invalid("invalid id"))
}
pub(crate) fn nonempty(value: &str) -> Result<()> {
    if value.trim().is_empty() {
        Err(Error::Invalid("empty metadata"))
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct VersionedContent {
    id: Id,
    #[serde(deserialize_with = "nonempty_version")]
    version: String,
    #[serde(rename = "sha256")]
    hash: ContentHash,
}
fn nonempty_version<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<String, D::Error> {
    let version = <String as serde::Deserialize>::deserialize(d)?;
    nonempty(&version).map_err(serde::de::Error::custom)?;
    Ok(version)
}
impl VersionedContent {
    pub fn new(name: String, version: String, hash: ContentHash) -> Result<Self> {
        nonempty(&version)?;
        Ok(Self {
            id: id(name)?,
            version,
            hash,
        })
    }
    /// Identity of a method whose behavior is named by its version, not by its source bytes.
    pub fn contract(name: &str, version: &str) -> Result<Self> {
        let hasher = Sha256::new()
            .chain_update(b"otohane.contract.v1\0")
            .chain_update((name.len() as u64).to_le_bytes())
            .chain_update(name)
            .chain_update(version);
        Self::new(name.into(), version.into(), hasher.into())
    }
    pub fn id(&self) -> &Id {
        &self.id
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn hash(&self) -> ContentHash {
        self.hash
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AudioRole {
    Edit,
    Delivery,
    Processed,
    Marker,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioIdentity {
    role: AudioRole,
    media: MediaAsset,
    sha256: ContentHash,
    clock: Clock<Source>,
}
impl AudioIdentity {
    pub fn new(
        role: AudioRole,
        media: MediaAsset,
        sha256: ContentHash,
        clock: Clock<Source>,
    ) -> Result<Self> {
        if clock.rate() != media.rate() {
            return Err(Error::ClockMismatch);
        }
        Ok(Self {
            role,
            media,
            sha256,
            clock,
        })
    }
    pub fn role(&self) -> AudioRole {
        self.role
    }
    pub fn media(&self) -> &MediaAsset {
        &self.media
    }
    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
    pub fn clock(&self) -> Clock<Source> {
        self.clock
    }
}

#[derive(Debug, Clone)]
pub struct InputSnapshotInput {
    pub identity: ContentHash,
    pub source: SourceBinding,
    pub bundle: ChannelBundle,
    pub audio: Vec<AudioIdentity>,
    pub config: ContentHash,
    pub script: ContentHash,
    pub profile: VersionedContent,
    pub se_labels: Option<ContentHash>,
    pub se_catalog: Option<ContentHash>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputSnapshot {
    identity: ContentHash,
    source: SourceBinding,
    bundle: ChannelBundle,
    audio: BTreeMap<AudioRole, AudioIdentity>,
    config: ContentHash,
    script: ContentHash,
    profile: VersionedContent,
    se_labels: Option<ContentHash>,
    se_catalog: Option<ContentHash>,
}
impl InputSnapshot {
    pub fn new(raw: InputSnapshotInput) -> Result<Self> {
        if raw.source.clock() != raw.bundle.clock()
            || raw.source.frame_count() != raw.bundle.frames()
        {
            return Err(Error::Synchronization);
        }
        if raw.source.source_id().as_str() != raw.bundle.edit().id().as_str() {
            return Err(Error::Invalid("source binding media mismatch"));
        }
        let mut audio = BTreeMap::new();
        let mut media = BTreeMap::new();
        for item in raw.audio {
            if item.clock != raw.bundle.clock() || item.media.frames() != raw.bundle.frames() {
                return Err(Error::Synchronization);
            }
            if let Some((asset, hash)) =
                media.insert(item.media.id().clone(), (item.media.clone(), item.sha256))
            {
                if asset != item.media || hash != item.sha256 {
                    return Err(Error::Invalid("conflicting media identity"));
                }
            }
            if audio.insert(item.role, item).is_some() {
                return Err(Error::DuplicateId);
            }
        }
        for (role, expected) in [
            (AudioRole::Edit, Some(raw.bundle.edit())),
            (AudioRole::Delivery, raw.bundle.delivery()),
            (
                AudioRole::Processed,
                raw.bundle.processed().map(|p| p.media()),
            ),
        ] {
            if audio.get(&role).map(|a| &a.media) != expected {
                return Err(Error::Invalid("audio roles do not match channel bundle"));
            }
        }
        if audio[&AudioRole::Edit].sha256 != raw.source.sha256() {
            return Err(Error::Invalid("source binding content mismatch"));
        }
        if let Some(marker) = audio.get(&AudioRole::Marker) {
            if audio.iter().any(|(role, item)| {
                *role != AudioRole::Marker && item.media.id() == marker.media.id()
            }) {
                return Err(Error::Invalid("marker aliases a voice media id"));
            }
        }
        Ok(Self {
            identity: raw.identity,
            source: raw.source,
            bundle: raw.bundle,
            audio,
            config: raw.config,
            script: raw.script,
            profile: raw.profile,
            se_labels: raw.se_labels,
            se_catalog: raw.se_catalog,
        })
    }
    pub fn identity(&self) -> ContentHash {
        self.identity
    }
    pub fn source_binding(&self) -> &SourceBinding {
        &self.source
    }
    pub fn bundle(&self) -> &ChannelBundle {
        &self.bundle
    }
    pub fn audio(&self, role: AudioRole) -> Option<&AudioIdentity> {
        self.audio.get(&role)
    }
    pub fn config(&self) -> ContentHash {
        self.config
    }
    pub fn script(&self) -> ContentHash {
        self.script
    }
    pub fn profile(&self) -> &VersionedContent {
        &self.profile
    }
    pub fn se_labels(&self) -> Option<ContentHash> {
        self.se_labels
    }
    pub fn se_catalog(&self) -> Option<ContentHash> {
        self.se_catalog
    }
}
