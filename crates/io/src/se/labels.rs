mod catalog;
mod settings;
use super::{
    cache::{asset, StableText},
    label,
    library::{
        probe_wav_or_flac, resolve_relative_no_symlink, LoadedSeLibrary, SE_LABELS_SCHEMA_VERSION,
    },
    time::{interval, positive},
    Asset, Binding, Labels, Layer, Material, SePreparationCache, Seconds, SpatialRole,
};
use crate::{audio::StableSource, invalid};
pub(super) use catalog::parse_catalog_for_labels;
pub use catalog::{load_catalog, CatalogEntry};
use serde::{Deserialize, Serialize};
use settings::{analysis_parsed_labels_hash, build_parsed_binding_hash};
pub(crate) use settings::{build_settings_hash, hash_analysis_labels};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Component, Path},
};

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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ParsedLayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_start_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_end_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) range_s: Option<[String; 2]>,
    pub(super) at_s: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gain_db: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ParsedPattern {
    pub(super) layers: Vec<ParsedLayer>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ParsedBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) object: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) spatial_role: Option<SpatialRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) patterns: Option<Vec<ParsedPattern>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_start_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_end_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) range_s: Option<[String; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gain_reference_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) vocabulary_gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) vocabulary_reference_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) after_voice_gap_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) after_se_gap_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) end_post_roll_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_length_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repeat_gap_s: Option<String>,
    #[serde(default, alias = "allow_nonverbal_overlap")]
    pub(super) spans_performed_sound: Option<bool>,
}

impl ParsedBinding {
    fn to_legacy_raw(&self) -> Option<RawBinding> {
        if self.path.is_some() || self.range_s.is_some() || self.gain_reference_lufs.is_some() {
            return None;
        }
        let patterns = match &self.patterns {
            None => None,
            Some(patterns) => {
                let mut converted = Vec::with_capacity(patterns.len());
                for pattern in patterns {
                    let mut layers = Vec::with_capacity(pattern.layers.len());
                    for layer in &pattern.layers {
                        if layer.path.is_some() || layer.range_s.is_some() {
                            return None;
                        }
                        layers.push(RawLayer {
                            asset: layer.asset.clone()?,
                            source_start_s: layer.source_start_s.clone()?,
                            source_end_s: layer.source_end_s.clone()?,
                            at_s: layer.at_s.clone(),
                            gain_db: layer.gain_db,
                        });
                    }
                    converted.push(RawPattern { layers });
                }
                Some(converted)
            }
        };
        Some(RawBinding {
            target: self.target.clone(),
            site: self.site.clone(),
            object: self.object.clone(),
            spatial_role: self.spatial_role.clone(),
            asset: self.asset.clone(),
            patterns,
            source_start_s: self.source_start_s.clone(),
            source_end_s: self.source_end_s.clone(),
            gain_db: self.gain_db,
            vocabulary_gain_db: self.vocabulary_gain_db,
            vocabulary_reference_lufs: self.vocabulary_reference_lufs,
            after_voice_gap_s: self.after_voice_gap_s.clone(),
            after_se_gap_s: self.after_se_gap_s.clone(),
            end_post_roll_s: self.end_post_roll_s.clone(),
            default_length_s: self.default_length_s.clone(),
            repeat_gap_s: self.repeat_gap_s.clone(),
            spans_performed_sound: self.spans_performed_sound,
        })
    }

    fn effective_range(&self) -> (Option<&str>, Option<&str>) {
        match &self.range_s {
            Some([start, end]) => (Some(start.as_str()), Some(end.as_str())),
            None => (self.source_start_s.as_deref(), self.source_end_s.as_deref()),
        }
    }

    fn asset_input<'a>(&'a self, name: &'a str) -> Option<AssetInput<'a>> {
        let (start, end) = self.effective_range();
        Some(AssetInput {
            name,
            id: self.asset.as_deref()?,
            layer: None,
            start,
            end,
        })
    }

    fn path_input<'a>(&'a self, name: &'a str) -> Option<PathInput<'a>> {
        let (start, end) = self.effective_range();
        Some(PathInput {
            name,
            path: self.path.as_deref()?,
            layer: None,
            start,
            end,
        })
    }
}

