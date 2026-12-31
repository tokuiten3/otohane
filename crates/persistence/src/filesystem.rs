use crate::{Error, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
};

mod copy;
#[cfg(unix)]
use std::{
    ffi::CString,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
};
#[cfg_attr(windows, path = "filesystem/entry_windows.rs")]
mod entry;
#[cfg(windows)]
pub use entry::Metadata;
#[cfg(unix)]
pub use std::fs::Metadata;
pub fn snapshot(file: &File) -> io::Result<Metadata> {
    #[cfg(unix)]
    {
        file.metadata()
    }
    #[cfg(windows)]
    {
        entry::snapshot(file)
    }
}
pub fn path_snapshot(path: &Path) -> io::Result<Metadata> {
    #[cfg(unix)]
    {
        fs::symlink_metadata(path)
    }
    #[cfg(windows)]
    {
        snapshot(&otohane_foundation::windows::open_entry(path)?)
    }
}
mod source;
mod stable_hash;

pub use copy::{clone_or_copy_with_umask, create_immutable_file_from_path};
use entry::NamedEntry;
pub use source::{file_identity, hash_regular_file, open_source, verify_stable_file};
pub use stable_hash::sha256_stable_file;

pub(crate) fn validate_path(path: &Path, message: &'static str) -> Result<()> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(Error::value(message));
    }
    Ok(())
}

fn lstat(path: &Path) -> Result<Metadata> {
    validate_path(path, "lstat: embedded null character in path")?;
    Ok(path_snapshot(path)?)
}

type FaultHook<'a> = dyn Fn(&str) -> Result<()> + 'a;

