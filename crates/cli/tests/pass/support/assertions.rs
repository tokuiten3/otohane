use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) trait JsonFields {
    fn has_row(&self, field: &str, value: &Value) -> bool;
    fn row(&self, field: &str, value: &Value) -> &Value;
    fn rows(&self) -> &Vec<Value>;
    fn rows_mut(&mut self) -> &mut Vec<Value>;
    fn text(&self) -> &str;
    fn number(&self) -> f64;
    fn fields_mut(&mut self) -> &mut serde_json::Map<String, Value>;
}

impl JsonFields for Value {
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

pub(crate) fn artifact_path(report: &Value) -> PathBuf {
    PathBuf::from(report["tracks"][0]["artifacts"][0].text())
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

pub(crate) fn checks_with_id<'a>(
    report: &'a Value,
    id: &'a str,
) -> impl Iterator<Item = (&'a String, &'a Value)> {
    report["checks"]
        .as_object()
        .unwrap()
        .iter()
        .filter(move |(_, item)| item["check_id"] == id)
}

pub(crate) fn acceptance(finding: &Value, reason: &str) -> Value {
    serde_json::json!({"finding_id":finding["id"],"fingerprint":finding["fingerprint"],"reason":reason})
}
