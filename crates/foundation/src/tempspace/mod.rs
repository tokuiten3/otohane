pub mod machine_temp;

use std::{
    ffi::OsStr,
    io,
    path::{Component, Path, PathBuf},
};

#[cfg(windows)]
pub fn home_dir() -> io::Result<PathBuf> {
    std::env::home_dir().ok_or_else(|| io::ErrorKind::NotFound.into())
}
#[cfg(windows)]
pub fn expand_current_user(path: &Path) -> io::Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(tail) => Ok(home_dir()?.join(tail)),
        Err(_) => Ok(path.to_owned()),
    }
}
#[cfg(unix)]
use std::{ffi::CStr, os::unix::ffi::OsStrExt};
#[cfg(unix)]
pub fn home_dir() -> io::Result<PathBuf> {
    let home = if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        PathBuf::from(home)
    } else {
        let mut size = 16_384usize;
        let mut buffer = Vec::<u8>::new();
        loop {
            buffer
                .try_reserve_exact(size - buffer.len())
                .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
            buffer.resize(size, 0);
            let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
            let mut result = std::ptr::null_mut();
            // SAFETY: getuid takes no arguments and cannot fail.
            let uid = unsafe { libc::getuid() };
            // SAFETY: `entry` is writable storage for one `passwd`, `buffer` is an initialized
            // allocation of exactly the `buffer.len()` bytes passed as its size, and `result` is a
            // live out-pointer; all three outlive the call.
            let status = unsafe {
                libc::getpwuid_r(
                    uid,
                    entry.as_mut_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    &mut result,
                )
            };
            match status {
                libc::ERANGE => {
                    size = size
                        .checked_mul(2)
                        .ok_or_else(|| io::Error::from(io::ErrorKind::OutOfMemory))?;
                    continue;
                }
                0 => (),
                errno => return Err(io::Error::from_raw_os_error(errno)),
            }
            if result.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Could not determine home directory.",
                ));
            }
            // SAFETY: getpwuid_r returned 0 and `result` is non-null, so it points at `entry`,
            // which the call initialized and which is still in scope.
            let dir = unsafe { (*result).pw_dir };
            if dir.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Home directory must be an absolute path",
                ));
            }
            // SAFETY: `dir` is non-null and getpwuid_r stores the NUL-terminated string inside
            // `buffer`, which is not touched again before the bytes are copied into the `PathBuf`.
            break PathBuf::from(OsStr::from_bytes(unsafe { CStr::from_ptr(dir) }.to_bytes()));
        }
    };
    if !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Home directory must be an absolute path",
        ));
    }
    Ok(home)
}

#[cfg(unix)]
pub fn expand_current_user(path: &Path) -> io::Result<PathBuf> {
    let bytes = path.as_os_str().as_bytes();
    if !bytes.starts_with(b"~") {
        return Ok(path.to_path_buf());
    }
    let mut parts = bytes.splitn(2, |&byte| byte == b'/');
    if parts.next() != Some(b"~") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Other users' home directories are not supported",
        ));
    }
    let home = home_dir()?;
    let mut suffix = parts.next().unwrap_or_default();
    while let Some(rest) = suffix.strip_prefix(b"/") {
        suffix = rest;
    }
    if suffix.is_empty() {
        Ok(home)
    } else {
        Ok(home.join(OsStr::from_bytes(suffix)))
    }
}

