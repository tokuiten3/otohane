use otohane_io::script::CueMode;
use otohane_io::script::LineKind;
use otohane_io::script::Script;
use otohane_io::se::CatalogEntry;
use otohane_io::se::Labels;
use otohane_io::se::Material;
use otohane_io::snapshot::ProfileInput;
use otohane_io::work::Profile;
use otohane_io::work::Work;
use std::fs;

use super::fixtures::{catalog_entry, prepare_options, prepare_track, project, wav, write};

pub(super) fn work_script_and_se_bindings() {
    let dir = project(
        &[("voice01.wav", 4800), ("asset.wav", 4800)],
        &[(
            "Tr1.txt",
            "こんにちは\n[ト書き: 静かに]\n[演技: 囁き]\n[SE: 波、以降]\n[SE: 波、停止]\n",
        )],
    );
    let root = dir.path();
    write(
        root,
        "labels.yaml",
        "波:\n  asset: wave\n  source_start_s: 0.00003125\n  source_end_s: 0.05\n  spans_performed_sound: false\n",
    );
    write(root, "otohane.yaml", "work_id: WORK\noutput: output\ntracks: [Tr1]\nscript: '{track}.txt'\naudio:\n  edit: 'voice{nn}.wav'\nse_labels: labels.yaml\n");
    write(root, "profile.json", b"profile");
    write(root, "catalog.yaml", b"catalog");
    let original = fs::read(root.join("voice01.wav")).unwrap();
    let work = Work::load(root).unwrap();
    assert!(matches!(work.profile, Profile::DistributedDefault));
    assert_eq!(work.tracks[0].project_id, "WORK_Tr1");
    let script = Script::load(&work.tracks[0].script).unwrap();
    assert!(matches!(script.lines[0].kind, LineKind::Dialogue(_)));
    assert!(matches!(script.lines[1].kind, LineKind::StageDirection(_)));
    assert!(matches!(script.lines[2].kind, LineKind::Performance(_)));
    assert!(matches!(
        &script.lines[3].kind,
        LineKind::Se {
            mode: CueMode::Start,
            ..
        }
    ));
    assert!(
        matches!(&script.lines[4].kind,LineKind::Se{mode:CueMode::Stop,linked_start:Some(id),..} if id==&script.lines[3].id)
    );
    let labels = Labels::load(
        work.se_labels.as_ref().unwrap(),
        &[catalog_entry("wave", &root.join("asset.wav"))],
    )
    .unwrap();
    let binding = &labels.bindings["波"];
    if let Material::Asset(layer) = &binding.material {
        assert_eq!((layer.start, layer.end), (2, 2400));
    } else {
        panic!("wrong material")
    }
    let catalog = [catalog_entry("wave", &root.join("asset.wav"))];
    let prepare = || {
        prepare_track(
            &work,
            "Tr1",
            prepare_options(
                root.join("profile.json"),
                Some(root.join("catalog.yaml")),
                &catalog,
            ),
        )
    };
    let error = prepare().err().expect("short loop cannot be inspected");
    assert!(error.to_string().contains("継続SE「波」"), "{error}");
    fs::write(&work.tracks[0].script, "こんにちは\n[SE: 波]\n").unwrap();
    let script = Script::load(&work.tracks[0].script).unwrap();
    let prepared = prepare().unwrap();
    assert_eq!(
        prepared.snapshot.source_binding().source_id().as_str(),
        prepared.snapshot.bundle().edit().id().as_str()
    );
    assert_eq!(
        prepared.snapshot.se_labels().unwrap().to_hex(),
        labels.sha256
    );
    assert_eq!(prepared.snapshot.script().to_hex(), script.sha256);
    use otohane_plan::{
        observation::{
            Observation, ObservationAbsence, ObservationInput, ObservationKind, ObservationState,
            ObservationSubject, ObservationValue,
        },
        snapshot::AudioRole,
    };
    let observation = Observation::new(
        ObservationInput {
            provenance: None,
            id: "marker-absent".into(),
            snapshot_id: prepared.snapshot.identity(),
            subject: ObservationSubject {
                role: AudioRole::Marker,
                media_id: None,
                range: prepared.snapshot.bundle().extent(),
            },
            method: None,
            origin: None,
            state: ObservationState::<ObservationValue>::NotObserved {
                requested: ObservationKind::Marker,
                reason: ObservationAbsence::NotRequested,
            },
        },
        &prepared.snapshot,
    )
    .unwrap();
    assert_eq!(observation.snapshot_id(), prepared.snapshot.identity());
    assert_eq!(fs::read(root.join("voice01.wav")).unwrap(), original);
    write(
        root,
        "labels.yaml",
        "波: {asset: wave, gain_db: -1}
",
    );
    let changed = prepare().unwrap();
    assert_ne!(prepared.snapshot.identity(), changed.snapshot.identity());
    assert_ne!(prepared.snapshot.se_labels(), changed.snapshot.se_labels());
    let mut audio_bytes = fs::read(root.join("asset.wav")).unwrap();
    let last = audio_bytes.len() - 1;
    audio_bytes[last] = 1;
    write(root, "asset.wav", audio_bytes);
    let mismatch = prepare();
    assert!(mismatch.is_err());
    let updated_catalog = [catalog_entry("wave", &root.join("asset.wav"))];
    let profile = ProfileInput {
        id: "default".into(),
        version: "v1".into(),
        path: root.join("profile.json"),
    };
    let catalog_path = root.join("catalog.yaml");
    let prepare_updated = || {
        prepare_track(
            &work,
            "Tr1",
            prepare_options(
                profile.path.clone(),
                Some(catalog_path.clone()),
                &updated_catalog,
            ),
        )
        .unwrap()
    };
    let asset_changed = prepare_updated();
    assert_ne!(
        changed.snapshot.identity(),
        asset_changed.snapshot.identity()
    );
    let track = &work.tracks[0];
    let verify = |prepared: &otohane_io::work::PreparedTrack| {
        prepared.verify_reusable_inputs(&work, track, &profile, Some(&catalog_path))
    };
    let rejects = |result: std::io::Result<()>, role: &str| {
        let error = result.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(role), "{error}");
    };
    verify(&asset_changed).unwrap();
    let labels_path = work.se_labels.as_deref().unwrap();
    for (path, error, replacement) in [
        (track.script.as_path(), Some("script"), None),
        (profile.path.as_path(), Some("editing profile"), None),
        (catalog_path.as_path(), Some("SE catalog"), None),
        (work.config.as_path(), None, None),
        (labels_path, None, None),
        (labels_path, Some("SE labels"), Some("波:\n  asset: wave\n  gain_db: -1\n  spans_performed_sound: true\n")),
        (labels_path, Some("SE labels"), Some("波:\n  asset: missing\n  gain_db: -1\n")),
        (labels_path, Some("SE labels"), Some("波:\n  asset: wave\n  source_start_s: 0\n  source_end_s: 0.02\n")),
        (work.config.as_path(), Some("work config"), Some("work_id: WORK\noutput: output\ntracks: [Tr1]\nscript: 'other{n}.txt'\naudio:\n  edit: 'voice{nn}.wav'\nse_labels: labels.yaml\n")),
    ] {
        let original = fs::read(path).unwrap();
        let appended = || [original.as_slice(), b"\n"].concat();
        fs::write(path, replacement.map_or_else(appended, |text| text.as_bytes().to_vec())).unwrap();
        match error {
            Some(role) => rejects(verify(&asset_changed), role),
            None => verify(&asset_changed).unwrap(),
        }
        fs::write(path, original).unwrap();
        verify(&asset_changed).unwrap();
    }
    let vocabulary_path = root.join("vocabulary.yaml");
    let vocabulary = b"schema: biz.se-vocabulary.v1\nitems: []\n";
    fs::write(&vocabulary_path, vocabulary).unwrap();
    rejects(verify(&asset_changed), "SE vocabulary");
    let with_vocabulary = prepare_updated();
    verify(&with_vocabulary).unwrap();
    fs::write(&vocabulary_path, [vocabulary.as_slice(), b"\n"].concat()).unwrap();
    rejects(verify(&with_vocabulary), "SE vocabulary");
    fs::write(&vocabulary_path, vocabulary).unwrap();
    verify(&with_vocabulary).unwrap();
    fs::remove_file(vocabulary_path).unwrap();
    rejects(verify(&with_vocabulary), "SE vocabulary");
    verify(&asset_changed).unwrap();
}

