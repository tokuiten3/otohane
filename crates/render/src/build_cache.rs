use otohane_foundation::platform::has_no_link_component;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use crate::build_timing::{self, TimingStage};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheKey {
    kind: CacheKind,
    schema: &'static str,
    sha256: String,
}
impl CacheKey {
    pub fn new(
        kind: CacheKind,
        schema: &'static str,
        document: &impl Serialize,
    ) -> io::Result<Self> {
        Ok(Self {
            kind,
            schema,
            sha256: sha256_json(document)?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheKind {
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMissReason {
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

fn is_plain_name(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

#[cfg(target_os = "macos")]
fn expand_macos_system_prefix(path: &Path) -> PathBuf {
    for (alias, real) in [
        ("/var", "/private/var"),
        ("/tmp", "/private/tmp"),
        ("/etc", "/private/etc"),
    ] {
        let alias_path = Path::new(alias);
        if let Ok(rest) = path.strip_prefix(alias_path) {
            if fs::symlink_metadata(alias_path)
                .is_ok_and(|meta| otohane_foundation::platform::link(&meta))
            {
                let real_path = Path::new(real);
                return if rest.as_os_str().is_empty() {
                    real_path.to_path_buf()
                } else {
                    real_path.join(rest)
                };
            }
        }
    }
    path.to_path_buf()
}

fn normalize_cache_path(raw: &Path) -> io::Result<PathBuf> {
    if raw.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "build cache path must not be empty",
        ));
    }
    let expanded = otohane_foundation::tempspace::expand_current_user(raw)?;
    if !expanded.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "build cache path must be absolute",
        ));
    }
    #[cfg(target_os = "macos")]
    let expanded = expand_macos_system_prefix(&expanded);
    otohane_foundation::tempspace::normalize_directory_path(&expanded)
}

fn validate_cache_root_against_home(raw: &Path, home: &Path) -> io::Result<PathBuf> {
    let cache_root = normalize_cache_path(raw)?;
    let home = otohane_foundation::tempspace::expand_current_user(home)?;
    if !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OTOHANE_HOME must be absolute",
        ));
    }
    let resolved_home = otohane_foundation::tempspace::resolve_nonstrict(&home)?;
    otohane_foundation::tempspace::machine_temp::require_disjoint_machine_temp_roots(
        &resolved_home,
        &cache_root,
    )
    .map_err(|error| io::Error::new(io::ErrorKind::PermissionDenied, error.to_string()))?;
    Ok(cache_root)
}

fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cache payload is not a regular file: {}", path.display()),
        ));
    }
    let digest = otohane_persistence::hash_regular_file(path)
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

fn read_manifest_bytes(directory: &Path) -> Result<Vec<u8>, CacheMissReason> {
    if let Some(parent) = directory.parent() {
        if !has_no_link_component(parent) {
            return Err(CacheMissReason::Io);
        }
    }
    match fs::symlink_metadata(directory) {
        Ok(meta) if !otohane_foundation::platform::link(&meta) && meta.is_dir() => {}
        Ok(_) => return Err(CacheMissReason::Corrupt),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(CacheMissReason::NotFound);
        }
        Err(_) => return Err(CacheMissReason::Io),
    }
    let manifest_path = directory.join("manifest.json");
    let file = match otohane_persistence::open_source(&manifest_path) {
        Ok(file) => file,
        Err(otohane_persistence::Error::Io(error)) => {
            if error.kind() == io::ErrorKind::NotFound
                || fs::symlink_metadata(&manifest_path)
                    .is_ok_and(|meta| otohane_foundation::platform::link(&meta))
            {
                return Err(CacheMissReason::Corrupt);
            }
            #[cfg(unix)]
            if matches!(
                error.raw_os_error(),
                Some(libc::ELOOP) | Some(libc::ENOTDIR)
            ) {
                return Err(CacheMissReason::Corrupt);
            }
            return Err(CacheMissReason::Io);
        }
        Err(otohane_persistence::Error::Persistence(_)) => return Err(CacheMissReason::Corrupt),
        Err(_) => return Err(CacheMissReason::Io),
    };
    let size = file.metadata().map_err(|_| CacheMissReason::Io)?.len();
    if size > MAX_MANIFEST_BYTES {
        return Err(CacheMissReason::Corrupt);
    }
    let mut bytes = Vec::new();
    file.take(size + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CacheMissReason::Io)?;
    if bytes.len() as u64 != size {
        return Err(CacheMissReason::Corrupt);
    }
    Ok(bytes)
}