#[cfg(unix)]
fn configured_tempdirs() -> impl Iterator<Item = PathBuf> {
    ["TMPDIR", "TEMP", "TMP"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

// Linux accounts share `/tmp`, where the first account would own the cache of every other one.
#[cfg(unix)]
fn user_cache_dir(xdg_cache_home: Option<&OsStr>) -> io::Result<PathBuf> {
    match xdg_cache_home
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        Some(path) => resolve_nonstrict(path),
        None => resolve_nonstrict(&home_dir()?.join(".cache")),
    }
}

#[cfg(unix)]
fn default_tempdir() -> io::Result<PathBuf> {
    use std::io::Write;
    static DEFAULT: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
    let mut cached = DEFAULT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(path) = &*cached {
        return Ok(path.clone());
    }
    let mut candidates: Vec<PathBuf> = configured_tempdirs().collect();
    candidates.extend(["/tmp", "/var/tmp", "/usr/tmp"].map(PathBuf::from));
    for candidate in &candidates {
        let Ok(path) = resolve_nonstrict(candidate) else {
            continue;
        };
        if let Ok(mut probe) = tempfile::tempfile_in(&path) {
            if probe.write_all(b"blat").is_ok() {
                *cached = Some(path.clone());
                return Ok(path);
            }
        }
    }
    let names = candidates
        .iter()
        .map(|p| crate::diagnostics::quoted(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(", ");
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("[Errno 2] No usable temporary directory found in [{names}]"),
    ))
}

fn resolve_path(path: &Path, allow_symlinks: bool) -> io::Result<PathBuf> {
    fn walk(
        path: &Path,
        mut result: PathBuf,
        links_left: &mut usize,
        allow_symlinks: bool,
    ) -> io::Result<PathBuf> {
        for component in path.components() {
            match component {
                Component::CurDir => (),
                Component::ParentDir => {
                    match std::fs::symlink_metadata(&result) {
                        Ok(metadata) if metadata.is_dir() => (),
                        Ok(_) => return Err(io::Error::from_raw_os_error(libc::ENOTDIR)),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        Err(e) => return Err(e),
                    }
                    result.pop();
                }
                Component::RootDir => result.push(component.as_os_str()),
                Component::Prefix(prefix) => result.push(prefix.as_os_str()),
                Component::Normal(name) => {
                    let candidate = result.join(name);
                    match std::fs::symlink_metadata(&candidate) {
                        Ok(info) if crate::platform::link(&info) => {
                            if cfg!(windows) || !allow_symlinks || *links_left == 0 {
                                return Err(io::Error::from_raw_os_error(libc::ELOOP));
                            }
                            *links_left -= 1;
                            result =
                                walk(&std::fs::read_link(candidate)?, result, links_left, true)?;
                        }
                        Ok(info) if !allow_symlinks && !info.is_dir() => {
                            return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
                        }
                        Ok(_) => result = candidate,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => result = candidate,
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(result)
    }

    let initial = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir()?
    };
    walk(path, initial, &mut 40, allow_symlinks)
}

pub fn resolve_nonstrict(path: &Path) -> io::Result<PathBuf> {
    resolve_path(path, true)
}

pub fn normalize_directory_path(path: &Path) -> io::Result<PathBuf> {
    resolve_path(path, false)
}

#[cfg(unix)]
fn ensure_private_temp_dir(path: PathBuf) -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if let Some(parent) = path.parent() {
        crate::platform::create_private_dir_all(parent)?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.is_dir() || crate::platform::link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "temporary directory must be a non-symlink directory: {}",
                path.display()
            ),
        ));
    }
    // SAFETY: geteuid takes no arguments and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "temporary directory is not owned by the current user: {}",
                path.display()
            ),
        ));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "temporary directory is writable by other users: {} (inspect it, then remove it or run chmod 700)",
                path.display()
            ),
        ));
    }
    // Earlier releases created this directory with the default umask.
    if meta.mode() & 0o777 != 0o700 {
        crate::platform::private_mode(&path, 0o700)?;
    }
    Ok(path)
}

pub fn resolve_temp_root(configured_root: Option<&str>) -> io::Result<PathBuf> {
    let env = std::env::var_os("OTOHANE_TEMP_ROOT");
    let Some(root) = configured_root.map(OsStr::new).or(env.as_deref()) else {
        #[cfg(windows)]
        return Ok(std::env::temp_dir().join("otohane"));
        #[cfg(unix)]
        let parent = if cfg!(target_os = "linux") && configured_tempdirs().next().is_none() {
            user_cache_dir(std::env::var_os("XDG_CACHE_HOME").as_deref())?
        } else {
            default_tempdir()?
        };
        #[cfg(unix)]
        return ensure_private_temp_dir(parent.join("otohane"));
    };
    if root.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OTOHANE_TEMP_ROOT must be a non-empty absolute path",
        ));
    }
    let expanded = expand_current_user(Path::new(root))?;
    if !expanded.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OTOHANE_TEMP_ROOT must be an absolute path",
        ));
    }
    resolve_nonstrict(&expanded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn user_cache_follows_an_absolute_xdg_directory() {
        let home_cache = resolve_nonstrict(&home_dir().unwrap().join(".cache")).unwrap();
        assert_eq!(user_cache_dir(None).unwrap(), home_cache);
        assert_eq!(
            user_cache_dir(Some(OsStr::new("relative"))).unwrap(),
            home_cache
        );
        assert_eq!(
            user_cache_dir(Some(OsStr::new("/otohane-missing/cache"))).unwrap(),
            Path::new("/otohane-missing/cache")
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_temp_dir_enforces_mode_and_rejects_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let private = base.path().join("otohane");
        assert_eq!(ensure_private_temp_dir(private.clone()).unwrap(), private);
        let mode = || {
            std::fs::symlink_metadata(&private)
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        let set = |mode| {
            std::fs::set_permissions(&private, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        assert_eq!(mode(), 0o700);
        set(0o755);
        assert_eq!(ensure_private_temp_dir(private.clone()).unwrap(), private);
        assert_eq!(mode(), 0o700);
        for shared in [0o777, 0o770] {
            set(shared);
            assert_eq!(
                ensure_private_temp_dir(private.clone()).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(mode(), shared);
        }
        set(0o700);
        let link = base.path().join("otohane-link");
        #[expect(
            clippy::disallowed_methods,
            reason = "test symlink rejection in ensure_private_temp_dir"
        )]
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert_eq!(
            ensure_private_temp_dir(link).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn relative_root_is_rejected() {
        for (input, expected) in [
            ("relative", Err(io::ErrorKind::InvalidInput)),
            ("~/cache", Ok(home_dir().unwrap().join("cache"))),
            ("~other/cache", Err(io::ErrorKind::InvalidInput)),
        ] {
            assert_eq!(
                resolve_temp_root(Some(input)).map_err(|e| e.kind()),
                expected,
                "{input}"
            );
        }
    }
}
