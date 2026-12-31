use super::source::{initial_source, open_verified_source, read_chunks, verify_stable_file};
use super::{lstat, parent, publish_staged, stage_dir, FaultHook, NamedEntry, PublicationPolicy};
use crate::{Error, FileDigest, Result};
use otohane_foundation::clone_copy::clone_file_to_new;
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
};

fn copy_and_publish(
    source: &Path,
    staged: &Path,
    dest: &NamedEntry<'_>,
    mode: u32,
    expected: Option<&FileDigest>,
    clone: impl FnOnce(&File, &Path, u32) -> io::Result<()>,
    hook: Option<&FaultHook<'_>>,
) -> Result<()> {
    let staged_entry = NamedEntry::open(staged)?;
    let initial = initial_source(source)?;
    if expected.is_some_and(|e| initial.len() != e.size_bytes) {
        return Err(Error::persistence(
            "source size does not match expected_size before copy",
        ));
    }
    let (mut file, baseline) = open_verified_source(source, &initial, "cloning/copying")?;
    let cloned = clone(&file, staged, mode | 0o600).is_ok();
    if !cloned {
        verify_stable_file(source, &file, &baseline)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW).mode(mode | 0o600);
    if cloned {
        #[cfg(unix)]
        fs::set_permissions(staged, fs::Permissions::from_mode(mode | 0o600))?;
    } else {
        options.create_new(true);
    }
    let mut target = options.open(staged)?;
    let mut hash = expected.map(|_| Sha256::new());
    let total = if cloned {
        if let Some(hash) = &mut hash {
            read_chunks(&mut target, baseline.len(), |b| {
                hash.update(b);
                Ok(())
            })?
        } else {
            baseline.len()
        }
    } else {
        let result = read_chunks(&mut file, baseline.len(), |b| {
            if let Some(hash) = &mut hash {
                hash.update(b);
            }
            target.write_all(b)?;
            Ok(())
        });
        verify_stable_file(source, &file, &baseline)?;
        result?
    };
    verify_stable_file(source, &file, &baseline)?;
    let m = lstat(staged)?;
    if !m.is_file()
        || m.len() != baseline.len()
        || otohane_foundation::platform::file_id(&target)?
            == otohane_foundation::platform::file_id(&file)?
    {
        return Err(Error::persistence(
            "clone/copy must produce an independent regular file",
        ));
    }
    #[cfg(unix)]
    target.set_permissions(fs::Permissions::from_mode(mode))?;
    let policy = if expected.is_some() {
        PublicationPolicy::Immutable
    } else {
        PublicationPolicy::Exclusive
    };
    let validate = || {
        if let Some(expected) = expected {
            if total != expected.size_bytes
                || !hash.is_some_and(|h| format!("{:x}", h.finalize()) == expected.sha256)
            {
                return Err(Error::persistence(
                    "source bytes do not match the expected CAS identity",
                ));
            }
        }
        verify_stable_file(source, &file, &baseline)
    };
    publish_staged(&staged_entry, &target, dest, policy, hook, validate)
}

pub fn clone_or_copy_with_umask(source: &Path, dest: &Path, requested_mode: u32) -> Result<()> {
    let entry = NamedEntry::open(dest)?;
    let dir = stage_dir(parent(dest))?;
    let staged = dir.path().join("file");
    #[cfg(windows)]
    let mode = requested_mode;
    #[cfg(unix)]
    let mode = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(requested_mode)
        .open(&staged)?
        .metadata()?
        .permissions()
        .mode()
        & 0o777;
    #[cfg(unix)]
    fs::remove_file(&staged)?;
    copy_and_publish(source, &staged, &entry, mode, None, clone_file_to_new, None)
}

pub fn create_immutable_file_from_path(
    path: &Path,
    source: &Path,
    expected: &FileDigest,
    mode: u32,
) -> Result<()> {
    let entry = NamedEntry::open(path)?;
    entry.require_regular_or_missing()?;
    let dir = stage_dir(parent(path))?;
    let staged = dir.path().join("file");
    copy_and_publish(
        source,
        &staged,
        &entry,
        mode,
        Some(expected),
        clone_file_to_new,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn copy(
        source: &Path,
        dest: &Path,
        mode: u32,
        expected: Option<&FileDigest>,
        clone: impl FnOnce(&File, &Path, u32) -> io::Result<()>,
        hook: Option<&FaultHook<'_>>,
    ) -> Result<()> {
        let entry = NamedEntry::open(dest)?;
        let dir = stage_dir(parent(dest))?;
        let staged = dir.path().join("file");
        copy_and_publish(source, &staged, &entry, mode, expected, clone, hook)
    }

    fn cannot_clone(_: &File, _: &Path, _: u32) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn digest(bytes: &[u8]) -> FileDigest {
        FileDigest {
            sha256: format!("{:x}", Sha256::digest(bytes)),
            size_bytes: bytes.len() as u64,
        }
    }

    #[test]
    fn changed_source_is_rejected() {
        for clone in [clone_file_to_new, cannot_clone] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let aside = dir.path().join("aside");
            let dest = dir.path().join("dest");
            fs::write(&source, b"original").unwrap();
            let hook = |point: &str| -> Result<()> {
                if point == "after_file_fsync" {
                    fs::rename(&source, &aside)?;
                    fs::write(&source, b"replacement")?;
                }
                Ok(())
            };
            let expected = digest(b"original");
            let err = copy(&source, &dest, 0o600, Some(&expected), clone, Some(&hook)).unwrap_err();
            assert!(matches!(err, Error::SourceChanged { .. }));
            assert!(!dest.exists());
        }
    }

    #[test]
    fn copies_without_clone_support_match_the_source() {
        for size in [0, 1, 257, 1024 * 1024 + 17] {
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let right = digest(&bytes);
            let wrong = FileDigest {
                sha256: "0".repeat(64),
                ..right.clone()
            };
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let dest = dir.path().join("dest");
            fs::write(&source, &bytes).unwrap();
            let err = copy(&source, &dest, 0o755, Some(&wrong), cannot_clone, None).unwrap_err();
            assert_eq!(
                err.to_string(),
                "source bytes do not match the expected CAS identity"
            );
            assert!(!dest.exists());
            for expected in [None, Some(&right)] {
                copy(&source, &dest, 0o755, expected, cannot_clone, None).unwrap();
                assert_eq!(fs::read(&dest).unwrap(), bytes);
                #[cfg(unix)]
                assert_eq!(
                    fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
                    0o755
                );
                assert!(copy(&source, &dest, 0o755, expected, cannot_clone, None).is_err());
                fs::write(&dest, b"independent").unwrap();
                assert_eq!(fs::read(&source).unwrap(), bytes);
                fs::remove_file(&dest).unwrap();
            }
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }
}
