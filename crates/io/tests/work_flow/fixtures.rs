use std::{
    fs,
    path::{Path, PathBuf},
};

use otohane_io::{
    se::CatalogEntry,
    snapshot::ProfileInput,
    work::{PrepareOptions, Work},
};

use super::{support, work_yaml};

pub(super) const SINGLE_TRACK: &str =
    "work_id: W\noutput: out\ntracks: [Tr1]\nscript: script\naudio: {edit: voice.wav}\n";

pub(super) fn project(wavs: &[(&str, u32)], files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for &(name, frames) in wavs {
        wav(&dir.path().join(name), frames);
    }
    for &(name, contents) in files {
        write(dir.path(), name, contents);
    }
    dir
}

pub(super) fn write(root: &Path, name: &str, content: impl AsRef<[u8]>) {
    fs::write(root.join(name), content).unwrap();
}

pub(super) fn prepare_track(
    work: &Work,
    name: &str,
    options: PrepareOptions<'_>,
) -> std::io::Result<otohane_io::work::PreparedTrack> {
    work.prepare_track_with_context(
        name,
        options,
        &otohane_io::work::PreparationContext::new(None),
    )
}
pub(super) fn prepare_options(
    profile_path: PathBuf,
    catalog_path: Option<PathBuf>,
    catalog: &[CatalogEntry],
) -> PrepareOptions<'_> {
    PrepareOptions {
        clock_id: 1,
        profile: ProfileInput {
            id: "default".into(),
            version: "v1".into(),
            path: profile_path,
        },
        catalog_path,
        catalog,
        sync_profile: None,
    }
}

pub(super) fn wav(path: &Path, frames: u32) {
    write_wav_samples(path, frames, |_| 0);
}
pub(super) fn write_wav_samples(path: &Path, frames: u32, sample: impl Fn(usize) -> i16) {
    fs::write(
        path,
        support::pcm(
            support::Container::Riff,
            48_000,
            2,
            16,
            frames as usize,
            |f, _| i32::from(sample(f)),
        ),
    )
    .unwrap();
}
pub(super) fn catalog_entry(id: &str, path: &Path) -> CatalogEntry {
    use sha2::{Digest, Sha256};
    CatalogEntry {
        category_id: None,
        id: id.into(),
        path: path.to_owned(),
        sha256: format!("{:x}", Sha256::digest(fs::read(path).unwrap())),
        rate: 48000,
        channels: 2,
        frames: 4800,
    }
}

pub(super) fn prepare_with_catalog(
    root: &Path,
    name: &str,
    profile: &str,
    catalog: &[CatalogEntry],
) -> std::io::Result<otohane_io::work::PreparedTrack> {
    prepare_track(
        &Work::load(root)?,
        name,
        prepare_options(root.join(profile), Some(root.join("catalog.yaml")), catalog),
    )
}

pub(super) fn prepare_build_track(
    root: &Path,
    catalog: &[CatalogEntry],
    name: &str,
) -> otohane_io::work::PreparedTrack {
    prepare_with_catalog(root, name, "profile.json", catalog).unwrap()
}

pub(super) fn two_track_catalog(root: &Path) -> Vec<CatalogEntry> {
    let paths = [
        "voice01",
        "voice02",
        "shared",
        "exclusive1",
        "exclusive2",
        "unused",
    ]
    .map(|name| {
        let path = root.join(format!("{name}.wav"));
        wav(&path, 4800);
        path
    });
    paths
        .into_iter()
        .zip(["shared", "exclusive1", "exclusive2", "unused"])
        .map(|(path, id)| catalog_entry(id, &path))
        .collect()
}

pub(super) fn two_track_work_config(tr1: &str, tr2: &str) -> String {
    work_yaml::work_yaml(&format!("{tr1}{tr2}"), "{track}.txt", "voice{nn}.wav")
        + "se_labels: labels.yaml\nediting_profile: profile.json\n"
}

pub(super) fn write_two_track_inputs(root: &Path, scripts: [&str; 2], labels: &str) {
    write(root, "profile.json", "profile");
    write(root, "catalog.yaml", "catalog");
    write(root, "Tr1.txt", scripts[0]);
    write(root, "Tr2.txt", scripts[1]);
    write(root, "labels.yaml", labels);
}
