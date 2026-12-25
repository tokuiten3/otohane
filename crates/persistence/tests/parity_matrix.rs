#![cfg(test)]
#![cfg(unix)]

use otohane_persistence::*;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

fn no_staging(parent: &Path) {
    for entry in fs::read_dir(parent).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".otohane-stage-"), "leftover {name}");
    }
}

#[test]
fn clone_property_size_mode_strategy_matrix() {
    for strategy in [CopyStrategy::Copy, CopyStrategy::Auto, CopyStrategy::Clone] {
        for size in [0, 1, 257, 1024 * 1024 + 17] {
            for mode in [0o600, 0o400] {
                let dir = tempfile::tempdir().unwrap();
                let source = dir.path().join("source");
                let target = dir.path().join("copy");
                let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
                fs::write(&source, &bytes).unwrap();
                fs::set_permissions(&source, fs::Permissions::from_mode(mode)).unwrap();
                let result = clone_or_copy_with_umask(&source, &target, strategy, 0o600);
                if strategy == CopyStrategy::Clone
                    && matches!(&result,Err(Error::Io(e)) if [libc::ENOTSUP,libc::EOPNOTSUPP,libc::ENOTTY,libc::EXDEV,libc::EINVAL,libc::ENOSYS].contains(&e.raw_os_error().unwrap_or(0)))
                {
                    no_staging(dir.path());
                    continue;
                }
                let method = result.unwrap();
                if strategy == CopyStrategy::Copy {
                    assert_eq!(method, CopyMethod::Copy);
                }
                assert!(clone_or_copy_with_umask(&source, &target, strategy, 0o600).is_err());
                assert_eq!(fs::read(&target).unwrap(), bytes);
                assert_ne!(
                    fs::metadata(&source).unwrap().ino(),
                    fs::metadata(&target).unwrap().ino()
                );
                assert_eq!(
                    fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                fs::write(&target, b"independent").unwrap();
                assert_eq!(fs::read(&source).unwrap(), bytes);
                no_staging(dir.path());
            }
        }
    }
}

#[test]
fn copy_strategy_validation_and_non_utf8_names() {
    use std::os::unix::ffi::OsStringExt;
    assert!(matches!(
        CopyStrategy::try_from("bad"),
        Err(Error::Value(_))
    ));
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join(std::ffi::OsString::from_vec(b"item\xff".to_vec()));
    let result = atomic_write_bytes(&path, b"bytes", FilePublicationOptions::default());
    if cfg!(target_os = "macos")
        && matches!(&result, Err(Error::Io(e)) if e.raw_os_error()==Some(libc::EILSEQ))
    {
        return;
    }
    result.unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"bytes");
}
