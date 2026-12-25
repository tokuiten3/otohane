use super::{
    allow_unsupported_directory_sync, cpath, parent, sync, validate_destination_path, Error, Result,
};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io,
    mem::MaybeUninit,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::Path,
};

pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

pub(super) struct NamedEntry<'a> {
    pub(super) path: &'a Path,
    directory: File,
    name: CString,
}

fn result(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

impl<'a> NamedEntry<'a> {
    pub(super) fn open(path: &'a Path) -> Result<Self> {
        validate_destination_path(path)?;
        let name = path
            .file_name()
            .ok_or_else(|| Error::value("destination has no basename"))?;
        Ok(Self {
            path,
            directory: open_directory(parent(path))?,
            name: cpath(Path::new(name))?,
        })
    }

    fn stat(&self) -> io::Result<libc::stat> {
        let mut stat = MaybeUninit::uninit();
        // SAFETY: the directory descriptor and C string are live, and stat is writable storage.
        result(unsafe {
            libc::fstatat(
                self.directory.as_raw_fd(),
                self.name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: successful fstatat initializes stat.
        Ok(unsafe { stat.assume_init() })
    }

    pub(super) fn require_regular_or_missing(&self) -> Result<()> {
        match self.stat() {
            Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFREG => Ok(()),
            Ok(_) => Err(Error::persistence(format!(
                "destination is not a regular file: {}",
                self.path.display()
            ))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn require_descriptor(&self, file: &File) -> Result<()> {
        let metadata = file.metadata()?;
        self.require_identity(metadata.dev(), metadata.ino())
    }

    pub(super) fn require_identity(&self, dev: u64, ino: u64) -> Result<()> {
        let stat = self.stat()?;
        #[cfg(target_os = "linux")]
        let identity = (stat.st_dev, stat.st_ino);
        #[cfg(target_os = "macos")]
        let identity = (stat.st_dev as u64, stat.st_ino);
        if identity != (dev, ino) {
            return Err(Error::persistence(format!(
                "publication source changed: {}",
                self.path.display()
            )));
        }
        Ok(())
    }

    pub(super) fn rename(&self, to: &Self, exclusive: bool) -> io::Result<()> {
        let from_fd = self.directory.as_raw_fd();
        let to_fd = to.directory.as_raw_fd();
        let from_name = self.name.as_ptr();
        let to_name = to.name.as_ptr();
        if !exclusive {
            // SAFETY: both files and both C strings outlive the call.
            return result(unsafe { libc::renameat(from_fd, from_name, to_fd, to_name) });
        }
        // SAFETY: both files and both C strings outlive the call.
        #[cfg(target_os = "macos")]
        let status =
            unsafe { libc::renameatx_np(from_fd, from_name, to_fd, to_name, libc::RENAME_EXCL) };
        // SAFETY: both files and both C strings outlive the call.
        #[cfg(target_os = "linux")]
        let status =
            unsafe { libc::renameat2(from_fd, from_name, to_fd, to_name, libc::RENAME_NOREPLACE) };
        result(status).map_err(|error| {
            if error.raw_os_error() == Some(libc::ENOTEMPTY) {
                io::Error::from_raw_os_error(libc::EEXIST)
            } else {
                error
            }
        })
    }

    pub(super) fn link(&self, to: &Self) -> io::Result<()> {
        // SAFETY: both files and both C strings outlive the call.
        result(unsafe {
            libc::linkat(
                self.directory.as_raw_fd(),
                self.name.as_ptr(),
                to.directory.as_raw_fd(),
                to.name.as_ptr(),
                0,
            )
        })
    }

    pub(super) fn unlink(&self) -> io::Result<()> {
        // SAFETY: the directory descriptor and C string outlive the call.
        result(unsafe { libc::unlinkat(self.directory.as_raw_fd(), self.name.as_ptr(), 0) })
    }

    pub(super) fn sync_parents(&self, dest: &Self) -> io::Result<()> {
        let dest_result = allow_unsupported_directory_sync(sync(&dest.directory));
        let source_result = allow_unsupported_directory_sync(sync(&self.directory));
        dest_result.and(source_result)
    }
}
