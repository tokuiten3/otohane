#![cfg(unix)]
use otohane_foundation::clone_copy::clone_copy2;
use std::{fs, os::unix::fs::symlink};

#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn link_copied_onto_itself_is_rejected_as_same_file() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("target"), b"voice").unwrap();
    let link = t.path().join("link");
    symlink("target", &link).unwrap();
    let error = clone_copy2(&link, &link).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("{link:?} and {link:?} are the same file")
    );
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
        clone_copy2(&source, &dest).unwrap_err().raw_os_error(),
        Some(libc::EISDIR)
    );
    assert!(!dest.exists());
    fs::write(&dest, b"keep").unwrap();
    assert_eq!(
        clone_copy2(&source, &dest).unwrap_err().raw_os_error(),
        Some(libc::EISDIR)
    );
    assert_eq!(fs::read(&dest).unwrap(), b"keep");
}

#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn links_to_fifos_are_rejected_without_a_destination() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let fifo = root.path().join("fifo");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is a live `CString`, so the pointer is a valid NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let link = root.path().join("link");
    symlink("fifo", &link).unwrap();
    let dest = root.path().join("dest");
    let error = clone_copy2(&link, &dest).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("`{}` is not a regular file or directory", link.display())
    );
    assert!(!dest.exists());
}