pub(super) fn se_ranges_are_checked_in_source_frames() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.yaml");
    let audio = dir.path().join("asset.wav");
    for (frames, start, end, accepted) in [
        (4800, "0", "0.1", true),
        (102905, "0", "2.143854166666667", true),
        (4804, "0", "0.10009375", false),
        (4804, "0", "0.100093751", false),
        (4800, "0.099999", "0.1", false),
        (4800, "0.05", "0.05", false),
        (4800, "0.05", "0.04", false),
    ] {
        wav(&audio, frames);
        let entry = CatalogEntry {
            frames: frames.into(),
            ..catalog_entry("a", &audio)
        };
        fs::write(&path, format!(
            "wave:\n  patterns:\n    - layers:\n        - {{asset: a, source_start_s: {start}, source_end_s: {end}, at_s: 0}}\n"
        )).unwrap();
        let result = Labels::load(&path, &[entry]);
        if accepted {
            let labels = result.unwrap();
            let Material::Patterns(p) = &labels.bindings["wave"].material else {
                panic!()
            };
            assert_eq!((p[0][0].start, p[0][0].end), (0, frames.into()));
        } else {
            let error = result.unwrap_err().to_string();
            for detail in [
                "wave",
                "pattern 1, layer 1",
                "asset \"a\"",
                &format!("source_start_s={start}"),
                &format!("source_end_s={end}"),
                &format!("{} s ({frames} frames)", f64::from(frames) / 48000.0),
                "SE range too short or out of bounds",
            ] {
                assert!(error.contains(detail), "{error}");
            }
        }
    }
}

