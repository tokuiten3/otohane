use std::path::Path;

use otohane_io::script::LineKind;
use otohane_io::script::Script;
use otohane_io::se::CatalogEntry;
use otohane_io::work::Role;
use otohane_io::work::Work;

use super::fixtures::{
    catalog_entry, prepare_build_track, prepare_options, prepare_track, prepare_with_catalog,
    project, two_track_catalog, two_track_work_config, write, write_two_track_inputs,
};

fn two_track_config(cue: &str, gain: Option<f64>) -> String {
    let track = match gain {
        Some(gain) => {
            format!("  - track: Tr2\n    se_gain_adjustments_db: {{'se:{cue}:0': {gain}}}\n")
        }
        None => "  - Tr2\n".into(),
    };
    two_track_work_config("  - Tr1\n", &track)
}

fn two_track_labels() -> &'static str {
    "shared:\n  asset: shared\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -20\nexclusive1:\n  asset: exclusive1\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -22\nexclusive2:\n  asset: exclusive2\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -24\nunused:\n  asset: unused\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -30\n"
}

fn two_track_files(root: &Path) -> Vec<CatalogEntry> {
    let catalog = two_track_catalog(root);
    write_two_track_inputs(
        root,
        [
            "はじめ\n[SE: shared]\n[SE: exclusive1]\nおわり\n",
            "はじめ\n[SE: shared]\n[SE: exclusive2]\nおわり\n",
        ],
        two_track_labels(),
    );
    catalog
}

pub(super) fn build_only_settings_change_the_build_digest_not_the_snapshot() {
    let dir = project(&[("voice01.wav", 4800), ("asset.wav", 4800)], &[("Tr1.txt", "こんにちは\n[SE: 波]\n"), ("profile", "profile"), ("catalog.yaml", "catalog"), ("otohane.yaml", "work_id: W\noutput: out\ntracks: [Tr1]\nscript: '{track}.txt'\naudio: {edit: 'voice{nn}.wav'}\nse_labels: labels.yaml\n")]);
    let root = dir.path();
    write(
        root,
        "labels.yaml",
        "波:\n  asset: wave\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -1\n  after_voice_gap_s: 0.5\n",
    );
    let catalog = [catalog_entry("wave", &root.join("asset.wav"))];
    let prepare = || prepare_with_catalog(root, "Tr1", "profile", &catalog).unwrap();
    let baseline = prepare();
    let cue = &baseline
        .script
        .lines
        .iter()
        .find(|line| matches!(line.kind, LineKind::Se { .. }))
        .unwrap()
        .id;

    write(root, "otohane.yaml", format!(
            "mute: [edit]\noutput: moved\nscript: '{{track}}.txt'\nwork_id: W\nse_labels: labels.yaml\naudio: {{edit: 'voice{{nn}}.wav'}}\ntracks:\n  - track: Tr1\n    se_gain_adjustments_db: {{'se:{cue}:1': -2}}\n"
        ));
    write(root, "labels.yaml", "波:\n  gain_db: -2\n  source_start_s: 0.0\n  source_end_s: 0.050\n  asset: wave\n  end_post_roll_s: 0.1\n");
    let changed = prepare();
    assert_eq!(changed.snapshot.identity(), baseline.snapshot.identity());
    assert_eq!(changed.snapshot.config(), baseline.snapshot.config());
    assert_eq!(changed.snapshot.se_labels(), baseline.snapshot.se_labels());
    assert_ne!(
        changed.build_settings_sha256,
        baseline.build_settings_sha256
    );
    let binding = &changed.labels.as_ref().unwrap().bindings["波"];
    assert_eq!(binding.gain_db, Some(-2.0));
    assert_eq!(
        binding.end_post_roll_s.as_ref().map(|s| s.as_str()),
        Some("0.1")
    );
    assert_eq!(
        changed.se_gain_adjustments.keys().next().unwrap().as_str(),
        format!("se:{cue}:1")
    );
    let work = changed.load_build_work(root).unwrap();
    assert_eq!(work.mute, [Role::Edit]);
    assert_eq!(work.output, root.join("moved"));
    assert!(baseline
        .load_build_work(root)
        .unwrap_err()
        .to_string()
        .contains("work settings changed during build preparation"));

    for content in [
        "波:\n  asset: wave\n  source_start_s: 0.01\n  source_end_s: 0.05\n",
        "波:\n  asset: wave\n  source_start_s: 0\n  source_end_s: 0.06\n",
        "波:\n  asset: wave\n  spans_performed_sound: true\n",
    ] {
        write(root, "labels.yaml", content);
        assert_ne!(prepare().snapshot.identity(), changed.snapshot.identity());
    }
    write(root, "labels.yaml", "波:\n  asset: missing\n");
    assert!(prepare_with_catalog(root, "Tr1", "profile", &catalog).is_err());
    let pattern = |at: &str| {
        format!(
            "波:\n  patterns:\n    - layers:\n        - {{asset: wave, source_start_s: 0, source_end_s: 0.02, at_s: 0}}\n        - {{asset: wave, source_start_s: 0, source_end_s: 0.02, at_s: {at}}}\n"
        )
    };
    write(root, "labels.yaml", pattern("0.001"));
    let offset_a = prepare();
    write(root, "labels.yaml", pattern("0.002"));
    let offset_b = prepare();
    assert_ne!(offset_a.snapshot.se_labels(), offset_b.snapshot.se_labels());
    write(root, "labels.yaml", "波:\n  default_length_s: 0.1\n  repeat_gap_s: 1.5\n  patterns:\n    - layers:\n        - {asset: wave, source_start_s: 0, source_end_s: 0.02, at_s: 0}\n        - {asset: wave, source_start_s: 0, source_end_s: 0.02, at_s: 0.002, gain_db: -3}\n");
    let tuned = prepare();
    assert_eq!(tuned.snapshot.se_labels(), offset_b.snapshot.se_labels());
    assert_eq!(tuned.snapshot.identity(), offset_b.snapshot.identity());
    assert_ne!(tuned.build_settings_sha256, offset_b.build_settings_sha256);

    let gap = |value: &str| {
        format!(
            "波:\n  asset: wave\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: -1\n{value}"
        )
    };
    let mut previous: Option<otohane_io::work::PreparedTrack> = None;
    for (field, expected) in [
        ("", None),
        ("  after_se_gap_s: 0\n", Some("0")),
        ("  after_se_gap_s: 0.5\n", Some("0.5")),
    ] {
        write(root, "labels.yaml", gap(field));
        let track = prepare();
        let binding = &track.labels.as_ref().unwrap().bindings["波"];
        assert_eq!(
            binding.after_se_gap_s.as_ref().map(|s| s.as_str()),
            expected
        );
        if let Some(base) = &previous {
            assert_eq!(track.snapshot.identity(), base.snapshot.identity());
            assert_eq!(track.snapshot.se_labels(), base.snapshot.se_labels());
            assert_ne!(track.build_settings_sha256, base.build_settings_sha256);
        }
        previous = Some(track);
    }
    for bad in ["  after_se_gap_s: -0.5\n", "  after_se_gap_s: soon\n"] {
        write(root, "labels.yaml", gap(bad));
        assert!(prepare_with_catalog(root, "Tr1", "profile", &catalog).is_err());
    }
}

