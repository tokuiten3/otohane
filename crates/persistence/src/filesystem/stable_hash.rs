use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::SystemTime,
};

use super::source::hash_with_identity;
use crate::{file_identity, Error, FileIdentity, Result};

/// A file whose mtime or ctime is within `TIMESTAMP_TICK_NS` of the moment
/// hashing started is never remembered: on a filesystem with coarse
/// timestamps an in-place rewrite of the same size inside that tick would keep
/// the identity unchanged (the "racy clean" case known from Git's index).
#[derive(Default)]
pub struct StableHashCache {
    entries: Mutex<HashMap<PathBuf, (FileIdentity, String)>>,
}

/// Coarsest timestamp granularity the cache tolerates (FAT/exFAT, SMB).
const TIMESTAMP_TICK_NS: i128 = 2_000_000_000;

fn unix_ns(time: SystemTime) -> i128 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

fn settled_before(identity: &FileIdentity, hashing_started_ns: i128) -> bool {
    let newest = identity.mtime_ns.max(identity.ctime_ns);
    newest < hashing_started_ns - TIMESTAMP_TICK_NS
}

impl StableHashCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sha256(&self, path: impl AsRef<Path>) -> Result<String> {
        let path = path.as_ref();
        let hashing_started_ns = unix_ns(SystemTime::now());
        let baseline = super::lstat(path)?;
        if !baseline.is_file() {
            return Err(Error::persistence(format!(
                "hashing needs a regular non-symlink file: {}",
                path.display()
            )));
        }
        let identity = file_identity(&baseline);
        if let Some((cached, digest)) = self
            .entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(path).cloned())
        {
            if cached == identity {
                return Ok(digest);
            }
        }
        let (digest, opened) = hash_with_identity(path, None, crate::COPY_CHUNK_BYTES, None)?;
        if settled_before(&opened, hashing_started_ns) {
            if let Ok(mut entries) = self.entries.lock() {
                entries.insert(path.to_path_buf(), (opened, digest.sha256.clone()));
            }
        }
        Ok(digest.sha256)
    }
}

static HASHES: OnceLock<StableHashCache> = OnceLock::new();

pub fn sha256_stable_file(path: impl AsRef<Path>) -> Result<String> {
    HASHES.get_or_init(StableHashCache::new).sha256(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn stamped(mtime_ns: i128, ctime_ns: i128) -> FileIdentity {
        FileIdentity {
            device: 1,
            inode: 2,
            size_bytes: 3,
            mtime_ns,
            ctime_ns,
        }
    }

    #[test]
    fn only_stamps_older_than_one_coarse_tick_are_remembered() {
        let now = 100 * TIMESTAMP_TICK_NS;
        let old = now - TIMESTAMP_TICK_NS - 1;
        assert!(settled_before(&stamped(old, old), now));
        for recent in [now - TIMESTAMP_TICK_NS, now - 1, now, now + 1] {
            assert!(!settled_before(&stamped(recent, old), now));
            assert!(!settled_before(&stamped(old, recent), now));
        }
    }

    #[test]
    fn rewrites_and_replacements_are_rehashed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("media.wav");
        let cache = StableHashCache::new();
        fs::write(&path, b"first!").unwrap();
        let first = cache.sha256(&path).unwrap();
        assert!(!cache.entries.lock().unwrap().contains_key(&path));
        assert_eq!(cache.sha256(&path).unwrap(), first);
        fs::write(&path, b"second").unwrap();
        assert_ne!(cache.sha256(&path).unwrap(), first);
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"first!").unwrap();
        assert_eq!(cache.sha256(&path).unwrap(), first);
        assert_eq!(first.len(), 64);
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a symlink exists only to prove the cache rejects it"
    )]
    fn symlinks_and_directories_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let cache = StableHashCache::new();
        let target = root.path().join("media.wav");
        fs::write(&target, b"first").unwrap();
        let link = root.path().join("link.wav");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(cache.sha256(&link).is_err());
        assert!(cache.sha256(root.path()).is_err());
    }
}
