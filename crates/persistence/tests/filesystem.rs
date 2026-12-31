#![cfg(test)]
#![cfg(unix)]

use otohane_persistence::*;
use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;

#[test]
fn stream_error_order_and_callback_mutations() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("source");
    fs::write(&p, b"abcdef").unwrap();
    let err = stream_hash_regular_file(&p, Some(7), 2, None).unwrap_err();
    assert!(
        matches!(&err, Error::Persistence(s) if s == "source size does not match expected_size before copy")
    );
    assert!(matches!(
        stream_hash_regular_file(&p, None, 0, None),
        Err(Error::Value(_))
    ));

    for (mutation, chunk) in [
        ("unlink", 6),
        ("shrink", 2),
        ("grow", 2),
        ("stop", 2),
        ("replace", 2),
    ] {
        fs::write(&p, b"abcdef").unwrap();
        let mut changed = false;
        let mut apply = |_: &[u8]| {
            if changed {
                return Ok(());
            }
            changed = true;
            match mutation {
                "unlink" => fs::remove_file(&p)?,
                "shrink" => fs::write(&p, b"a")?,
                "grow" => fs::write(&p, b"abcdefghijkl")?,
                "stop" => {
                    fs::remove_file(&p)?;
                    return Err(Error::Callback("stop".into()));
                }
                _ => {
                    fs::remove_file(&p)?;
                    fs::write(&p, b"abcdef")?;
                }
            }
            Ok(())
        };
        let size = (mutation != "replace").then_some(6);
        let err = stream_hash_regular_file(&p, size, chunk, Some(&mut apply)).unwrap_err();
        match mutation {
            "grow" => assert!(
                matches!(err, Error::Persistence(s) if s == "source exceeds expected_size while copying")
            ),
            "stop" => assert!(matches!(err, Error::Callback(s) if s == "stop")),
            _ => assert!(
                matches!(err, Error::SourceChanged { path, operation: "copying" } if path == p)
            ),
        }
    }
}

#[test]
fn destination_error_details() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("p");
    fs::create_dir(&p).unwrap();
    let err = atomic_write_bytes(&p, b"x", FilePublicationOptions::default()).unwrap_err();
    assert!(
        matches!(err, Error::Persistence(s) if s == format!("destination is not a regular file: {}", p.display()))
    );
}

#[test]
fn stable_hash_and_publication() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("item");
    atomic_write_bytes(&path, b"abc", FilePublicationOptions::default()).unwrap();
    let d = stream_hash_regular_file(&path, Some(3), 2, None).unwrap();
    assert_eq!(
        d.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(create_immutable_bytes(&path, b"other", FilePublicationOptions::default()).is_err());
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
    assert!(
        clone_or_copy_with_umask(&link, &d.path().join("out"), CopyStrategy::Copy, 0o600).is_err()
    );
    assert!(try_exclusive_lock(&link).is_err());
}
#[test]
fn immutable_path_verified() {
    let d = tempfile::tempdir().unwrap();
    let s = d.path().join("s");
    fs::write(&s, b"abc").unwrap();
    let hash = stream_hash_regular_file(&s, None, 8, None).unwrap().sha256;
    let bad = "0".repeat(64);
    for (strategy, digest) in [
        (CopyStrategy::Auto, &hash),
        (CopyStrategy::Copy, &hash),
        (CopyStrategy::Copy, &bad),
    ] {
        let t = d.path().join("target");
        let result = create_immutable_file_from_path(
            &t,
            &s,
            ExpectedFile {
                sha256: digest,
                size_bytes: 3,
            },
            0o755,
            2,
            None,
            strategy,
        );
        if digest == &bad {
            assert!(result.is_err());
        } else {
            result.unwrap();
            assert_eq!(fs::read(&t).unwrap(), b"abc");
            assert_eq!(
                fs::metadata(&t).unwrap().permissions().mode() & 0o777,
                0o755
            );
            fs::remove_file(t).unwrap();
        }
    }
    assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1);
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

#[test]
fn file_publication_fault_policy_destination_matrix() {
    for replace in [false, true] {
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
                let options = FilePublicationOptions {
                    fault_hook: Some(&fault),
                    ..Default::default()
                };
                let result = if replace {
                    atomic_write_bytes(&dest, b"new", options)
                } else {
                    create_immutable_bytes(&dest, b"new", options)
                };
                let precommit_failure =
                    ["before_file_fsync", "after_file_fsync", before].contains(&stop);
                let conflict = !precommit_failure && !replace && (prior.is_some() || concurrent);
                let published = !precommit_failure && !conflict;
                let label = (replace, prior, stop);
                if precommit_failure {
                    assert!(matches!(result, Err(Error::Callback(_))), "{label:?}");
                } else if conflict {
                    assert!(matches!(result, Err(Error::ImmutablePath(_))), "{label:?}");
                } else if ["success", "concurrent"].contains(&stop) {
                    assert_eq!(result.unwrap(), dest, "{label:?}");
                } else {
                    let error = result.unwrap_err();
                    let failure = error.publication_failure().unwrap();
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
                        std::io::ErrorKind::NotFound,
                        "{label:?}"
                    );
                    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
                }
            }
        }
    }
}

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