pub(super) fn discontinuous_pause_bounds_are_build_only() {
    use otohane_io::work::{AuditionWork, PauseBoundsConfig};

    let dir = project(
        &[("voice.wav", 4800)],
        &[("script.txt", "台詞です\n"), ("profile", "{}")],
    );
    let root = dir.path();
    let set = |setting: &str| {
        write(
            root,
            "otohane.yaml",
            format!(
                "work_id: W\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {{edit: voice.wav}}\n{setting}"
            ),
        );
    };
    let prepare = |work: &Work| {
        prepare_track(
            work,
            "Tr1",
            prepare_options(root.join("profile"), None, &[]),
        )
        .unwrap()
    };
    set("");
    let unset = Work::load(root).unwrap();
    assert_eq!(unset.discontinuous_pause_s, None);
    let baseline = prepare(&unset);
    let mut previous = baseline.build_settings_sha256;
    for (min_s, max_s) in [(0.0, 0.0), (0.5, 2.0), (0.5, 3.0)] {
        set(&format!(
            "discontinuous_pause_s: {{min_s: {min_s}, max_s: {max_s}}}\n"
        ));
        let work = Work::load(root).unwrap();
        assert_eq!(
            work.discontinuous_pause_s,
            Some(PauseBoundsConfig { min_s, max_s })
        );
        let track = prepare(&work);
        assert_eq!(work.config_sha256, unset.config_sha256);
        assert_eq!(track.snapshot.identity(), baseline.snapshot.identity());
        assert_ne!(track.build_settings_sha256, previous);
        previous = track.build_settings_sha256;
        assert_eq!(AuditionWork::load(root).unwrap().projects, ["W_Tr1"]);
    }
    set("discontinuous_pause_s: null");
    assert_eq!(Work::load(root).unwrap().discontinuous_pause_s, None);
    for fields in [
        "min_s: -.inf, max_s: 2",
        "min_s: .nan, max_s: 2",
        "min_s: 0, max_s: .inf",
        "min_s: 0, max_s: .nan",
        "min_s: -0.1, max_s: 2",
        "min_s: 2, max_s: 1",
        "min_s: 0",
        "min_s: 0, max_s: 1, other: 3",
    ] {
        set(&format!("discontinuous_pause_s: {{{fields}}}"));
        assert_eq!(
            Work::load(root).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }
    set("discontinuous_pause_typo_s: {min_s: 1, max_s: 2}");
    assert!(AuditionWork::load(root).is_err());
}

pub(super) fn build_settings_are_scoped_to_track_gain_adjustments() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let catalog = two_track_files(root);
    write(root, "otohane.yaml", two_track_config("placeholder", None));
    let cue = Script::load(&root.join("Tr2.txt")).unwrap().lines[1]
        .id
        .clone();
    let save_config = |gain: Option<f64>| write(root, "otohane.yaml", two_track_config(&cue, gain));
    let pair = || {
        (
            prepare_build_track(root, &catalog, "Tr1"),
            prepare_build_track(root, &catalog, "Tr2"),
        )
    };

    save_config(None);
    let baseline = pair();
    let check_changes = |settings: [bool; 2], snapshots: [bool; 2]| {
        let current = pair();
        for (index, (current, base)) in [(&current.0, &baseline.0), (&current.1, &baseline.1)]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                current.build_settings_sha256 != base.build_settings_sha256,
                settings[index],
                "track {index} settings"
            );
            assert_eq!(
                current.snapshot.identity() != base.snapshot.identity(),
                snapshots[index],
                "track {index} snapshot"
            );
        }
    };
    let equivalent = "# reordered\nediting_profile: profile.json\nse_labels: labels.yaml\naudio: {edit: 'voice{nn}.wav'}\nscript: '{track}.txt'\noutput: out\nwork_id: W\ntracks:\n  - {track: Tr1}\n  - track: Tr2\n    se_gain_adjustments_db: {}\n";

    for gain in [4.0, 6.0] {
        save_config(Some(gain));
        check_changes([false, true], [false; 2]);
    }
    save_config(None);
    assert_eq!(
        pair().1.build_settings_sha256,
        baseline.1.build_settings_sha256
    );

    save_config(Some(0.0));
    let zero = pair();
    assert_eq!(
        zero.0.build_settings_sha256,
        baseline.0.build_settings_sha256
    );
    assert_ne!(
        zero.1.build_settings_sha256,
        baseline.1.build_settings_sha256
    );
    save_config(Some(-0.0));
    let negative_zero = pair();
    assert_eq!(
        negative_zero.1.build_settings_sha256,
        zero.1.build_settings_sha256
    );
    assert_eq!(
        negative_zero.1.snapshot.identity(),
        zero.1.snapshot.identity()
    );

    let tr1_config = two_track_config(&cue, None).replace(
        "  - Tr1\n",
        &format!(
            "  - track: Tr1\n    se_gain_adjustments_db: {{'se:{}:0': 4.0}}\n",
            Script::load(&root.join("Tr1.txt")).unwrap().lines[1].id
        ),
    );
    for (config, expected) in [
        (equivalent.to_owned(), [false; 2]),
        (tr1_config, [true, false]),
        (two_track_config(&cue, None).replace("output: out", "output: moved"), [true; 2]),
        (two_track_config(&cue, None).replace("se_labels: labels.yaml", "mute: [edit]\nse_labels: labels.yaml"), [true; 2]),
        (two_track_config(&cue, None).replace(
            "editing_profile: profile.json",
            "continuous_se_onset: require_voice_overlap\nediting_profile: profile.json\ndiscontinuous_pause_s: {min_s: 0, max_s: 0.5}",
        ), [true; 2]),
    ] {
        write(root, "otohane.yaml", config);
        check_changes(expected, [false; 2]);
    }

    save_config(None);
    let original_labels = two_track_labels();
    write(
        root,
        "labels.yaml",
        format!("# reordered and decimal-equivalent\n{original_labels}")
            .replace("source_end_s: 0.05", "source_end_s: 0.0500"),
    );
    check_changes([false; 2], [false; 2]);

    for (from, to, changed) in [
        (-24, -18, [false, true]),
        (-22, -18, [true, false]),
        (-20, -18, [true, true]),
        (-30, -10, [false; 2]),
    ] {
        write(
            root,
            "labels.yaml",
            two_track_labels().replace(&format!("gain_db: {from}"), &format!("gain_db: {to}")),
        );
        check_changes(changed, [false; 2]);
    }

    write(
        root,
        "labels.yaml",
        original_labels.replace(
            "exclusive2:\n  asset: exclusive2",
            "exclusive2:\n  asset: shared",
        ),
    );
    check_changes([false, true], [true; 2]);

    write(
        root,
        "labels.yaml",
        two_track_labels().replace("shared:\n", "shared:\n  spans_performed_sound: true\n"),
    );
    check_changes([true; 2], [true; 2]);

    write(root, "labels.yaml", two_track_labels());
    save_config(Some(f64::NAN));
    let error = Work::load(root).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    save_config(None);
    write(
        root,
        "labels.yaml",
        two_track_labels().replace("gain_db: -20", "gain_db: .nan"),
    );
    assert_eq!(
        prepare_with_catalog(root, "Tr1", "profile.json", &catalog)
            .err()
            .unwrap()
            .kind(),
        std::io::ErrorKind::InvalidData
    );
}

