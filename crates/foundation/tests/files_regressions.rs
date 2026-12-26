#![cfg(unix)]
use otohane_foundation::clone_copy::*;
use std::{fs, os::unix::fs::symlink};

#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn nofollow_source_link_still_checks_samefile_before_creating_link() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("target"), b"voice").unwrap();
    let link = t.path().join("link");
    symlink("target", &link).unwrap();
    let error = clone_copy2(&link, &link, false).unwrap_err();
    let specific = error.get_ref().and_then(|e| e.downcast_ref::<CopyError>());
    assert_eq!(specific.map(|e| e.kind), Some(CopyErrorKind::SameFile));
    assert_eq!(
        fs::read_link(&link).unwrap(),
        std::path::Path::new("target")
    );
}

#[test]
fn directory_source_does_not_create_or_truncate_a_destination_file() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    let dest = root.path().join("dest");
    assert_eq!(
        clone_copy2(&source, &dest, true)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EISDIR)
    );
    assert!(!dest.exists());
    fs::write(&dest, b"keep").unwrap();
    assert_eq!(
        clone_copy2(&source, &dest, true)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EISDIR)
    );
    assert_eq!(fs::read(&dest).unwrap(), b"keep");
}

#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn nofollow_links_to_fifos_are_rejected_before_link_creation() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let fifo = root.path().join("fifo");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a live `CString`, so the pointer is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let link = root.path().join("link");
    symlink("fifo", &link).unwrap();
    let dest = root.path().join("dest");
    let error = clone_copy2(&link, &dest, false).unwrap_err();
    assert_eq!(
        error
            .get_ref()
            .and_then(|e| e.downcast_ref::<CopyError>())
            .map(|e| e.kind),
        Some(CopyErrorKind::SpecialFile)
    );
    assert!(!dest.exists());
}
