mod catalog;
mod settings;
use super::{
    cache::{asset, StableText},
    label,
    library::{
        collect_library_catalog_entries, probe_wav, resolve_gain_reference_lufs,
        resolve_relative_no_symlink, LoadedSeLibrary, SeReviewState, SE_LABELS_SCHEMA_VERSION,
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
    pub(super) after_voice_gap_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) after_se_gap_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) end_post_roll_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) default_length_s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) repeat_gap_s: Option<String>,
    #[serde(default)]
    pub(super) allow_nonverbal_overlap: Option<bool>,
}

impl ParsedBinding {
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

#[derive(Clone, Copy, Debug)]
enum AssetOrigin<'a> {
    Library(&'a LoadedSeLibrary),
    NonLibrary,
}

fn classify_layer_origin<'a>(layer: &Layer, libraries: &'a [LoadedSeLibrary]) -> AssetOrigin<'a> {
    if let Some(owner) = libraries.iter().find(|lib| {
        lib.assets
            .get(layer.asset.id.as_str())
            .is_some_and(|resolved| {
                resolved
                    .asset
                    .sha256
                    .eq_ignore_ascii_case(&layer.asset.sha256)
            })
    }) {
        AssetOrigin::Library(owner)
    } else {
        AssetOrigin::NonLibrary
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

    let bindings: BTreeMap<String, ParsedBinding> = if Labels::is_level2_envelope(mapping) {
        let schema = mapping
            .get("schema")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("missing SE labels schema"))?;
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
        if binding.gain_reference_lufs.is_some() && binding.gain_db.is_none() {
            return Err(invalid(format!(
                "SE {name:?}: gain_reference_lufs requires gain_db"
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
    let (rate, channels, frames) = probe_wav(&mut source)?;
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
    pub(crate) fn is_level2_envelope(mapping: &serde_yaml::Mapping) -> bool {
        mapping
            .get(serde_yaml::Value::String("schema".to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .is_some()
    }

    pub(crate) fn extract_referenced_asset_ids(text: &str) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(text) else {
            return ids;
        };
        let Some(root_map) = value.as_mapping() else {
            return ids;
        };
        let entries = if Self::is_level2_envelope(root_map) {
            match root_map
                .get(serde_yaml::Value::String("labels".to_owned()))
                .and_then(serde_yaml::Value::as_mapping)
            {
                Some(labels_map) => labels_map,
                None => return ids,
            }
        } else {
            root_map
        };
        for (_, entry) in entries {
            let Some(map) = entry.as_mapping() else {
                continue;
            };
            if let Some(id) = map
                .get(serde_yaml::Value::String("asset".to_owned()))
                .and_then(serde_yaml::Value::as_str)
            {
                ids.insert(id.to_owned());
            }
            if let Some(patterns) = map
                .get(serde_yaml::Value::String("patterns".to_owned()))
                .and_then(serde_yaml::Value::as_sequence)
            {
                for pattern in patterns {
                    if let Some(layers) = pattern
                        .as_mapping()
                        .and_then(|m| m.get(serde_yaml::Value::String("layers".to_owned())))
                        .and_then(serde_yaml::Value::as_sequence)
                    {
                        for layer in layers {
                            if let Some(id) = layer
                                .as_mapping()
                                .and_then(|m| m.get(serde_yaml::Value::String("asset".to_owned())))
                                .and_then(serde_yaml::Value::as_str)
                            {
                                ids.insert(id.to_owned());
                            }
                        }
                    }
                }
            }
        }
        ids
    }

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

    pub fn apply_library_gain_references(
        &mut self,
        libraries: &[LoadedSeLibrary],
    ) -> io::Result<()> {
        const INHERITED_GAIN_REF_DOMAIN: &[u8] =
            b"otohane-build-se-label-inherited-gain-reference-v1\0";

        let non_rejected_sound_ref = |library: &LoadedSeLibrary, label_name: &str| {
            library
                .name_index
                .get(label_name)
                .and_then(|sound_id| library.sounds.get(sound_id))
                .filter(|sound| sound.review_state != SeReviewState::Rejected)
                .map(|sound| sound.gain_reference_lufs)
        };

        for (label_name, binding) in &mut self.bindings {
            if binding.gain_reference_lufs.is_some() || binding.gain_db.is_none() {
                continue;
            }
            let Some(owner) =
                binding.material.layers().find_map(|layer| {
                    match classify_layer_origin(layer, libraries) {
                        AssetOrigin::Library(owner) => Some(owner),
                        AssetOrigin::NonLibrary => None,
                    }
                })
            else {
                continue;
            };

            let sound_ref = non_rejected_sound_ref(owner, label_name).flatten();
            let library_ref = owner.manifest.loudness_reference_lufs;

            let inherited = resolve_gain_reference_lufs(None, sound_ref, library_ref);
            let Some(ref_lufs) = finite(inherited)? else {
                continue;
            };
            binding.gain_reference_lufs = Some(ref_lufs);
            if let Some(base_hash) = self.build_binding_hashes.get(label_name).copied() {
                let bytes = crate::settings_hash::canonical_bytes(&(
                    label_name.as_str(),
                    base_hash.to_hex(),
                    ref_lufs,
                ))?;
                let updated = crate::settings_hash::domain_hash(INHERITED_GAIN_REF_DOMAIN, &bytes);
                self.build_binding_hashes
                    .insert(label_name.clone(), updated);
            }
        }
        Ok(())
    }

    pub fn load_with_libraries(
        path: &Path,
        work_root: &Path,
        libraries: &[LoadedSeLibrary],
    ) -> io::Result<Self> {
        let entries = collect_library_catalog_entries(libraries)?;
        let mut labels = Self::load_in_work(path, work_root, &entries)?;
        labels.apply_library_gain_references(libraries)?;
        Ok(labels)
    }

    pub(super) fn from_text(
        text: &str,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Self> {
        Self::from_text_in_root(text, None, catalog, cache)
    }

    pub(super) fn from_text_in_root(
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
                    after_voice_gap_s: positive(r.after_voice_gap_s.clone(), true)?,
                    after_se_gap_s: positive(r.after_se_gap_s.clone(), true)?,
                    end_post_roll_s: positive(r.end_post_roll_s.clone(), true)?,
                    default_length_s: positive(r.default_length_s.clone(), false)?,
                    repeat_gap_s: positive(r.repeat_gap_s.clone(), false)?,
                    allow_nonverbal_overlap: r.allow_nonverbal_overlap.unwrap_or(false),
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
    use std::{collections::BTreeSet, fs};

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
    fn direct_path_ids_drop_current_directory_and_repeated_separators() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("dir")).expect("mkdir");
        write_pcm24(&root.join("dir/a.wav"), &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let labels_path = root.join("se_labels.yaml");
        fs::write(
            &labels_path,
            "x: {path: ./dir/a.wav}\ny: {path: dir//a.wav}\n",
        )
        .expect("write");
        let labels = Labels::load_in_work(&labels_path, root, &[]).expect("load");
        assert_eq!(
            labels.assets().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            ["path:dir/a.wav", "path:dir/a.wav"]
        );
    }

    #[test]
    fn source_errors_name_the_label_layer_source_and_length() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav = root.join("a.wav");
        write_pcm24(&wav, &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let entry = CatalogEntry {
            id: "a".into(),
            category_id: None,
            path: wav.clone(),
            sha256: crate::snapshot::hash_path(&wav).expect("hash").to_hex(),
            rate: 48_000,
            channels: 1,
            frames: 4_800,
        };
        let labels_path = root.join("se_labels.yaml");
        for (document, expected) in [
            (
                "x: {path: a.wav, range_s: [0.0, 0.5]}",
                r#"SE "x", path "a.wav", range_s=(0.0, 0.5), length=0.1 s (4800 frames): SE range too short or out of bounds"#,
            ),
            (
                "x: {asset: a, source_start_s: 0}",
                r#"SE "x", asset "a", source_start_s=0, source_end_s=omitted, length=0.1 s (4800 frames): both SE range ends are required"#,
            ),
            (
                "x: {asset: b}",
                r#"SE "x", asset "b", source_start_s=omitted, source_end_s=omitted, length=unknown: unknown SE asset b"#,
            ),
            (
                "x: {path: ' '}",
                r#"SE "x", path " ", range_s=(omitted, omitted), length=unknown: SE direct path must not be empty"#,
            ),
            (
                "x: {patterns: [{layers: [{path: a.wav, range_s: [0, 0.1], at_s: 0.01}]}]}",
                r#"SE "x", pattern 1, layer 1, path "a.wav", range_s=(0, 0.1), length=0.1 s (4800 frames): first layer requires at_s=0, got 0.01"#,
            ),
            (
                "x: {patterns: [{layers: [{asset: a, range_s: [0, 0.1], at_s: 0.01}]}]}",
                r#"SE "x", pattern 1, layer 1, asset "a", source_start_s=0, source_end_s=0.1, length=0.1 s (4800 frames): first layer requires at_s=0, got 0.01"#,
            ),
            (
                "x: {patterns: [{layers: [{asset: a, path: a.wav, range_s: [0, 0.1], at_s: 0}]}]}",
                r#"SE "x", pattern 1, layer 1: requires exactly one of asset or path"#,
            ),
            (
                "x: {patterns: [{layers: [{path: a.wav, at_s: 0}]}]}",
                r#"SE "x", pattern 1, layer 1: requires range_s or both source_start_s and source_end_s"#,
            ),
            (
                "x: {asset: a, path: a.wav}",
                "SE label requires exactly one of asset, path, or patterns",
            ),
            (
                "x: {asset: a, path: a.wav, patterns: [{layers: [{asset: a, range_s: [0, 0.1], at_s: 0}]}]}",
                "SE label requires exactly one of asset, path, or patterns",
            ),
            (
                "x: {object: door}",
                "SE label requires exactly one of asset, path, or patterns",
            ),
        ] {
            fs::write(&labels_path, document).expect("write");
            let error = Labels::load_in_work(&labels_path, root, std::slice::from_ref(&entry))
                .expect_err(document);
            assert_eq!(error.to_string(), expected, "{document}");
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

    #[test]
    fn direct_path_rejects_flac_with_wav_required_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let flac = root.join("clip.flac");
        fs::write(&flac, b"fLaC\x80\x00\x00\x22").expect("write flac header");
        let labels_path = root.join("se_labels.yaml");
        fs::write(&labels_path, "音:\n  path: clip.flac\n").expect("write labels");
        let err = Labels::load_in_work(&labels_path, root, &[]).expect_err("flac must fail");
        assert!(
            err.to_string()
                .contains("unsupported SE audio format (WAV required)"),
            "{err}"
        );
    }

    #[test]
    fn load_with_libraries_rejects_conflicting_asset_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_a = root.join("lib_a/a.wav");
        let wav_b = root.join("lib_b/b.wav");
        fs::create_dir_all(root.join("lib_a")).expect("mkdir a");
        fs::create_dir_all(root.join("lib_b")).expect("mkdir b");
        write_pcm24(&wav_a, &vec![0i32; 4_800], 48_000, 1).expect("write a");
        write_pcm24(&wav_b, &vec![0i32; 9_600], 48_000, 1).expect("write b");
        let sha_a = crate::snapshot::hash_path(&wav_a).expect("hash a").to_hex();
        let sha_b = crate::snapshot::hash_path(&wav_b).expect("hash b").to_hex();

        let lib_a_path = root.join("lib_a/library.yaml");
        fs::write(
            &lib_a_path,
            format!(
                "schema: otohane.se-library.v1\nid: a\nassets:\n  - id: dup\n    path: a.wav\n    sha256: {sha_a}\n"
            ),
        )
        .expect("write lib_a");
        let lib_b_path = root.join("lib_b/library.yaml");
        fs::write(
            &lib_b_path,
            format!(
                "schema: otohane.se-library.v1\nid: b\nassets:\n  - id: dup\n    path: b.wav\n    sha256: {sha_b}\n"
            ),
        )
        .expect("write lib_b");
        let labels_path = root.join("se_labels.yaml");
        fs::write(&labels_path, "音:\n  asset: dup\n").expect("write labels");

        let lib_a = LoadedSeLibrary::load(&lib_a_path).expect("load a");
        let lib_b = LoadedSeLibrary::load(&lib_b_path).expect("load b");
        let err = Labels::load_with_libraries(&labels_path, root, &[lib_a, lib_b])
            .expect_err("conflicting asset id must fail");
        assert!(err.to_string().contains("conflicting SE asset id"), "{err}");
    }

    #[test]
    fn apply_library_gain_references_skips_rejected_prefers_owner_and_updates_build_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("lib_a")).expect("mkdir a");
        fs::create_dir_all(root.join("lib_b")).expect("mkdir b");
        let wav_a = root.join("lib_a/a.wav");
        let wav_b = root.join("lib_b/b.wav");
        write_pcm24(&wav_a, &vec![0i32; 4_800], 48_000, 1).expect("write a");
        write_pcm24(&wav_b, &vec![0i32; 4_800], 48_000, 1).expect("write b");
        let sha_a = crate::snapshot::hash_path(&wav_a).expect("hash a").to_hex();
        let sha_b = crate::snapshot::hash_path(&wav_b).expect("hash b").to_hex();

        let lib_a_path = root.join("lib_a/library.yaml");
        fs::write(
            &lib_a_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: lib_a\n",
                    "loudness_reference_lufs: -20.0\n",
                    "assets:\n",
                    "  - id: asset_a\n",
                    "    path: a.wav\n",
                    "    sha256: {sha_a}\n",
                    "sounds:\n",
                    "  - id: s_a\n",
                    "    names: [ドア]\n",
                    "    mode: one_shot\n",
                    "    asset: asset_a\n",
                    "    gain_db: -5.0\n",
                    "    gain_reference_lufs: -18.0\n",
                    "    review_state: heard\n",
                ),
                sha_a = sha_a,
            ),
        )
        .expect("write lib_a");

        let lib_b_path = root.join("lib_b/library.yaml");
        fs::write(
            &lib_b_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: lib_b\n",
                    "loudness_reference_lufs: -34.0\n",
                    "assets:\n",
                    "  - id: asset_b\n",
                    "    path: b.wav\n",
                    "    sha256: {sha_b}\n",
                    "sounds:\n",
                    "  - id: s_b_rejected\n",
                    "    names: [ドア]\n",
                    "    mode: one_shot\n",
                    "    asset: asset_b\n",
                    "    gain_db: -5.0\n",
                    "    gain_reference_lufs: -99.0\n",
                    "    review_state: rejected\n",
                ),
                sha_b = sha_b,
            ),
        )
        .expect("write lib_b");

        let labels_path = root.join("se_labels.yaml");
        fs::write(&labels_path, "ドア:\n  asset: asset_b\n  gain_db: -6.0\n")
            .expect("write labels");

        let lib_a = LoadedSeLibrary::load(&lib_a_path).expect("load a");
        let lib_b = LoadedSeLibrary::load(&lib_b_path).expect("load b");
        let used = BTreeSet::from(["ドア".to_owned()]);

        let loaded = Labels::load_with_libraries(&labels_path, root, &[lib_a.clone(), lib_b])
            .expect("load with libs");
        assert_eq!(loaded.bindings["ドア"].gain_reference_lufs, Some(-34.0));
        let hash_34 = build_settings_hash(Some(&loaded), &used).expect("hash -34");

        // Idempotent when called a second time.
        let mut loaded_again = loaded.clone();
        let lib_b_same = LoadedSeLibrary::load(&lib_b_path).expect("load b again");
        loaded_again
            .apply_library_gain_references(&[lib_a.clone(), lib_b_same])
            .expect("idempotent apply");
        assert_eq!(
            build_settings_hash(Some(&loaded_again), &used).expect("hash idempotent"),
            hash_34
        );

        // Changing library loudness_reference_lufs changes build_settings_hash.
        fs::write(
            &lib_b_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: lib_b\n",
                    "loudness_reference_lufs: -28.0\n",
                    "assets:\n",
                    "  - id: asset_b\n",
                    "    path: b.wav\n",
                    "    sha256: {sha_b}\n",
                ),
                sha_b = sha_b,
            ),
        )
        .expect("update lib_b");
        let lib_b_updated = LoadedSeLibrary::load(&lib_b_path).expect("load updated b");
        let loaded_28 = Labels::load_with_libraries(&labels_path, root, &[lib_a, lib_b_updated])
            .expect("load with updated b");
        assert_eq!(loaded_28.bindings["ドア"].gain_reference_lufs, Some(-28.0));
        let hash_28 = build_settings_hash(Some(&loaded_28), &used).expect("hash -28");
        assert_ne!(hash_34, hash_28);
    }

    #[test]
    fn extract_referenced_asset_ids_handles_level1_label_named_labels() {
        let level1 = "labels:\n  asset: bell\ndoor:\n  asset: oak\n";
        let ids = Labels::extract_referenced_asset_ids(level1);
        assert_eq!(ids, BTreeSet::from(["bell".to_owned(), "oak".to_owned()]));

        let level2 = "schema: otohane.se-labels.v1\nlabels:\n  labels:\n    asset: bell\n  door:\n    asset: oak\n";
        assert_eq!(
            Labels::extract_referenced_asset_ids(level2),
            BTreeSet::from(["bell".to_owned(), "oak".to_owned()])
        );

        let empty_level2 = "schema: otohane.se-labels.v1\nlabels: null\n";
        assert!(Labels::extract_referenced_asset_ids(empty_level2).is_empty());
    }

    #[test]
    fn apply_library_gain_references_uses_explicit_library_origin_not_path_prefix() {
        use super::super::library::{
            AssetsSource, ResolvedSeLibraryAsset, SeLibraryAsset, SeLibraryManifest,
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav = root.join("bell.wav");
        write_pcm24(&wav, &vec![0i32; 4_800], 48_000, 1).expect("write wav");
        let sha = crate::snapshot::hash_path(&wav).expect("hash").to_hex();

        let synth_lib = LoadedSeLibrary {
            manifest_path: root.join("library.yaml"),
            root_dir: root.to_path_buf(),
            manifest: SeLibraryManifest {
                schema: super::super::library::SE_LIBRARY_SCHEMA_VERSION.to_owned(),
                id: "synth".to_owned(),
                loudness_reference_lufs: Some(-29.5),
                categories: BTreeMap::new(),
                assets: AssetsSource::Inline(Vec::new()),
                sounds: None,
            },
            assets: BTreeMap::from([(
                "path:bell".to_owned(),
                ResolvedSeLibraryAsset {
                    asset: SeLibraryAsset {
                        id: "path:bell".to_owned(),
                        path: std::path::PathBuf::from("bell.wav"),
                        sha256: sha.clone(),
                        category: None,
                    },
                    resolved_path: wav.clone(),
                    sample_rate: 48_000,
                    channels: 1,
                    frames: 4_800,
                    duration_s: 0.1,
                },
            )]),
            sounds: BTreeMap::new(),
            name_index: BTreeMap::new(),
        };

        let labels_path = root.join("se_labels.yaml");
        fs::write(
            &labels_path,
            "ベル:\n  asset: 'path:bell'\n  gain_db: -4.0\n直指定:\n  path: bell.wav\n  gain_db: -4.0\n",
        )
        .expect("write labels");

        let loaded =
            Labels::load_with_libraries(&labels_path, root, &[synth_lib]).expect("load labels");
        assert_eq!(loaded.bindings["ベル"].gain_reference_lufs, Some(-29.5));
        assert_eq!(loaded.bindings["直指定"].gain_reference_lufs, None);
    }
}
