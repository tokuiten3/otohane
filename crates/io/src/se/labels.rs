mod catalog;
mod settings;
use super::{
    cache::asset,
    label,
    time::{interval, positive},
    Asset, Binding, Labels, Layer, Material, SePreparationCache, Seconds, SpatialRole,
};
use crate::invalid;
pub(super) use catalog::parse_catalog_for_labels;
pub use catalog::{load_catalog, CatalogEntry};
use serde::{Deserialize, Serialize};
use settings::{analysis_labels_hash, build_binding_hash};
pub(crate) use settings::{build_settings_hash, hash_analysis_labels};
use std::{collections::BTreeMap, io};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawLayer {
    asset: String,
    source_start_s: String,
    source_end_s: String,
    at_s: String,
    gain_db: Option<f64>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawPattern {
    layers: Vec<RawLayer>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    object: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    spatial_role: Option<SpatialRole>,
    asset: Option<String>,
    patterns: Option<Vec<RawPattern>>,
    source_start_s: Option<String>,
    source_end_s: Option<String>,
    gain_db: Option<f64>,
    vocabulary_gain_db: Option<f64>,
    vocabulary_reference_lufs: Option<f64>,
    after_voice_gap_s: Option<String>,
    after_se_gap_s: Option<String>,
    end_post_roll_s: Option<String>,
    default_length_s: Option<String>,
    repeat_gap_s: Option<String>,
    #[serde(alias = "allow_nonverbal_overlap")]
    spans_performed_sound: Option<bool>,
}

struct AssetInput<'a> {
    name: &'a str,
    id: &'a str,
    layer: Option<(usize, usize)>,
    start: Option<&'a str>,
    end: Option<&'a str>,
}

impl RawBinding {
    fn asset_input<'a>(&'a self, name: &'a str) -> Option<AssetInput<'a>> {
        Some(AssetInput {
            name,
            id: self.asset.as_deref()?,
            layer: None,
            start: self.source_start_s.as_deref(),
            end: self.source_end_s.as_deref(),
        })
    }
}

impl RawLayer {
    fn input<'a>(&'a self, name: &'a str, p: usize, i: usize) -> AssetInput<'a> {
        AssetInput {
            name,
            id: &self.asset,
            layer: Some((p + 1, i + 1)),
            start: Some(&self.source_start_s),
            end: Some(&self.source_end_s),
        }
    }
}

impl AssetInput<'_> {
    fn error(&self, cause: io::Error, entry: Option<&CatalogEntry>) -> io::Error {
        let layer = self
            .layer
            .map(|(p, i)| format!(", pattern {p}, layer {i}"))
            .unwrap_or_default();
        let length = match entry {
            Some(e) if e.rate > 0 => {
                format!(
                    "{} s ({} frames)",
                    e.frames as f64 / f64::from(e.rate),
                    e.frames
                )
            }
            _ => "unknown".into(),
        };
        io::Error::new(cause.kind(), format!(
            "SE {:?}{layer}, asset {:?}, source_start_s={}, source_end_s={}, length={length}: {cause}",
            self.name, self.id, self.start.unwrap_or("omitted"), self.end.unwrap_or("omitted")
        ))
    }
}
fn finite(v: Option<f64>) -> io::Result<Option<f64>> {
    if v.is_some_and(|v| !v.is_finite()) {
        Err(invalid("non-finite SE value"))
    } else {
        Ok(v.map(crate::settings_hash::normalize_zero))
    }
}

fn parse_labels(text: &str) -> io::Result<BTreeMap<String, RawBinding>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Validate scalar types separately because serde_yaml's String decoder accepts
    // numbers verbatim, which preserves the spelling needed for sample-exact timing.
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    match syntax.as_mapping() {
        Some(labels) => validate_label_shape(labels)?,
        None if syntax.is_null() => return Ok(BTreeMap::new()),
        None => return Err(invalid("SE labels must be a mapping")),
    }
    let bindings: BTreeMap<String, RawBinding> = serde_yaml::from_str(text).map_err(invalid)?;
    for (name, binding) in &bindings {
        if binding
            .spatial_role
            .as_ref()
            .is_some_and(|role| !(-1.0..=1.0).contains(&role.pan(None)))
        {
            return Err(invalid("fixed pan outside [-1,1]"));
        }
        if binding.gain_db.is_some() && binding.vocabulary_gain_db.is_some() {
            return Err(invalid(format!(
                "SE {name:?}: gain_db and vocabulary_gain_db are mutually exclusive"
            )));
        }
        if binding.vocabulary_reference_lufs.is_some() && binding.vocabulary_gain_db.is_none() {
            return Err(invalid(format!(
                "SE {name:?}: vocabulary_reference_lufs requires vocabulary_gain_db"
            )));
        }
    }
    Ok(bindings)
}

