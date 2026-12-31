use super::{parse_extended_labels, ParsedBinding, SourceInput, SourceRef};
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

fn material_inputs(bindings: &BTreeMap<String, ParsedBinding>) -> BTreeMap<&str, SourceInput<'_>> {
    let mut ids = BTreeMap::new();
    for (name, binding) in bindings {
        if let Some(id) = &binding.asset {
            ids.insert(id.as_str(), binding.input(name, SourceRef::Asset(id)));
        }
        for (p, pattern) in (1..).zip(binding.patterns.iter().flatten()) {
            for (i, layer) in (1..).zip(&pattern.layers) {
                if let Some(id) = &layer.asset {
                    ids.insert(id, layer.input(name, (p, i), SourceRef::Asset(id)));
                }
            }
        }
    }
    ids
}

pub(in crate::se) fn parse_catalog(
    path: &Path,
    text: &str,
    labels: &str,
) -> io::Result<Vec<CatalogEntry>> {
    let bindings = parse_extended_labels(labels)?;
    let ids = material_inputs(&bindings);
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
        category: Option<String>,
    }

    let text = crate::yaml::strip_bom(text);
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
                .category
                .map(|category| category.trim().to_owned())
                .filter(|category| !category.is_empty())
                .unwrap_or_else(|| super::super::library::UNCLASSIFIED_CATEGORY.into());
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