impl ParsedLayer {
    pub(super) fn effective_range(&self) -> (Option<&str>, Option<&str>) {
        match &self.range_s {
            Some([start, end]) => (Some(start.as_str()), Some(end.as_str())),
            None => (self.source_start_s.as_deref(), self.source_end_s.as_deref()),
        }
    }

    fn asset_input<'a>(&'a self, name: &'a str, p: usize, i: usize) -> Option<AssetInput<'a>> {
        let (start, end) = self.effective_range();
        Some(AssetInput {
            name,
            id: self.asset.as_deref()?,
            layer: Some((p + 1, i + 1)),
            start,
            end,
        })
    }

    fn path_input<'a>(&'a self, name: &'a str, p: usize, i: usize) -> Option<PathInput<'a>> {
        let (start, end) = self.effective_range();
        Some(PathInput {
            name,
            path: self.path.as_deref()?,
            layer: Some((p + 1, i + 1)),
            start,
            end,
        })
    }
}

struct AssetInput<'a> {
    name: &'a str,
    id: &'a str,
    layer: Option<(usize, usize)>,
    start: Option<&'a str>,
    end: Option<&'a str>,
}

struct PathInput<'a> {
    name: &'a str,
    path: &'a str,
    layer: Option<(usize, usize)>,
    start: Option<&'a str>,
    end: Option<&'a str>,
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
        io::Error::new(
            cause.kind(),
            format!(
                "SE {:?}{layer}, asset {:?}, source_start_s={}, source_end_s={}, length={length}: {cause}",
                self.name,
                self.id,
                self.start.unwrap_or("omitted"),
                self.end.unwrap_or("omitted")
            ),
        )
    }
}

impl PathInput<'_> {
    fn error(&self, cause: io::Error, asset: Option<&Asset>) -> io::Error {
        let layer = self
            .layer
            .map(|(p, i)| format!(", pattern {p}, layer {i}"))
            .unwrap_or_default();
        let length = match asset {
            Some(a) if a.rate > 0 => {
                format!(
                    "{} s ({} frames)",
                    a.frames as f64 / f64::from(a.rate),
                    a.frames
                )
            }
            _ => "unknown".into(),
        };
        io::Error::new(
            cause.kind(),
            format!(
                "SE {:?}{layer}, path {:?}, range_s=({}, {}), length={length}: {cause}",
                self.name,
                self.path,
                self.start.unwrap_or("omitted"),
                self.end.unwrap_or("omitted")
            ),
        )
    }
}

fn finite(v: Option<f64>) -> io::Result<Option<f64>> {
    if v.is_some_and(|v| !v.is_finite()) {
        Err(invalid("non-finite SE value"))
    } else {
        Ok(v.map(crate::settings_hash::normalize_zero))
    }
}