pub(super) fn continuous_cue_errors_identify_the_script_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    for (text, expected) in [
        (
            "\n[SE: wave、以降]\n\n[SE: wave、以降]",
            "line 4, \"wave\": continuous SE already started at line 2",
        ),
        (
            "\n[SE: wave、停止]",
            "line 2, \"wave\": continuous SE stop has no matching start",
        ),
        (
            "\n[SE: wave、以降]",
            "line 2, \"wave\": continuous SE has no matching stop",
        ),
    ] {
        fs::write(&path, text).unwrap();
        assert!(Script::load(&path)
            .unwrap_err()
            .to_string()
            .contains(expected));
    }
}

pub(super) fn patterns_preserve_relative_seconds_and_validate_first_layer() {
    let dir = project(&[("asset.wav", 4800)], &[]);
    let root = dir.path();
    let cat = [catalog_entry("a", &root.join("asset.wav"))];
    let path = root.join("labels.yaml");
    let yaml="door:\n  patterns:\n    - layers:\n        - {asset: a, source_start_s: 0, source_end_s: 0.05, at_s: 0}\n        - {asset: a, source_start_s: 0.02, source_end_s: 0.05, at_s: 0.015, gain_db: -1}\n  default_length_s: 0.1\n  repeat_gap_s: 1.5\n  spans_performed_sound: true\n";
    fs::write(&path, yaml).unwrap();
    let labels = Labels::load(&path, &cat).unwrap();
    match &labels.bindings["door"].material {
        Material::Patterns(patterns) => {
            assert_eq!(patterns[0][1].at_s.as_str(), "0.015");
            assert_eq!(patterns[0][1].gain_db, Some(-1.0));
        }
        Material::Asset(_) => panic!("expected patterns"),
    }
    assert!(labels.bindings["door"].spans_performed_sound);
    fs::write(&path, yaml.replacen("at_s: 0}", "at_s: 0.001}", 1)).unwrap();
    assert!(Labels::load(&path, &cat).is_err());
}

pub(super) fn yaml_decimal_seconds_keep_precision_before_ties_even_rounding() {
    let dir = project(&[("asset.wav", 4800)], &[]);
    let root = dir.path();
    let entry = catalog_entry("a", &root.join("asset.wav"));
    let labels = root.join("labels.yaml");
    fs::write(
        &labels,
        "x: {asset: a, source_start_s: 0.000031249999999999999999999, source_end_s: 0.05}\n",
    )
    .unwrap();
    let parsed = Labels::load(&labels, &[entry]).unwrap();
    match &parsed.bindings["x"].material {
        Material::Asset(layer) => assert_eq!(layer.start, 1),
        Material::Patterns(_) => panic!("wrong material"),
    }
}

pub(super) fn asset_labels_reject_pattern_only_duration_fields() {
    let dir = project(&[("asset.wav", 4800)], &[]);
    let root = dir.path();
    let entry = catalog_entry("a", &root.join("asset.wav"));
    let path = root.join("labels.yaml");
    for (fields, valid) in [
        ("default_length_s: 1.5", false),
        ("repeat_gap_s: 1.5", false),
        ("repeat_gap_s: null", false),
        ("default_length_s: null", true),
    ] {
        fs::write(&path, format!("x: {{asset: a, {fields}}}\n")).unwrap();
        let result = Labels::load(&path, std::slice::from_ref(&entry));
        if valid {
            assert!(result.unwrap().bindings["x"].default_length_s.is_none());
        } else {
            assert!(result.is_err(), "{fields}");
        }
    }
}

