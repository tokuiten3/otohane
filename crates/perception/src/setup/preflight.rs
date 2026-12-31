use super::{local_ffmpeg_for_home, PINNED_ORT};
use crate::{Error, Result};
use std::path::Path;

pub(super) const UNSUPPORTED_PLATFORM: &str = "otohane install supports Windows x64, macOS 14 or later on Apple silicon and Linux with glibc 2.28 or later on x86_64 or aarch64";
const RUNTIME_BYTES: u128 = 512 << 20;

pub(crate) fn preflight(home: &Path) -> Result<()> {
    let mut problems = Vec::new();
    if PINNED_ORT.is_none() || !supported_system_version() {
        problems.push(UNSUPPORTED_PLATFORM.to_owned());
    }
    if let Err(error) = local_ffmpeg_for_home(home) {
        problems.push(error.message);
    }
    #[cfg(windows)]
    if u128::from(otohane_foundation::windows::physical_memory()?) < RUNTIME_BYTES {
        problems.push("insufficient physical memory for setup".into());
    }
    let available = available_bytes(home)?;
    if available < RUNTIME_BYTES {
        problems.push(format!(
            "{} has {:.1} GB free; setup needs about {} MiB while it runs",
            home.display(),
            available as f64 / f64::from(1 << 30),
            RUNTIME_BYTES >> 20
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Error::value(problems.join("\n")))
    }
}

#[cfg(windows)]
fn available_bytes(path: &Path) -> Result<u128> {
    Ok(otohane_foundation::windows::available_bytes(path)?.into())
}
#[cfg(unix)]
fn available_bytes(path: &Path) -> Result<u128> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| Error::value(e.to_string()))?;
    // SAFETY: statvfs is plain old data, for which all-zero bytes are valid.
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a live NUL-terminated string and `info` is writable for the call.
    if unsafe { libc::statvfs(path.as_ptr(), &mut info) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info.f_bavail as u128 * info.f_frsize as u128)
}

#[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
fn at_least(version: &str, minimum: (u32, u32)) -> bool {
    let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= minimum
}

#[cfg(target_os = "macos")]
fn supported_system_version() -> bool {
    let mut buffer = [0u8; 32];
    let mut size = buffer.len();
    // SAFETY: the name is NUL-terminated, and the kernel writes at most `size` bytes to `buffer`.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let version = String::from_utf8_lossy(&buffer[..size.min(buffer.len())]);
    status == 0 && at_least(version.trim_end_matches('\0'), (14, 0))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn supported_system_version() -> bool {
    // SAFETY: the call takes no arguments and has no preconditions.
    let version = unsafe { libc::gnu_get_libc_version() };
    // SAFETY: glibc returns a static NUL-terminated string.
    let version = unsafe { std::ffi::CStr::from_ptr(version) };
    at_least(&version.to_string_lossy(), (2, 28))
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
fn supported_system_version() -> bool {
    cfg!(all(windows, target_arch = "x86_64"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
    #[test]
    fn system_versions_are_compared_numerically() {
        assert!(at_least("14.0", (14, 0)));
        assert!(at_least("27.2.1", (14, 0)));
        assert!(!at_least("13.7.8", (14, 0)));
        assert!(at_least("2.39", (2, 28)));
        assert!(!at_least("2.5", (2, 28)));
    }

    #[test]
    fn current_system_version_is_supported() {
        assert!(supported_system_version());
    }

    #[test]
    fn free_space_is_read_from_the_target_volume() {
        assert!(available_bytes(&std::env::temp_dir()).unwrap() > 0);
        assert!(available_bytes(Path::new("/otohane-missing-directory")).is_err());
    }
}