pub(super) fn parse_extended_labels(text: &str) -> io::Result<BTreeMap<String, ParsedBinding>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LabelsEnvelope {
        schema: String,
        #[serde(default)]
        labels: Option<BTreeMap<String, ParsedBinding>>,
    }

    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Validate scalar types separately because serde_yaml's String decoder accepts
    // numbers verbatim, which preserves the spelling needed for sample-exact timing.
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    let mapping = match syntax.as_mapping() {
        Some(labels) => labels,
        None if syntax.is_null() => return Ok(BTreeMap::new()),
        None => return Err(invalid("SE labels must be a mapping")),
    };

    let bindings: BTreeMap<String, ParsedBinding> =
        if let Some(schema) = mapping.get("schema").and_then(|v| v.as_str()) {
            if schema != SE_LABELS_SCHEMA_VERSION {
                return Err(invalid(format!("unsupported SE labels schema: {schema}")));
            }
            for (key, _) in mapping {
                match key.as_str() {
                    Some("schema" | "labels") => {}
                    Some(other) => {
                        return Err(invalid(format!(
                            "unknown top-level field in SE labels document: {other}"
                        )))
                    }
                    None => return Err(invalid("expected a YAML field name")),
                }
            }
            match mapping.get("labels") {
                Some(value) if value.is_null() => return Ok(BTreeMap::new()),
                Some(value) => {
                    let labels_mapping = value
                        .as_mapping()
                        .ok_or_else(|| invalid("SE labels must be a mapping"))?;
                    validate_label_shape(labels_mapping)?;
                }
                None => return Ok(BTreeMap::new()),
            }
            let envelope: LabelsEnvelope = serde_yaml::from_str(text).map_err(invalid)?;
            if envelope.schema != SE_LABELS_SCHEMA_VERSION {
                return Err(invalid(format!(
                    "unsupported SE labels schema: {}",
                    envelope.schema
                )));
            }
            envelope.labels.unwrap_or_default()
        } else {
            validate_label_shape(mapping)?;
            serde_yaml::from_str(text).map_err(invalid)?
        };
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
        if binding.gain_reference_lufs.is_some()
            && (binding.vocabulary_gain_db.is_some() || binding.vocabulary_reference_lufs.is_some())
        {
            return Err(invalid(format!(
                "SE {name:?}: gain_reference_lufs cannot be combined with vocabulary_gain_db or vocabulary_reference_lufs"
            )));
        }
        if binding.range_s.is_some()
            && (binding.source_start_s.is_some() || binding.source_end_s.is_some())
        {
            return Err(invalid(format!(
                "SE {name:?}: range_s cannot be combined with source_start_s or source_end_s"
            )));
        }
        if let Some(patterns) = &binding.patterns {
            for (p_idx, pattern) in patterns.iter().enumerate() {
                for (l_idx, layer) in pattern.layers.iter().enumerate() {
                    if layer.range_s.is_some()
                        && (layer.source_start_s.is_some() || layer.source_end_s.is_some())
                    {
                        return Err(invalid(format!(
                            "SE {name:?}, pattern {}, layer {}: range_s cannot be combined with source_start_s or source_end_s",
                            p_idx + 1,
                            l_idx + 1
                        )));
                    }
                }
            }
        }
    }
    Ok(bindings)
}

