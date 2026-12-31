use otohane_persistence::{read_json, strict_json_dumps, strict_json_loads};
use proptest::prelude::*;
use serde_json::{json, Value};

fn document() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<i32>().prop_map(|eighths| Value::from(f64::from(eighths) / 8.0)),
        "\\PC{0,6}".prop_map(Value::from),
    ];
    leaf.prop_recursive(4, 32, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            prop::collection::btree_map("\\PC{0,3}", inner, 0..4)
                .prop_map(|entries| Value::Object(entries.into_iter().collect())),
        ]
    })
}

proptest! {
    #[test]
    fn strict_json_rejects_a_duplicate_key_at_any_depth(
        key in "\\PC{0,3}",
        values in prop::array::uniform2(document()),
        wrappers in prop::collection::vec(any::<bool>(), 0..6),
    ) {
        let text = |value: &Value| String::from_utf8(strict_json_dumps(value).unwrap()).unwrap();
        let key = text(&Value::from(key));
        let mut input = format!("{{{key}:{},{key}:{}}}", text(&values[0]), text(&values[1]));
        for array in wrappers {
            input = if array { format!("[null,{input}]") } else { format!(r#"{{"outer":{input}}}"#) };
        }
        prop_assert!(strict_json_loads(&input).is_err(), "{}", input);
    }
}

#[test]
fn strict_json_roundtrips_and_rejects_nonfinite_numbers() {
    for input in [r#"{"x":1e999}"#, r#"{"x":NaN}"#] {
        assert!(strict_json_loads(input).is_err(), "{input}");
    }
    let value = json!({"声": [1, 2.5, true]});
    assert_eq!(
        strict_json_loads(strict_json_dumps(&value).unwrap()).unwrap(),
        value
    );
}

#[test]
fn json_file_roundtrips_and_rejects_duplicate_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("document.json");
    let value = json!({"source_id":"声", "start_frame":0, "end_frame":42});
    std::fs::write(&path, strict_json_dumps(&value).unwrap()).unwrap();
    assert_eq!(read_json(&path).unwrap(), value);
    std::fs::write(&path, br#"{"source_id":"a","source_id":"b"}"#).unwrap();
    assert!(read_json(&path).is_err());
}

#[test]
fn strict_json_distinguishes_objects_from_serde_tokens_and_bounds_nesting() {
    let input = br#"{"$serde_json::private::Number":"17","raw":{"$serde_json::private::RawValue":"null"},"large":184467440737095516160}"#;
    let value = strict_json_loads(input).unwrap();
    assert_eq!(value["$serde_json::private::Number"], "17");
    assert_eq!(value["raw"]["$serde_json::private::RawValue"], "null");
    assert_eq!(value["large"].to_string(), "184467440737095516160");
    assert!(strict_json_loads(format!("{}0{}", "[".repeat(20_000), "]".repeat(20_000))).is_err());
}

#[test]
fn accepts_utf8_and_valid_pairs_but_rejects_lone_surrogates() {
    for text in [r#""\ud83d\ude00""#, "\"😀\""] {
        let value = strict_json_loads(text).unwrap();
        assert_eq!(strict_json_dumps(&value).unwrap(), "\"😀\"".as_bytes());
    }
    for text in [r#""\ud800""#, r#"{"x":"\udc00"}"#] {
        assert!(strict_json_loads(text).is_err());
    }
}
