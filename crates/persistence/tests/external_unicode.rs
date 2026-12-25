use otohane_persistence::{strict_json_dumps, strict_json_loads};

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
