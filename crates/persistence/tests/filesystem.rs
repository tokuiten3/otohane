#![cfg(test)]
#![cfg(unix)]

use otohane_persistence::*;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;

#[test]
fn destination_error_details() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("p");
    fs::create_dir(&p).unwrap();
    let err = atomic_write_bytes(&p, b"x", 0o600).unwrap_err();
    assert!(
        matches!(err, Error::Persistence(s) if s == format!("destination is not a regular file: {}", p.display()))
    );
}

#[test]
fn stable_hash_and_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("item");
    atomic_write_bytes(&path, b"abc", 0o600).unwrap();
    let d = hash_regular_file(&path).unwrap();
    assert_eq!(
        d.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(create_immutable_bytes(&path, b"other").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"abc");
}
#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn copy_and_lock_reject_symlinks() {
    let d = tempfile::tempdir().unwrap();
    let source = d.path().join("source");
    let link = d.path().join("link");
    fs::write(&source, b"x").unwrap();
    symlink(&source, &link).unwrap();
    assert!(clone_or_copy_with_umask(&link, &d.path().join("out"), 0o600).is_err());
    assert!(try_exclusive_lock(&link).is_err());
}
#[test]
fn immutable_path_verified() {
    let d = tempfile::tempdir().unwrap();
    let s = d.path().join("s");
    let t = d.path().join("target");
    fs::write(&s, b"abc").unwrap();
    let right = hash_regular_file(&s).unwrap();
    let wrong = |sha256: &str, size_bytes| FileDigest {
        sha256: sha256.into(),
        size_bytes,
    };
    for (digest, message) in [
        (
            wrong(&"0".repeat(64), 3),
            "source bytes do not match the expected CAS identity",
        ),
        (
            wrong(&right.sha256, 7),
            "source size does not match expected_size before copy",
        ),
    ] {
        let err = create_immutable_file_from_path(&t, &s, &digest, 0o755).unwrap_err();
        assert_eq!(err.to_string(), message);
        assert!(!t.exists());
    }
    create_immutable_file_from_path(&t, &s, &right, 0o755).unwrap();
    assert_eq!(fs::read(&t).unwrap(), b"abc");
    assert_eq!(
        fs::metadata(&t).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(matches!(
        create_immutable_file_from_path(&t, &s, &right, 0o755),
        Err(Error::ImmutablePath(_))
    ));
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 2);
}
#[test]
fn directory_publishes_staged_root() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("tree");
    publish_directory(&p, |s| {
        fs::write(s.join("file"), b"x")?;
        fs::create_dir(s.join("sub"))?;
        fs::write(s.join("sub/other"), b"y")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(fs::read(p.join("file")).unwrap(), b"x");
    assert_eq!(fs::read(p.join("sub/other")).unwrap(), b"y");
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
}
#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn directory_lock_follows_a_linked_directory() {
    let d = tempfile::tempdir().unwrap();
    let (real, link) = (d.path().join("real"), d.path().join("link"));
    fs::create_dir(&real).unwrap();
    symlink(&real, &link).unwrap();
    let held = lock_directory(&link).unwrap();
    assert!(lock_file_exclusive(&fs::File::open(&real).unwrap(), false).is_err());
    drop(held);
    lock_directory(&real).unwrap();
}
#[test]
fn lock_busy_and_release() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("lock");
    let first = lock_exclusive(&p).unwrap();
    assert!(try_exclusive_lock(&p).unwrap().is_none());
    drop(first);
    assert!(try_exclusive_lock(&p).unwrap().is_some());
}
#[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
#[test]
fn mkdir_modes_and_rejection() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a/b");
    durable_mkdirs(&p, 0o700).unwrap();
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o700
    );
    symlink(&p, d.path().join("link")).unwrap();
    assert!(durable_mkdirs(d.path().join("link"), 0o700).is_err());
}
#[test]
fn panic_cleans_file_staging() {
    use std::io::Write;
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("p");
    let _ = std::panic::catch_unwind(|| {
        let _ = publish_file(
            &p,
            |f| {
                f.write_all(b"x")?;
                panic!("writer")
            },
            0o600,
        );
    });
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}
#[test]
fn panic_cleans_directory_staging() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("p");
    let _ = std::panic::catch_unwind(|| {
        let _ = publish_directory(&p, |_| panic!("writer"));
    });
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 0);
}

fn assert_rename_conflict(err: Error) {
    assert!(
        matches!(err, Error::Io(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
}

#[test]
fn directory_conflict_preserves_existing_tree() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("child"), b"keep").unwrap();
    let old = fs::symlink_metadata(&target).unwrap().ino();
    let err = publish_directory(&target, |s| {
        fs::write(s.join("other"), b"new")?;
        Ok(())
    })
    .unwrap_err();
    assert_rename_conflict(err);
    assert_eq!(fs::symlink_metadata(&target).unwrap().ino(), old);
    assert_eq!(fs::read(target.join("child")).unwrap(), b"keep");
    assert!(!target.join("other").exists());
}

#[test]
fn move_conflicts_for_files_and_trees() {
    for tree in [false, true] {
        let d = tempfile::tempdir().unwrap();
        let source = d.path().join("source");
        let target = d.path().join("target");
        if tree {
            fs::create_dir(&source).unwrap();
            fs::create_dir(&target).unwrap();
            fs::write(target.join("child"), b"keep").unwrap();
        } else {
            fs::write(&source, b"source").unwrap();
            fs::write(&target, b"keep").unwrap();
        }
        let err = move_path(&source, &target).unwrap_err();
        assert_rename_conflict(err);
        assert!(source.exists());
    }
}

fn no_staging(parent: &Path) {
    for entry in fs::read_dir(parent).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".otohane-stage-"), "leftover {name}");
    }
}

#[test]
fn copies_are_independent_for_every_size_and_source_mode() {
    for size in [0, 1, 257, 1024 * 1024 + 17] {
        for mode in [0o600, 0o400] {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let target = dir.path().join("copy");
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            fs::write(&source, &bytes).unwrap();
            fs::set_permissions(&source, fs::Permissions::from_mode(mode)).unwrap();
            clone_or_copy_with_umask(&source, &target, 0o600).unwrap();
            assert!(clone_or_copy_with_umask(&source, &target, 0o600).is_err());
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

#[test]
fn non_utf8_names_are_published() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join(std::ffi::OsString::from_vec(b"item\xff".to_vec()));
    let result = atomic_write_bytes(&path, b"bytes", 0o600);
    if cfg!(target_os = "macos")
        && matches!(&result, Err(Error::Io(e)) if e.raw_os_error()==Some(libc::EILSEQ))
    {
        return;
    }
    result.unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"bytes");
}
