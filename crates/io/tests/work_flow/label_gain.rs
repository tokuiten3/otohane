use std::{fs, path::Path};

use otohane_io::se::CatalogEntry;
use otohane_io::work::Work;

use super::fixtures::{
    catalog_entry, prepare_build_track, prepare_options, prepare_track, prepare_with_catalog,
    two_track_catalog, two_track_work_config, wav, write, write_se_overrides,
    write_two_track_inputs, write_wav_samples,
};

fn tone_wav(path: &Path, frames: u32) {
    write_wav_samples(path, frames, |frame| {
        let phase = std::f64::consts::TAU * 250.0 * frame as f64 / 48_000.0;
        (0.15 * phase.sin() * f64::from(i16::MAX)).round() as i16
    });
}

fn label_gain_work(
    tr1_script: &str,
    tr2_script: &str,
    tr1_entries: &[(&str, f64)],
    tr2_entries: &[(&str, f64)],
) -> (tempfile::TempDir, Vec<CatalogEntry>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut catalog = two_track_catalog(root);
    wav(&root.join("voice01.wav"), 48_000);
    let shared = catalog
        .iter_mut()
        .find(|entry| entry.id == "shared")
        .unwrap();
    shared.frames = 48_000;
    shared.sha256 = catalog_entry("shared", &shared.path).sha256;
    write_two_track_inputs(
        root,
        [tr1_script, tr2_script],
        "足音: {asset: shared, source_start_s: 0, source_end_s: 0.05, gain_db: -20}\n衣擦れ: {asset: exclusive1, source_start_s: 0, source_end_s: 0.05}\n",
    );
    write(
        root,
        "otohane.yaml",
        two_track_work_config("  - Tr1\n", "  - Tr2\n"),
    );
    let tr1_overrides: Vec<_> = tr1_entries
        .iter()
        .enumerate()
        .map(|(i, &(label, db))| (format!("lbl-{i}"), label, db))
        .collect();
    let tr1_refs: Vec<_> = tr1_overrides
        .iter()
        .map(|(k, l, d)| (k.as_str(), *l, *d))
        .collect();
    write_se_overrides(root, "Tr1", &tr1_refs);
    let tr2_overrides: Vec<_> = tr2_entries
        .iter()
        .enumerate()
        .map(|(i, &(label, db))| (format!("lbl-{i}"), label, db))
        .collect();
    let tr2_refs: Vec<_> = tr2_overrides
        .iter()
        .map(|(k, l, d)| (k.as_str(), *l, *d))
        .collect();
    write_se_overrides(root, "Tr2", &tr2_refs);
    (dir, catalog)
}

pub(super) fn prepare_track_loads_label_gain_adjustments_and_scopes_them_to_the_selected_track() {
    let (dir, catalog) = label_gain_work(
        "はじめ\n[SE: 足音]\n[SE: 足音]\nおわり\n",
        "はじめ\n[SE: 足音]\nおわり\n",
        &[("足音", 6.0)],
        &[],
    );
    let root = dir.path();
    let tr1 = prepare_build_track(root, &catalog, "Tr1");
    let tr2 = prepare_build_track(root, &catalog, "Tr2");
    assert_eq!(tr1.se_label_gain_adjustments["足音"].db(), 6.0);
    assert!(tr2.se_label_gain_adjustments.is_empty());
}

pub(super) fn prepare_track_matches_normalized_script_label() {
    let (dir, catalog) = label_gain_work(
        "はじめ\n[SE: 足音]\nおわり\n",
        "はじめ\nおわり\n",
        &[("  足音　", 6.0)],
        &[],
    );
    let track = prepare_build_track(dir.path(), &catalog, "Tr1");
    assert_eq!(track.se_label_gain_adjustments["足音"].db(), 6.0);
}

pub(super) fn prepare_track_accepts_continuous_label_gain() {
    let (dir, mut catalog) = label_gain_work(
        "はじめ\n[SE: 足音、以降]\n[SE: 足音 停止]\nおわり\n",
        "はじめ\nおわり\n",
        &[("足音", 6.0)],
        &[],
    );
    let root = dir.path();
    tone_wav(&root.join("voice01.wav"), 48_000);
    let shared = catalog
        .iter_mut()
        .find(|entry| entry.id == "shared")
        .unwrap();
    shared.sha256 = catalog_entry("shared", &shared.path).sha256;
    write(
        root,
        "labels.yaml",
        "足音: {asset: shared, source_start_s: 0.1, source_end_s: 0.5, gain_db: -20}\n",
    );
    let track = prepare_build_track(root, &catalog, "Tr1");
    assert_eq!(track.se_label_gain_adjustments["足音"].db(), 6.0);
}

pub(super) fn prepare_track_rejects_unknown_unused_and_other_track_only_label_gain() {
    use otohane_io::work::{SeLabelGainError, SeLabelGainErrorKind};

    for (tr1, tr2, label, kind) in [
        (
            "はじめ\n[SE: 足音]\n",
            "はじめ\n",
            "未知",
            SeLabelGainErrorKind::UnknownLabel,
        ),
        (
            "はじめ\n[SE: 足音]\n",
            "はじめ\n",
            "衣擦れ",
            SeLabelGainErrorKind::UnusedLabel,
        ),
        (
            "はじめ\n",
            "はじめ\n[SE: 衣擦れ]\n",
            "衣擦れ",
            SeLabelGainErrorKind::UnusedLabel,
        ),
        (
            "はじめ\n",
            "はじめ\n",
            "足音",
            SeLabelGainErrorKind::UnusedLabel,
        ),
    ] {
        let (dir, catalog) = label_gain_work(tr1, tr2, &[(label, 6.0)], &[]);
        let Err(error) = prepare_with_catalog(dir.path(), "Tr1", &catalog) else {
            panic!("invalid label gain must be rejected");
        };
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        let cause = error
            .get_ref()
            .unwrap()
            .downcast_ref::<SeLabelGainError>()
            .unwrap();
        assert_eq!(cause.track, "Tr1");
        assert_eq!(cause.label, label);
        assert_eq!(cause.kind, kind);
    }
}

