#![cfg(test)]

#[path = "support/lock.rs"]
pub mod lock;
#[path = "support/wave.rs"]
pub mod wave;
use otohane_io::{
    se::CatalogEntry,
    snapshot::{hash_path, preparation_io_stats, reset_preparation_io_stats, ProfileInput},
    work::{PreparationContext, PrepareOptions, Work},
};
use std::fs;

use lock::test_lock;

use wave::write_pcm24;

struct Fixture {
    _temp: tempfile::TempDir,
    work: Work,
    profile: ProfileInput,
    catalog: CatalogEntry,
    catalog_path: std::path::PathBuf,
    labels_path: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write_pcm24(
            &root.join("voice.wav"),
            48_000,
            2,
            4_800,
            |frame, channel| ((frame as i32 * 97 + channel as i32 * 31) % 100_000) - 50_000,
        );
        write_pcm24(&root.join("effect.wav"), 48_000, 2, 19_200, |frame, _| {
            ((frame % 256) as i32 - 128) * 1_000
        });
        fs::write(
            root.join("script.txt"),
            "[SE: room 以降]\nhello\n[SE: room 停止]\n",
        )
        .unwrap();
        fs::write(
            root.join("labels.yaml"),
            "room: {asset: effect, source_start_s: 0, source_end_s: 0.4}\n",
        )
        .unwrap();
        fs::write(root.join("profile.json"), b"{}").unwrap();
        fs::write(
            root.join("otohane.yaml"),
            "work_id: W\noutput: out\ntracks: [Tr1, Tr2]\nscript: script.txt\naudio: {edit: voice.wav}\nse_labels: labels.yaml\n",
        )
        .unwrap();
        let effect = root.join("effect.wav");
        let catalog = CatalogEntry {
            id: "effect".into(),
            category_id: None,
            path: effect.clone(),
            sha256: hash_path(&effect).unwrap().to_hex(),
            rate: 48_000,
            channels: 2,
            frames: 19_200,
        };
        let catalog_path = root.join("catalog.json");
        fs::write(
            &catalog_path,
            serde_json::to_vec(&serde_json::json!({
                "materials": [{
                    "id": "effect",
                    "path": "effect.wav",
                    "content_sha256": catalog.sha256,
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let profile = ProfileInput {
            id: "p".into(),
            version: "v1".into(),
            path: root.join("profile.json"),
        };
        let labels_path = root.join("labels.yaml");
        Self {
            _temp: temp,
            work,
            profile,
            catalog,
            catalog_path,
            labels_path,
        }
    }

    fn options<'a>(&'a self, catalog: &'a [CatalogEntry]) -> PrepareOptions<'a> {
        PrepareOptions {
            clock_id: 7,
            profile: self.profile.clone(),
            catalog_path: Some(self.catalog_path.clone()),
            catalog,
            sync_profile: None,
        }
    }
}

#[test]
fn shared_se_asset_labels_and_loop_are_measured_once_across_tracks() {
    let _guard = test_lock();
    let fixture = Fixture::new();
    let context = PreparationContext::new(None);
    let catalog = context
        .load_catalog(&fixture.catalog_path, &fixture.labels_path)
        .unwrap();
    reset_preparation_io_stats();
    let first = fixture
        .work
        .prepare_track_with_context("Tr1", fixture.options(&catalog), &context)
        .unwrap();
    let second = fixture
        .work
        .prepare_track_with_context("Tr2", fixture.options(&catalog), &context)
        .unwrap();
    assert_eq!(preparation_io_stats().hash_calls, 1);
    assert_eq!(
        first.labels.as_ref().unwrap().sha256,
        second.labels.as_ref().unwrap().sha256
    );
    assert!(first.se_asset("effect").is_some());
    assert!(second.se_asset("effect").is_some());
}

#[test]
fn se_asset_replacement_between_tracks_is_rejected() {
    let _guard = test_lock();
    let fixture = Fixture::new();
    let context = PreparationContext::new(None);
    let catalog = context
        .load_catalog(&fixture.catalog_path, &fixture.labels_path)
        .unwrap();
    fixture
        .work
        .prepare_track_with_context("Tr1", fixture.options(&catalog), &context)
        .unwrap();
    let path = fixture._temp.path().join("effect.wav");
    let mut changed = fs::read(&path).unwrap();
    changed[44] ^= 1;
    fs::write(path, changed).unwrap();
    assert!(fixture
        .work
        .prepare_track_with_context("Tr2", fixture.options(&catalog), &context)
        .is_err());
}

#[test]
fn wrong_catalog_sha_is_not_hidden_by_another_successful_path() {
    let _guard = test_lock();
    let fixture = Fixture::new();
    let context = PreparationContext::new(None);
    let catalog = context
        .load_catalog(&fixture.catalog_path, &fixture.labels_path)
        .unwrap();
    fixture
        .work
        .prepare_track_with_context("Tr1", fixture.options(&catalog), &context)
        .unwrap();
    let mut wrong = fixture.catalog.clone();
    wrong.sha256 = "00".repeat(32);
    assert!(fixture
        .work
        .prepare_track_with_context("Tr2", fixture.options(&[wrong]), &context)
        .is_err());
}

#[test]
fn prepared_catalog_binds_the_version_that_selected_the_categories() {
    let _guard = test_lock();
    let fixture = Fixture::new();
    let context = PreparationContext::new(None);
    let catalog = context
        .load_catalog(&fixture.catalog_path, &fixture.labels_path)
        .unwrap();
    let bytes = fs::read(&fixture.catalog_path).unwrap();
    let mut document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    document["materials"][0]["act_groups"] = serde_json::json!(["ambience.room"]);
    fs::write(
        &fixture.catalog_path,
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    assert!(fixture
        .work
        .prepare_track_with_context("Tr1", fixture.options(&catalog), &context)
        .is_err());

    let catalog = context
        .load_catalog(&fixture.catalog_path, &fixture.labels_path)
        .unwrap();
    let prepared = fixture
        .work
        .prepare_track_with_context("Tr1", fixture.options(&catalog), &context)
        .unwrap();
    assert_eq!(
        prepared.snapshot.se_catalog(),
        Some(hash_path(&fixture.catalog_path).unwrap())
    );
    assert_eq!(catalog[0].category_id.as_deref(), Some("ambience.room"));
}
