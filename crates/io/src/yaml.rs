pub(crate) fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub(crate) fn finite_number(value: &serde_yaml::Value, field: &str) -> std::io::Result<()> {
    if value.is_null() || value.as_f64().is_some_and(f64::is_finite) {
        Ok(())
    } else {
        Err(crate::invalid(format!("{field} must be a finite number")))
    }
}

fn reject_non_finite(value: &serde_yaml::Value) -> std::io::Result<()> {
    match value {
        serde_yaml::Value::Number(number) => {
            if number.as_f64().is_some_and(|f| !f.is_finite()) {
                return Err(crate::invalid(format!(
                    "non-finite YAML number is not allowed: {number}"
                )));
            }
            Ok(())
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                reject_non_finite(item)?;
            }
            Ok(())
        }
        serde_yaml::Value::Mapping(entries) => {
            for (key, val) in entries {
                reject_non_finite(key)?;
                reject_non_finite(val)?;
            }
            Ok(())
        }
        serde_yaml::Value::Tagged(tagged) => reject_non_finite(&tagged.value),
        serde_yaml::Value::Null | serde_yaml::Value::Bool(_) | serde_yaml::Value::String(_) => {
            Ok(())
        }
    }
}

pub fn parse_yaml_to_json(text: &str) -> std::io::Result<serde_json::Value> {
    let raw: serde_yaml::Value = serde_yaml::from_str(text).map_err(crate::invalid)?;
    reject_non_finite(&raw)?;
    serde_json::to_value(raw).map_err(crate::invalid)
}

pub fn format_yaml<T: serde::Serialize>(value: &T) -> std::io::Result<String> {
    serde_yaml::to_string(value).map_err(crate::invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_yaml_to_json_rejects_non_finite_numbers() {
        for yaml in [
            "a: .nan\n",
            "a: .NaN\n",
            "a: .inf\n",
            "a: +.inf\n",
            "a: -.inf\n",
            "nested:\n  items: [1.0, .nan]\n",
            "nested:\n  deep:\n    value: -.inf\n",
            ".inf: value\n",
        ] {
            let err = parse_yaml_to_json(yaml)
                .expect_err(&format!("expected non-finite rejection for {yaml:?}"));
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(err.to_string().contains("non-finite"), "{err}");
        }

        let ok = parse_yaml_to_json("a: 1.5\nb: -23.0\nc: null\nd: [0, 42]\n")
            .expect("finite numbers and explicit null succeed");
        assert_eq!(ok["a"], 1.5);
        assert_eq!(ok["b"], -23.0);
        assert!(ok["c"].is_null());
        assert_eq!(ok["d"][1], 42);
    }
}