pub(super) fn vocabulary_gain_fields_are_checked_when_loading_labels_and_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let asset = root.join("asset.wav");
    wav(&asset, 4800);
    let path = root.join("labels.yaml");
    let catalog_path = root.join("catalog.yaml");
    let catalog = [catalog_entry("a", &asset)];
    fs::write(
        &catalog_path,
        format!(
            "materials: [{{id: a, path: asset.wav, content_sha256: {}}}]",
            catalog[0].sha256
        ),
    )
    .unwrap();
    fs::write(
        &path,
        "default: {asset: a, vocabulary_gain_db: -4.5}\ncustom: {asset: a, vocabulary_gain_db: -4.5, vocabulary_reference_lufs: -46}\nlegacy: {asset: a, gain_db: -4.5}\nunset: {asset: a}\n",
    )
    .unwrap();
    let assets = otohane_io::se::load_catalog(&catalog_path, &path).unwrap();
    let labels = Labels::load(&path, &assets).unwrap();
    let bindings = &labels.bindings;
    assert_eq!(bindings["default"].vocabulary_gain_db, Some(-4.5));
    assert_eq!(
        bindings["default"].word_gain_db(-34.46).unwrap(),
        Some(-4.5)
    );
    assert_eq!(bindings["custom"].vocabulary_reference_lufs, Some(-46.0));
    assert_eq!(bindings["custom"].word_gain_db(-56.0).unwrap(), Some(-14.5));
    assert_eq!(bindings["legacy"].word_gain_db(-56.0).unwrap(), Some(-4.5));
    assert_eq!(bindings["unset"].word_gain_db(-56.0).unwrap(), None);

    for (fields, expected) in [
        (
            "gain_db: 0, vocabulary_gain_db: -1",
            "gain_db and vocabulary_gain_db are mutually exclusive",
        ),
        (
            "vocabulary_reference_lufs: -34.46",
            "vocabulary_reference_lufs requires vocabulary_gain_db",
        ),
        (
            "vocabulary_gain_db: .nan",
            "vocabulary_gain_db must be a finite number",
        ),
        (
            "vocabulary_gain_db: -1, vocabulary_reference_lufs: -.inf",
            "vocabulary_reference_lufs must be a finite number",
        ),
    ] {
        fs::write(&path, format!("x: {{asset: a, {fields}}}\n")).unwrap();
        let label_error = Labels::load(&path, &catalog).unwrap_err();
        let catalog_error = otohane_io::se::load_catalog(&catalog_path, &path).unwrap_err();
        for error in [label_error, catalog_error] {
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}

pub(super) fn empty_labels_bind_the_snapshot_without_a_catalog() {
    let dir = project(&[("voice.wav", 4800)], &[("script", "こんにちは"), ("profile", "default"), ("labels.yaml", "# SEなし\n"), ("otohane.yaml", "work_id: W\noutput: out\ntracks: [Tr1]\nscript: script\naudio: {edit: voice.wav}\nse_labels: labels.yaml\n")]);
    let root = dir.path();
    let prepared = prepare_track(
        &Work::load(root).unwrap(),
        "Tr1",
        prepare_options(root.join("profile"), None, &[]),
    )
    .unwrap();
    let labels = prepared.labels.unwrap();
    assert!(labels.bindings.is_empty());
    assert_eq!(
        prepared.snapshot.se_labels().unwrap().to_hex(),
        labels.sha256
    );
}
pub(super) fn numeric_field_names_are_valid_se_labels() {
    let dir = project(&[("asset.wav", 4800)], &[]);
    let root = dir.path();
    let entry = catalog_entry("a", &root.join("asset.wav"));
    let path = root.join("labels.yaml");
    fs::write(
        &path,
        "gain_db: {asset: a, gain_db: -1}\nat_s: {asset: a}\nsource_start_s: {asset: a}\n",
    )
    .unwrap();
    let labels = Labels::load(&path, std::slice::from_ref(&entry)).unwrap();
    assert_eq!(labels.bindings.len(), 3);
    fs::write(&path, "gain_db: {asset: a, gain_db: .nan}\n").unwrap();
    assert!(Labels::load(&path, &[entry]).is_err());
}

pub(super) fn standalone_se_event_gap_override_validates_by_mode() {
    use otohane_io::script::Script;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.yaml");
    let doc = |mode: &str, block_limit: u64, extra: &str| {
        format!(
            r#"schema: voice.script.v1
variant: recording
next_ids: {{block: {block_limit}, se: 2}}
cast: {{a: {{}}}}
timeline:
  - {{id: b0001, kind: utterance, speaker: a, text: 前です}}
  - {{id: b0002, kind: se_event, mode: {mode}{extra}, se: {{id: se0001, label: bell}}}}
  - {{id: b0003, kind: utterance, speaker: a, text: 後です}}
"#
        )
    };
    std::fs::write(&path, doc("standalone_gap", 4, ", gap_override_s: 0.45")).unwrap();
    let script = Script::load(&path).unwrap();
    assert!(script.events["se0001"].standalone);
    assert_eq!(script.events["se0001"].gap_override_s, Some(0.45));

    for bad in [
        doc("concurrent_next", 4, ", gap_override_s: 0.45"),
        doc("standalone_gap", 4, ", gap_override_s: -0.1"),
        doc("standalone_gap", 3, ", gap_override_s: 0.45"),
    ] {
        std::fs::write(&path, bad).unwrap();
        assert!(Script::load(&path).is_err());
    }
}
