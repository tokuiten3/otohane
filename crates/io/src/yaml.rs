pub(crate) fn finite_number(value: &serde_yaml::Value, field: &str) -> std::io::Result<()> {
    if value.is_null() || value.as_f64().is_some_and(f64::is_finite) {
        Ok(())
    } else {
        Err(crate::invalid(format!("{field} must be a finite number")))
    }
}

pub fn parse_yaml_to_json(text: &str) -> std::io::Result<serde_json::Value> {
    let raw: serde_yaml::Value = serde_yaml::from_str(text).map_err(crate::invalid)?;
    serde_json::to_value(raw).map_err(crate::invalid)
}

pub fn format_yaml<T: serde::Serialize>(value: &T) -> std::io::Result<String> {
    serde_yaml::to_string(value).map_err(crate::invalid)
}
