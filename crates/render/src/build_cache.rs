use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::build_timing::{self, TimingStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    ReadWrite,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    VoiceRender,
    VoiceQc,
    IsolatedSe,
}

impl CacheKind {
    fn directory(self) -> &'static str {
        match self {
            Self::VoiceRender => "voice-render",
            Self::VoiceQc => "voice-qc",
            Self::IsolatedSe => "isolated-se",
        }
    }
}

static FORCE_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct BuildCache {
    root: PathBuf,
    mode: CacheMode,
}

#[derive(Debug, Clone, Default)]
pub struct RenderCacheContext {
    pub voice_input_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMissReason {
    Disabled,
    NotFound,
    SchemaMismatch,
    KeyMismatch,
    Corrupt,
    PayloadHashMismatch,
    Io,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PayloadIdentity {
    pub byte_len: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheManifest<T> {
    schema: String,
    key_sha256: String,
    producer_sha256: String,
    payloads: std::collections::BTreeMap<String, PayloadIdentity>,
    value: T,
}

#[derive(Debug)]
pub struct CacheHit<T> {
    pub directory: PathBuf,
    pub value: T,
    pub payloads: std::collections::BTreeMap<String, PayloadIdentity>,
}

pub fn sha256_json(value: &impl Serialize) -> io::Result<String> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cache payload is not a regular file: {}", path.display()),
        ));
    }
    let digest = otohane_persistence::stream_hash_regular_file(path, None, 1024 * 1024, None)
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok((digest.size_bytes, digest.sha256))
}

impl CacheMissReason {
    fn is_damaged_entry(self) -> bool {
        matches!(
            self,
            Self::Corrupt | Self::SchemaMismatch | Self::KeyMismatch | Self::PayloadHashMismatch
        )
    }
}

fn verify_entry<T: DeserializeOwned>(
    directory: &Path,
    key_sha256: &str,
    schema: &str,
    hash_payloads: bool,
) -> Result<CacheManifest<T>, CacheMissReason> {
    let bytes = match fs::read(directory.join("manifest.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(if directory.exists() {
                CacheMissReason::Corrupt
            } else {
                CacheMissReason::NotFound
            });
        }
        Err(_) => return Err(CacheMissReason::Io),
    };
    let manifest: CacheManifest<T> =
        serde_json::from_slice(&bytes).map_err(|_| CacheMissReason::Corrupt)?;
    if manifest.schema != schema {
        return Err(CacheMissReason::SchemaMismatch);
    }
    if manifest.key_sha256 != key_sha256 {
        return Err(CacheMissReason::KeyMismatch);
    }
    for (name, payload) in &manifest.payloads {
        let path = directory.join(name);
        if !hash_payloads {
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    if metadata.len() != payload.byte_len {
                        return Err(CacheMissReason::PayloadHashMismatch);
                    }
                }
                _ => return Err(CacheMissReason::Corrupt),
            }
            continue;
        }
        let (byte_len, sha256) = hash_file(&path).map_err(|_| CacheMissReason::Corrupt)?;
        build_timing::record_bytes(TimingStage::CacheRead, byte_len);
        if byte_len != payload.byte_len || sha256 != payload.sha256 {
            return Err(CacheMissReason::PayloadHashMismatch);
        }
    }
    Ok(manifest)
}

