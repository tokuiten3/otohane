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
