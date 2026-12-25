#![cfg(test)]

#[path = "support/links.rs"]
pub mod links;
#[path = "support/wave.rs"]
pub mod wave;
use otohane_io::{
    audio::AudioReader,
    filesystem::{
        clone_or_copy, open_source, publish_directory, publish_file, resolve_input, CopyStrategy,
    },
};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

fn samples(container: wave::Container) -> Vec<u8> {
    wave::pcm(container, 48_000, 2, 16, 2, |frame, channel| {
        [0, 16384, -16384, 32767][frame * 2 + channel]
    })
}
fn wav(path: &Path) -> Vec<u8> {
    let bytes = samples(wave::Container::Riff);
    fs::write(path, &bytes).unwrap();
    bytes
}
#[test]
fn read_clone_and_publish_without_harming_source() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("ガ.wav");
    let original = wav(&source);
    let resolved = resolve_input(&dir.path().join("カ\u{3099}.wav")).unwrap();
    assert_eq!(fs::read(&resolved).unwrap(), original);
    let mut reader = AudioReader::open(&resolved).unwrap();
    assert_eq!(
        (
            reader.info().sample_rate,
            reader.info().channels,
            reader.info().frames
        ),
        (48000, 2, 2)
    );
    let mut samples = [0.; 4];
    assert_eq!(reader.read_frames(&mut samples).unwrap(), 2);
    assert_eq!(samples, [0., 0.5, -0.5, 32767. / 32768.]);
    assert_eq!(reader.read_frames(&mut samples).unwrap(), 0);
    assert!(open_source(&source).unwrap().write_all(b"bad").is_err());
    let target = dir.path().join("clone.wav");
    clone_or_copy(&source, &target, CopyStrategy::Auto).unwrap();
    assert_eq!(fs::read(&target).unwrap(), original);
    fs::write(&target, b"changed clone").unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
    let output = dir.path().join("output");
    let failure = publish_file(&output, |f| {
        f.write_all(b"partial")?;
        Err(io::Error::other("injected failure"))
    });
    assert!(failure.is_err());
    assert!(!output.exists());
    publish_file(&output, |f| f.write_all(b"complete")).unwrap();
    assert!(publish_file(&output, |f| f.write_all(b"overwrite")).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"complete");
    let tree = dir.path().join("tree");
    assert!(publish_directory(&tree, |p| {
        fs::write(p.join("partial"), b"x")?;
        Err(io::Error::other("injected failure"))
    })
    .is_err());
    assert!(!tree.exists());
    publish_directory(&tree, |p| fs::write(p.join("complete"), b"ok")).unwrap();
    assert!(publish_directory(&tree, |_| Ok(())).is_err());
    assert_eq!(fs::read(tree.join("complete")).unwrap(), b"ok");
    assert_eq!(fs::read(&source).unwrap(), original);
    assert!(fs::read_dir(dir.path()).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".otohane-stage-")));
}
#[test]
fn rejects_invalid_source_and_unsafe_tree() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.wav");
    fs::write(&bad, b"not audio").unwrap();
    assert!(AudioReader::open(&bad).is_err());
    #[cfg(unix)]
    {
        let target = dir.path().join("tree");
        let result = publish_directory(&target, |p| {
            links::link_fixture(&bad, p.join("link"), true);
            Ok(())
        });
        assert!(result.is_err());
        assert!(!target.exists());
    }
}
#[test]
fn exact_spelling_wins_but_ambiguous_fallback_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Å"), b"1").unwrap();
    if dir.path().join("A\u{30a}").exists() {
        return;
    }
    fs::write(dir.path().join("A\u{30a}"), b"2").unwrap();
    let exact = dir.path().join("Å");
    assert_eq!(resolve_input(&exact).unwrap(), exact);
    assert_eq!(fs::read(&exact).unwrap(), b"1");
    assert_eq!(
        resolve_input(&dir.path().join("Å")).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn rejects_malformed_riff_before_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.wav");
    let base = wav(&path);
    let mut cases = Vec::new();
    let mut truncated = base.clone();
    truncated[40..44].copy_from_slice(&4000u32.to_le_bytes());
    cases.push(truncated);
    let mut bad_riff = base.clone();
    bad_riff[4..8].copy_from_slice(&40u32.to_le_bytes());
    cases.push(bad_riff);
    let mut misaligned = base.clone();
    misaligned[40..44].copy_from_slice(&7u32.to_le_bytes());
    cases.push(misaligned);
    let mut duplicated = base.clone();
    duplicated.extend(b"data");
    duplicated.extend(0u32.to_le_bytes());
    let size = (duplicated.len() - 8) as u32;
    duplicated[4..8].copy_from_slice(&size.to_le_bytes());
    cases.push(duplicated);
    for (i, bytes) in cases.iter().enumerate() {
        fs::write(&path, bytes).unwrap();
        assert!(AudioReader::open(&path).is_err(), "case {i}");
    }
}
#[cfg(unix)]
#[test]
fn destination_modes_and_path_lookup() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("ガ");
    fs::create_dir(&parent).unwrap();
    let source = dir.path().join("input");
    fs::write(&source, b"source").unwrap();
    let alternate = dir.path().join("カ\u{3099}");
    let a = alternate.join("written");
    let b = alternate.join("copied");
    let c = alternate.join("cloned");
    publish_file(&a, |f| f.write_all(b"generated")).unwrap();
    clone_or_copy(&source, &b, CopyStrategy::Copy).unwrap();
    clone_or_copy(&source, &c, CopyStrategy::Auto).unwrap();
    let modes: Vec<_> = ["written", "copied", "cloned"]
        .iter()
        .map(|p| fs::metadata(parent.join(p)).unwrap().permissions().mode() & 0o777)
        .collect();
    assert_eq!(modes[0], modes[1]);
    assert_eq!(modes[1], modes[2]);
    assert_eq!(modes[0] & !0o644, 0);
    let only = dir.path().join("traverse");
    fs::create_dir(&only).unwrap();
    fs::write(only.join("Mixed"), b"ok").unwrap();
    fs::set_permissions(&only, fs::Permissions::from_mode(0o111)).unwrap();
    assert!(open_source(&only.join("Mixed")).is_ok());
    let lower = only.join("mixed");
    if fs::metadata(&lower).is_ok() {
        assert!(open_source(&lower).is_ok());
    }
    fs::set_permissions(&only, fs::Permissions::from_mode(0o700)).unwrap();
}

