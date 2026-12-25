pub(crate) fn finite_number(value: &serde_yaml::Value, field: &str) -> std::io::Result<()> {
    if value.is_null() || value.as_f64().is_some_and(f64::is_finite) {
        Ok(())
    } else {
        Err(crate::invalid(format!("{field} must be a finite number")))
    }
}
