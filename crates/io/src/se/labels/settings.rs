use super::{finite, label, parse_extended_labels, Labels, ParsedBinding, RawBinding, SpatialRole};
use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
    se::time::normalized_seconds,
};
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::Path,
};

pub(super) fn analysis_parsed_labels_hash(
    raw: &BTreeMap<String, ParsedBinding>,
) -> io::Result<ContentHash> {
    let legacy: Option<BTreeMap<String, RawBinding>> = raw
        .iter()
        .map(|(k, v)| v.to_legacy_raw().map(|r| (k.clone(), r)))
        .collect();
    if let Some(legacy) = legacy {
        return analysis_labels_hash(&legacy);
    }
    let range = |value: Option<&str>| value.map(normalized_seconds).transpose();
    let mut map = BTreeMap::new();
    for (name, binding) in raw {
        let name = label(name);
        if name.is_empty() || map.contains_key(&name) {
            return Err(invalid("empty or duplicate SE label"));
        }
        let (start_s, end_s) = binding.effective_range();
        let patterns = binding
            .patterns
            .as_ref()
            .map(|patterns| {
                patterns
                    .iter()
                    .map(|pattern| {
                        pattern
                            .layers
                            .iter()
                            .map(|layer| {
                                let (ls, le) = layer.effective_range();
                                Ok((
                                    layer.asset.clone(),
                                    layer.path.clone(),
                                    range(ls)?,
                                    range(le)?,
                                    normalized_seconds(&layer.at_s)?,
                                ))
                            })
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .collect::<io::Result<Vec<_>>>()
            })
            .transpose()?;
        map.insert(
            name,
            (
                binding.asset.clone(),
                binding.path.clone(),
                range(start_s)?,
                range(end_s)?,
                patterns,
                binding.spans_performed_sound.unwrap_or(false),
            ),
        );
    }
    let bytes = serde_json::to_vec(&("otohane-se-labels-analysis-v1", &map)).map_err(invalid)?;
    Ok(ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes))))
}

pub(super) fn analysis_labels_hash(raw: &BTreeMap<String, RawBinding>) -> io::Result<ContentHash> {
    let range = |value: &Option<String>| value.as_deref().map(normalized_seconds).transpose();
    let mut map = BTreeMap::new();
    for (name, binding) in raw {
        let name = label(name);
        if name.is_empty() || map.contains_key(&name) {
            return Err(invalid("empty or duplicate SE label"));
        }
        let patterns = binding
            .patterns
            .as_ref()
            .map(|patterns| {
                patterns
                    .iter()
                    .map(|pattern| {
                        pattern
                            .layers
                            .iter()
                            .map(|layer| {
                                Ok((
                                    layer.asset.clone(),
                                    normalized_seconds(&layer.source_start_s)?,
                                    normalized_seconds(&layer.source_end_s)?,
                                    normalized_seconds(&layer.at_s)?,
                                ))
                            })
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .collect::<io::Result<Vec<_>>>()
            })
            .transpose()?;
        map.insert(
            name,
            (
                binding.asset.clone(),
                range(&binding.source_start_s)?,
                range(&binding.source_end_s)?,
                patterns,
                binding.spans_performed_sound.unwrap_or(false),
            ),
        );
    }
    let bytes = serde_json::to_vec(&("otohane-se-labels-analysis-v1", &map)).map_err(invalid)?;
    Ok(ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes))))
}
pub(crate) fn hash_analysis_labels(path: &Path) -> io::Result<ContentHash> {
    let resolved = resolve_input(path)?;
    let mut text = String::new();
    open_source(&resolved)?.read_to_string(&mut text)?;
    analysis_parsed_labels_hash(&parse_extended_labels(&text)?)
}

fn canonical_seconds(value: &str) -> io::Result<String> {
    let (n, d) = normalized_seconds(value)?;
    Ok(format!("{n}/{d}"))
}