#[cfg(unix)]
#[test]
fn publishes_tree_containing_read_only_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("tree");
    publish_directory(&target, |p| {
        let file = p.join("readonly");
        fs::write(&file, b"complete")?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o444))
    })
    .unwrap();
    assert_eq!(fs::read(target.join("readonly")).unwrap(), b"complete");
    assert_eq!(
        fs::metadata(target.join("readonly"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o444
    );
}
#[test]
fn rejects_non_wav_before_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("truncated.aiff");
    let mut bytes = Vec::new();
    bytes.extend(b"FORM");
    bytes.extend(54u32.to_be_bytes());
    bytes.extend(b"AIFFCOMM");
    bytes.extend(18u32.to_be_bytes());
    bytes.extend(1u16.to_be_bytes());
    bytes.extend(1000u32.to_be_bytes());
    bytes.extend(16u16.to_be_bytes());
    bytes.extend([0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0]);
    bytes.extend(b"SSND");
    bytes.extend(12u32.to_be_bytes());
    bytes.extend([0u8; 8]);
    bytes.extend([0u8; 4]);
    fs::write(&path, bytes).unwrap();
    let e = match AudioReader::open(&path) {
        Ok(_) => panic!("AIFF accepted"),
        Err(e) => e,
    };
    assert_eq!(e.kind(), io::ErrorKind::Unsupported);
    assert!(e.to_string().contains("RIFF/RF64"));
}
#[test]
fn rf64_ds64_geometry_reaches_decoder_and_rejects_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.rf64.wav");
    let b = samples(wave::Container::Rf64);
    assert_eq!(b.len(), 88);
    fs::write(&path, &b).unwrap();
    let mut reader = AudioReader::open(&path).unwrap();
    let mut samples = [0.; 4];
    assert_eq!(reader.info().frames, 2);
    assert_eq!(reader.read_frames(&mut samples).unwrap(), 2);
    assert_eq!(samples, [0., 0.5, -0.5, 32767. / 32768.]);
    drop(reader);
    for (offset, value) in [(20, 81u64), (28, 4000u64), (28, 7u64), (36, 1000u64)] {
        let mut invalid = b.clone();
        invalid[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        fs::write(&path, invalid).unwrap();
        assert!(
            AudioReader::open(&path).is_err(),
            "invalid ds64 at {offset}: {value}"
        );
    }
}
