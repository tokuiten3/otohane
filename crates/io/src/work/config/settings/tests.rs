use super::*;
use crate::work::config::TrackOverrides;

fn parse_raw_result(tracks: &str) -> io::Result<RawWork> {
    parse_work(&format!(
        "work_id: W\noutput: out\nscript: script\naudio: {{edit: voice.wav}}\ntracks:\n{tracks}"
    ))
}

fn parse_raw(tracks: &str) -> RawWork {
    parse_raw_result(tracks).unwrap()
}

fn label_gain(track: &str) -> RawWork {
    parse_raw(&format!(
        "  - track: Tr1\n    se_label_gain_adjustments_db: {{{track}}}\n"
    ))
}

fn label_gain_map(raw: &RawWork, track: usize) -> &BTreeMap<String, f64> {
    let TrackSpec::Detailed(track) = &raw.tracks[track] else {
        panic!("expected detailed track");
    };
    &track.se_label_gain_adjustments_db
}

#[test]
fn label_gain_defaults_to_empty_and_accepts_empty_mapping() {
    assert!(matches!(
        parse_raw("  - Tr1\n").tracks[0],
        TrackSpec::Name(_)
    ));
    assert!(label_gain_map(&label_gain(""), 0).is_empty());
}

#[test]
fn label_gain_accepts_unicode_labels_and_integer_and_float_values() {
    let raw = label_gain("'足音': 6, '衣擦れ　強': -3.5, ABC: 0.0");
    let map = label_gain_map(&raw, 0);
    assert_eq!(map["足音"], 6.0);
    assert_eq!(map["衣擦れ 強"], -3.5);
    assert_eq!(map["ABC"], 0.0);
}