/// Readers already holding payload files keep their open descriptors;
/// a concurrent quarantine of the same entry makes the rename fail with
/// `NotFound`, which means the other process already did the work.
fn quarantine(directory: &Path) -> io::Result<()> {
    let parent = directory
        .parent()
        .ok_or_else(|| io::Error::other("cache key directory has no parent"))?;
    let trash = tempfile::Builder::new()
        .prefix(".otohane-cache-quarantine-")
        .tempdir_in(parent)?;
    match otohane_foundation::platform::rename(directory, trash.path().join("entry")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

impl BuildCache {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            mode: CacheMode::ReadWrite,
        }
    }

    pub fn disabled() -> Self {
        Self {
            root: PathBuf::new(),
            mode: CacheMode::Disabled,
        }
    }

    pub fn disable_for_process() {
        FORCE_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn from_env() -> Option<Self> {
        if FORCE_DISABLED.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if std::env::var_os("OTOHANE_BUILD_CACHE").is_some_and(|value| {
            value == "0" || value == "off" || value == "false" || value == "disabled"
        }) {
            return None;
        }
        if let Some(root) = std::env::var_os("OTOHANE_BUILD_CACHE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            return Some(Self::new(root.join("v1")));
        }
        let temp_root = otohane_foundation::tempspace::resolve_temp_root(None).ok()?;
        Some(Self::new(temp_root.join("build-cache").join("v1")))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn directory(&self, kind: CacheKind, key_sha256: &str) -> PathBuf {
        self.root.join(kind.directory()).join(key_sha256)
    }

    fn key_lock(
        &self,
        kind: CacheKind,
        key_sha256: &str,
    ) -> io::Result<otohane_persistence::ExclusiveLock> {
        let locks = self.root.join("locks").join(kind.directory());
        fs::create_dir_all(&locks)?;
        otohane_foundation::platform::private_mode(&locks, 0o700)?;
        otohane_persistence::exclusive_lock(locks.join(format!("{key_sha256}.lock")), true)
            .map_err(|error| io::Error::other(format!("cache lock failed: {error}")))
    }

    pub fn load<T: DeserializeOwned>(
        &self,
        kind: CacheKind,
        key_sha256: &str,
        schema: &str,
    ) -> Result<CacheHit<T>, CacheMissReason> {
        let loaded = build_timing::measure(TimingStage::CacheLookup, || {
            self.load_entry(kind, key_sha256, schema)
        });
        match &loaded {
            Ok(_) => build_timing::record_cache_hit(TimingStage::CacheLookup),
            Err(_) => build_timing::record_cache_miss(TimingStage::CacheLookup),
        }
        loaded
    }

    fn load_entry<T: DeserializeOwned>(
        &self,
        kind: CacheKind,
        key_sha256: &str,
        schema: &str,
    ) -> Result<CacheHit<T>, CacheMissReason> {
        if self.mode == CacheMode::Disabled {
            return Err(CacheMissReason::Disabled);
        }
        let directory = self.directory(kind, key_sha256);
        let _lock = if directory.exists() {
            Some(
                self.key_lock(kind, key_sha256)
                    .map_err(|_| CacheMissReason::Io)?,
            )
        } else {
            None
        };
        let verified = verify_entry::<T>(&directory, key_sha256, schema, true);
        if let Err(reason) = &verified {
            if reason.is_damaged_entry() {
                let _ = quarantine(&directory);
            }
        }
        let manifest = verified?;
        Ok(CacheHit {
            directory,
            value: manifest.value,
            payloads: manifest.payloads,
        })
    }

    pub fn store<T: Serialize>(
        &self,
        kind: CacheKind,
        key_sha256: &str,
        schema: &str,
        producer_sha256: &str,
        value: &T,
        files: &[(&str, &Path)],
    ) -> io::Result<()> {
        if self.mode == CacheMode::Disabled {
            return Ok(());
        }
        build_timing::measure(TimingStage::CacheWrite, || {
            self.store_entry(kind, key_sha256, schema, producer_sha256, value, files)
        })
    }

    fn store_entry<T: Serialize>(
        &self,
        kind: CacheKind,
        key_sha256: &str,
        schema: &str,
        producer_sha256: &str,
        value: &T,
        files: &[(&str, &Path)],
    ) -> io::Result<()> {
        let final_directory = self.directory(kind, key_sha256);
        let _lock = self.key_lock(kind, key_sha256)?;
        match verify_entry::<serde_json::Value>(&final_directory, key_sha256, schema, false) {
            Ok(_) => return Ok(()),
            Err(CacheMissReason::NotFound) if !final_directory.exists() => {}
            Err(_) => quarantine(&final_directory)?,
        }
        let parent = final_directory
            .parent()
            .ok_or_else(|| io::Error::other("cache key directory has no parent"))?;
        fs::create_dir_all(parent)?;
        otohane_foundation::platform::private_mode(parent, 0o700)?;
        let stage = tempfile::Builder::new()
            .prefix(".otohane-cache-entry-")
            .tempdir_in(parent)?;
        let mut payloads = std::collections::BTreeMap::new();
        for (name, source) in files {
            if name.contains('/') || name.contains('\\') || name.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cache payload name must be a plain file name",
                ));
            }
            let target = stage.path().join(name);
            clone_payload(source, &target)?;
            let (byte_len, sha256) = hash_file(&target)?;
            payloads.insert((*name).to_owned(), PayloadIdentity { byte_len, sha256 });
        }
        let manifest = CacheManifest {
            schema: schema.to_owned(),
            key_sha256: key_sha256.to_owned(),
            producer_sha256: producer_sha256.to_owned(),
            payloads,
            value,
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        fs::write(stage.path().join("manifest.json"), bytes)?;
        otohane_foundation::platform::private_mode(stage.path().join("manifest.json"), 0o600)?;
        match otohane_foundation::platform::rename(stage.path(), &final_directory) {
            Ok(()) => {
                let _ = stage.keep();
                Ok(())
            }
            Err(_) if final_directory.exists() => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub fn restore_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        let metadata = fs::symlink_metadata(source)?;
        if !metadata.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache payload is not a regular file",
            ));
        }
        clone_payload(source, destination)
    }
}

