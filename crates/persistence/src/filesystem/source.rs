use super::{lstat, ChunkHook};
use crate::{Error, FileDigest, FileIdentity, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    path::Path,
};

use super::{snapshot, Metadata};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
pub fn file_identity(m: &Metadata) -> FileIdentity {
    m.identity
}
#[cfg(unix)]
pub fn file_identity(m: &Metadata) -> FileIdentity {
    FileIdentity {
        device: m.dev(),
        inode: m.ino(),
        size_bytes: m.size(),
        mtime_ns: m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128,
        ctime_ns: m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128,
    }
}
fn inode_settled_on_open(
    initial: &FileIdentity,
    opened: &FileIdentity,
    after: &FileIdentity,
) -> bool {
    cfg!(unix)
        && after == opened
        && FileIdentity {
            inode: opened.inode,
            ..*initial
        } == *opened
}
fn source_changed(path: &Path, operation: &'static str) -> Error {
    Error::SourceChanged {
        path: path.to_path_buf(),
        operation,
    }
}
fn open_source_file(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        otohane_foundation::windows::open(OpenOptions::new().read(true), path)
    }
    #[cfg(unix)]
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}
pub fn open_source(path: &Path) -> Result<File> {
    let file = open_source_file(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::persistence("source is not a regular file"));
    }
    Ok(file)
}
fn source_metadata(path: &Path, operation: &'static str) -> Result<Metadata> {
    match lstat(path) {
        Err(Error::Io(e))
            if e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENOTDIR) =>
        {
            Err(source_changed(path, operation))
        }
        other => other,
    }
}
fn verify_source(
    path: &Path,
    file: &File,
    baseline: &Metadata,
    operation: &'static str,
) -> Result<()> {
    let current = source_metadata(path, operation)?;
    if !current.is_file()
        || file_identity(&current) != file_identity(baseline)
        || file_identity(&snapshot(file)?) != file_identity(baseline)
    {
        return Err(source_changed(path, operation));
    }
    Ok(())
}
pub fn verify_stable_file(path: &Path, file: &File, baseline: &Metadata) -> Result<()> {
    verify_source(path, file, baseline, "cloning/copying")
}
fn opened_baseline(
    path: &Path,
    file: &File,
    initial: &Metadata,
    operation: &'static str,
) -> Result<Metadata> {
    let opened = snapshot(file)?;
    if !initial.is_file() || !opened.is_file() {
        return Err(source_changed(path, operation));
    }
    let (before, now) = (file_identity(initial), file_identity(&opened));
    if before != now {
        let after = source_metadata(path, operation)?;
        if !after.is_file() || !inode_settled_on_open(&before, &now, &file_identity(&after)) {
            return Err(source_changed(path, operation));
        }
    }
    verify_source(path, file, &opened, operation)?;
    Ok(opened)
}
pub(super) fn open_verified_source(
    path: &Path,
    initial: &Metadata,
    operation: &'static str,
) -> Result<(File, Metadata)> {
    let file = match open_source_file(path) {
        Ok(f) => f,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                || matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) =>
        {
            return Err(source_changed(path, operation));
        }
        Err(e) => return Err(e.into()),
    };
    let baseline = opened_baseline(path, &file, initial, operation)?;
    Ok((file, baseline))
}
pub(super) fn read_chunks(
    file: &mut File,
    expected: Option<u64>,
    chunk_size: usize,
    mut chunk: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let mut total = 0u64;
    let mut buf = vec![0; chunk_size.min(crate::COPY_CHUNK_BYTES)];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| Error::persistence("source length exceeds u64"))?;
        if expected.is_some_and(|s| total > s) {
            return Err(Error::persistence(
                "source exceeds expected_size while copying",
            ));
        }
        chunk(&buf[..n])?;
    }
    Ok(total)
}
pub(super) fn initial_source(path: &Path, expected_size: Option<u64>) -> Result<Metadata> {
    let initial = lstat(path)?;
    if !initial.is_file() {
        return Err(Error::persistence(format!(
            "source must be a regular non-symlink file: {}",
            path.display()
        )));
    }
    if expected_size.is_some_and(|s| initial.len() != s) {
        return Err(Error::persistence(
            "source size does not match expected_size before copy",
        ));
    }
    Ok(initial)
}
pub fn stream_hash_regular_file(
    path: impl AsRef<Path>,
    expected_size: Option<u64>,
    chunk_size: usize,
    on_chunk: Option<&mut ChunkHook<'_>>,
) -> Result<FileDigest> {
    Ok(hash_with_identity(path.as_ref(), expected_size, chunk_size, on_chunk)?.0)
}

pub(super) fn hash_with_identity(
    path: &Path,
    expected_size: Option<u64>,
    chunk_size: usize,
    mut on_chunk: Option<&mut ChunkHook<'_>>,
) -> Result<(FileDigest, FileIdentity)> {
    if chunk_size == 0 {
        return Err(Error::value("chunk_size must be a positive integer"));
    }
    let initial = initial_source(path, expected_size)?;
    let (mut file, opened) = open_verified_source(path, &initial, "opening")?;
    let mut hash = Sha256::new();
    let total = read_chunks(&mut file, Some(opened.len()), chunk_size, |b| {
        hash.update(b);
        if let Some(cb) = on_chunk.as_deref_mut() {
            cb(b)?;
        }
        Ok(())
    })?;
    verify_source(path, &file, &opened, "copying")?;
    if total != opened.len() {
        return Err(Error::persistence(
            "source size does not match expected_size after copy",
        ));
    }
    Ok((
        FileDigest {
            sha256: format!("{:x}", hash.finalize()),
            size_bytes: total,
        },
        file_identity(&opened),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn open_accepts_only_smb_inode_renumbering() {
        let before = FileIdentity {
            device: 1,
            inode: 0x3f98_3f48_e0e4_3623,
            size_bytes: 159_929_716,
            mtime_ns: 10,
            ctime_ns: 20,
        };
        let opened = FileIdentity {
            inode: 0xa892_5abe_1e05_c7c4,
            ..before
        };
        assert_eq!(inode_settled_on_open(&before, &opened, &opened), cfg!(unix));
        assert!(!inode_settled_on_open(&before, &opened, &before));
        for changed in [
            FileIdentity {
                size_bytes: before.size_bytes + 1,
                ..opened
            },
            FileIdentity {
                mtime_ns: before.mtime_ns + 1,
                ..opened
            },
            FileIdentity {
                ctime_ns: before.ctime_ns + 1,
                ..opened
            },
            FileIdentity {
                device: before.device + 1,
                ..opened
            },
        ] {
            assert!(!inode_settled_on_open(&before, &changed, &changed));
        }
    }

    #[test]
    fn open_rejects_file_rewritten_after_lstat() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("source");
        fs::write(&p, b"abc").unwrap();
        let initial = lstat(&p).unwrap();
        fs::write(&p, b"abcdef").unwrap();
        let f = open_source(&p).unwrap();
        assert!(opened_baseline(&p, &f, &initial, "opening").is_err());
        assert!(opened_baseline(&p, &f, &lstat(&p).unwrap(), "opening").is_ok());
    }
}