fn verify_entry<T: DeserializeOwned>(
    directory: &Path,
    key_sha256: &str,
    schema: &str,
    hash_payloads: bool,
) -> Result<CacheManifest<T>, CacheMissReason> {
    let bytes = read_manifest_bytes(directory)?;
    let manifest: CacheManifest<T> =
        serde_json::from_slice(&bytes).map_err(|_| CacheMissReason::Corrupt)?;
    if manifest.schema != schema {
        return Err(CacheMissReason::SchemaMismatch);
    }
    if manifest.key_sha256 != key_sha256 {
        return Err(CacheMissReason::KeyMismatch);
    }
    for (name, payload) in &manifest.payloads {
        if !is_plain_name(name) {
            return Err(CacheMissReason::Corrupt);
        }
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

fn quarantine(directory: &Path) -> io::Result<()> {
    let parent = directory
        .parent()
        .ok_or_else(|| io::Error::other("cache key directory has no parent"))?;
    if !has_no_link_component(parent) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe cache parent directory",
        ));
    }
    let trash = tempfile::Builder::new()
        .prefix(".otohane-cache-quarantine-")
        .tempdir_in(parent)?;
    match otohane_foundation::platform::rename(directory, trash.path().join("entry")) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn private_cache_dir(path: &Path, reason: &'static str) -> io::Result<()> {
    let check = || {
        if !has_no_link_component(path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        Ok(())
    };
    check()?;
    otohane_foundation::platform::create_private_dir_all(path)?;
    check()?;
    otohane_foundation::platform::private_mode(path, 0o700)
}
impl BuildCache {
    fn open(root: PathBuf) -> io::Result<Self> {
        Ok(Self {
            root: normalize_cache_path(&root)?,
        })
    }

    pub fn disable_for_process() {
        FORCE_DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn from_env() -> Option<Self> {
        if FORCE_DISABLED.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        if std::env::var_os("OTOHANE_BUILD_CACHE").is_some_and(|value| {
            value == "0" || value == "off" || value == "false" || value == "disabled"
        }) {
            return None;
        }
        let home = otohane_foundation::config::machine_home().ok()?;
        if let Some(root) = std::env::var_os("OTOHANE_BUILD_CACHE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            return match validate_cache_root_against_home(&root, &home) {
                Ok(validated) => Self::open(validated.join("v1")).ok(),
                Err(error) => {
                    static WARNED: std::sync::Once = std::sync::Once::new();
                    WARNED.call_once(|| {
                        eprintln!(
                            "OTOHANE_BUILD_CACHE_DIR を使えないため、ビルドキャッシュを無効にします: {}: {error}",
                            root.display()
                        );
                    });
                    None
                }
            };
        }
        let temp_root = otohane_foundation::tempspace::resolve_temp_root().ok()?;
        let validated =
            validate_cache_root_against_home(&temp_root.join("build-cache"), &home).ok()?;
        Self::open(validated.join("v1")).ok()
    }

    fn directory(&self, key: &CacheKey) -> PathBuf {
        self.root.join(key.kind.directory()).join(&key.sha256)
    }

    fn key_lock(&self, key: &CacheKey) -> io::Result<otohane_persistence::AcquiredLock> {
        let locks = self.root.join("locks").join(key.kind.directory());
        private_cache_dir(&locks, "unsafe cache lock directory")?;
        otohane_persistence::lock_exclusive(locks.join(format!("{}.lock", key.sha256)))
            .map_err(|error| io::Error::other(format!("cache lock failed: {error}")))
    }

    pub(crate) fn load<T: DeserializeOwned>(
        &self,
        key: &CacheKey,
    ) -> Result<CacheHit<T>, CacheMissReason> {
        let loaded = build_timing::measure(TimingStage::CacheLookup, || self.load_entry(key));
        match &loaded {
            Ok(_) => build_timing::record_cache_hit(TimingStage::CacheLookup),
            Err(_) => build_timing::record_cache_miss(TimingStage::CacheLookup),
        }
        loaded
    }

    fn load_entry<T: DeserializeOwned>(
        &self,
        key: &CacheKey,
    ) -> Result<CacheHit<T>, CacheMissReason> {
        if !has_no_link_component(&self.root) {
            return Err(CacheMissReason::Io);
        }
        let directory = self.directory(key);
        let _lock = if directory.symlink_metadata().is_ok() {
            Some(self.key_lock(key).map_err(|_| CacheMissReason::Io)?)
        } else {
            None
        };
        let verified = verify_entry::<T>(&directory, &key.sha256, key.schema, true);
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

    pub(crate) fn store<T: Serialize>(
        &self,
        key: &CacheKey,
        producer_sha256: &str,
        value: &T,
        files: &[(&str, &Path)],
    ) -> io::Result<()> {
        build_timing::measure(TimingStage::CacheWrite, || {
            self.store_entry(key, producer_sha256, value, files)
        })
    }

    fn store_entry<T: Serialize>(
        &self,
        key: &CacheKey,
        producer_sha256: &str,
        value: &T,
        files: &[(&str, &Path)],
    ) -> io::Result<()> {
        if !has_no_link_component(&self.root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe build cache root",
            ));
        }
        let final_directory = self.directory(key);
        let _lock = self.key_lock(key)?;
        match verify_entry::<serde_json::Value>(&final_directory, &key.sha256, key.schema, false) {
            Ok(_) => return Ok(()),
            Err(CacheMissReason::NotFound) if final_directory.symlink_metadata().is_err() => {}
            Err(_) => quarantine(&final_directory)?,
        }
        let parent = final_directory
            .parent()
            .ok_or_else(|| io::Error::other("cache key directory has no parent"))?;
        private_cache_dir(parent, "unsafe cache parent directory")?;
        let stage = tempfile::Builder::new()
            .prefix(".otohane-cache-entry-")
            .tempdir_in(parent)?;
        let mut payloads = std::collections::BTreeMap::new();
        for (name, source) in files {
            if !is_plain_name(name) {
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
            schema: key.schema.to_owned(),
            key_sha256: key.sha256.clone(),
            producer_sha256: producer_sha256.to_owned(),
            payloads,
            value,
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
        otohane_persistence::create_immutable_bytes(stage.path().join("manifest.json"), &bytes)?;
        match otohane_foundation::platform::rename(stage.path(), &final_directory) {
            Ok(()) => {
                let _ = stage.keep();
                Ok(())
            }
            Err(_) if final_directory.symlink_metadata().is_ok() => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn restore_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        if !has_no_link_component(source) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe cache payload path",
            ));
        }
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
    otohane_foundation::clone_copy::clone_copy2(source, destination)?;
    otohane_foundation::platform::private_mode(destination, 0o600)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use CacheMissReason::*;
    fn key() -> CacheKey {
        CacheKey::new(KIND, "test.v1", &json!({"key":"fixture"})).unwrap()
    }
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
            let cache = BuildCache::open(root.path().join("cache")).unwrap();
            let source = root.path().join("voice.wav");
            let entry = cache.directory(&key());
            let fixture = Self {
                _root: root,
                cache,
                source,
                entry,
            };
            fs::write(&fixture.source, b"abcdef").unwrap();
            fixture.store(json!({"x":1}));
            fixture
        }
        fn store(&self, value: Value) {
            self.cache
                .store(&key(), "producer", &value, &[("voice.wav", &self.source)])
                .unwrap();
        }
        fn load(&self) -> Result<CacheHit<Value>, CacheMissReason> {
            self.cache.load(&key())
        }
        fn assert_hit(&self, value: Value, bytes: &[u8]) {
            let hit = self.load().unwrap();
            assert_eq!(hit.directory, self.entry);
            assert_eq!(hit.value, value);
            assert_eq!(fs::read(hit.directory.join("voice.wav")).unwrap(), bytes);
        }
    }
    #[test]
    fn key_document_hash_is_stable() {
        assert_eq!(
            sha256_json(&json!({"key":"fixture"})).unwrap(),
            "3c285d3e62799b87501033554c47ff08140b5e2c7b2e66a047d39a881e3a404b"
        );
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
            f.store(json!({"x":2}));
            f.assert_hit(json!({"x":2}), b"repaired");
            let siblings: Vec<_> = fs::read_dir(f.entry.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name != "locks")
                .collect();
            assert_eq!(siblings, [std::ffi::OsString::from(key().sha256)]);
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
    fn published_entries_are_reused_until_damaged() {
        let f = Fixture::new();
        f.assert_hit(json!({"x":1}), b"abcdef");
        fs::write(&f.source, b"replacement").unwrap();
        f.store(json!({"x":2}));
        f.assert_hit(json!({"x":1}), b"abcdef");
        fs::remove_file(f.entry.join("manifest.json")).unwrap();
        fs::write(&f.source, b"repaired").unwrap();
        f.store(json!({"x":3}));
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
    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "symlinks exist only to prove manifest and root validation reject them"
    )]
    fn symlinked_manifest_and_unsafe_cache_roots_are_rejected() {
        let f = Fixture::new();
        let manifest_path = f.entry.join("manifest.json");
        let external_manifest = f._root.path().join("external-manifest.json");
        fs::write(&external_manifest, fs::read(&manifest_path).unwrap()).unwrap();
        fs::remove_file(&manifest_path).unwrap();
        std::os::unix::fs::symlink(&external_manifest, &manifest_path).unwrap();
        assert_eq!(f.load().unwrap_err(), Corrupt);

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home/.otohane");
        fs::create_dir_all(&home).unwrap();
        let target = dir.path().join("target");
        fs::create_dir_all(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(validate_cache_root_against_home(Path::new("relative/cache"), &home).is_err());
        assert!(validate_cache_root_against_home(&link, &home).is_err());
        assert!(validate_cache_root_against_home(&link.join("nested"), &home).is_err());
        assert!(validate_cache_root_against_home(&home, &home).is_err());
        assert!(validate_cache_root_against_home(&home.join("cache"), &home).is_err());
        assert!(validate_cache_root_against_home(dir.path(), &home).is_err());
        assert!(validate_cache_root_against_home(&dir.path().join("cache"), &home).is_ok());
    }
    #[test]
    fn traversal_payload_name_in_manifest_is_rejected() {
        let f = Fixture::new();
        let path = f.entry.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        manifest["payloads"] = json!({"../voice.wav": {"byte_len": 6, "sha256": "0".repeat(64)}});
        fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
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
                    fixture.store(json!({"writer":index}));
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