#[cfg(windows)]
fn sync(file: &File) -> io::Result<()> {
    file.sync_all()
}
#[cfg(unix)]
fn sync(file: &File) -> io::Result<()> {
    loop {
        // SAFETY: the fd belongs to `file`, which is borrowed for the whole call and so stays open.
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
#[cfg(windows)]
fn unsupported(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Unsupported
}
#[cfg(unix)]
fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::ENOTSUP) | Some(libc::ENOSYS) | Some(libc::EINVAL)
    )
}
fn unsupported_destination() -> io::Error {
    #[cfg(target_os = "macos")]
    const MESSAGE: &str =
        "atomic no-clobber publication is unsupported; use a local APFS output destination";
    #[cfg(not(target_os = "macos"))]
    const MESSAGE: &str =
        "atomic no-clobber publication is unsupported; use a local filesystem that supports atomic no-clobber rename";
    io::Error::new(io::ErrorKind::Unsupported, MESSAGE)
}
#[cfg(unix)]
fn allow_unsupported_directory_sync(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if unsupported(&e) => Ok(()),
        result => result,
    }
}
#[cfg(windows)]
pub fn sync_directory(path: &Path) -> io::Result<()> {
    entry::open_directory(path).map(drop)
}
#[cfg(unix)]
pub fn sync_directory(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)?;
    allow_unsupported_directory_sync(sync(&file))
}
fn stage_dir(parent: &Path) -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(".otohane-stage-")
        .tempdir_in(parent)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublicationPolicy {
    Replace,
    Exclusive,
    Immutable,
}
fn parent(p: &Path) -> &Path {
    if p.as_os_str().as_encoded_bytes() == b"/" || p.as_os_str().as_encoded_bytes() == b"//" {
        return p;
    }
    if p.as_os_str().as_encoded_bytes().starts_with(b"//") && p.parent() == Some(Path::new("/")) {
        return Path::new("//");
    }
    p.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn require_directory(p: &Path) -> Result<()> {
    if !lstat(p)?.is_dir() {
        return Err(Error::persistence(format!(
            "expected a non-symlink directory: {}",
            p.display()
        )));
    }
    Ok(())
}
fn validate_destination_path(p: &Path) -> Result<()> {
    validate_path(p, "lstat: embedded null character in path")?;
    if p.file_name().is_none() {
        return Err(Error::value("destination has no basename"));
    }
    Ok(())
}
fn conflict(p: &Path, policy: PublicationPolicy, e: std::io::Error) -> Error {
    if policy == PublicationPolicy::Immutable && e.kind() == std::io::ErrorKind::AlreadyExists {
        Error::immutable(format!(
            "immutable destination already exists: {}",
            p.display()
        ))
    } else {
        e.into()
    }
}
#[cfg(unix)]
fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}
fn rename_tree(from: &NamedEntry<'_>, to: &NamedEntry<'_>) -> Result<()> {
    from.rename(to, true).map_err(|e| {
        if unsupported(&e) {
            Error::from(unsupported_destination())
        } else {
            Error::from(e)
        }
    })
}
#[cfg(unix)]
fn publish_staged_file_with_ops(
    from: &NamedEntry<'_>,
    to: &NamedEntry<'_>,
    rename: impl FnOnce() -> io::Result<()>,
    unlink: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match rename() {
        Ok(()) => Ok(()),
        Err(e) if unsupported(&e) => {
            from.link(to).map_err(|e| {
                if unsupported(&e) {
                    unsupported_destination()
                } else {
                    e
                }
            })?;
            let _ = unlink();
            Ok(())
        }
        Err(e) => Err(e),
    }
}
fn publish_staged(
    staged: &NamedEntry<'_>,
    file: &File,
    dest: &NamedEntry<'_>,
    policy: PublicationPolicy,
    hook: Option<&FaultHook<'_>>,
    validate: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let checkpoint = |point: &str| hook.map_or(Ok(()), |call| call(point));
    checkpoint("before_file_fsync")?;
    sync(file)?;
    checkpoint("after_file_fsync")?;
    let (before, after) = match policy {
        PublicationPolicy::Replace => ("before_replace", "after_replace"),
        _ => ("before_immutable_link", "after_immutable_link"),
    };
    checkpoint(before)?;
    validate()?;
    staged.require_descriptor(file)?;
    if policy == PublicationPolicy::Replace {
        dest.require_regular_or_missing()?;
        staged.rename(dest, false)?;
    } else {
        #[cfg(windows)]
        staged
            .rename(dest, true)
            .map_err(|e| conflict(dest.path, policy, e))?;
        #[cfg(unix)]
        publish_staged_file_with_ops(
            staged,
            dest,
            || staged.rename(dest, true),
            || staged.unlink(),
        )
        .map_err(|e| conflict(dest.path, policy, e))?;
    }
    checkpoint(after)
        .and_then(|()| checkpoint("before_parent_fsync"))
        .and_then(|()| staged.sync_parents(dest).map_err(Error::from))
        .and_then(|()| checkpoint("after_parent_fsync"))
        .map_err(|e| Error::after_publication(dest.path, e))
}
pub fn publish_file(
    path: impl AsRef<Path>,
    writer: impl FnOnce(&mut File) -> Result<()>,
    mode: u32,
) -> Result<()> {
    publish_written(
        path.as_ref(),
        writer,
        PublicationPolicy::Exclusive,
        mode,
        None,
        None,
    )
}
pub fn publish_file_in(
    path: impl AsRef<Path>,
    staging_parent: &Path,
    writer: impl FnOnce(&mut File) -> Result<()>,
    mode: u32,
) -> Result<()> {
    publish_written(
        path.as_ref(),
        writer,
        PublicationPolicy::Exclusive,
        mode,
        Some(staging_parent),
        None,
    )
}
fn publish_written(
    path: &Path,
    writer: impl FnOnce(&mut File) -> Result<()>,
    policy: PublicationPolicy,
    mode: u32,
    staging_parent: Option<&Path>,
    hook: Option<&FaultHook<'_>>,
) -> Result<()> {
    let dest = NamedEntry::open(path)?;
    if policy != PublicationPolicy::Exclusive {
        dest.require_regular_or_missing()?;
    }
    let dir = stage_dir(staging_parent.unwrap_or_else(|| parent(path)))?;
    let staged = dir.path().join("file");
    let entry = NamedEntry::open(&staged)?;
    let mut create = OpenOptions::new();
    #[cfg(unix)]
    create.mode(mode);
    #[cfg(windows)]
    let _ = mode;
    let mut file = create.write(true).create_new(true).open(&staged)?;
    writer(&mut file)?;
    publish_staged(&entry, &file, &dest, policy, hook, || Ok(()))
}
pub fn replace_file(
    path: &Path,
    staging_parent: &Path,
    writer: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    validate_destination_path(path)?;
    let previous = open_source(path)?;
    publish_written(
        path,
        |file| {
            file.set_permissions(previous.metadata()?.permissions())?;
            writer(file)
        },
        PublicationPolicy::Replace,
        0o600,
        Some(staging_parent),
        None,
    )
}
pub fn atomic_write_bytes(path: impl AsRef<Path>, data: &[u8], mode: u32) -> Result<()> {
    publish_written(
        path.as_ref(),
        |f| Ok(f.write_all(data)?),
        PublicationPolicy::Replace,
        mode,
        None,
        None,
    )
}
pub fn create_immutable_bytes(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    publish_written(
        path.as_ref(),
        |f| Ok(f.write_all(data)?),
        PublicationPolicy::Immutable,
        0o600,
        None,
        None,
    )
}
pub fn durable_mkdirs(path: impl AsRef<Path>, mode: u32) -> Result<()> {
    let p = path.as_ref();
    let mut missing = Vec::new();
    let mut cur = p;
    loop {
        match lstat(cur) {
            Ok(_) => {
                require_directory(cur)?;
                for ancestor in cur.ancestors().skip(1) {
                    sync_directory(if ancestor.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        ancestor
                    })?;
                }
                break;
            }
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(cur.to_path_buf());
                let next = parent(cur);
                if next == cur {
                    return Err(Error::persistence("no existing directory ancestor"));
                }
                cur = next;
            }
            Err(e) => return Err(e),
        }
    }
    for d in missing.iter().rev() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        builder.mode(mode);
        #[cfg(windows)]
        let _ = mode;
        match builder.create(d) {
            Ok(()) => sync_directory(parent(d))?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => require_directory(d)?,
            Err(e) => return Err(e.into()),
        }
    }
    require_directory(p)
}

