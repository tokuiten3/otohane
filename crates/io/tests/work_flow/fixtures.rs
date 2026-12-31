use std::{
    fs,
    path::{Path, PathBuf},
};

use otohane_io::{
    se::CatalogEntry,
    work::{PrepareOptions, Work},
};

use super::support::wave;

pub(super) const SINGLE_TRACK: &str =
    "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks: [Tr1]\nscript: script\naudio: {edit: voice.wav}\n";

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
    let path = root.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

pub(super) fn prepare_track(
    work: &Work,
    name: &str,
    options: PrepareOptions<'_>,
) -> std::io::Result<otohane_io::work::PreparedTrack> {
    let track = work.tracks.iter().find(|track| track.name == name).unwrap();
    work.prepare_lane(
        track,
        options,
        &otohane_io::work::PreparationContext::discover(),
    )
}

pub(super) fn prepare_options<'a>(
    catalog_path: Option<PathBuf>,
    catalog: &'a [CatalogEntry],
) -> PrepareOptions<'a> {
    PrepareOptions {
        clock_id: 1,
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
        wave::pcm(
            wave::Container::Riff,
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
        frames: otohane_audio::media::audio_io::sound_info(path)
            .unwrap()
            .frames
            .try_into()
            .unwrap(),
    }
}

pub(super) fn prepare_with_catalog(
    root: &Path,
    name: &str,
    catalog: &[CatalogEntry],
) -> std::io::Result<otohane_io::work::PreparedTrack> {
    let work = Work::load(root)?;
    let opts = prepare_options(Some(root.join("catalog.yaml")), catalog);
    prepare_track(&work, name, opts)
}

pub(super) fn prepare_build_track(
    root: &Path,
    catalog: &[CatalogEntry],
    name: &str,
) -> otohane_io::work::PreparedTrack {
    prepare_with_catalog(root, name, catalog).unwrap()
}

pub(super) fn two_track_catalog(root: &Path) -> Vec<CatalogEntry> {
    for voice in ["voice01", "voice02"] {
        wav(&root.join(format!("{voice}.wav")), 4800);
    }
    ["shared", "exclusive1", "exclusive2", "unused"]
        .into_iter()
        .map(|id| {
            let path = root.join(format!("{id}.wav"));
            wav(&path, 4800);
            catalog_entry(id, &path)
        })
        .collect()
}

pub(super) fn two_track_work_config(tr1: &str, tr2: &str) -> String {
    format!(
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks:\n{tr1}{tr2}script: '{{track}}.txt'\naudio: {{edit: 'voice{{nn}}.wav'}}\n"
    )
        + "se: {labels: labels.yaml}\n"
}

pub(super) fn write_two_track_inputs(root: &Path, scripts: [&str; 2], labels: &str) {
    write(root, "catalog.yaml", "catalog");
    write(root, "Tr1.txt", scripts[0]);
    write(root, "Tr2.txt", scripts[1]);
    write(root, "labels.yaml", labels);
}

pub(super) fn write_se_overrides(root: &Path, track: &str, overrides: &[(&str, &str, f64)]) {
    let path = root.join("decisions").join(format!("{track}.json"));
    if overrides.is_empty() {
        let _ = fs::remove_file(path);
        return;
    }
    let mut decisions = otohane_plan::edit::TrackDecisions::default();
    for &(key, label, gain_db) in overrides {
        decisions.se_overrides.insert(
            key.to_owned(),
            otohane_plan::edit::SeOverride {
                label: label.to_owned(),
                anchor_id: None,
                context_fingerprint: String::new(),
                gain_db: Some(gain_db),
                pan: None,
            },
        );
    }
    write(
        root,
        &format!("decisions/{track}.json"),
        serde_json::to_vec_pretty(&decisions).unwrap(),
    );
}
