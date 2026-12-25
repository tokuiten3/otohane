use serde_json::{json, Value};
use std::path::Path;

pub(crate) fn passing_verdicts(manifest: &Value) -> Value {
    let verdicts: Vec<_> = manifest["required_clips"]
        .rows()
        .iter()
        .map(|clip| json!({"clip_id":clip["clip_id"],"verdict":"pass"}))
        .collect();
    json!({"schema":"otohane.verify.answers.v1","build_id":manifest["build_id"],
        "manifest_sha256":manifest["manifest_sha256"],"verdicts":verdicts})
}

pub(crate) trait JsonFields {
    fn assert_fields(&self, expected: Value);
    fn has_row(&self, field: &str, value: &Value) -> bool;
    fn row(&self, field: &str, value: &Value) -> &Value;
    fn rows(&self) -> &Vec<Value>;
    fn rows_mut(&mut self) -> &mut Vec<Value>;
    fn text(&self) -> &str;
    fn number(&self) -> f64;
    fn fields_mut(&mut self) -> &mut serde_json::Map<String, Value>;
}

impl JsonFields for Value {
    fn assert_fields(&self, expected: Value) {
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&self[key], value, "{key}: {self}");
        }
    }
    fn has_row(&self, field: &str, value: &Value) -> bool {
        self.rows().iter().any(|row| &row[field] == value)
    }
    fn row(&self, field: &str, value: &Value) -> &Value {
        self.rows()
            .iter()
            .find(|row| &row[field] == value)
            .unwrap_or_else(|| panic!("missing {field}={value}: {self}"))
    }
    fn rows(&self) -> &Vec<Value> {
        self.as_array().unwrap()
    }
    fn rows_mut(&mut self) -> &mut Vec<Value> {
        self.as_array_mut().unwrap()
    }
    fn text(&self) -> &str {
        self.as_str().unwrap()
    }
    fn number(&self) -> f64 {
        self.as_f64().unwrap()
    }
    fn fields_mut(&mut self) -> &mut serde_json::Map<String, Value> {
        self.as_object_mut().unwrap()
    }
}

pub(crate) fn artifact_path(report: &Value, index: usize) -> &Path {
    Path::new(report["tracks"][0]["artifacts"][index].as_str().unwrap())
}

#[track_caller]
pub(crate) fn assert_fields(actual: &Value, expected: Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&actual[key], value, "{key} in {actual}");
    }
}

#[track_caller]
pub(crate) fn array(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value}"))
}

pub(crate) fn reported_file<'a>(report: &'a Value, name: &str) -> &'a Path {
    array(&report["tracks"][0]["artifacts"])
        .iter()
        .filter_map(Value::as_str)
        .map(Path::new)
        .find(|path| path.ends_with(name))
        .unwrap_or_else(|| panic!("missing {name} in {report}"))
}

pub(crate) fn row_by<'a>(rows: &'a [Value], field: &str, expected: &str) -> &'a Value {
    rows.iter()
        .find(|row| row[field] == expected)
        .unwrap_or_else(|| panic!("missing {field}={expected} in {rows:?}"))
}
