use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION},
    Storage::FileSystem::*,
};

pub fn file_id(file: &File) -> io::Result<(u64, u64)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed file keeps its handle live; info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info.dwVolumeSerialNumber.into(),
        u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
    ))
}
pub fn checked(file: File) -> io::Result<File> {
    if crate::platform::link(&file.metadata()?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "reparse point not allowed",
        ));
    }
    Ok(file)
}
fn check_prefixes(path: &Path) -> io::Result<()> {
    for ancestor in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        if crate::platform::link(&std::fs::symlink_metadata(ancestor)?) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "reparse point in path",
            ));
        }
    }
    Ok(())
}
pub fn open_entry(path: &Path) -> io::Result<File> {
    check_prefixes(path)?;
    checked(
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?,
    )
}
pub fn open(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
    check_prefixes(path)?;
    checked(
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?,
    )
}
pub fn local_home() -> io::Result<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("otohane"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA must be absolute"))
}

pub fn times(file: &File) -> io::Result<(i128, i128)> {
    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: info matches the requested class and size; file remains borrowed.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ns = |t: i64| (i128::from(t) - 116444736000000000) * 100;
    Ok((ns(info.LastWriteTime), ns(info.ChangeTime)))
}
pub fn wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::{
        os::windows::ffi::OsStrExt,
        path::{Component, Prefix},
    };
    if path.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = std::path::absolute(path)?;
    let (marker, skip) = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => (r"\\?\", 0),
            Prefix::UNC(..) => (r"\\?\UNC\", 2),
            _ => ("", 0),
        },
        _ => ("", 0),
    };
    Ok(marker
        .encode_utf16()
        .chain(path.as_os_str().encode_wide().skip(skip))
        .chain([0])
        .collect())
}
pub fn rename(from: &Path, to: &Path, exclusive: bool) -> io::Result<()> {
    check_prefixes(from)?;
    check_prefixes(to)?;
    let (wide_from, wide_to) = (wide(from)?, wide(to)?);
    let flags = MOVEFILE_WRITE_THROUGH
        | if exclusive {
            0
        } else {
            MOVEFILE_REPLACE_EXISTING
        };
    let mut attempt = 0;
    loop {
        // SAFETY: both buffers are live NUL-terminated UTF-16 paths.
        if unsafe { MoveFileExW(wide_from.as_ptr(), wide_to.as_ptr(), flags) } != 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        let code = e.raw_os_error().map(|code| code as u32);
        // MoveFileExW cannot replace a file another handle holds open; std falls back to a POSIX rename.
        if code == Some(ERROR_ACCESS_DENIED) && !exclusive && std::fs::rename(from, to).is_ok() {
            return Ok(());
        }
        if !matches!(
            code,
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        ) || attempt >= 6
        {
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(5 << attempt));
        attempt += 1;
    }
}

pub fn available_bytes(path: &Path) -> io::Result<u64> {
    let path = wide(&path.join(""))?;
    let mut free = 0;
    // SAFETY: path is NUL-terminated; only free is requested.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}
pub fn physical_memory() -> io::Result<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut info = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: info is writable and has the required length field.
    if unsafe { GlobalMemoryStatusEx(&mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ullTotalPhys)
}
pub mod supervisor;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

    fn text(path: &str) -> PathBuf {
        let name = wide(Path::new(path)).unwrap();
        assert_eq!(name.last(), Some(&0));
        OsString::from_wide(&name[..name.len() - 1]).into()
    }

    #[test]
    fn native_paths_are_verbatim() {
        assert_eq!(text(r"C:\a/b\..\c"), Path::new(r"\\?\C:\a\c"));
        assert_eq!(text(r"\\host\share\a"), Path::new(r"\\?\UNC\host\share\a"));
        assert_eq!(text(r"\\?\C:\a"), Path::new(r"\\?\C:\a"));
        assert!(wide(Path::new("a\0b")).is_err());
    }

    #[test]
    fn rename_handles_long_paths_open_targets_and_exclusion() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&root).unwrap();
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::write(&to, b"old").unwrap();
        std::fs::write(&from, b"new").unwrap();
        let error = rename(&from, &to, true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        let reader = File::open(&to).unwrap();
        rename(&from, &to, false).unwrap();
        assert_eq!(io::read_to_string(&reader).unwrap(), "old");
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert!(available_bytes(&root).unwrap() > 0);
    }
}
