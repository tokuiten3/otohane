use super::*;
use crate::se::{
    label,
    labels::{ParsedLayer, ParsedPattern},
    SpatialRole,
};

fn binding() -> ParsedBinding {
    ParsedBinding {
        target: None,
        site: None,
        object: None,
        spatial_role: None,
        asset: Some("wave".into()),
        path: None,
        patterns: None,
        source_start_s: Some("0.05".into()),
        source_end_s: Some("0.1".into()),
        range_s: None,
        gain_db: Some(-20.0),
        gain_reference_lufs: None,
        after_voice_gap_s: Some("0.1".into()),
        after_se_gap_s: None,
        end_post_roll_s: None,
        default_length_s: None,
        repeat_gap_s: None,
        allow_nonverbal_overlap: None,
    }
}

fn make_labels(hashes: &[(&str, ContentHash)]) -> Labels {
    Labels {
        sha256: ContentHash::from([0; 32]),
        bindings: BTreeMap::new(),
        build_binding_hashes: hashes
            .iter()
            .map(|(name, hash)| ((*name).to_owned(), *hash))
            .collect(),
    }
}

#[test]
fn label_normalizes_nfc_and_whitespace_and_preserves_width_and_case() {
    for (input, expected) in [
        ("か\u{3099}", "が"),
        ("が", "が"),
        ("  衣擦れ　  強  ", "衣擦れ 強"),
        ("ＡＢＣ abc", "ＡＢＣ abc"),
        (" \t　\n", ""),
    ] {
        assert_eq!(label(input), expected, "{input:?}");
    }
}

#[test]
fn build_binding_normalizes_decimal_seconds_and_signed_zero() {
    let mut equivalent = binding();
    equivalent.source_start_s = Some("5e-2".into());
    equivalent.source_end_s = Some("0.1000".into());
    assert_eq!(
        build_parsed_binding_hash("波", &binding()).unwrap(),
        build_parsed_binding_hash("波", &equivalent).unwrap()
    );
    let zeroed = |zero: f64| ParsedBinding {
        spatial_role: Some(SpatialRole::Fixed { fixed: zero }),
        gain_db: Some(zero),
        gain_reference_lufs: Some(zero),
        patterns: Some(vec![ParsedPattern {
            layers: vec![ParsedLayer {
                asset: Some("wave".into()),
                path: None,
                source_start_s: None,
                source_end_s: None,
                range_s: None,
                at_s: "0".into(),
                gain_db: Some(zero),
            }],
        }]),
        ..binding()
    };
    assert_eq!(
        build_parsed_binding_hash("波", &zeroed(0.0)).unwrap(),
        build_parsed_binding_hash("波", &zeroed(-0.0)).unwrap()
    );
}

#[test]
fn build_binding_preserves_optional_zero_and_omitted_allow_nonverbal_overlap() {
    let mut zero = binding();
    zero.gain_db = None;
    zero.after_se_gap_s = Some("0".into());
    let baseline = build_parsed_binding_hash("波", &binding()).unwrap();
    assert_ne!(baseline, build_parsed_binding_hash("波", &zero).unwrap());
    let mut explicit_false = binding();
    explicit_false.allow_nonverbal_overlap = Some(false);
    assert_eq!(
        build_parsed_binding_hash("波", &binding()).unwrap(),
        build_parsed_binding_hash("波", &explicit_false).unwrap()
    );
}

#[test]
fn build_binding_includes_pattern_layer_gain_and_order() {
    let layer = |asset: &str, gain: f64| ParsedLayer {
        asset: Some(asset.into()),
        path: None,
        source_start_s: Some("0".into()),
        source_end_s: Some("0.1".into()),
        range_s: None,
        at_s: "0".into(),
        gain_db: Some(gain),
    };
    let pattern = |layers: Vec<ParsedLayer>| ParsedBinding {
        patterns: Some(vec![ParsedPattern { layers }]),
        ..binding()
    };
    let baseline = pattern(vec![layer("a", -20.0), layer("b", -20.0)]);
    let mut gained = baseline.clone();
    gained.patterns.as_mut().unwrap()[0].layers[1].gain_db = Some(-18.0);
    assert_ne!(
        build_parsed_binding_hash("波", &baseline).unwrap(),
        build_parsed_binding_hash("波", &gained).unwrap()
    );
    let reordered = pattern(vec![layer("b", -20.0), layer("a", -20.0)]);
    assert_ne!(
        build_parsed_binding_hash("波", &baseline).unwrap(),
        build_parsed_binding_hash("波", &reordered).unwrap()
    );
}

#[test]
fn build_binding_rejects_nonfinite_values() {
    let mut value = binding();
    value.gain_db = Some(f64::NAN);
    assert_eq!(
        build_parsed_binding_hash("波", &value).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn build_settings_selects_only_used_labels_and_rejects_missing() {
    let used = build_parsed_binding_hash("波", &binding()).unwrap();
    let unused = build_parsed_binding_hash("足音", &binding()).unwrap();
    let labels = make_labels(&[("波", used), ("足音", unused)]);
    let selected = BTreeSet::from(["波".to_owned()]);
    let without_unused = make_labels(&[("波", used)]);
    assert_eq!(
        build_settings_hash(Some(&labels), &selected).unwrap(),
        build_settings_hash(Some(&without_unused), &selected).unwrap()
    );

    assert_eq!(
        build_settings_hash(Some(&labels), &BTreeSet::new()).unwrap(),
        build_settings_hash(None, &BTreeSet::new()).unwrap()
    );
    for labels in [Some(&labels), None] {
        assert_eq!(
            build_settings_hash(labels, &BTreeSet::from(["欠落".into()]))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