fn validate_label_shape(labels: &serde_yaml::Mapping) -> io::Result<()> {
    use serde_yaml::Value;
    fn validate_range_array(value: &Value) -> io::Result<()> {
        if value.is_null() {
            return Ok(());
        }
        let seq = value
            .as_sequence()
            .ok_or_else(|| invalid("range_s must be a 2-element sequence"))?;
        if seq.len() != 2 {
            return Err(invalid("range_s must have exactly 2 elements"));
        }
        for item in seq {
            if item.is_null() {
                return Err(invalid("range_s elements must be finite numbers"));
            }
            crate::yaml::finite_number(item, "range_s")?;
        }
        Ok(())
    }
    fn fields(value: &Value) -> io::Result<()> {
        for (key, value) in value
            .as_mapping()
            .ok_or_else(|| invalid("SE binding must be a mapping"))?
        {
            match key.as_str() {
                Some("asset") if !value.is_null() && !value.is_string() => {
                    return Err(invalid("asset must be a YAML string"))
                }
                Some("path") if !value.is_null() && !value.is_string() => {
                    return Err(invalid("path must be a YAML string"))
                }
                Some("range_s") => validate_range_array(value)?,
                Some(
                    name @ ("source_start_s"
                    | "source_end_s"
                    | "gain_db"
                    | "gain_reference_lufs"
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
        let has_single_source = binding.get("asset").is_some_and(|v| !v.is_null())
            || binding.get("path").is_some_and(|v| !v.is_null());
        if has_single_source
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

fn load_direct_path_asset(rel_path: &str, work_root: &Path) -> io::Result<Asset> {
    if rel_path.trim().is_empty() {
        return Err(invalid("SE direct path must not be empty"));
    }
    let rel = Path::new(rel_path);
    let resolved_path = resolve_relative_no_symlink(work_root, rel)?;
    let mut source = StableSource::open(&resolved_path)?;
    let (rate, channels, frames) = probe_wav_or_flac(&mut source)?;
    let digest = crate::snapshot::hash_file(source.file())?;
    source.verify()?;
    let mut normalized = Vec::new();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => normalized.push("..".to_owned()),
            Component::Normal(part) => {
                let s = part
                    .to_str()
                    .ok_or_else(|| invalid("SE path is not valid UTF-8"))?;
                normalized.push(s.to_owned());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid("SE direct path must be relative to work root"));
            }
        }
    }
    let id = format!("path:{}", normalized.join("/"));
    Ok(Asset {
        id,
        category_id: None,
        path: resolved_path,
        sha256: digest.to_hex(),
        rate,
        channels,
        frames,
    })
}

impl Labels {
    pub fn load_in_work(
        path: &Path,
        work_root: &Path,
        catalog: &[CatalogEntry],
    ) -> io::Result<Self> {
        let input = StableText::read(path)?;
        let cache = SePreparationCache::default();
        let labels = Self::from_text_in_root(&input.text, Some(work_root), catalog, &cache)?;
        input.stamp.verify_current()?;
        Ok(labels)
    }

    pub fn load_with_libraries(
        path: &Path,
        work_root: &Path,
        libraries: &[LoadedSeLibrary],
    ) -> io::Result<Self> {
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for library in libraries {
            for entry in library.catalog_entries() {
                if seen.insert(entry.id.clone()) {
                    entries.push(entry);
                }
            }
        }
        Self::load_in_work(path, work_root, &entries)
    }

    pub(super) fn from_text(
        text: &str,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Self> {
        Self::from_text_in_root(text, None, catalog, cache)
    }

    fn from_text_in_root(
        text: &str,
        work_root: Option<&Path>,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Self> {
        let raw = parse_extended_labels(text)?;
        let mut entries = BTreeMap::new();
        for entry in catalog.iter().filter(|_| !raw.is_empty()) {
            if entry.id.trim().is_empty() || entries.insert(entry.id.clone(), entry).is_some() {
                return Err(invalid("invalid or duplicate catalog ID"));
            }
        }
        let mut assets: BTreeMap<String, Asset> = BTreeMap::new();
        let mut path_assets: BTreeMap<String, Asset> = BTreeMap::new();
        let mut bindings = BTreeMap::new();
        let mut build_binding_hashes = BTreeMap::new();

        let mut resolve_asset = |input: AssetInput<'_>, at_s: String, gain_db| {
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

        let mut resolve_path = |input: PathInput<'_>, at_s: String, gain_db| {
            let root = work_root.ok_or_else(|| {
                input.error(
                    invalid("direct SE path requires work_root; use Labels::load_in_work"),
                    None,
                )
            })?;
            let asset = match path_assets.get(input.path) {
                Some(value) => value.clone(),
                None => {
                    let value = load_direct_path_asset(input.path, root)
                        .map_err(|e| input.error(e, None))?;
                    path_assets.insert(input.path.to_owned(), value.clone());
                    value
                }
            };
            let context = |e| input.error(e, Some(&asset));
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
            build_binding_hashes.insert(name.clone(), build_parsed_binding_hash(&name, r)?);
            let material = match (r.asset_input(&name), r.path_input(&name), &r.patterns) {
                (Some(input), None, None) => {
                    Material::Asset(resolve_asset(input, "0".into(), None)?)
                }
                (None, Some(input), None) => {
                    Material::Asset(resolve_path(input, "0".into(), None)?)
                }
                (None, None, Some(patterns)) => {
                    if r.source_start_s.is_some()
                        || r.source_end_s.is_some()
                        || r.range_s.is_some()
                        || patterns.is_empty()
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
                            let (start_opt, end_opt) = l.effective_range();
                            if start_opt.is_none() || end_opt.is_none() {
                                return Err(invalid(format!(
                                    "SE {name:?}, pattern {}, layer {}: requires range_s or both source_start_s and source_end_s",
                                    p_index + 1,
                                    i + 1
                                )));
                            }
                            let layer = match (
                                l.asset_input(&name, p_index, i),
                                l.path_input(&name, p_index, i),
                            ) {
                                (Some(input), None) => {
                                    resolve_asset(input, l.at_s.clone(), l.gain_db)?
                                }
                                (None, Some(input)) => {
                                    resolve_path(input, l.at_s.clone(), l.gain_db)?
                                }
                                _ => {
                                    return Err(invalid(format!(
                                        "SE {name:?}, pattern {}, layer {}: requires exactly one of asset or path",
                                        p_index + 1,
                                        i + 1
                                    )))
                                }
                            };
                            layers.push(layer);
                        }
                        result.push(layers);
                    }
                    Material::Patterns(result)
                }
                _ => {
                    return Err(invalid(
                        "SE label requires exactly one of asset, path, or patterns",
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
                    gain_reference_lufs: finite(r.gain_reference_lufs)?,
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
            sha256: analysis_parsed_labels_hash(&raw)?.to_hex(),
            bindings,
            build_binding_hashes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_audio::media::wave::write_pcm24;
    use std::fs;

    #[test]
    fn direct_path_range_s_and_gain_reference_lufs_work_end_to_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let se_dir = root.join("se");
        fs::create_dir_all(&se_dir).expect("mkdir");
        let wav = se_dir.join("door.wav");
        write_pcm24(&wav, &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let expected_sha = crate::snapshot::hash_path(&wav).expect("hash").to_hex();

        let labels_path = root.join("se_labels.yaml");
        fs::write(
            &labels_path,
            concat!(
                "ドア:\n",
                "  path: se/door.wav\n",
                "  range_s: [0.02, 0.08]\n",
                "  gain_db: -6.0\n",
                "  gain_reference_lufs: -34.46\n",
                "  object: door\n",
                "素:\n",
                "  path: se/door.wav\n",
                "  gain_db: -3.0\n",
            ),
        )
        .expect("write labels");

        let labels = Labels::load_in_work(&labels_path, root, &[]).expect("load labels");
        let door = &labels.bindings["ドア"];
        let Material::Asset(layer) = &door.material else {
            assert!(matches!(door.material, Material::Asset(_)));
            return;
        };
        assert_eq!(layer.asset.sha256, expected_sha);
        assert_eq!(layer.asset.rate, 48_000);
        assert_eq!(layer.asset.channels, 1);
        assert_eq!(layer.asset.frames, 4_800);
        assert_eq!((layer.start, layer.end), (960, 3_840));
        assert_eq!(door.gain_reference_lufs, Some(-34.46));
        let adjusted = door
            .resolve_word_gain_db(-24.46)
            .expect("resolve gain")
            .expect("some gain");
        assert!((adjusted - 4.0).abs() < 1e-12);

        let raw = &labels.bindings["素"];
        assert_eq!(raw.gain_reference_lufs, None);
        assert_eq!(
            raw.resolve_word_gain_db(-24.46).expect("raw gain"),
            Some(-3.0)
        );
    }

    #[test]
    fn direct_path_rejects_absolute_symlink_and_out_of_bounds_range() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav = root.join("a.wav");
        write_pcm24(&wav, &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let labels_path = root.join("se_labels.yaml");

        fs::write(&labels_path, format!("x: {{path: {:?}}}\n", wav)).expect("write");
        assert!(Labels::load_in_work(&labels_path, root, &[]).is_err());

        fs::write(&labels_path, "x: {path: a.wav, range_s: [0.0, 0.5]}\n").expect("write");
        assert!(Labels::load_in_work(&labels_path, root, &[]).is_err());

        fs::write(
            &labels_path,
            "x: {path: a.wav, range_s: [0.0, 0.1], source_start_s: 0.0}\n",
        )
        .expect("write");
        assert!(Labels::load_in_work(&labels_path, root, &[]).is_err());

        fs::write(&labels_path, "x: {path: a.wav, asset: id}\n").expect("write");
        assert!(Labels::load_in_work(&labels_path, root, &[]).is_err());

        #[cfg(unix)]
        {
            #[expect(
                clippy::disallowed_methods,
                reason = "Create a symlink to verify symlink rejection"
            )]
            fn make_symlink(src: &Path, dst: &Path) -> io::Result<()> {
                std::os::unix::fs::symlink(src, dst)
            }
            let link = root.join("link.wav");
            make_symlink(&wav, &link).expect("symlink");
            fs::write(&labels_path, "x: {path: link.wav}\n").expect("write");
            assert!(Labels::load_in_work(&labels_path, root, &[]).is_err());
        }
    }

    #[test]
    fn schema_envelope_and_analysis_hash_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav = root.join("a.wav");
        write_pcm24(&wav, &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let labels_path = root.join("se_labels.yaml");
        fs::write(
            &labels_path,
            "schema: otohane.se-labels.v1\nlabels:\n  波:\n    path: a.wav\n    range_s: [0.0, 0.1]\n",
        )
        .expect("write labels");
        let labels = Labels::load_in_work(&labels_path, root, &[]).expect("load");
        assert!(labels.bindings.contains_key("波"));
        let hash = hash_analysis_labels(&labels_path).expect("hash");
        assert_eq!(hash.to_hex(), labels.sha256);
    }
}
