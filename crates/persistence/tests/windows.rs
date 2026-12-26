#![cfg(windows)]

use otohane_persistence::*;
use std::fs::{self, File};

#[test]
fn publication_survives_open_readers_and_read_only_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("item");
    atomic_write_bytes(&path, b"old", FilePublicationOptions::default()).unwrap();
    let reader = File::open(&path).unwrap();
    atomic_write_bytes(&path, b"new", FilePublicationOptions::default()).unwrap();
    drop(reader);
    assert_eq!(fs::read(&path).unwrap(), b"new");
    assert!(create_immutable_bytes(&path, b"other", FilePublicationOptions::default()).is_err());

    let tree = dir.path().join("tree");
    publish_directory(&tree, |stage| {
        let file = stage.join("read-only");
        fs::write(&file, b"x")?;
        let mut permissions = fs::metadata(&file)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions)?;
        Ok(())
    })
    .unwrap();
    assert!(publish_directory(&tree, |_| Ok(())).is_err());
    let file = tree.join("read-only");
    assert_eq!(fs::read(&file).unwrap(), b"x");
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "Cleanup runs only on Windows"
    )]
    {
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&file, permissions).unwrap();
    }
}

#[test]
fn locks_are_exclusive_and_released() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let held = lock_exclusive(&path).unwrap();
    assert!(try_exclusive_lock(&path).unwrap().is_none());
    drop(held);
    assert!(try_exclusive_lock(&path).unwrap().is_some());
}
