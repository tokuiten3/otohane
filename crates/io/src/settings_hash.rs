use crate::invalid;
use otohane_plan::snapshot::ContentHash;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io};

pub(crate) fn normalize_zero(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn canonicalize(value: serde_yaml::Value) -> io::Result<serde_json::Value> {
    use serde_json::Value as Json;
    use serde_yaml::Value as Yaml;

    Ok(match value {
        Yaml::Null => Json::Null,
        Yaml::Bool(value) => Json::Bool(value),
        Yaml::Number(value) => {
            if let Some(value) = value.as_i64() {
                Json::Number(value.into())
            } else if let Some(value) = value.as_u64() {
                Json::Number(value.into())
            } else {
                let value = value
                    .as_f64()
                    .ok_or_else(|| invalid("non-finite build setting"))?;
                if !value.is_finite() {
                    return Err(invalid("non-finite build setting"));
                }
                Json::Number(
                    serde_json::Number::from_f64(normalize_zero(value))
                        .ok_or_else(|| invalid("non-finite build setting"))?,
                )
            }
        }
        Yaml::String(value) => Json::String(value),
        Yaml::Sequence(values) => Json::Array(
            values
                .into_iter()
                .map(canonicalize)
                .collect::<io::Result<Vec<_>>>()?,
        ),
        Yaml::Mapping(values) => {
            let mut ordered = BTreeMap::new();
            for (key, value) in values {
                let key = key
                    .as_str()
                    .ok_or_else(|| invalid("build setting mapping keys must be strings"))?
                    .to_owned();
                if ordered.insert(key, canonicalize(value)?).is_some() {
                    return Err(invalid("duplicate build setting mapping key"));
                }
            }
            Json::Object(ordered.into_iter().collect())
        }
        Yaml::Tagged(_) => return Err(invalid("tagged build setting is not supported")),
    })
}

fn canonical_bytes<T: Serialize>(value: &T) -> io::Result<Vec<u8>> {
    let typed = serde_yaml::to_value(value).map_err(invalid)?;
    serde_json::to_vec(&canonicalize(typed)?).map_err(invalid)
}

pub(crate) fn settings_hash<T: Serialize>(domain: &[u8], value: &T) -> io::Result<ContentHash> {
    Ok(domain_hash(domain, &canonical_bytes(value)?))
}

pub(crate) fn domain_hash(domain: &[u8], bytes: &[u8]) -> ContentHash {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(bytes);
    ContentHash::from(<[u8; 32]>::from(hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use std::collections::BTreeMap;

    #[derive(Serialize)]
    struct NestedOption {
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<Option<String>>,
    }

    fn setting() -> impl proptest::strategy::Strategy<Value = serde_yaml::Value> {
        use proptest::prelude::*;
        use serde_yaml::Value;
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            (-1.0e6_f64..1.0e6).prop_map(Value::from),
            Just(Value::from(0.0_f64)),
            "[a-z]{0,4}".prop_map(Value::from),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Sequence),
                prop::collection::btree_map("[a-z]{1,3}", inner, 0..4).prop_map(|entries| {
                    Value::Mapping(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
                }),
            ]
        })
    }

    fn respelled(value: &serde_yaml::Value) -> serde_yaml::Value {
        use serde_yaml::Value;
        match value {
            Value::Number(number) if number.as_f64() == Some(0.0) && number.is_f64() => {
                Value::from(-0.0_f64)
            }
            Value::Sequence(items) => Value::Sequence(items.iter().map(respelled).collect()),
            Value::Mapping(entries) => {
                let mut entries: Vec<_> = entries
                    .iter()
                    .map(|(key, value)| (key.clone(), respelled(value)))
                    .collect();
                entries.reverse();
                Value::Mapping(entries.into_iter().collect())
            }
            other => other.clone(),
        }
    }

    proptest::proptest! {
        #[test]
        fn canonical_bytes_ignore_mapping_order_and_the_sign_of_zero(value in setting()) {
            proptest::prop_assert_eq!(canonical_bytes(&respelled(&value)).unwrap(), canonical_bytes(&value).unwrap());
        }
    }

    #[test]
    fn canonical_bytes_keep_sequence_order_and_optional_zero() {
        assert_ne!(
            canonical_bytes(&[1, 2]).unwrap(),
            canonical_bytes(&[2, 1]).unwrap()
        );
        assert_ne!(
            canonical_bytes(&None::<f64>).unwrap(),
            canonical_bytes(&Some(0.0_f64)).unwrap()
        );
    }

    #[test]
    fn canonical_nested_option_preserves_all_three_states() {
        let states = [
            NestedOption { value: None },
            NestedOption { value: Some(None) },
            NestedOption {
                value: Some(Some("path".into())),
            },
        ];
        let hashes: Vec<_> = states
            .iter()
            .map(|state| canonical_bytes(state).unwrap())
            .collect();
        assert_ne!(hashes[0], hashes[1]);
        assert_ne!(hashes[1], hashes[2]);
        assert_ne!(hashes[0], hashes[2]);
    }

    #[test]
    fn canonical_nonfinite_is_rejected() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let error = canonical_bytes(&value).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn canonical_domain_separation() {
        let value = BTreeMap::from([("gain", -1.0)]);
        assert_ne!(
            settings_hash(b"work\0", &value).unwrap(),
            settings_hash(b"se\0", &value).unwrap()
        );
    }
}