pub(super) fn prepare_track_rejects_label_gain_without_se_cues() {
    let (dir, catalog) = label_gain_work("はじめ\n", "はじめ\n", &[("足音", 6.0)], &[]);
    let Err(error) = prepare_with_catalog(dir.path(), "Tr1", &catalog) else {
        panic!("label gain without SE cues must be rejected");
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("unused SE label"));
}

pub(super) fn final_excerpt_ignores_label_gain_usage() {
    let (dir, _) = label_gain_work("はじめ\n", "はじめ\n", &[("未知", 6.0)], &[]);
    let root = dir.path();
    let work = Work::load_final_excerpt(root, "Tr1", &root.join("voice01.wav")).unwrap();
    let track = prepare_track(&work, "Tr1", prepare_options(&work, None, &[])).unwrap();
    assert!(track.se_label_gain_adjustments.is_empty());
    assert!(track.labels.is_none());
}

pub(super) fn build_settings_are_scoped_to_track_label_gain() {
    let (dir, catalog) = label_gain_work(
        "はじめ\n[SE: 足音]\nおわり\n",
        "はじめ\n[SE: 足音]\nおわり\n",
        &[("足音", 0.0)],
        &[("足音", -3.0)],
    );
    let root = dir.path();
    let pair = || {
        (
            prepare_build_track(root, &catalog, "Tr1"),
            prepare_build_track(root, &catalog, "Tr2"),
        )
    };
    let baseline = pair();
    let baseline_hashes = (
        baseline.0.build_settings_sha256,
        baseline.1.build_settings_sha256,
    );
    let snapshots = (
        baseline.0.snapshot.identity(),
        baseline.1.snapshot.identity(),
    );

    write_se_overrides(root, "Tr1", &[("lbl-0", "足音", 6.0)]);
    let changed = pair();
    assert_ne!(
        changed.0.build_settings_sha256,
        baseline.0.build_settings_sha256
    );
    assert_eq!(
        changed.1.build_settings_sha256,
        baseline.1.build_settings_sha256
    );
    assert_eq!(changed.0.se_label_gain_adjustments["足音"].db(), 6.0);
    assert_eq!(changed.1.se_label_gain_adjustments["足音"].db(), -3.0);
    assert_eq!(
        (changed.0.snapshot.identity(), changed.1.snapshot.identity()),
        snapshots
    );

    write_se_overrides(root, "Tr2", &[("lbl-0", "足音", 0.0)]);
    let changed_tr2 = pair();
    assert_eq!(
        changed_tr2.0.build_settings_sha256,
        changed.0.build_settings_sha256
    );
    assert_ne!(changed_tr2.1.build_settings_sha256, baseline_hashes.1);
    assert_eq!(
        (
            changed_tr2.0.snapshot.identity(),
            changed_tr2.1.snapshot.identity()
        ),
        snapshots
    );
}

pub(super) fn label_gain_equivalent_spellings_signed_zero_comments_and_key_order_preserve_build_hash(
) {
    let (dir, catalog) = label_gain_work(
        "はじめ\n[SE: 足音]\n[SE: 衣擦れ]\n",
        "はじめ\n",
        &[("足音", 0.0), ("衣擦れ", 6.0)],
        &[],
    );
    let root = dir.path();
    let baseline = prepare_build_track(root, &catalog, "Tr1");
    write_se_overrides(
        root,
        "Tr1",
        &[("lbl-0", "足音", -0.0), ("lbl-1", "衣擦れ", 6.0)],
    );
    let track = prepare_build_track(root, &catalog, "Tr1");
    assert_eq!(track.build_settings_sha256, baseline.build_settings_sha256);
    assert_eq!(track.snapshot.identity(), baseline.snapshot.identity());
    let config = root.join("otohane.yaml");
    fs::write(
        &config,
        format!("# comment\n{}", fs::read_to_string(&config).unwrap()),
    )
    .unwrap();
    assert_eq!(
        prepare_build_track(root, &catalog, "Tr1").build_settings_sha256,
        baseline.build_settings_sha256
    );
}

pub(super) fn label_gain_changes_preserve_analysis_snapshot_and_raw_config_change_guard() {
    let (dir, catalog) = label_gain_work("はじめ\n[SE: 足音]\n", "はじめ\n", &[("足音", 0.0)], &[]);
    let root = dir.path();
    let baseline = prepare_build_track(root, &catalog, "Tr1");
    write_se_overrides(root, "Tr1", &[("lbl-0", "足音", 6.0)]);
    let changed = prepare_build_track(root, &catalog, "Tr1");
    assert_eq!(changed.snapshot.identity(), baseline.snapshot.identity());
    assert_ne!(
        changed.build_settings_sha256,
        baseline.build_settings_sha256
    );
    write(
        root,
        "otohane.yaml",
        format!(
            "# change\n{}",
            two_track_work_config("  - Tr1\n", "  - Tr2\n")
        ),
    );
    assert!(baseline
        .load_build_work(root)
        .unwrap_err()
        .to_string()
        .contains("work settings changed during build preparation"));
}