pub(super) fn every_se_build_setting_is_bound_to_referencing_track() {
    let dir = project(
        &[("voice.wav", 4800), ("a.wav", 4800), ("b.wav", 4800)],
        &[],
    );
    let root = dir.path();
    let catalog = [
        catalog_entry("a", &root.join("a.wav")),
        catalog_entry("b", &root.join("b.wav")),
    ];
    write(root, "profile", "profile");
    write(root, "catalog.yaml", "catalog");
    write(root, "script.txt", "こんにちは\n[SE: used]\n");
    write(root, "otohane.yaml", "work_id: W\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: voice.wav}\nse_labels: labels.yaml\n");
    let prepare = || prepare_with_catalog(root, "Tr1", "profile", &catalog).unwrap();
    let base = "used:\n  asset: a\n  source_start_s: 0.01\n  source_end_s: 0.05\n  gain_db: -20\n  after_voice_gap_s: 0.1\n  after_se_gap_s: 0.1\n  end_post_roll_s: 0.1\n";
    let vocabulary = "used:\n  asset: a\n  source_start_s: 0.01\n  source_end_s: 0.05\n  vocabulary_gain_db: -20\n  vocabulary_reference_lufs: -24\n";
    let pattern = "used:\n  default_length_s: 0.5\n  repeat_gap_s: 0.5\n  patterns:\n    - layers:\n        - {asset: a, source_start_s: 0.01, source_end_s: 0.05, at_s: 0}\n        - {asset: a, source_start_s: 0.01, source_end_s: 0.05, at_s: 0.1, gain_db: -20}\n";
    type SettingChange<'a> = (&'a str, &'a str, bool);
    let cases: &[(&str, &[SettingChange<'_>])] = &[
        (
            base,
            &[
                ("gain_db: -20", "gain_db: -18", false),
                ("after_voice_gap_s: 0.1", "after_voice_gap_s: 0.2", false),
                ("after_se_gap_s: 0.1", "after_se_gap_s: 0.2", false),
                ("end_post_roll_s: 0.1", "end_post_roll_s: 0.2", false),
                ("asset: a", "asset: b", true),
                (
                    "  gain_db: -20",
                    "  gain_db: -20\n  spans_performed_sound: true",
                    true,
                ),
            ],
        ),
        (
            vocabulary,
            &[
                ("vocabulary_gain_db: -20", "vocabulary_gain_db: -18", false),
                (
                    "vocabulary_reference_lufs: -24",
                    "vocabulary_reference_lufs: -22",
                    false,
                ),
            ],
        ),
        (
            pattern,
            &[
                ("default_length_s: 0.5", "default_length_s: 0.7", false),
                ("repeat_gap_s: 0.5", "repeat_gap_s: 0.7", false),
                ("gain_db: -20", "gain_db: -18", false),
                ("at_s: 0.1", "at_s: 0.2", true),
                ("source_start_s: 0.01", "source_start_s: 0.02", true),
                ("source_end_s: 0.05", "source_end_s: 0.06", true),
            ],
        ),
    ];
    for &(labels, cases) in cases {
        write(root, "labels.yaml", labels);
        let baseline = prepare();
        for &(old, new, snapshot_changes) in cases {
            write(root, "labels.yaml", labels.replace(old, new));
            let changed = prepare();
            assert_ne!(
                changed.build_settings_sha256, baseline.build_settings_sha256,
                "{old}"
            );
            assert_eq!(
                changed.snapshot.identity() != baseline.snapshot.identity(),
                snapshot_changes,
                "{old}"
            );
        }
    }
}

pub(super) fn build_settings_guard_rejects_changes_during_preparation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let catalog = two_track_files(root);
    let cue = Script::load(&root.join("Tr2.txt")).unwrap().lines[1]
        .id
        .clone();
    let config = two_track_config(&cue, None);
    for changed in [
        two_track_config(&cue, Some(4.0)),
        format!("{config}\n# raw byte change\n"),
    ] {
        write(root, "otohane.yaml", &config);
        let baseline = prepare_build_track(root, &catalog, "Tr1");
        write(root, "otohane.yaml", changed);
        assert!(baseline
            .load_build_work(root)
            .unwrap_err()
            .to_string()
            .contains("work settings changed during build preparation"));
        let fresh = prepare_build_track(root, &catalog, "Tr1");
        assert_eq!(fresh.build_settings_sha256, baseline.build_settings_sha256);
        assert!(fresh.load_build_work(root).is_ok());
    }
    let labels = two_track_labels();
    for (original, changed) in [
        (
            labels.to_owned(),
            labels.replace("gain_db: -24", "gain_db: -18"),
        ),
        (
            format!("{labels}\n# raw label byte change\n"),
            format!("{labels}\n# another comment\n"),
        ),
    ] {
        write(root, "labels.yaml", original);
        let baseline = prepare_build_track(root, &catalog, "Tr1");
        write(root, "labels.yaml", changed);
        assert!(baseline.load_build_work(root).is_ok());
        let fresh = prepare_build_track(root, &catalog, "Tr1");
        assert_eq!(fresh.build_settings_sha256, baseline.build_settings_sha256);
        assert_eq!(fresh.snapshot.identity(), baseline.snapshot.identity());
    }
}

type BuildOnly = (i32, u8, u8, Option<u8>, bool);

fn build_only() -> impl proptest::strategy::Strategy<Value = BuildOnly> {
    use proptest::prelude::*;
    (
        -300_i32..=0,
        0_u8..20,
        0_u8..20,
        prop::option::of(0_u8..20),
        any::<bool>(),
    )
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]

    #[test]
    fn build_only_values_never_reach_the_snapshot_and_always_reach_the_build_digest(
        settings in proptest::array::uniform2(build_only()),
    ) {
        let dir = project(&[("voice01.wav", 4800), ("asset.wav", 4800)], &[("Tr1.txt", "こんにちは\n[SE: 波]\n"), ("profile", "profile"), ("catalog.yaml", "catalog")]);
        let root = dir.path();
        let catalog = [catalog_entry("wave", &root.join("asset.wav"))];
        let prepared = settings.map(|(gain, after_voice, post_roll, after_se, mute)| {
            let tenths = |value: u8| f64::from(value) / 10.0;
            write(root, "otohane.yaml", format!(
                "work_id: W\noutput: out{post_roll}\ntracks: [Tr1]\nscript: '{{track}}.txt'\naudio: {{edit: 'voice{{nn}}.wav'}}\nse_labels: labels.yaml\n{}",
                if mute { "mute: [edit]\n" } else { "" },
            ));
            write(root, "labels.yaml", format!(
                "波:\n  asset: wave\n  source_start_s: 0\n  source_end_s: 0.05\n  gain_db: {}\n  after_voice_gap_s: {}\n  end_post_roll_s: {}\n{}",
                f64::from(gain) / 10.0,
                tenths(after_voice),
                tenths(post_roll),
                after_se.map(|gap| format!("  after_se_gap_s: {}\n", tenths(gap))).unwrap_or_default(),
            ));
            prepare_with_catalog(root, "Tr1", "profile", &catalog).unwrap()
        });
        proptest::prop_assert_eq!(prepared[0].snapshot.identity(), prepared[1].snapshot.identity());
        proptest::prop_assert_eq!(
            prepared[0].build_settings_sha256 == prepared[1].build_settings_sha256,
            settings[0] == settings[1]
        );
    }
}
