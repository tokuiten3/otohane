use super::super::cache::StableText;
use super::parse_extended_labels;
use crate::{audio::AudioReader, invalid};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogEntry {
    pub id: String,
    pub category_id: Option<String>,
    pub path: PathBuf,
    pub sha256: String,
    pub rate: u32,
    pub channels: u32,
    pub frames: u64,
}
pub fn load_catalog(path: &Path, labels: &Path) -> io::Result<Vec<CatalogEntry>> {
    let labels = StableText::read(labels)?;
    let bindings = parse_extended_labels(&labels.text)?;
    let material_ids = material_inputs(&bindings);
    if material_ids.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = StableText::read(path)?;
    parse_catalog(catalog.stamp.path(), &catalog.text, material_ids)
}

fn material_inputs(
    bindings: &BTreeMap<String, super::ParsedBinding>,
) -> BTreeMap<&str, super::AssetInput<'_>> {
    let mut ids = BTreeMap::new();
    for (name, binding) in bindings {
        if let Some(input) = binding.asset_input(name) {
            ids.insert(input.id, input);
        }
        for (p, pattern) in binding.patterns.iter().flatten().enumerate() {
            for (i, layer) in pattern.layers.iter().enumerate() {
                if let Some(input) = layer.asset_input(name, p, i) {
                    ids.insert(input.id, input);
                }
            }
        }
    }
    ids
}

pub(in crate::se) fn parse_catalog_for_labels(
    path: &Path,
    text: &str,
    labels: &str,
) -> io::Result<Vec<CatalogEntry>> {
    let bindings = parse_extended_labels(labels)?;
    parse_catalog(path, text, material_inputs(&bindings))
}

fn parse_catalog(
    path: &Path,
    text: &str,
    ids: BTreeMap<&str, super::AssetInput<'_>>,
) -> io::Result<Vec<CatalogEntry>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    #[derive(Deserialize)]
    struct Catalog {
        materials: Vec<MaterialInput>,
    }
    #[derive(Deserialize)]
    struct MaterialInput {
        id: String,
        path: PathBuf,
        content_sha256: String,
        #[serde(default)]
        act_groups: Option<Vec<String>>,
    }

    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    syntax.apply_merge().map_err(invalid)?;
    let catalog: Catalog = serde_yaml::from_value(syntax).map_err(invalid)?;
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    catalog
        .materials
        .into_iter()
        .filter_map(|material| Some((ids.get(material.id.as_str())?, material)))
        .map(|(input, material)| {
            let context = |e| input.error(e, None);
            let path =
                crate::filesystem::resolve_input(&root.join(material.path)).map_err(context)?;
            let info = AudioReader::open(&path).map_err(context)?.info();
            let category_id = material
                .act_groups
                .into_iter()
                .flatten()
                .map(|category| category.trim().to_owned())
                .find(|category| !category.is_empty())
                .unwrap_or_else(|| "ambiguous.generic_sound".into());
            Ok(CatalogEntry {
                id: material.id,
                category_id: Some(category_id),
                path,
                sha256: material.content_sha256,
                rate: info.sample_rate,
                channels: info.channels,
                frames: info.frames,
            })
        })
        .collect()
}