fn normalize_build_binding(raw: &RawBinding) -> io::Result<RawBinding> {
    let mut normalized = raw.clone();
    if let Some(SpatialRole::Fixed { fixed }) = &mut normalized.spatial_role {
        if *fixed == 0.0 {
            *fixed = 0.0;
        }
    }
    normalized.gain_db = finite(normalized.gain_db)?;
    normalized.vocabulary_gain_db = finite(normalized.vocabulary_gain_db)?;
    normalized.vocabulary_reference_lufs = finite(normalized.vocabulary_reference_lufs)?;
    normalized.spans_performed_sound = Some(normalized.spans_performed_sound.unwrap_or(false));
    let seconds = |value: &mut Option<String>| -> io::Result<()> {
        if let Some(value) = value {
            *value = canonical_seconds(value)?;
        }
        Ok(())
    };
    for value in [
        &mut normalized.source_start_s,
        &mut normalized.source_end_s,
        &mut normalized.after_voice_gap_s,
        &mut normalized.after_se_gap_s,
        &mut normalized.end_post_roll_s,
        &mut normalized.default_length_s,
        &mut normalized.repeat_gap_s,
    ] {
        seconds(value)?;
    }
    for layer in normalized
        .patterns
        .iter_mut()
        .flatten()
        .flat_map(|p| &mut p.layers)
    {
        for value in [
            &mut layer.source_start_s,
            &mut layer.source_end_s,
            &mut layer.at_s,
        ] {
            *value = canonical_seconds(value)?;
        }
        layer.gain_db = finite(layer.gain_db)?;
    }
    Ok(normalized)
}

fn normalize_parsed_build_binding(raw: &ParsedBinding) -> io::Result<ParsedBinding> {
    let mut normalized = raw.clone();
    if let Some(SpatialRole::Fixed { fixed }) = &mut normalized.spatial_role {
        if *fixed == 0.0 {
            *fixed = 0.0;
        }
    }
    normalized.gain_db = finite(normalized.gain_db)?;
    normalized.gain_reference_lufs = finite(normalized.gain_reference_lufs)?;
    normalized.vocabulary_gain_db = finite(normalized.vocabulary_gain_db)?;
    normalized.vocabulary_reference_lufs = finite(normalized.vocabulary_reference_lufs)?;
    normalized.spans_performed_sound = Some(normalized.spans_performed_sound.unwrap_or(false));
    let seconds = |value: &mut Option<String>| -> io::Result<()> {
        if let Some(value) = value {
            *value = canonical_seconds(value)?;
        }
        Ok(())
    };
    if let Some([start, end]) = &mut normalized.range_s {
        *start = canonical_seconds(start)?;
        *end = canonical_seconds(end)?;
    }
    for value in [
        &mut normalized.source_start_s,
        &mut normalized.source_end_s,
        &mut normalized.after_voice_gap_s,
        &mut normalized.after_se_gap_s,
        &mut normalized.end_post_roll_s,
        &mut normalized.default_length_s,
        &mut normalized.repeat_gap_s,
    ] {
        seconds(value)?;
    }
    for layer in normalized
        .patterns
        .iter_mut()
        .flatten()
        .flat_map(|p| &mut p.layers)
    {
        if let Some([start, end]) = &mut layer.range_s {
            *start = canonical_seconds(start)?;
            *end = canonical_seconds(end)?;
        }
        seconds(&mut layer.source_start_s)?;
        seconds(&mut layer.source_end_s)?;
        layer.at_s = canonical_seconds(&layer.at_s)?;
        layer.gain_db = finite(layer.gain_db)?;
    }
    Ok(normalized)
}

const LABEL_BUILD_SETTINGS_DOMAIN: &[u8] = b"otohane-build-se-label-settings-v1\0";
const BUILD_SETTINGS_DOMAIN: &[u8] = b"otohane-build-se-settings-v1\0";

pub(super) fn build_parsed_binding_hash(
    name: &str,
    raw: &ParsedBinding,
) -> io::Result<ContentHash> {
    if let Some(legacy) = raw.to_legacy_raw() {
        return build_binding_hash(name, &legacy);
    }
    let normalized = normalize_parsed_build_binding(raw)?;
    let bytes = crate::settings_hash::canonical_bytes(&(name, normalized))?;
    Ok(crate::settings_hash::domain_hash(
        LABEL_BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
}

pub(super) fn build_binding_hash(name: &str, raw: &RawBinding) -> io::Result<ContentHash> {
    let normalized = normalize_build_binding(raw)?;
    let bytes = crate::settings_hash::canonical_bytes(&(name, normalized))?;
    Ok(crate::settings_hash::domain_hash(
        LABEL_BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
}

pub(crate) fn build_settings_hash(
    labels: Option<&Labels>,
    used_labels: &BTreeSet<String>,
) -> io::Result<ContentHash> {
    let mut selected = BTreeMap::new();
    for name in used_labels {
        let hash = labels
            .and_then(|labels| labels.build_binding_hashes.get(name))
            .ok_or_else(|| invalid(format!("missing build settings for SE label: {name}")))?;
        selected.insert(name.as_str(), hash.to_hex());
    }
    let bytes = crate::settings_hash::canonical_bytes(&selected)?;
    Ok(crate::settings_hash::domain_hash(
        BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
}

#[cfg(test)]
mod tests;
