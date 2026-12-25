use super::source::{initial_source, open_verified_source, read_chunks, verify_stable_file};
use super::{lstat, parent, publish_staged, stage_dir, NamedEntry, PublicationPolicy};
use crate::{Error, FaultHook, Result};
use otohane_foundation::clone_copy::clone_file_to_new;
use sha2::{Digest, Sha256};
#[cfg(any(unix, test))]
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CopyStrategy {
    #[default]
    Auto,
    Copy,
    Clone,
}
impl std::str::FromStr for CopyStrategy {
    type Err = Error;
    fn from_str(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "copy" => Ok(Self::Copy),
            "clone" => Ok(Self::Clone),
            _ => Err(Error::value("strategy must be 'auto', 'copy', or 'clone'")),
        }
    }
}
impl TryFrom<&str> for CopyStrategy {
    type Error = Error;
    fn try_from(value: &str) -> Result<Self> {
        value.parse()
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum CopyMethod {
    Clone,
    Copy,
}
fn copy_and_publish(
    source: &Path,
    staged: &Path,
    dest: &NamedEntry<'_>,
    mode: u32,
    strategy: CopyStrategy,
    expected: Option<&CasIdentity<'_>>,
    hook: Option<&FaultHook<'_>>,
) -> Result<CopyMethod> {
    let staged_entry = NamedEntry::open(staged)?;
    let initial = initial_source(source, expected.map(|e| e.size))?;
    let (mut file, baseline) = open_verified_source(source, &initial, "cloning/copying")?;
    let cloned = if strategy == CopyStrategy::Copy {
        false
    } else {
        match clone_file_to_new(&file, staged, mode | 0o600) {
            Ok(()) => true,
            Err(error) => {
                verify_stable_file(source, &file, &baseline)?;
                if strategy == CopyStrategy::Clone {
                    return Err(error.into());
                }
                false
            }
        }
    };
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
    let chunk_size = expected.map_or(crate::COPY_CHUNK_BYTES, |e| e.chunk_size);
    let total = if cloned {
        if let Some(hash) = &mut hash {
            read_chunks(&mut target, Some(baseline.len()), chunk_size, |b| {
                hash.update(b);
                Ok(())
            })?
        } else {
            baseline.len()
        }
    } else {
        let result = read_chunks(&mut file, Some(baseline.len()), chunk_size, |b| {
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
            if total != expected.size
                || !hash.is_some_and(|h| format!("{:x}", h.finalize()) == expected.sha256)
            {
                return Err(Error::persistence(
                    "source bytes do not match the expected CAS identity",
                ));
            }
        }
        verify_stable_file(source, &file, &baseline)
    };
    publish_staged(&staged_entry, &target, dest, policy, hook, validate)?;
    Ok(if cloned {
        CopyMethod::Clone
    } else {
        CopyMethod::Copy
    })
}

struct CasIdentity<'a> {
    sha256: &'a str,
    size: u64,
    chunk_size: usize,
}
pub fn clone_or_copy_with_umask(
    source: &Path,
    dest: &Path,
    strategy: CopyStrategy,
    requested_mode: u32,
) -> Result<CopyMethod> {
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
    copy_and_publish(source, &staged, &entry, mode, strategy, None, None)
}
pub struct ExpectedFile<'a> {
    pub sha256: &'a str,
    pub size_bytes: u64,
}

pub fn create_immutable_file_from_path(
    path: impl AsRef<Path>,
    source: impl AsRef<Path>,
    expected: ExpectedFile<'_>,
    mode: u32,
    chunk_size: usize,
    hook: Option<&FaultHook<'_>>,
    strategy: CopyStrategy,
) -> Result<PathBuf> {
    let ExpectedFile { sha256, size_bytes } = expected;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::persistence(
            "expected_sha256 must be 64 lowercase hexadecimal characters",
        ));
    }
    if chunk_size == 0 {
        return Err(Error::value("chunk_size must be a positive integer"));
    }
    let p = path.as_ref();
    let entry = NamedEntry::open(p)?;
    entry.require_regular_or_missing()?;
    let dir = stage_dir(parent(p))?;
    let staged = dir.path().join("file");
    let expected = CasIdentity {
        sha256,
        size: size_bytes,
        chunk_size,
    };
    copy_and_publish(
        source.as_ref(),
        &staged,
        &entry,
        mode,
        strategy,
        Some(&expected),
        hook,
    )?;
    Ok(p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{create_immutable_file_from_path, CopyStrategy, ExpectedFile};
    use crate::{stream_hash_regular_file, Error, Result};
    use std::fs;

    #[test]
    fn changed_source_is_rejected() {
        for strategy in [CopyStrategy::Auto, CopyStrategy::Copy] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let aside = dir.path().join("aside");
            let dest = dir.path().join("dest");
            fs::write(&source, b"original").unwrap();
            let hash = stream_hash_regular_file(&source, None, 8, None)
                .unwrap()
                .sha256;
            let hook = |point: &str| -> Result<()> {
                if point == "after_file_fsync" {
                    fs::rename(&source, &aside)?;
                    fs::write(&source, b"replacement")?;
                }
                Ok(())
            };
            let err = create_immutable_file_from_path(
                &dest,
                &source,
                ExpectedFile {
                    sha256: &hash,
                    size_bytes: 8,
                },
                0o600,
                8,
                Some(&hook),
                strategy,
            )
            .unwrap_err();
            assert!(matches!(err, Error::SourceChanged { .. }));
            assert!(!dest.exists());
        }
    }
}