fn validate_label_shape(labels: &serde_yaml::Mapping) -> io::Result<()> {
    use serde_yaml::Value;
    fn fields(value: &Value) -> io::Result<()> {
        for (key, value) in value
            .as_mapping()
            .ok_or_else(|| invalid("SE binding must be a mapping"))?
        {
            match key.as_str() {
                Some("asset") if !value.is_null() && !value.is_string() => {
                    return Err(invalid("asset must be a YAML string"))
                }
                Some(
                    name @ ("source_start_s"
                    | "source_end_s"
                    | "gain_db"
                    | "vocabulary_gain_db"
                    | "vocabulary_reference_lufs"
                    | "after_voice_gap_s"
                    | "after_se_gap_s"
                    | "end_post_roll_s"
                    | "default_length_s"
                    | "repeat_gap_s"
                    | "at_s"),
                ) => crate::yaml::finite_number(value, name)?,
                Some(_) => (),
                None => return Err(invalid("expected a YAML field name")),
            }
        }
        Ok(())
    }
    for (name, binding) in labels {
        if !name.is_string() {
            return Err(invalid("SE label must be a YAML string"));
        }
        fields(binding)?;
        if binding.get("asset").is_some_and(|v| !v.is_null())
            && (binding
                .get("default_length_s")
                .is_some_and(|v| !v.is_null())
                || binding.get("repeat_gap_s").is_some())
        {
            return Err(invalid(
                "default_length_s and repeat_gap_s require patterns",
            ));
        }
        if let Some(patterns) = binding.get("patterns").filter(|v| !v.is_null()) {
            for pattern in patterns
                .as_sequence()
                .ok_or_else(|| invalid("patterns must be a sequence"))?
            {
                let pattern = pattern
                    .as_mapping()
                    .ok_or_else(|| invalid("SE pattern must be a mapping"))?;
                if let Some(layers) = pattern.get("layers") {
                    for layer in layers
                        .as_sequence()
                        .ok_or_else(|| invalid("layers must be a sequence"))?
                    {
                        fields(layer)?;
                    }
                }
            }
        }
    }
    Ok(())
}

impl Labels {
    pub(super) fn from_text(
        text: &str,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Self> {
        let raw = parse_labels(text)?;
        let mut entries = BTreeMap::new();
        for entry in catalog.iter().filter(|_| !raw.is_empty()) {
            if entry.id.trim().is_empty() || entries.insert(entry.id.clone(), entry).is_some() {
                return Err(invalid("invalid or duplicate catalog ID"));
            }
        }
        let mut assets: BTreeMap<String, Asset> = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        let mut build_binding_hashes = BTreeMap::new();
        let mut resolve = |input: AssetInput<'_>, at_s: String, gain_db| {
            let entry = entries.get(input.id).copied();
            let context = |e| input.error(e, entry);
            let asset = match assets.get(input.id) {
                Some(value) => value.clone(),
                None => {
                    let entry = entry.ok_or_else(|| {
                        context(invalid(format!("unknown SE asset {}", input.id)))
                    })?;
                    let value = asset(entry, cache).map_err(context)?;
                    assets.insert(input.id.to_owned(), value.clone());
                    value
                }
            };
            let (start, end) = match (input.start, input.end) {
                (None, None) => Ok((0, asset.frames)),
                (Some(s), Some(e)) => interval(s, e, &asset),
                _ => Err(invalid("both SE range ends are required")),
            }
            .map_err(context)?;
            let at_s = Seconds::parse(at_s).map_err(context)?;
            if let Some((_, layer)) = input.layer {
                if layer == 1 && !at_s.value.is_zero() {
                    return Err(context(invalid(format!(
                        "first layer requires at_s=0, got {}",
                        at_s.as_str()
                    ))));
                }
            }
            Ok(Layer {
                asset,
                start,
                end,
                at_s,
                gain_db: finite(gain_db)?,
            })
        };
        for (name, r) in &raw {
            let name = label(name);
            if name.is_empty() || bindings.contains_key(&name) {
                return Err(invalid("empty or duplicate SE label"));
            }
            build_binding_hashes.insert(name.clone(), build_binding_hash(&name, r)?);
            let material = match (r.asset_input(&name), &r.patterns) {
                (Some(input), None) => Material::Asset(resolve(input, "0".into(), None)?),
                (None, Some(patterns)) => {
                    if r.source_start_s.is_some() || r.source_end_s.is_some() || patterns.is_empty()
                    {
                        return Err(invalid("invalid patterns"));
                    }
                    let mut result = Vec::new();
                    for (p_index, p) in patterns.iter().enumerate() {
                        if p.layers.is_empty() {
                            return Err(invalid("empty pattern"));
                        }
                        let mut layers = Vec::new();
                        for (i, l) in p.layers.iter().enumerate() {
                            layers.push(resolve(
                                l.input(&name, p_index, i),
                                l.at_s.clone(),
                                l.gain_db,
                            )?);
                        }
                        result.push(layers);
                    }
                    Material::Patterns(result)
                }
                _ => {
                    return Err(invalid(
                        "SE label requires exactly one of asset or patterns",
                    ))
                }
            };
            bindings.insert(
                name,
                Binding {
                    physical: [
                        ("target", &r.target),
                        ("site", &r.site),
                        ("object", &r.object),
                    ]
                    .into_iter()
                    .filter_map(|(k, v)| v.clone().map(|v| (k.into(), v)))
                    .collect(),
                    spatial_role: r.spatial_role.clone().unwrap_or_default(),
                    material,
                    gain_db: finite(r.gain_db)?,
                    vocabulary_gain_db: finite(r.vocabulary_gain_db)?,
                    vocabulary_reference_lufs: finite(r.vocabulary_reference_lufs)?,
                    after_voice_gap_s: positive(r.after_voice_gap_s.clone(), true)?,
                    after_se_gap_s: positive(r.after_se_gap_s.clone(), true)?,
                    end_post_roll_s: positive(r.end_post_roll_s.clone(), true)?,
                    default_length_s: positive(r.default_length_s.clone(), false)?,
                    repeat_gap_s: positive(r.repeat_gap_s.clone(), false)?,
                    spans_performed_sound: r.spans_performed_sound.unwrap_or(false),
                },
            );
        }
        Ok(Self {
            sha256: analysis_labels_hash(&raw)?.to_hex(),
            bindings,
            build_binding_hashes,
        })
    }
}