pub struct AcquiredLock {
    _file: File,
}

fn open_lock(path: &Path) -> Result<File> {
    validate_path(path, "open: embedded null character in path")?;
    #[cfg(windows)]
    let file = otohane_foundation::windows::open(
        OpenOptions::new().read(true).write(true).create(true),
        path,
    )?;
    #[cfg(unix)]
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::persistence(format!(
            "lock is not a regular file: {}",
            path.display()
        )));
    }
    Ok(file)
}

pub fn lock_exclusive(path: impl AsRef<Path>) -> Result<AcquiredLock> {
    let file = open_lock(path.as_ref())?;
    lock_file_exclusive(&file, true)?;
    Ok(AcquiredLock { _file: file })
}

pub fn try_exclusive_lock(path: impl AsRef<Path>) -> Result<Option<AcquiredLock>> {
    let file = open_lock(path.as_ref())?;
    match lock_file_exclusive(&file, false) {
        Ok(()) => Ok(Some(AcquiredLock { _file: file })),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn lock_file_exclusive(file: &File, blocking: bool) -> io::Result<()> {
    loop {
        let result = if blocking {
            file.lock()
        } else {
            file.try_lock().map_err(Into::into)
        };
        match result {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

fn sync_source(path: &Path) -> Result<File> {
    #[cfg(unix)]
    let file = open_source(path)?;
    #[cfg(windows)]
    let file = {
        // FlushFileBuffers needs write access, which a read-only file never grants.
        if lstat(path)?.permissions().readonly() {
            return Ok(otohane_foundation::windows::open(
                OpenOptions::new().read(true),
                path,
            )?);
        }
        otohane_foundation::windows::open(OpenOptions::new().write(true), path)?
    };
    sync(&file)?;
    Ok(file)
}
pub fn sync_regular(path: &Path) -> Result<()> {
    sync_source(path).map(drop)
}
pub fn lock_directory(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)?;
    #[cfg(windows)]
    let file = {
        let (device, inode) = otohane_foundation::platform::path_id(path)?;
        let locks = otohane_foundation::windows::local_home()?.join("directory-locks");
        durable_mkdirs(&locks, 0o700)?;
        open_lock(&locks.join(format!("{device:x}-{inode:x}.lock")))?
    };
    lock_file_exclusive(&file, true)?;
    Ok(file)
}
fn sync_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = lstat(&entry.path())?;
        if kind.is_dir() {
            sync_tree(&entry.path())?;
        } else if kind.is_file() {
            sync_regular(&entry.path())?;
        } else {
            return Err(Error::persistence(
                "staged tree contains a symlink or special file",
            ));
        }
    }
    sync_directory(path)?;
    Ok(())
}
pub fn publish_directory(
    path: impl AsRef<Path>,
    writer: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let p = path.as_ref();
    let dest = NamedEntry::open(p)?;
    let dir = stage_dir(parent(p))?;
    let staged = dir.path().join("tree");
    let source = NamedEntry::open(&staged)?;
    fs::create_dir(&staged)?;
    writer(&staged)?;
    let tree = entry::open_directory(&staged)?;
    sync_tree(&staged)?;
    source.require_descriptor(&tree)?;
    rename_tree(&source, &dest)?;
    source
        .sync_parents(&dest)
        .map_err(|e| Error::after_publication(p, e.into()))
}
pub fn move_path(source: impl AsRef<Path>, dest: impl AsRef<Path>) -> Result<()> {
    let s = source.as_ref();
    let d = dest.as_ref();
    let source = NamedEntry::open(s)?;
    let dest = NamedEntry::open(d)?;
    let m = lstat(s)?;
    if m.is_file() {
        let file = sync_source(s)?;
        source.require_descriptor(&file)?;
    } else if m.is_dir() {
        let directory = entry::open_directory(s)?;
        sync_tree(s)?;
        source.require_descriptor(&directory)?;
    } else {
        #[cfg(windows)]
        return Err(Error::persistence("unsupported entry"));
        #[cfg(unix)]
        source.require_identity(m.dev(), m.ino())?;
    }
    rename_tree(&source, &dest)?;
    source
        .sync_parents(&dest)
        .map_err(|e| Error::after_publication(d, e.into()))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_directory_rejects_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("file");
        fs::write(&p, b"x").unwrap();
        assert!(matches!(
            sync_directory(&p),
            Err(e) if e.kind() == io::ErrorKind::NotADirectory
        ));
    }

    #[cfg(unix)]
    #[test]
    fn hardlink_fallback_does_not_replace() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        let dest = dir.path().join("dest");
        fs::write(&stage, b"complete").unwrap();
        let from = NamedEntry::open(&stage).unwrap();
        let to = NamedEntry::open(&dest).unwrap();
        let fail = || Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        publish_staged_file_with_ops(&from, &to, fail, || from.unlink()).unwrap();
        assert!(!stage.exists());
        fs::write(&stage, b"new").unwrap();
        assert!(publish_staged_file_with_ops(&from, &to, fail, || from.unlink()).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"complete");
    }

    #[cfg(unix)]
    #[test]
    fn published_file_survives_staging_unlink_failure() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        let dest = dir.path().join("dest");
        fs::write(&stage, b"complete").unwrap();
        let from = NamedEntry::open(&stage).unwrap();
        let to = NamedEntry::open(&dest).unwrap();
        let rename = || Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        let unlink = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        publish_staged_file_with_ops(&from, &to, rename, unlink).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"complete");
        assert_eq!(fs::read(&stage).unwrap(), b"complete");
    }

    #[cfg(unix)]
    #[test]
    fn directory_sync_classification() {
        assert!(
            allow_unsupported_directory_sync(Err(io::Error::from_raw_os_error(libc::ENOTSUP)))
                .is_ok()
        );
        assert!(allow_unsupported_directory_sync(Err(io::Error::from(
            io::ErrorKind::PermissionDenied
        )))
        .is_err());
    }

    #[test]
    fn replacement_keeps_the_previous_file_on_failure_and_cleans_staging() {
        let dir = tempfile::tempdir().unwrap();
        let build = dir.path().join("build");
        let staging = dir.path().join("staging");
        fs::create_dir(&build).unwrap();
        fs::create_dir(&staging).unwrap();
        let report = build.join("report");
        fs::write(&report, b"initial").unwrap();
        let error = replace_file(&report, &staging, |file| {
            file.write_all(b"partial")?;
            Err(Error::Callback("fixture stopped writing".into()))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "fixture stopped writing");
        assert_eq!(fs::read(&report).unwrap(), b"initial");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);

        replace_file(&report, &staging, |file| {
            file.write_all(b"updated")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&report).unwrap(), b"updated");
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    }
    const POLICIES: [PublicationPolicy; 3] = [
        PublicationPolicy::Replace,
        PublicationPolicy::Exclusive,
        PublicationPolicy::Immutable,
    ];

    fn no_staging(parent: &Path) {
        assert!(fs::read_dir(parent).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .as_encoded_bytes()
            .starts_with(b".otohane-stage-")));
    }

    #[test]
    fn concurrent_publication_and_mkdir_matrix() {
        let cases = POLICIES
            .map(|policy| (false, policy))
            .into_iter()
            .chain([(true, PublicationPolicy::Exclusive)]);
        for (tree, policy) in cases {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("nested/a/published");
            let barrier = std::sync::Barrier::new(8);
            let publish = |i| {
                durable_mkdirs(parent(&target), 0o700).unwrap();
                let bytes = format!("value:{i}");
                let ready = || {
                    barrier.wait();
                    Ok(())
                };
                if tree {
                    publish_directory(&target, |p| {
                        fs::write(p.join("value"), bytes)?;
                        ready()
                    })
                } else {
                    publish_written(
                        &target,
                        |f| {
                            f.write_all(bytes.as_bytes())?;
                            ready()
                        },
                        policy,
                        0o600,
                        None,
                        None,
                    )
                }
            };
            let successes = std::thread::scope(|scope| {
                let threads: Vec<_> = (0..8).map(|i| scope.spawn(move || publish(i))).collect();
                threads
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .filter(Result::is_ok)
                    .count()
            });
            assert_eq!(
                successes,
                if policy == PublicationPolicy::Replace {
                    8
                } else {
                    1
                }
            );
            let value = if tree {
                target.join("value")
            } else {
                target.clone()
            };
            assert!(fs::read_to_string(value).unwrap().starts_with("value:"));
            no_staging(parent(&target));
        }
    }

    #[test]
    fn file_publication_fault_policy_destination_matrix() {
        for policy in [PublicationPolicy::Immutable, PublicationPolicy::Replace] {
            let replace = policy == PublicationPolicy::Replace;
            let (before, after) = if replace {
                ("before_replace", "after_replace")
            } else {
                ("before_immutable_link", "after_immutable_link")
            };
            for prior in [None, Some(b"old".as_slice())] {
                for stop in [
                    "before_file_fsync",
                    "after_file_fsync",
                    before,
                    after,
                    "before_parent_fsync",
                    "after_parent_fsync",
                    "success",
                    "concurrent",
                ] {
                    let dir = tempfile::tempdir().unwrap();
                    let dest = dir.path().join("published");
                    if let Some(old) = prior {
                        fs::write(&dest, old).unwrap();
                    }
                    let concurrent = prior.is_none() && stop == "concurrent";
                    let fault = |point: &str| {
                        if point == before && concurrent {
                            fs::write(&dest, b"peer")?;
                        }
                        if point == stop {
                            return Err(Error::Callback(stop.into()));
                        }
                        Ok(())
                    };
                    let result = publish_written(
                        &dest,
                        |file| Ok(file.write_all(b"new")?),
                        policy,
                        0o600,
                        None,
                        Some(&fault),
                    );
                    let precommit_failure =
                        ["before_file_fsync", "after_file_fsync", before].contains(&stop);
                    let conflict =
                        !precommit_failure && !replace && (prior.is_some() || concurrent);
                    let published = !precommit_failure && !conflict;
                    let label = (replace, prior, stop);
                    if precommit_failure {
                        assert!(matches!(result, Err(Error::Callback(_))), "{label:?}");
                    } else if conflict {
                        assert!(matches!(result, Err(Error::ImmutablePath(_))), "{label:?}");
                    } else if ["success", "concurrent"].contains(&stop) {
                        assert!(result.is_ok(), "{label:?}");
                    } else {
                        let Err(Error::Io(error)) = result else {
                            panic!("{label:?}");
                        };
                        let failure = error
                            .get_ref()
                            .and_then(|e| e.downcast_ref::<crate::error::PublicationFailure>())
                            .unwrap();
                        assert_eq!(failure.path, dest, "{label:?}");
                        assert!(
                            matches!(&failure.error, Error::Callback(checkpoint) if checkpoint == stop)
                        );
                    }
                    let contents = if published {
                        Some(b"new".as_slice())
                    } else if concurrent {
                        Some(b"peer".as_slice())
                    } else {
                        prior
                    };
                    if let Some(bytes) = contents {
                        assert_eq!(fs::read(&dest).unwrap(), bytes, "{label:?}");
                        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
                    } else {
                        assert_eq!(
                            fs::read(&dest).unwrap_err().kind(),
                            io::ErrorKind::NotFound,
                            "{label:?}"
                        );
                        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
                    }
                }
            }
        }
    }
}
