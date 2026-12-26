#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyErrorKind {
    SameFile,
    SpecialFile,
}

#[derive(Debug)]
pub struct CopyError {
    pub kind: CopyErrorKind,
    pub message: String,
}
impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for CopyError {}
fn special(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    if meta.is_file() || meta.is_dir() {
        return Ok(());
    }
    Err(io::Error::other(CopyError {
        kind: CopyErrorKind::SpecialFile,
        message: format!("`{}` is not a regular file or directory", path.display()),
    }))
}
#[cfg(target_os = "macos")]
fn cpath(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
}
#[cfg(unix)]
fn copystat_link(src: &Path, dst: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(src)?;
    filetime::set_symlink_file_times(
        dst,
        filetime::FileTime::from_last_access_time(&m),
        filetime::FileTime::from_last_modification_time(&m),
    )?;
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt as DarwinMetadataExt;
        let dst = cpath(dst)?;
        // SAFETY: `dst` is the `CString` built above and outlives the call, so the pointer is a
        // valid NUL-terminated path; lchmod only reads it.
        if unsafe { libc::lchmod(dst.as_ptr(), (m.mode() & 0o7777) as libc::mode_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: same live `dst` CString as for lchmod.
        if unsafe { libc::lchflags(dst.as_ptr(), m.st_flags()) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ENOTSUP) {
                return Err(e);
            }
        }
    }
    Ok(())
}

pub fn clone_file_to_new(source: &fs::File, destination: &Path, mode: u32) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::{ffi::CString, os::fd::AsRawFd};
        let _ = mode;
        let name = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
        // SAFETY: the file descriptor and pathname remain valid for the call.
        if unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let target = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(destination)?;
        // SAFETY: both file descriptors remain valid for the FICLONE ioctl.
        if unsafe { libc::ioctl(target.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) } != 0 {
            let error = io::Error::last_os_error();
            fs::remove_file(destination)?;
            return Err(error);
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (source, destination, mode);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

fn copy_regular(src: &Path, dst: &Path, follow_symlinks: bool) -> io::Result<()> {
    #[cfg(unix)]
    let flags = if follow_symlinks { 0 } else { libc::O_NOFOLLOW };
    #[cfg(windows)]
    let mut input = if follow_symlinks {
        fs::File::open(src)?
    } else {
        crate::windows::open(fs::OpenOptions::new().read(true), src)?
    };
    #[cfg(unix)]
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_NONBLOCK)
        .open(src)?;
    let metadata = input.metadata()?;
    if metadata.is_dir() {
        return Err(io::Error::from_raw_os_error(libc::EISDIR));
    }
    special(src, &metadata)?;
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let staging = tempfile::tempdir_in(parent)?;
    let staged = staging.path().join("file");
    let cloned = clone_file_to_new(&input, &staged, 0o600).is_ok();
    let output = if cloned {
        fs::File::open(&staged)?
    } else {
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        options.mode(0o600);
        let mut output = options.write(true).create_new(true).open(&staged)?;
        if io::copy(&mut input, &mut output)? != metadata.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "copy source length changed",
            ));
        }
        output
    };
    #[cfg(unix)]
    output.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o7777))?;
    filetime::set_file_handle_times(
        &output,
        Some(filetime::FileTime::from_last_access_time(&metadata)),
        Some(filetime::FileTime::from_last_modification_time(&metadata)),
    )?;
    #[cfg(target_os = "macos")]
    {
        use std::{os::fd::AsRawFd, os::macos::fs::MetadataExt as DarwinMetadataExt};
        // SAFETY: output holds the descriptor open for the call.
        if unsafe { libc::fchflags(output.as_raw_fd(), metadata.st_flags()) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOTSUP) {
                return Err(error);
            }
        }
    }
    output.sync_all()?;
    crate::platform::rename(staged, dst)
}

pub fn clone_copy2(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    follow_symlinks: bool,
) -> io::Result<PathBuf> {
    let src = src.as_ref();
    let mut dst = dst.as_ref().to_path_buf();
    if dst.is_dir() {
        dst.push(src.file_name().unwrap_or_default());
    }
    let src_link = fs::symlink_metadata(src)?;
    if let (Ok(a), Ok(b)) = (
        crate::platform::path_id(src),
        crate::platform::path_id(&dst),
    ) {
        if a == b {
            return Err(io::Error::other(CopyError {
                kind: CopyErrorKind::SameFile,
                message: format!("{src:?} and {dst:?} are the same file"),
            }));
        }
    }
    for path in [src, dst.as_path()] {
        if let Ok(metadata) = fs::metadata(path) {
            special(path, &metadata)?;
        }
    }
    #[cfg(windows)]
    if crate::platform::link(&src_link) && !follow_symlinks {
        return Err(io::ErrorKind::Unsupported.into());
    }
    #[cfg(unix)]
    if !follow_symlinks && src_link.file_type().is_symlink() {
        #[expect(
            clippy::disallowed_methods,
            reason = "Copy the link itself rather than its target"
        )]
        symlink(fs::read_link(src)?, &dst)?;
        copystat_link(src, &dst)?;
        return Ok(dst);
    }
    copy_regular(src, &dst, follow_symlinks)?;
    Ok(dst)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copy_to_itself_is_rejected() {
        let t = tempfile::tempdir().unwrap();
        let s = t.path().join("s");
        fs::create_dir(&s).unwrap();
        fs::write(s.join("f"), b"abc").unwrap();
        assert!(clone_copy2(s.join("f"), s.join("f"), true).is_err());
    }
}