fn clone_payload(source: &Path, destination: &Path) -> io::Result<()> {
    otohane_foundation::clone_copy::clone_copy2(source, destination, true)?;
    otohane_foundation::platform::private_mode(destination, 0o600)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use CacheMissReason::*;
    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const KIND: CacheKind = CacheKind::VoiceRender;
    struct Fixture {
        _root: tempfile::TempDir,
        cache: BuildCache,
        source: PathBuf,
        entry: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let cache = BuildCache::new(root.path().join("cache"));
            let source = root.path().join("voice.wav");
            let entry = cache.directory(KIND, KEY);
            let fixture = Self {
                _root: root,
                cache,
                source,
                entry,
            };
            fs::write(&fixture.source, b"abcdef").unwrap();
            fixture.store(&fixture.cache, json!({"x":1}));
            fixture
        }
        fn store(&self, cache: &BuildCache, value: Value) {
            cache
                .store(
                    KIND,
                    KEY,
                    "test.v1",
                    "producer",
                    &value,
                    &[("voice.wav", &self.source)],
                )
                .unwrap();
        }
        fn load(&self) -> Result<CacheHit<Value>, CacheMissReason> {
            self.cache.load(KIND, KEY, "test.v1")
        }
        fn assert_hit(&self, value: Value, bytes: &[u8]) {
            let hit = self.load().unwrap();
            assert_eq!(hit.directory, self.entry);
            assert_eq!(hit.value, value);
            assert_eq!(fs::read(hit.directory.join("voice.wav")).unwrap(), bytes);
        }
    }
    #[test]
    fn verified_payloads_and_damaged_entries() {
        for (name, replacement, reason) in [
            ("voice.wav", Some(b"abcdeX".as_slice()), PayloadHashMismatch),
            ("voice.wav", Some(b"abc".as_slice()), PayloadHashMismatch),
            ("manifest.json", Some(b"{not json".as_slice()), Corrupt),
            ("voice.wav", None, Corrupt),
            ("manifest.json", None, Corrupt),
        ] {
            let f = Fixture::new();
            let path = f.entry.join(name);
            match replacement {
                Some(bytes) => fs::write(path, bytes),
                None => fs::remove_file(path),
            }
            .unwrap();
            assert_eq!(f.load().unwrap_err(), reason);
            fs::write(&f.source, b"repaired").unwrap();
            f.store(&f.cache, json!({"x":2}));
            f.assert_hit(json!({"x":2}), b"repaired");
            let siblings: Vec<_> = fs::read_dir(f.entry.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name != "locks")
                .collect();
            assert_eq!(siblings, [std::ffi::OsString::from(KEY)]);
        }
    }
    #[test]
    fn manifest_schema_and_key() {
        for (field, value, reason) in [
            ("schema", "test.v0", SchemaMismatch),
            ("key_sha256", "another key", KeyMismatch),
        ] {
            let f = Fixture::new();
            let path = f.entry.join("manifest.json");
            let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            manifest[field] = json!(value);
            fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
            assert_eq!(f.load().unwrap_err(), reason);
        }
    }
    #[test]
    fn published_and_disabled_entries() {
        let f = Fixture::new();
        f.assert_hit(json!({"x":1}), b"abcdef");
        let disabled = BuildCache::disabled();
        assert_eq!(
            disabled.load::<Value>(KIND, KEY, "test.v1").unwrap_err(),
            Disabled
        );
        f.store(&disabled, json!({"x":2}));
        fs::write(&f.source, b"replacement").unwrap();
        f.store(&f.cache, json!({"x":2}));
        f.assert_hit(json!({"x":1}), b"abcdef");
        fs::remove_file(f.entry.join("manifest.json")).unwrap();
        fs::write(&f.source, b"repaired").unwrap();
        f.store(&f.cache, json!({"x":3}));
        f.assert_hit(json!({"x":3}), b"repaired");
    }
    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a symlink exists only to prove the cache rejects it"
    )]
    fn symlinked_payload_is_rejected() {
        let f = Fixture::new();
        let payload = f.entry.join("voice.wav");
        fs::remove_file(&payload).unwrap();
        std::os::unix::fs::symlink(&f.source, &payload).unwrap();
        assert!(f
            .cache
            .restore_file(&payload, &f.source.with_extension("copy"))
            .is_err());
        assert_eq!(f.load().unwrap_err(), Corrupt);
    }
    #[test]
    fn concurrent_writers_publish_one_complete_entry() {
        let f = Fixture::new();
        fs::remove_dir_all(&f.entry).unwrap();
        assert_eq!(f.load().unwrap_err(), NotFound);
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for index in 0..8 {
                let (fixture, start) = (&f, &barrier);
                scope.spawn(move || {
                    start.wait();
                    fixture.store(&fixture.cache, json!({"writer":index}));
                });
            }
        });
        let hit = f.load().unwrap();
        assert!(hit.value["writer"].is_number());
        assert_eq!(
            fs::read(hit.directory.join("voice.wav")).unwrap(),
            b"abcdef"
        );
    }
}