#[test]
fn label_gain_normalizes_nfc_keys() {
    let raw = label_gain(r#""\u304c": 6"#);
    assert_eq!(label_gain_map(&raw, 0)["が"], 6.0);
}

#[test]
fn label_gain_normalizes_whitespace_keys() {
    let raw = label_gain("'  足音　  強  ': 6");
    assert_eq!(label_gain_map(&raw, 0)["足音 強"], 6.0);
}

#[test]
fn label_gain_rejects_exact_duplicate_keys() {
    let error = parse_work(
        "work_id: W\noutput: out\nscript: script\ntracks:\n  - track: Tr1\n    se_label_gain_adjustments_db:\n      足音: 6\n      足音: 3\n",
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn label_gain_rejects_normalized_duplicate_keys() {
    for mapping in [
        "'衣擦れ 強': 6, '衣擦れ　強': 3",
        r#""\u304c": 6, "か\u3099": 3"#,
        "'足音': 6, ' 足音 ': 6",
    ] {
        let error = parse_raw_result(&format!(
            "  - track: Tr1\n    se_label_gain_adjustments_db: {{{mapping}}}\n"
        ))
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{mapping}");
        assert!(error.to_string().contains("duplicate normalized SE label"));
    }
}

#[test]
fn label_gain_rejects_empty_and_whitespace_only_keys() {
    for mapping in [r#""": 6"#, "'  　': 6"] {
        let error = parse_raw_result(&format!(
            "  - track: Tr1\n    se_label_gain_adjustments_db: {{{mapping}}}\n"
        ))
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn label_gain_rejects_non_string_keys_and_non_numeric_values() {
    for mapping in ["123: 6", "'足音': '6'", "'足音': true", "'足音': null"] {
        let error = parse_raw_result(&format!(
            "  - track: Tr1\n    se_label_gain_adjustments_db: {{{mapping}}}\n"
        ))
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{mapping}");
    }
    let error =
        parse_raw_result("  - track: Tr1\n    se_label_gain_adjustments_db: null\n").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn label_gain_rejects_nonfinite_values() {
    for value in [".nan", ".inf", "-.inf"] {
        let error = parse_raw_result(&format!(
            "  - track: Tr1\n    se_label_gain_adjustments_db: {{足音: {value}}}\n"
        ))
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{value}");
    }
}

#[test]
fn label_gain_rejects_unrepresentable_gain() {
    for value in ["1e300", "-1e300"] {
        let error = parse_raw_result(&format!(
            "  - track: Tr1\n    se_label_gain_adjustments_db: {{足音: {value}}}\n"
        ))
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}

#[test]
fn label_gain_normalizes_negative_zero_and_preserves_explicit_zero() {
    let negative = label_gain("足音: -0.0");
    assert_eq!(
        label_gain_map(&negative, 0)["足音"].to_bits(),
        0.0_f64.to_bits()
    );
    assert!(label_gain_map(&negative, 0).contains_key("足音"));
    assert_ne!(
        build_work_settings_hash(&parse_raw("  - Tr1\n"), "Tr1").unwrap(),
        build_work_settings_hash(&label_gain("足音: 0.0"), "Tr1").unwrap()
    );
}

#[test]
fn label_gain_allows_same_label_on_different_tracks() {
    let raw = parse_raw(
        "  - track: Tr1\n    se_label_gain_adjustments_db: {足音: 6}\n  - track: Tr2\n    se_label_gain_adjustments_db: {足音: -6}\n",
    );
    assert_eq!(label_gain_map(&raw, 0)["足音"], 6.0);
    assert_eq!(label_gain_map(&raw, 1)["足音"], -6.0);
}

#[test]
fn label_gain_rejects_work_level_field() {
    let error = parse_work(
        "work_id: W\noutput: out\nscript: script\nse_label_gain_adjustments_db: {足音: 6}\ntracks: [Tr1]\n",
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn projection_preserves_target_label_gain_and_clears_foreign_maps() {
    let raw = parse_raw(
        "  - track: Tr1\n    se_label_gain_adjustments_db: {足音: 6}\n  - track: Tr2\n    se_gain_adjustments_db: {'se:a:0': 4}\n    se_label_gain_adjustments_db: {足音: -3}\n",
    );
    let tr1 = project_build_work(&raw, "Tr1").unwrap();
    assert_eq!(label_gain_map(&tr1, 0)["足音"], 6.0);
    assert!(label_gain_map(&tr1, 1).is_empty());
    let tr2 = project_build_work(&raw, "Tr2").unwrap();
    assert!(label_gain_map(&tr2, 0).is_empty());
    assert_eq!(label_gain_map(&tr2, 1)["足音"], -3.0);
    let TrackSpec::Detailed(track) = &tr2.tracks[1] else {
        panic!("expected detailed track");
    };
    assert_eq!(track.se_gain_adjustments_db["se:a:0"], 4.0);
}

#[test]
fn projection_normalizes_label_gain_and_preserves_explicit_zero() {
    let omitted = parse_raw("  - Tr1\n");
    let empty = label_gain("");
    assert_eq!(
        build_work_settings_hash(&omitted, "Tr1").unwrap(),
        build_work_settings_hash(&empty, "Tr1").unwrap()
    );
    let normalized = label_gain("' が ': 6");
    let equivalent = label_gain(r#""か\u3099": 6.0"#);
    assert_eq!(
        build_work_settings_hash(&normalized, "Tr1").unwrap(),
        build_work_settings_hash(&equivalent, "Tr1").unwrap()
    );
    assert_ne!(
        build_work_settings_hash(&omitted, "Tr1").unwrap(),
        build_work_settings_hash(&label_gain("足音: 0.0"), "Tr1").unwrap()
    );
}

#[test]
fn projection_clears_only_foreign_gain_adjustments() {
    let raw = parse_raw(
        "  - Tr1\n  - track: Tr2\n    se_gain_adjustments_db: {'se:a:0': 4.0}\n    se_label_gain_adjustments_db: {足音: -3.0}\n",
    );
    let projected = project_build_work(&raw, "Tr1").unwrap();
    let mut expected = raw.clone();
    expected.tracks[0] = TrackSpec::Detailed(Box::new(TrackOverrides {
        track: "Tr1".into(),
        ..TrackOverrides::default()
    }));
    if let TrackSpec::Detailed(track) = &mut expected.tracks[1] {
        track.clear_foreign_build_settings();
    } else {
        panic!("expected detailed track");
    }
    assert_eq!(
        crate::settings_hash::canonical_bytes(&projected).unwrap(),
        crate::settings_hash::canonical_bytes(&expected).unwrap()
    );
    let target = project_build_work(&raw, "Tr2").unwrap();
    let TrackSpec::Detailed(track) = &target.tracks[1] else {
        panic!("expected detailed track");
    };
    assert_eq!(track.se_gain_adjustments_db["se:a:0"], 4.0);
    assert_eq!(track.se_label_gain_adjustments_db["足音"], -3.0);
}

#[test]
fn projection_normalizes_shorthand_empty_gain_maps_and_empty_audio() {
    let shorthand = parse_raw("  - Tr1\n  - Tr2\n");
    let detailed = parse_raw(
        "  - {track: Tr1, audio: {}}\n  - track: Tr2\n    audio: {}\n    se_gain_adjustments_db: {}\n",
    );
    for track in ["Tr1", "Tr2"] {
        assert_eq!(
            build_work_settings_hash(&shorthand, track).unwrap(),
            build_work_settings_hash(&detailed, track).unwrap()
        );
    }
    let reordered = parse_raw("  - Tr2\n  - Tr1\n");
    assert_ne!(
        build_work_settings_hash(&shorthand, "Tr1").unwrap(),
        build_work_settings_hash(&reordered, "Tr1").unwrap()
    );
}

#[test]
fn projection_preserves_explicit_zero_gain() {
    let unset = parse_raw("  - Tr1\n");
    let zero = parse_raw("  - track: Tr1\n    se_gain_adjustments_db: {'se:a:0': 0.0}\n");
    assert_ne!(
        build_work_settings_hash(&unset, "Tr1").unwrap(),
        build_work_settings_hash(&zero, "Tr1").unwrap()
    );
}

#[test]
fn projection_preserves_null_overrides() {
    let hashes: Vec<_> = [
        "  - Tr1\n",
        "  - track: Tr1\n    script: null\n",
        "  - track: Tr1\n    script: other\n",
        "  - track: Tr1\n    audio: {edit: null}\n",
        "  - track: Tr1\n    audio: {edit: other.wav}\n",
        "  - track: Tr1\n    se_interpretation: null\n",
    ]
    .into_iter()
    .map(|tracks| build_work_settings_hash(&parse_raw(tracks), "Tr1").unwrap())
    .collect();
    let unique: BTreeSet<_> = hashes.iter().map(|hash| hash.to_hex()).collect();
    assert_eq!(unique.len(), hashes.len());
}

#[test]
fn projection_rejects_unknown_and_duplicate_targets() {
    let raw = parse_raw("  - Tr1\n");
    assert!(project_build_work(&raw, "missing").is_err());
    let duplicate = parse_raw("  - Tr1\n  - Tr1\n");
    assert!(project_build_work(&duplicate, "Tr1").is_err());
}

#[test]
fn build_work_hash_ignores_yaml_comments_and_key_order() {
    let a = parse_raw("  - Tr1\n  - track: Tr2\n    se_gain_adjustments_db: {'se:a:0': 4.0}\n");
    let b: RawWork = serde_yaml::from_str(
        "# comment\noutput: out\naudio: {edit: voice.wav}\nscript: script\ntracks:\n  - {track: Tr1}\n  - {se_gain_adjustments_db: {'se:a:0': 4}, track: Tr2}\nwork_id: W\n",
    )
    .unwrap();
    assert_eq!(
        build_work_settings_hash(&a, "Tr1").unwrap(),
        build_work_settings_hash(&b, "Tr1").unwrap()
    );
}

#[test]
fn overlay_gain_db_validation_and_build_settings_isolation() {
    let base = parse_raw("  - Tr1\n  - Tr2\n");
    let tr2_ducked = parse_raw("  - Tr1\n  - track: Tr2\n    overlay_gain_db: -8.0\n");
    assert_eq!(
        build_work_settings_hash(&base, "Tr1").unwrap(),
        build_work_settings_hash(&tr2_ducked, "Tr1").unwrap()
    );
    assert_ne!(
        build_work_settings_hash(&base, "Tr2").unwrap(),
        build_work_settings_hash(&tr2_ducked, "Tr2").unwrap()
    );
    let work_ducked =
        parse_raw_result("  - Tr1\n  - track: Tr2\n    overlay_gain_db: -0.0\n").unwrap();
    let TrackSpec::Detailed(tr2) = &work_ducked.tracks[1] else {
        panic!("expected detailed track");
    };
    assert_eq!(tr2.overlay_gain_db, Some(0.0));
    assert!(tr2.overlay_gain_db.unwrap().is_sign_positive());
    assert!(parse_raw_result("  - track: Tr1\n    overlay_gain_db: 1.0\n").is_err());
    assert!(parse_raw_result("  - track: Tr1\n    overlay_gain_db: -200.0\n").is_err());
    assert!(parse_raw_result("  - track: Tr1\n    overlay_gain_db: .nan\n").is_err());
    assert!(parse_raw_result("  - track: Tr1\n    overlay_gain_db: '-8'\n").is_err());
}

fn write_test_wav(path: &std::path::Path, frames: usize, amplitude: i32) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let samples: Vec<i32> = (0..frames)
        .map(|i| if i % 48 < 24 { amplitude } else { -amplitude })
        .collect();
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
}

fn write_test_profile(path: &std::path::Path) -> crate::snapshot::ProfileInput {
    std::fs::write(
        path,
        otohane_foundation::config::Resource::EditingProfile.embedded(),
    )
    .unwrap();
    crate::snapshot::ProfileInput {
        id: "default".into(),
        version: "otohane.editing-profile.v1".into(),
        path: path.to_path_buf(),
    }
}

#[test]
fn work_v1_loads_preset_extends_cast_se_libraries_and_resolved_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work_dir = root.join("work");
    std::fs::create_dir_all(work_dir.join("script")).unwrap();
    std::fs::create_dir_all(work_dir.join("recording")).unwrap();
    std::fs::create_dir_all(work_dir.join("se")).unwrap();

    std::fs::write(
        root.join("studio.profile.toml"),
        r#"
schema = "otohane.profile.v1"

[analysis]
asr_prompt = "studio prompt"

[editing.voice]
overlay_gain_db = -8.0

[qc]
local_voice_diff_lu = 5.0
"#,
    )
    .unwrap();

    let lib_dir = root.join("se_lib");
    std::fs::create_dir_all(lib_dir.join("wav")).unwrap();
    let lib_wav = lib_dir.join("wav/rain.wav");
    write_test_wav(&lib_wav, 4_800, 10_000);
    let lib_sha = crate::snapshot::hash_path(&lib_wav).unwrap().to_hex();
    std::fs::write(
        lib_dir.join("assets.yaml"),
        format!(
            "- id: rain_loop\n  path: wav/rain.wav\n  sha256: {lib_sha}\n  category: ambient\n"
        ),
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("library.yaml"),
        "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: -34.46\ncategories:\n  ambient: 環境音\nassets: assets.yaml\n",
    )
    .unwrap();

    write_test_wav(&work_dir.join("se/door.wav"), 4_800, 10_000);
    write_test_wav(&work_dir.join("recording/Tr1.wav"), 48_000, 50_000);
    std::fs::write(
        work_dir.join("script/Tr1.txt"),
        "こんにちは。\n[SE: ドア]{id=door-1}\n[SE: 雨]\n",
    )
    .unwrap();
    std::fs::write(
        work_dir.join("se_labels.yaml"),
        concat!(
            "schema: otohane.se-labels.v1\n",
            "labels:\n",
            "  ドア:\n",
            "    path: se/door.wav\n",
            "    gain_db: -4.0\n",
            "  雨:\n",
            "    asset: rain_loop\n",
            "    gain_db: -6.0\n",
        ),
    )
    .unwrap();
    std::fs::write(
        work_dir.join("otohane.yaml"),
        concat!(
            "schema: otohane.work.v1\n",
            "work_id: demo\n",
            "preset: narration\n",
            "extends: ../studio.profile.toml\n",
            "cast:\n",
            "  a: { name: \"葵\", acting: \"落ち着き\" }\n",
            "script: script/{track}.txt\n",
            "audio:\n",
            "  edit: recording/{track}.wav\n",
            "se:\n",
            "  libraries: [../se_lib/library.yaml]\n",
            "  labels: se_labels.yaml\n",
            "qc:\n",
            "  cross_track_diff_lu: 4.5\n",
            "tracks:\n",
            "  - id: Tr1\n",
        ),
    )
    .unwrap();

    let work = Work::load(&work_dir).unwrap();
    assert!(work.is_v1());
    assert_eq!(work.state_dir_name(), ".otohane");
    assert_eq!(work.output, work_dir.join("build"));
    assert_eq!(
        work.resolved_settings.preset,
        otohane_foundation::config::Preset::Narration
    );
    assert_eq!(work.resolved_settings.analysis.long_wait_s, 3.0);
    assert_eq!(
        work.resolved_settings.analysis.asr_prompt.as_deref(),
        Some("studio prompt")
    );
    assert_eq!(work.resolved_settings.editing.pause.min_s, Some(0.35));
    assert_eq!(work.resolved_settings.editing.pause.max_s, Some(0.80));
    assert_eq!(work.resolved_settings.editing.fade.quiet_crossfade_ms, 80.0);
    assert_eq!(work.resolved_settings.editing.voice.overlay_gain_db, -8.0);
    assert_eq!(work.resolved_settings.qc.local_voice_diff_lu, 5.0);
    assert_eq!(work.resolved_settings.qc.cross_track_diff_lu, 4.5);
    assert_eq!(work.cast["a"].name, "葵");
    assert_eq!(work.se_libraries.len(), 1);
    assert_eq!(
        work.project
            .settings
            .se_category_labels
            .get("ambient")
            .map(String::as_str),
        Some("環境音")
    );
    assert_eq!(
        work.provenance.origin_of("editing.fade.quiet_crossfade_ms"),
        Some(&otohane_foundation::config::ValueOrigin::Preset(
            otohane_foundation::config::Preset::Narration
        ))
    );
    assert!(matches!(
        work.provenance.origin_of("editing.voice.overlay_gain_db"),
        Some(otohane_foundation::config::ValueOrigin::Profile(_))
    ));
    assert!(matches!(
        work.provenance.origin_of("qc.cross_track_diff_lu"),
        Some(otohane_foundation::config::ValueOrigin::Work(_))
    ));

    let profile = write_test_profile(&root.join("editing-profile.v1.json"));
    let prepared = work
        .prepare_track(
            "Tr1",
            crate::work::PrepareOptions {
                clock_id: 1,
                profile,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
        )
        .unwrap();
    let labels = prepared.labels.as_ref().unwrap();
    assert_eq!(labels.bindings["ドア"].gain_reference_lufs, None);
    assert_eq!(labels.bindings["雨"].gain_reference_lufs, Some(-34.46));
}

#[test]
fn work_v1_four_stage_hashes_do_not_cross_invalidate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_test_wav(&root.join("Tr1.wav"), 48_000, 50_000);
    write_test_wav(&root.join("ref.wav"), 48_000, 50_000);
    write_test_wav(&root.join("se/door.wav"), 4_800, 10_000);
    std::fs::write(
        root.join("Tr1.txt"),
        "こんにちは。\n[SE: ドア]{id=door-1}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("se_labels.yaml"),
        "schema: otohane.se-labels.v1\nlabels:\n  ドア: { path: se/door.wav, gain_db: -4.0 }\n",
    )
    .unwrap();

    let write_yaml = |extra: &str| {
        std::fs::write(
            root.join("otohane.yaml"),
            format!(
                concat!(
                    "schema: otohane.work.v1\n",
                    "work_id: demo\n",
                    "script: '{{track}}.txt'\n",
                    "audio: {{ edit: '{{track}}.wav' }}\n",
                    "se: {{ labels: se_labels.yaml }}\n",
                    "tracks: [{{ id: Tr1 }}]\n",
                    "{extra}"
                ),
                extra = extra
            ),
        )
        .unwrap();
    };

    write_yaml("");
    let base = Work::load(root).unwrap();
    let base_hashes = base.stage_hashes.clone();

    write_yaml("qc: { local_voice_diff_lu: 9.0, cross_track_diff_lu: 8.0 }\n");
    let qc_changed = Work::load(root).unwrap();
    assert_eq!(qc_changed.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(qc_changed.stage_hashes.edit, base_hashes.edit);
    assert_eq!(qc_changed.stage_hashes.build, base_hashes.build);
    assert_ne!(qc_changed.stage_hashes.qc, base_hashes.qc);

    write_yaml("editing: { fade: { cut_in_ms: 30.0 } }\n");
    let editing_changed = Work::load(root).unwrap();
    assert_eq!(editing_changed.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(editing_changed.stage_hashes.edit, base_hashes.edit);
    assert_ne!(editing_changed.stage_hashes.build, base_hashes.build);
    assert_ne!(editing_changed.stage_hashes.qc, base_hashes.qc);

    write_yaml("references: [{ id: ref01, audio: ref.wav, kind: other_scene }]\n");
    let ref_changed = Work::load(root).unwrap();
    assert_eq!(ref_changed.stage_hashes, base_hashes);

    write_yaml("");
    std::fs::create_dir_all(root.join("decisions")).unwrap();
    let decisions_path = root.join("decisions/Tr1.json");
    let mut decisions = otohane_plan::edit::TrackDecisions::default();
    decisions
        .accepted_findings
        .push(otohane_plan::edit::FindingAcceptance {
            finding_id: "voice.seam.0".into(),
            fingerprint: "aa".repeat(32),
            reason: "verified".into(),
        });
    decisions
        .heard_lines
        .push(otohane_plan::edit::HeardLineAttribution {
            line_id: "pending:1".into(),
            segment_id: "seg-1".into(),
            heard: "こんにちは".into(),
            note: "clear".into(),
        });
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_verdicts = Work::load(root).unwrap();
    assert_eq!(with_verdicts.stage_hashes, base_hashes);

    decisions.se_overrides.insert(
        "door-1".into(),
        otohane_plan::edit::SeOverride {
            label: "ドア".into(),
            anchor_id: Some("door-1".into()),
            context_fingerprint: "fp-1".into(),
            gain_db: Some(-3.0),
            pan: None,
        },
    );
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_se_override = Work::load(root).unwrap();
    assert_eq!(with_se_override.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(with_se_override.stage_hashes.edit, base_hashes.edit);
    assert_ne!(with_se_override.stage_hashes.build, base_hashes.build);
    assert_ne!(with_se_override.stage_hashes.qc, base_hashes.qc);

    let profile = write_test_profile(&root.join("editing-profile.v1.json"));
    let prepared_with_override = with_se_override
        .prepare_track(
            "Tr1",
            crate::work::PrepareOptions {
                clock_id: 1,
                profile: profile.clone(),
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
        )
        .unwrap();
    let se_line = prepared_with_override
        .script
        .lines
        .iter()
        .find(|line| matches!(line.kind, crate::script::LineKind::Se { .. }))
        .unwrap();
    let placement_id =
        otohane_plan::se::SePlacementId::new(format!("se:{}:0", se_line.id)).unwrap();
    assert_eq!(
        prepared_with_override
            .se_gain_adjustments
            .get(&placement_id),
        Some(&otohane_plan::se::GainDb::new(-3.0).unwrap())
    );
    let build_settings_before = prepared_with_override.build_settings_sha256;

    decisions
        .accepted_findings
        .push(otohane_plan::edit::FindingAcceptance {
            finding_id: "voice.seam.1".into(),
            fingerprint: "bb".repeat(32),
            reason: "verified 2".into(),
        });
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let reloaded = Work::load(root).unwrap();
    assert_eq!(reloaded.stage_hashes, with_se_override.stage_hashes);
    let prepared_after_accept = reloaded
        .prepare_track(
            "Tr1",
            crate::work::PrepareOptions {
                clock_id: 1,
                profile,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
        )
        .unwrap();
    assert_eq!(
        prepared_after_accept.build_settings_sha256,
        build_settings_before
    );

    decisions.ledger = Some(serde_json::json!({ "segments": [1] }));
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_ledger = Work::load(root).unwrap();
    assert_eq!(with_ledger.stage_hashes.analysis, base_hashes.analysis);
    assert_ne!(with_ledger.stage_hashes.edit, base_hashes.edit);
    assert_ne!(
        with_ledger.stage_hashes.build,
        with_se_override.stage_hashes.build
    );

    write_yaml("analysis: { long_wait_s: 2.5 }\n");
    let analysis_changed = Work::load(root).unwrap();
    assert_ne!(analysis_changed.stage_hashes.analysis, base_hashes.analysis);
}

fn write_broadband_wav(path: &std::path::Path, frames: usize, seed_offset: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15 ^ seed_offset;
    let samples: Vec<i32> = (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ((state as i64) % 4_000_000) as i32
        })
        .collect();
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
}

#[test]
fn work_v1_allows_per_track_and_per_speaker_audio_processed_and_txt_voices() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_broadband_wav(&root.join("Tr1.wav"), 8_192, 1);
    write_broadband_wav(&root.join("Tr1_rx.wav"), 8_192, 1);
    write_broadband_wav(&root.join("Tr2_a.wav"), 8_192, 2);
    write_broadband_wav(&root.join("Tr2_a_rx.wav"), 8_192, 2);
    write_broadband_wav(&root.join("Tr2_b.wav"), 8_192, 3);
    std::fs::write(root.join("Tr1.txt"), "こんにちは。\n").unwrap();
    std::fs::write(root.join("Tr2.txt"), "葵：おはよう。\n凛：こんにちは。\n").unwrap();
    std::fs::write(
        root.join("otohane.yaml"),
        concat!(
            "schema: otohane.work.v1\n",
            "work_id: demo\n",
            "cast:\n",
            "  a: { name: \"葵\" }\n",
            "  b: { name: \"凛\" }\n",
            "tracks:\n",
            "  - id: Tr1\n",
            "    script: Tr1.txt\n",
            "    audio:\n",
            "      edit: Tr1.wav\n",
            "      processed: Tr1_rx.wav\n",
            "  - id: Tr2\n",
            "    script: Tr2.txt\n",
            "    voices:\n",
            "      a:\n",
            "        edit: Tr2_a.wav\n",
            "        processed: Tr2_a_rx.wav\n",
            "      b:\n",
            "        edit: Tr2_b.wav\n",
        ),
    )
    .unwrap();

    let work = Work::load(root).unwrap();
    assert!(work.tracks[0].audio.processed.is_some());
    assert!(work.tracks[1].voices["a"].processed.is_some());
    assert!(work.tracks[1].voices["b"].processed.is_none());

    let profile = write_test_profile(&root.join("editing-profile.v1.json"));
    let sync_profile = otohane_dsp::synchronization::SyncProfile {
        window_frames: 2_048,
        search_lag_frames: 256,
        min_ac_rms: 1e-4,
        min_correlation: 0.8,
        min_phat_peak_margin: 0.5,
        min_correlation_margin: 1e-4,
    };
    let lanes = work.tracks[1].lanes();
    assert_eq!(lanes.len(), 2);
    let context = crate::work::PreparationContext::new(None);
    let lane_a = work
        .prepare_lane(
            &lanes[0],
            crate::work::PrepareOptions {
                clock_id: 1,
                profile: profile.clone(),
                catalog_path: None,
                catalog: &[],
                sync_profile: Some(sync_profile),
            },
            &context,
        )
        .unwrap();
    assert!(lane_a.snapshot.bundle().processed().is_some());
    let lane_b = work
        .prepare_lane(
            &lanes[1],
            crate::work::PrepareOptions {
                clock_id: 2,
                profile,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
            &context,
        )
        .unwrap();
    assert!(lane_b.snapshot.bundle().processed().is_none());
}
