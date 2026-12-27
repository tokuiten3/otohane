use super::{cache::StableText, label, CatalogEntry, SpatialRole};
use crate::{
    audio::{AudioReader, StableSource},
    invalid,
};
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

pub const SE_LIBRARY_SCHEMA_VERSION: &str = "otohane.se-library.v1";
pub const SE_LABELS_SCHEMA_VERSION: &str = "otohane.se-labels.v1";
pub const UNCLASSIFIED_CATEGORY: &str = "unclassified";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeReviewState {
    #[default]
    Unheard,
    Heard,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeSoundMode {
    OneShot,
    Continuous,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryAsset {
    pub id: String,
    pub path: PathBuf,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryLayer {
    pub asset: String,
    pub range_s: [f64; 2],
    pub at_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryPattern {
    pub layers: Vec<SeLibraryLayer>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibrarySound {
    pub id: String,
    pub names: Vec<String>,
    pub mode: SeSoundMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_s: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<SeLibraryPattern>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_reference_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial_role: Option<SpatialRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_voice_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_se_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_post_roll_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_length_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_gap_s: Option<f64>,
    #[serde(default)]
    pub allow_nonverbal_overlap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default)]
    pub review_state: SeReviewState,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum AssetsSource {
    File(PathBuf),
    Inline(Vec<SeLibraryAsset>),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SoundsSource {
    File(PathBuf),
    Inline(Vec<SeLibrarySound>),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryManifest {
    pub schema: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_reference_lufs: Option<f64>,
    #[serde(default)]
    pub categories: BTreeMap<String, String>,
    pub assets: AssetsSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sounds: Option<SoundsSource>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSeLibraryAsset {
    pub asset: SeLibraryAsset,
    pub resolved_path: PathBuf,
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: u64,
    pub duration_s: f64,
}

#[derive(Clone, Debug)]
pub struct LoadedSeLibrary {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub manifest: SeLibraryManifest,
    pub assets: BTreeMap<String, ResolvedSeLibraryAsset>,
    pub sounds: BTreeMap<String, SeLibrarySound>,
    pub name_index: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct IndexReport {
    pub library_path: PathBuf,
    pub assets_path: PathBuf,
    pub total_assets: usize,
    pub added: usize,
    pub updated: usize,
    pub preserved_categories: usize,
    pub removed: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SeLibraryCheckReport {
    pub valid: bool,
    pub asset_count: usize,
    pub sound_count: usize,
    pub unheard_count: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ResolvedSeLabelLayer {
    pub asset: String,
    pub range_s: [f64; 2],
    pub at_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ResolvedSeLabelPattern {
    pub layers: Vec<ResolvedSeLabelLayer>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ResolvedSeLabelEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_s: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<ResolvedSeLabelPattern>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_reference_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial_role: Option<SpatialRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_voice_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_se_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_post_roll_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_length_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_nonverbal_overlap: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct UnheardSeResolution {
    pub label: String,
    pub library_id: String,
    pub sound_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SeResolveReport {
    pub labels: BTreeMap<String, ResolvedSeLabelEntry>,
    pub unresolved: Vec<String>,
    pub unheard: Vec<UnheardSeResolution>,
}

pub fn resolve_gain_reference_lufs(
    label_ref: Option<f64>,
    sound_ref: Option<f64>,
    library_ref: Option<f64>,
) -> Option<f64> {
    label_ref.or(sound_ref).or(library_ref)
}

impl LoadedSeLibrary {
    pub fn load(manifest_path: &Path) -> io::Result<Self> {
        Self::load_inner(manifest_path, true)
    }

    pub fn load_for_work(manifest_path: &Path) -> io::Result<Self> {
        Self::load_inner(manifest_path, false)
    }

    pub fn contains_any_asset_id(
        manifest_path: &Path,
        wanted: &BTreeSet<String>,
    ) -> io::Result<bool> {
        if wanted.is_empty() {
            return Ok(false);
        }
        reject_symlink(manifest_path)?;
        let manifest_text = StableText::read(manifest_path)?;
        let resolved_manifest_path = manifest_text.stamp.path().to_path_buf();
        let root_dir = parent_dir(&resolved_manifest_path).to_path_buf();
        let manifest: SeLibraryManifest =
            serde_yaml::from_str(strip_bom(&manifest_text.text)).map_err(invalid)?;
        let raw_assets = match &manifest.assets {
            AssetsSource::Inline(list) => list.clone(),
            AssetsSource::File(rel) => {
                let assets_file = resolve_relative_no_symlink(&root_dir, rel)?;
                read_yaml_list::<SeLibraryAsset>(&assets_file, "assets")?
            }
        };
        Ok(raw_assets.iter().any(|asset| wanted.contains(&asset.id)))
    }

    fn load_inner(manifest_path: &Path, verify_asset_digests: bool) -> io::Result<Self> {
        let outcome = inspect_library(manifest_path, verify_asset_digests)?;
        if !outcome.report.errors.is_empty() {
            return Err(invalid(outcome.report.errors.join("; ")));
        }
        outcome
            .loaded
            .ok_or_else(|| invalid("failed to load SE library"))
    }

    pub fn catalog_entries(&self) -> Vec<CatalogEntry> {
        self.assets
            .values()
            .map(|resolved| CatalogEntry {
                id: resolved.asset.id.clone(),
                category_id: resolved.asset.category.clone(),
                path: resolved.resolved_path.clone(),
                sha256: resolved.asset.sha256.clone(),
                rate: resolved.sample_rate,
                channels: resolved.channels,
                frames: resolved.frames,
            })
            .collect()
    }

    pub fn category_display<'a>(&'a self, category: &'a str) -> &'a str {
        super::se_category_display(category, &self.manifest.categories)
    }
}

pub fn collect_library_catalog_entries(
    libraries: &[LoadedSeLibrary],
) -> io::Result<Vec<CatalogEntry>> {
    let mut seen: BTreeMap<String, (String, String, PathBuf)> = BTreeMap::new();
    let mut entries = Vec::new();
    for library in libraries {
        for (id, resolved) in &library.assets {
            let canonical_path = fs::canonicalize(&resolved.resolved_path)
                .unwrap_or_else(|_| resolved.resolved_path.clone());
            if let Some((prev_lib, prev_sha, prev_path)) = seen.get(id) {
                if !prev_sha.eq_ignore_ascii_case(&resolved.asset.sha256)
                    || prev_path != &canonical_path
                {
                    return Err(invalid(format!(
                        "conflicting SE asset id {id:?} across libraries {prev_lib:?} and {:?}",
                        library.manifest.id
                    )));
                }
                continue;
            }
            seen.insert(
                id.clone(),
                (
                    library.manifest.id.clone(),
                    resolved.asset.sha256.clone(),
                    canonical_path,
                ),
            );
            entries.push(CatalogEntry {
                id: resolved.asset.id.clone(),
                category_id: resolved.asset.category.clone(),
                path: resolved.resolved_path.clone(),
                sha256: resolved.asset.sha256.clone(),
                rate: resolved.sample_rate,
                channels: resolved.channels,
                frames: resolved.frames,
            });
        }
    }
    Ok(entries)
}

pub fn check_library(manifest_path: &Path) -> io::Result<SeLibraryCheckReport> {
    Ok(inspect_library(manifest_path, true)?.report)
}

pub fn index_directory(dir: &Path, out_library: &Path) -> io::Result<IndexReport> {
    reject_symlink(dir)?;
    let dir_meta = fs::symlink_metadata(dir)?;
    if !dir_meta.is_dir() {
        return Err(invalid(format!(
            "SE index source is not a directory: {}",
            dir.display()
        )));
    }
    let out_dir = parent_dir(out_library);

    let existing_manifest = match fs::symlink_metadata(out_library) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "symlink is not allowed: {}",
                    out_library.display()
                )));
            }
            let text = StableText::read(out_library)?;
            let manifest: SeLibraryManifest =
                serde_yaml::from_str(strip_bom(&text.text)).map_err(invalid)?;
            if manifest.schema != SE_LIBRARY_SCHEMA_VERSION {
                return Err(invalid(format!(
                    "unsupported SE library schema: {}",
                    manifest.schema
                )));
            }
            Some(manifest)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let (assets_rel, assets_path) = match existing_manifest.as_ref().map(|m| &m.assets) {
        Some(AssetsSource::File(rel)) => {
            let resolved = resolve_output_relative(out_dir, rel)?;
            (rel.clone(), resolved)
        }
        _ => (PathBuf::from("assets.yaml"), out_dir.join("assets.yaml")),
    };
    let sounds_path = match existing_manifest.as_ref().and_then(|m| m.sounds.as_ref()) {
        Some(SoundsSource::File(rel)) => Some(resolve_output_relative(out_dir, rel)?),
        _ => None,
    };

    let manifest_norm = normalize_path_for_comparison(out_library)?;
    let assets_norm = normalize_path_for_comparison(&assets_path)?;
    if manifest_norm == assets_norm {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "SE library manifest path collides with assets path: {}",
                out_library.display()
            ),
        ));
    }
    if let Some(sounds_file) = sounds_path.as_deref() {
        let sounds_norm = normalize_path_for_comparison(sounds_file)?;
        if manifest_norm == sounds_norm {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "SE library manifest path collides with sounds path: {}",
                    out_library.display()
                ),
            ));
        }
        if assets_norm == sounds_norm {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "SE library assets path collides with sounds path: {}",
                    assets_path.display()
                ),
            ));
        }
    }

    fs::create_dir_all(out_dir)?;
    let assets_base_dir = parent_dir(&assets_path);
    fs::create_dir_all(assets_base_dir)?;

    let existing_assets = match existing_manifest.as_ref().map(|m| &m.assets) {
        Some(AssetsSource::Inline(list)) => list.clone(),
        _ => load_existing_assets(&assets_path)?,
    };
    let mut existing_by_path: BTreeMap<String, SeLibraryAsset> = BTreeMap::new();
    for asset in existing_assets {
        let key = nfc_path_key(&asset.path)?;
        existing_by_path.insert(key, asset);
    }

    let mut discovered = Vec::new();
    collect_audio_files(dir, &mut discovered)?;
    let mut entries_with_rel = Vec::with_capacity(discovered.len());
    for file_path in discovered {
        let rel_for_assets = relative_path(assets_base_dir, &file_path)?;
        let rel_key = nfc_path_key(&rel_for_assets)?;
        let rel_from_source = relative_path(dir, &file_path)?;
        entries_with_rel.push((rel_key, rel_for_assets, rel_from_source, file_path));
    }
    entries_with_rel.sort_by(|a, b| a.0.cmp(&b.0));

    let mut used_ids = BTreeSet::new();
    let mut reserved_ids: BTreeMap<String, String> = BTreeMap::new();
    for (rel_key, _, _, _) in &entries_with_rel {
        if let Some(prev) = existing_by_path.get(rel_key) {
            if !prev.id.trim().is_empty()
                && !prev.id.starts_with("path:")
                && used_ids.insert(prev.id.clone())
            {
                reserved_ids.insert(rel_key.clone(), prev.id.clone());
            }
        }
    }

    let mut matched_paths = BTreeSet::new();
    let mut assets = Vec::with_capacity(entries_with_rel.len());
    let mut added = 0usize;
    let mut updated = 0usize;
    let mut preserved_categories = 0usize;

    for (rel_key, rel_for_assets, rel_from_source, file_path) in entries_with_rel {
        let mut source = StableSource::open(&file_path)?;
        let _ = probe_wav(&mut source)?;
        let sha256 = crate::snapshot::hash_file(source.file())?.to_hex();
        source.verify()?;

        let (id, category) = if let Some(prev) = existing_by_path.get(&rel_key) {
            matched_paths.insert(rel_key.clone());
            if !prev.sha256.eq_ignore_ascii_case(&sha256) {
                updated += 1;
            }
            if prev.category.is_some() {
                preserved_categories += 1;
            }
            let id = match reserved_ids.remove(&rel_key) {
                Some(existing_id) => existing_id,
                None => allocate_asset_id(&rel_from_source, &mut used_ids)?,
            };
            (id, prev.category.clone())
        } else {
            added += 1;
            let id = allocate_asset_id(&rel_from_source, &mut used_ids)?;
            (id, None)
        };

        assets.push(SeLibraryAsset {
            id,
            path: PathBuf::from(portable_path(&rel_for_assets)?),
            sha256,
            category,
        });
    }

    let removed = existing_by_path
        .keys()
        .filter(|path| !matched_paths.contains(*path))
        .count();

    let library_id = existing_manifest
        .as_ref()
        .map(|m| m.id.clone())
        .unwrap_or_else(|| derive_library_id(dir, out_dir));
    let manifest = SeLibraryManifest {
        schema: SE_LIBRARY_SCHEMA_VERSION.to_owned(),
        id: library_id,
        loudness_reference_lufs: existing_manifest
            .as_ref()
            .and_then(|m| m.loudness_reference_lufs),
        categories: existing_manifest
            .as_ref()
            .map(|m| m.categories.clone())
            .unwrap_or_default(),
        assets: AssetsSource::File(assets_rel),
        sounds: existing_manifest.and_then(|m| m.sounds),
    };

    let assets_yaml = serde_yaml::to_string(&assets).map_err(invalid)?;
    let manifest_yaml = serde_yaml::to_string(&manifest).map_err(invalid)?;
    write_yaml_file(&assets_path, &assets_yaml)?;
    write_yaml_file(out_library, &manifest_yaml)?;

    Ok(IndexReport {
        library_path: out_library.to_path_buf(),
        assets_path,
        total_assets: assets.len(),
        added,
        updated,
        preserved_categories,
        removed,
    })
}

pub fn resolve_labels(
    script_labels: &[String],
    libraries: &[LoadedSeLibrary],
) -> io::Result<SeResolveReport> {
    let _ = collect_library_catalog_entries(libraries)?;
    let mut normalized_labels = BTreeSet::new();
    for raw in script_labels {
        let norm = label(raw);
        if !norm.is_empty() {
            normalized_labels.insert(norm);
        }
    }

    let mut labels = BTreeMap::new();
    let mut unresolved = Vec::new();
    let mut unheard = Vec::new();

    for name in normalized_labels {
        let mut matched: Option<(&LoadedSeLibrary, &SeLibrarySound)> = None;
        for library in libraries {
            if let Some(sound_id) = library.name_index.get(&name) {
                if let Some(sound) = library.sounds.get(sound_id) {
                    if sound.review_state != SeReviewState::Rejected {
                        matched = Some((library, sound));
                        break;
                    }
                }
            }
        }
        let Some((library, sound)) = matched else {
            unresolved.push(name);
            continue;
        };

        if sound.review_state == SeReviewState::Unheard {
            unheard.push(UnheardSeResolution {
                label: name.clone(),
                library_id: library.manifest.id.clone(),
                sound_id: sound.id.clone(),
            });
        }

        let gain_reference_lufs = if sound.gain_db.is_some() {
            resolve_gain_reference_lufs(
                None,
                sound.gain_reference_lufs,
                library.manifest.loudness_reference_lufs,
            )
        } else {
            sound.gain_reference_lufs
        };

        let patterns = sound.patterns.as_ref().map(|patterns| {
            patterns
                .iter()
                .map(|pattern| ResolvedSeLabelPattern {
                    layers: pattern
                        .layers
                        .iter()
                        .map(|layer| ResolvedSeLabelLayer {
                            asset: layer.asset.clone(),
                            range_s: layer.range_s,
                            at_s: layer.at_s,
                            gain_db: layer.gain_db,
                        })
                        .collect(),
                })
                .collect()
        });

        labels.insert(
            name,
            ResolvedSeLabelEntry {
                asset: sound.asset.clone(),
                range_s: sound.range_s,
                patterns,
                gain_db: sound.gain_db,
                gain_reference_lufs,
                spatial_role: sound.spatial_role.clone(),
                after_voice_gap_s: sound.after_voice_gap_s,
                after_se_gap_s: sound.after_se_gap_s,
                end_post_roll_s: sound.end_post_roll_s,
                default_length_s: sound.default_length_s,
                repeat_gap_s: sound.repeat_gap_s,
                target: sound.target.clone(),
                site: sound.site.clone(),
                object: sound.object.clone(),
                allow_nonverbal_overlap: sound.allow_nonverbal_overlap,
            },
        );
    }

    Ok(SeResolveReport {
        labels,
        unresolved,
        unheard,
    })
}

struct InspectOutcome {
    report: SeLibraryCheckReport,
    loaded: Option<LoadedSeLibrary>,
}

fn inspect_library(manifest_path: &Path, verify_asset_digests: bool) -> io::Result<InspectOutcome> {
    reject_symlink(manifest_path)?;
    let manifest_text = StableText::read(manifest_path)?;
    let resolved_manifest_path = manifest_text.stamp.path().to_path_buf();
    let root_dir = parent_dir(&resolved_manifest_path).to_path_buf();

    let manifest: SeLibraryManifest = match serde_yaml::from_str(strip_bom(&manifest_text.text)) {
        Ok(manifest) => manifest,
        Err(err) => {
            return Ok(InspectOutcome {
                report: SeLibraryCheckReport {
                    valid: false,
                    asset_count: 0,
                    sound_count: 0,
                    unheard_count: 0,
                    errors: vec![format!("invalid SE library manifest: {err}")],
                    warnings: Vec::new(),
                },
                loaded: None,
            });
        }
    };

    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if manifest.schema != SE_LIBRARY_SCHEMA_VERSION {
        errors.push(format!(
            "unsupported SE library schema {:?}, expected {:?}",
            manifest.schema, SE_LIBRARY_SCHEMA_VERSION
        ));
    }
    if manifest.id.trim().is_empty() {
        errors.push("SE library id must not be empty".to_owned());
    }
    if manifest
        .loudness_reference_lufs
        .is_some_and(|v| !v.is_finite())
    {
        errors.push("loudness_reference_lufs must be a finite number".to_owned());
    }
    for (key, value) in &manifest.categories {
        if !is_valid_category_id(key) {
            errors.push(format!(
                "SE library category id {key:?} must match ASCII [A-Za-z0-9._-]+"
            ));
        }
        if value.trim().is_empty() {
            errors.push(format!(
                "SE library category mapping must have non-empty value: {key:?} => {value:?}"
            ));
        }
    }

    let (raw_assets, assets_base_dir) = match &manifest.assets {
        AssetsSource::Inline(list) => (list.clone(), root_dir.clone()),
        AssetsSource::File(rel) => match resolve_relative_no_symlink(&root_dir, rel) {
            Ok(assets_file) => {
                let base = parent_dir(&assets_file).to_path_buf();
                match read_yaml_list::<SeLibraryAsset>(&assets_file, "assets") {
                    Ok(list) => (list, base),
                    Err(err) => {
                        errors.push(format!("failed to read assets {}: {err}", rel.display()));
                        (Vec::new(), base)
                    }
                }
            }
            Err(err) => {
                errors.push(format!("invalid assets path {}: {err}", rel.display()));
                (Vec::new(), root_dir.clone())
            }
        },
    };

    let raw_sounds = match &manifest.sounds {
        None => Vec::new(),
        Some(SoundsSource::Inline(list)) => list.clone(),
        Some(SoundsSource::File(rel)) => match resolve_relative_no_symlink(&root_dir, rel) {
            Ok(sounds_file) => match read_yaml_list::<SeLibrarySound>(&sounds_file, "sounds") {
                Ok(list) => list,
                Err(err) => {
                    errors.push(format!("failed to read sounds {}: {err}", rel.display()));
                    Vec::new()
                }
            },
            Err(err) => {
                errors.push(format!("invalid sounds path {}: {err}", rel.display()));
                Vec::new()
            }
        },
    };

    let mut assets = BTreeMap::new();
    let mut seen_asset_ids = BTreeSet::new();
    for raw in raw_assets {
        if raw.id.trim().is_empty() {
            errors.push("SE asset id must not be empty".to_owned());
            continue;
        }
        if raw.id.starts_with("path:") {
            errors.push(format!(
                "SE asset {:?}: asset ID cannot start with reserved prefix 'path:'",
                raw.id
            ));
            continue;
        }
        if !seen_asset_ids.insert(raw.id.clone()) {
            errors.push(format!("duplicate SE asset id: {:?}", raw.id));
            continue;
        }
        if let Some(category) = &raw.category {
            if !is_valid_category_id(category) {
                errors.push(format!(
                    "SE asset {:?}: category {:?} must match ASCII [A-Za-z0-9._-]+",
                    raw.id, category
                ));
            } else if !manifest.categories.is_empty() && !manifest.categories.contains_key(category)
            {
                warnings.push(format!(
                    "SE asset {:?}: category {:?} is not defined in library categories",
                    raw.id, category
                ));
            }
        }
        let expected_sha = match ContentHash::parse_hex(&raw.sha256) {
            Ok(hash) => hash,
            Err(err) => {
                errors.push(format!(
                    "SE asset {:?}: invalid sha256 {:?}: {err}",
                    raw.id, raw.sha256
                ));
                continue;
            }
        };
        let resolved_path = match resolve_relative_no_symlink(&assets_base_dir, &raw.path) {
            Ok(path) => path,
            Err(err) => {
                errors.push(format!(
                    "SE asset {:?}: invalid path {}: {err}",
                    raw.id,
                    raw.path.display()
                ));
                continue;
            }
        };
        let mut source = match StableSource::open(&resolved_path) {
            Ok(source) => source,
            Err(err) => {
                errors.push(format!(
                    "SE asset {:?}: cannot open {}: {err}",
                    raw.id,
                    raw.path.display()
                ));
                continue;
            }
        };
        let (sample_rate, channels, frames) = match probe_wav(&mut source) {
            Ok(geometry) => geometry,
            Err(err) => {
                errors.push(format!("SE asset {:?}: {err}", raw.id));
                continue;
            }
        };
        let resolved_sha = if verify_asset_digests {
            let actual_sha = match crate::snapshot::hash_file(source.file())
                .and_then(|hash| source.verify().map(|()| hash))
            {
                Ok(hash) => hash,
                Err(err) => {
                    errors.push(format!(
                        "SE asset {:?}: failed to hash {}: {err}",
                        raw.id,
                        raw.path.display()
                    ));
                    continue;
                }
            };
            if actual_sha != expected_sha {
                errors.push(format!(
                    "SE asset {:?}: sha256 mismatch for {} (expected {}, actual {})",
                    raw.id,
                    raw.path.display(),
                    expected_sha.to_hex(),
                    actual_sha.to_hex()
                ));
                continue;
            }
            actual_sha.to_hex()
        } else {
            expected_sha.to_hex()
        };
        let duration_s = frames as f64 / f64::from(sample_rate);
        assets.insert(
            raw.id.clone(),
            ResolvedSeLibraryAsset {
                asset: SeLibraryAsset {
                    sha256: resolved_sha,
                    ..raw
                },
                resolved_path,
                sample_rate,
                channels,
                frames,
                duration_s,
            },
        );
    }

    let mut sounds = BTreeMap::new();
    let mut seen_sound_ids = BTreeSet::new();
    let mut name_index = BTreeMap::new();
    let mut unheard_count = 0usize;

    for sound in raw_sounds {
        if sound.id.trim().is_empty() {
            errors.push("SE sound id must not be empty".to_owned());
            continue;
        }
        if !seen_sound_ids.insert(sound.id.clone()) {
            errors.push(format!("duplicate SE sound id: {:?}", sound.id));
            continue;
        }
        if sound.names.is_empty() {
            errors.push(format!("SE sound {:?}: names must not be empty", sound.id));
        }
        for raw_name in &sound.names {
            let norm = label(raw_name);
            if norm.is_empty() {
                errors.push(format!(
                    "SE sound {:?}: name {:?} must not be empty",
                    sound.id, raw_name
                ));
                continue;
            }
            if let Some(prev_id) = name_index.insert(norm.clone(), sound.id.clone()) {
                errors.push(format!(
                    "duplicate SE sound name {:?} in sounds {:?} and {:?}",
                    norm, prev_id, sound.id
                ));
            }
        }

        validate_sound_fields(&sound, &assets, &mut errors);

        match sound.review_state {
            SeReviewState::Unheard => {
                unheard_count += 1;
                warnings.push(format!("SE sound {:?} is unheard", sound.id));
            }
            SeReviewState::Rejected => {
                warnings.push(format!("SE sound {:?} is rejected", sound.id));
            }
            SeReviewState::Heard => {}
        }

        sounds.insert(sound.id.clone(), sound);
    }

    manifest_text.stamp.verify_current()?;

    let report = SeLibraryCheckReport {
        valid: errors.is_empty(),
        asset_count: assets.len(),
        sound_count: sounds.len(),
        unheard_count,
        errors,
        warnings,
    };
    let loaded = report.valid.then_some(LoadedSeLibrary {
        manifest_path: resolved_manifest_path,
        root_dir,
        manifest,
        assets,
        sounds,
        name_index,
    });
    Ok(InspectOutcome { report, loaded })
}

fn validate_sound_fields(
    sound: &SeLibrarySound,
    assets: &BTreeMap<String, ResolvedSeLibraryAsset>,
    errors: &mut Vec<String>,
) {
    let ctx = format!("SE sound {:?}", sound.id);
    if sound.gain_db.is_some_and(|v| !v.is_finite()) {
        errors.push(format!("{ctx}: gain_db must be finite"));
    }
    if sound.gain_reference_lufs.is_some_and(|v| !v.is_finite()) {
        errors.push(format!("{ctx}: gain_reference_lufs must be finite"));
    }
    if sound.gain_reference_lufs.is_some() && sound.gain_db.is_none() {
        errors.push(format!("{ctx}: gain_reference_lufs requires gain_db"));
    }
    if sound.mode == SeSoundMode::Continuous && sound.patterns.is_some() {
        errors.push(format!("{ctx}: continuous SE cannot use patterns"));
    }
    if let Some(SpatialRole::Fixed { fixed }) = &sound.spatial_role {
        if !fixed.is_finite() || !(-1.0..=1.0).contains(fixed) {
            errors.push(format!("{ctx}: fixed spatial_role must be within [-1, 1]"));
        }
    }
    for (field, value) in [
        ("after_voice_gap_s", sound.after_voice_gap_s),
        ("after_se_gap_s", sound.after_se_gap_s),
        ("end_post_roll_s", sound.end_post_roll_s),
    ] {
        if let Some(v) = value {
            if !v.is_finite() || v.is_sign_negative() {
                errors.push(format!("{ctx}: {field} must be finite and >= 0"));
            }
        }
    }
    for (field, value) in [
        ("default_length_s", sound.default_length_s),
        ("repeat_gap_s", sound.repeat_gap_s),
    ] {
        if let Some(v) = value {
            if !v.is_finite() || v <= 0.0 {
                errors.push(format!("{ctx}: {field} must be finite and > 0"));
            }
        }
    }
    for (field, value) in [
        ("target", sound.target.as_deref()),
        ("site", sound.site.as_deref()),
        ("object", sound.object.as_deref()),
    ] {
        if value.is_some_and(|s| s.trim().is_empty()) {
            errors.push(format!("{ctx}: {field} must not be empty"));
        }
    }

    match (&sound.asset, &sound.patterns) {
        (Some(asset_id), None) => {
            if sound.default_length_s.is_some() || sound.repeat_gap_s.is_some() {
                errors.push(format!(
                    "{ctx}: default_length_s and repeat_gap_s require patterns"
                ));
            }
            match assets.get(asset_id) {
                None => errors.push(format!("{ctx}: references unknown asset {asset_id:?}")),
                Some(resolved) => {
                    if let Some(range) = sound.range_s {
                        if let Err(msg) = validate_range_s(range, resolved, &ctx) {
                            errors.push(msg);
                        }
                    }
                }
            }
        }
        (None, Some(patterns)) => {
            if sound.range_s.is_some() {
                errors.push(format!("{ctx}: range_s cannot be used with patterns"));
            }
            if patterns.is_empty() {
                errors.push(format!("{ctx}: patterns must not be empty"));
            }
            for (p_idx, pattern) in patterns.iter().enumerate() {
                if pattern.layers.is_empty() {
                    errors.push(format!(
                        "{ctx}, pattern {}: layers must not be empty",
                        p_idx + 1
                    ));
                    continue;
                }
                for (l_idx, layer) in pattern.layers.iter().enumerate() {
                    let layer_ctx = format!("{ctx}, pattern {}, layer {}", p_idx + 1, l_idx + 1);
                    if !layer.at_s.is_finite() || layer.at_s.is_sign_negative() {
                        errors.push(format!("{layer_ctx}: at_s must be finite and >= 0"));
                    } else if l_idx == 0 && layer.at_s != 0.0 {
                        errors.push(format!("{layer_ctx}: first layer requires at_s=0"));
                    }
                    if layer.gain_db.is_some_and(|v| !v.is_finite()) {
                        errors.push(format!("{layer_ctx}: gain_db must be finite"));
                    }
                    match assets.get(&layer.asset) {
                        None => errors.push(format!(
                            "{layer_ctx}: references unknown asset {:?}",
                            layer.asset
                        )),
                        Some(resolved) => {
                            if let Err(msg) = validate_range_s(layer.range_s, resolved, &layer_ctx)
                            {
                                errors.push(msg);
                            }
                        }
                    }
                }
            }
        }
        _ => errors.push(format!("{ctx}: requires exactly one of asset or patterns")),
    }
}

fn validate_range_s(
    range: [f64; 2],
    asset: &ResolvedSeLibraryAsset,
    context: &str,
) -> Result<(), String> {
    let [start, end] = range;
    if !start.is_finite() || !end.is_finite() {
        return Err(format!("{context}: range_s must contain finite numbers"));
    }
    if start.is_sign_negative() || end <= start {
        return Err(format!(
            "{context}: range_s [{start}, {end}] must satisfy 0 <= start < end"
        ));
    }
    let start_str = start.to_string();
    let end_str = end.to_string();
    let start_frame = super::time::seconds_to_frame(&start_str, asset.sample_rate)
        .map_err(|e| format!("{context}: invalid range_s start {start}: {e}"))?;
    let end_frame = super::time::DecimalSeconds::parse(&end_str)
        .and_then(|sec| sec.rounded_frame(asset.sample_rate, Some(asset.frames)))
        .map_err(|e| format!("{context}: invalid range_s end {end}: {e}"))?;
    if start_frame >= end_frame || end_frame > asset.frames {
        return Err(format!(
            "{context}: range_s [{start}, {end}] is outside asset {:?} duration {:.6}s ({} frames)",
            asset.asset.id, asset.duration_s, asset.frames
        ));
    }
    Ok(())
}

pub(super) fn reject_symlink(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(invalid(format!(
            "symlink is not allowed: {}",
            path.display()
        )));
    }
    Ok(())
}

pub(super) fn resolve_relative_no_symlink(base: &Path, rel: &Path) -> io::Result<PathBuf> {
    if rel.as_os_str().is_empty() {
        return Err(invalid("relative path must not be empty"));
    }
    if rel.is_absolute() {
        return Err(invalid(format!(
            "expected relative path, got absolute path: {}",
            rel.display()
        )));
    }
    let mut current = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => current.push(".."),
            Component::Normal(part) => {
                let candidate = current.join(part);
                let resolved = match fs::symlink_metadata(&candidate) {
                    Ok(_) => candidate,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        crate::filesystem::resolve_input(&candidate)?
                    }
                    Err(err) => return Err(err),
                };
                reject_symlink(&resolved)?;
                current = resolved;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got absolute path: {}",
                    rel.display()
                )));
            }
        }
    }
    reject_symlink(&current)?;
    Ok(current)
}

fn resolve_output_relative(base: &Path, rel: &Path) -> io::Result<PathBuf> {
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return Err(invalid(format!(
            "expected relative path, got: {}",
            rel.display()
        )));
    }
    let mut current = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => current.push(".."),
            Component::Normal(part) => {
                current.push(part);
                match fs::symlink_metadata(&current) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(invalid(format!(
                            "symlink is not allowed: {}",
                            current.display()
                        )));
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got absolute path: {}",
                    rel.display()
                )));
            }
        }
    }
    Ok(current)
}

fn is_valid_category_id(category: &str) -> bool {
    !category.is_empty()
        && category
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

pub(super) fn probe_wav(source: &mut StableSource) -> io::Result<(u32, u32, u64)> {
    let source_path = source.path().to_path_buf();
    let file = source.file();
    file.rewind()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).map_err(|e| {
        invalid(format!(
            "unreadable SE audio {}: {e}",
            source_path.display()
        ))
    })?;
    file.rewind()?;
    if &magic != b"RIFF" && &magic != b"RF64" {
        return Err(invalid(format!(
            "unsupported SE audio format (WAV required): {}",
            source_path.display()
        )));
    }
    let reader = AudioReader::open_file(file.try_clone()?)?;
    let info = reader.info();
    if !(1..=2).contains(&info.channels) || info.frames == 0 || info.sample_rate == 0 {
        return Err(invalid(format!(
            "invalid WAV SE asset geometry: {}",
            source_path.display()
        )));
    }
    Ok((info.sample_rate, info.channels, info.frames))
}

fn read_yaml_list<T: for<'de> Deserialize<'de>>(path: &Path, kind: &str) -> io::Result<Vec<T>> {
    reject_symlink(path)?;
    let stable = StableText::read(path)?;
    let text = strip_bom(&stable.text);
    let value: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    if value.is_null() {
        return Ok(Vec::new());
    }
    if !value.is_sequence() {
        return Err(invalid(format!(
            "SE library {kind} must be a YAML sequence"
        )));
    }
    serde_yaml::from_str(text).map_err(invalid)
}

fn load_existing_assets(assets_path: &Path) -> io::Result<Vec<SeLibraryAsset>> {
    match fs::symlink_metadata(assets_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "symlink is not allowed: {}",
                    assets_path.display()
                )));
            }
            read_yaml_list(assets_path, "assets")
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(invalid(format!(
                "symlink is not allowed: {}",
                path.display()
            )));
        }
        if meta.is_dir() {
            collect_audio_files(&path, out)?;
        } else if meta.is_file() && is_supported_audio_extension(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_supported_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

fn nfc_path_key(path: &Path) -> io::Result<String> {
    Ok(portable_path(path)?.nfc().collect())
}

fn relative_path(from_dir: &Path, to_file: &Path) -> io::Result<PathBuf> {
    let from = fs::canonicalize(from_dir)?;
    let to = fs::canonicalize(to_file)?;
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts
        .iter()
        .zip(to_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = PathBuf::new();
    for _ in common..from_parts.len() {
        result.push("..");
    }
    for part in &to_parts[common..] {
        result.push(part.as_os_str());
    }
    if result.as_os_str().is_empty() {
        return Err(invalid("cannot compute relative path to audio file"));
    }
    Ok(result)
}

fn portable_path(path: &Path) -> io::Result<String> {
    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => segments.push("..".to_owned()),
            Component::Normal(part) => {
                let s = part
                    .to_str()
                    .ok_or_else(|| invalid("SE asset path is not valid UTF-8"))?;
                segments.push(s.to_owned());
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got: {}",
                    path.display()
                )));
            }
        }
    }
    if segments.is_empty() {
        return Err(invalid("empty SE asset path"));
    }
    Ok(segments.join("/"))
}

fn allocate_asset_id(rel_from_source: &Path, used: &mut BTreeSet<String>) -> io::Result<String> {
    let without_ext = rel_from_source.with_extension("");
    let raw_base = portable_path(&without_ext)?;
    let base = if raw_base.starts_with("path:") {
        format!("asset_{raw_base}")
    } else {
        raw_base
    };
    if used.insert(base.clone()) {
        return Ok(base);
    }
    if let Some(ext) = rel_from_source.extension().and_then(|e| e.to_str()) {
        let with_ext = format!("{base}_{}", ext.to_ascii_lowercase());
        if used.insert(with_ext.clone()) {
            return Ok(with_ext);
        }
    }
    let mut suffix = 2u64;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used.insert(candidate.clone()) {
            return Ok(candidate);
        }
        suffix = suffix
            .checked_add(1)
            .ok_or_else(|| invalid("asset id suffix overflow"))?;
    }
}

fn derive_library_id(source_dir: &Path, out_dir: &Path) -> String {
    let candidate = out_dir
        .file_name()
        .or_else(|| source_dir.file_name())
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    candidate.unwrap_or("default").to_owned()
}

fn normalize_path_for_comparison(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut lexical = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(part) => match part.to_str() {
                Some(text) => lexical.push(text.nfc().collect::<String>()),
                None => lexical.push(part),
            },
            Component::RootDir | Component::Prefix(_) => {
                lexical.push(component.as_os_str());
            }
        }
    }
    let mut existing = lexical.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        match existing.parent() {
            Some(parent) => existing = parent,
            None => break,
        }
    }
    let mut normalized = if existing.exists() {
        fs::canonicalize(existing)?
    } else {
        existing.to_path_buf()
    };
    for part in tail.into_iter().rev() {
        normalized.push(part);
    }
    Ok(normalized)
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn write_yaml_file(path: &Path, content: &str) -> io::Result<()> {
    let parent = parent_dir(path);
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "symlink is not allowed: {}",
                    path.display()
                )));
            }
            crate::filesystem::replace_file(path, parent, |file| file.write_all(content.as_bytes()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            crate::filesystem::publish_file(path, |file| file.write_all(content.as_bytes()))
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::se::{Labels, Material};
    use otohane_audio::media::wave::write_pcm24;

    fn write_wav(path: &Path, frames: usize) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let samples = vec![0i32; frames];
        write_pcm24(path, &samples, 48_000, 1)
    }

    fn write_minimal_flac(path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Minimal valid 2-frame stereo 16-bit 48 kHz constant-silence FLAC stream.
        let mut stream = b"fLaC".to_vec();
        stream.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
        let mut info = [0u8; 34];
        info[0..4].copy_from_slice(&[0x00, 0x10, 0x00, 0x10]);
        let packed = (48_000u64 << 44) | (1u64 << 41) | (15u64 << 36) | 2u64;
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        stream.extend_from_slice(&info);
        // Constant 2-sample frame with valid CRC-8 and CRC-16.
        let header = [0xffu8, 0xf8, 0x6a, 0xa8, 0x00, 0x01];
        let mut crc8 = 0u8;
        for byte in header {
            crc8 ^= byte;
            for _ in 0..8 {
                crc8 = if crc8 & 0x80 != 0 {
                    (crc8 << 1) ^ 0x07
                } else {
                    crc8 << 1
                };
            }
        }
        let mut frame = header.to_vec();
        frame.push(crc8);
        // Two channels, each constant 16-bit 0: subframe header 0x00 (padding 0, constant 0, wasted 0) + 2 zero bytes.
        frame.extend_from_slice(&[0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
        let mut crc16 = 0u16;
        for &byte in &frame {
            crc16 ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc16 = if crc16 & 0x8000 != 0 {
                    (crc16 << 1) ^ 0x8005
                } else {
                    crc16 << 1
                };
            }
        }
        frame.extend_from_slice(&crc16.to_be_bytes());
        stream.extend_from_slice(&frame);
        fs::write(path, stream)
    }

    #[test]
    fn index_directory_scans_wav_only_and_preserves_categories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        write_wav(&audio_dir.join("b/knock.wav"), 4_800).expect("write wav b");
        write_wav(&audio_dir.join("a/rain.wav"), 9_600).expect("write wav a");
        write_minimal_flac(&audio_dir.join("c/click.flac")).expect("write flac c");
        fs::write(audio_dir.join("readme.txt"), "ignored").expect("write txt");

        let lib_path = dir.path().join("se/library.yaml");
        let first = index_directory(&audio_dir, &lib_path).expect("first index");
        assert_eq!(first.total_assets, 2);
        assert_eq!(first.added, 2);
        assert_eq!(first.updated, 0);
        assert_eq!(first.preserved_categories, 0);
        assert_eq!(first.removed, 0);

        let loaded = LoadedSeLibrary::load(&lib_path).expect("load library");
        assert_eq!(loaded.assets.len(), 2);
        assert_eq!(
            loaded.assets.keys().cloned().collect::<Vec<_>>(),
            vec!["a/rain", "b/knock"]
        );

        let mut assets: Vec<SeLibraryAsset> =
            serde_yaml::from_str(&fs::read_to_string(&first.assets_path).expect("read assets"))
                .expect("parse assets");
        assets[0].category = Some("ambient".into());
        fs::write(
            &first.assets_path,
            serde_yaml::to_string(&assets).expect("serialize assets"),
        )
        .expect("write assets");

        let second = index_directory(&audio_dir, &lib_path).expect("second index");
        assert_eq!(second.total_assets, 2);
        assert_eq!(second.added, 0);
        assert_eq!(second.updated, 0);
        assert_eq!(second.preserved_categories, 1);
        assert_eq!(second.removed, 0);

        let reloaded = LoadedSeLibrary::load(&lib_path).expect("reload library");
        assert_eq!(
            reloaded.assets["a/rain"].asset.category.as_deref(),
            Some("ambient")
        );
    }

    #[test]
    fn load_for_work_and_contains_any_asset_id_avoid_eager_unused_asset_hashing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wav_path = dir.path().join("ok.wav");
        write_wav(&wav_path, 4_800).expect("write wav");
        let ok_sha = crate::snapshot::hash_path(&wav_path)
            .expect("hash")
            .to_hex();
        let wrong_sha = "0".repeat(64);
        let lib_path = dir.path().join("library.yaml");
        fs::write(
            dir.path().join("assets.yaml"),
            format!(
                "- id: ok_asset\n  path: ok.wav\n  sha256: {wrong_sha}\n- id: unreferenced\n  path: missing_file.wav\n  sha256: {ok_sha}\n"
            ),
        )
        .expect("write assets");
        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: fast\nassets: assets.yaml\n",
        )
        .expect("write manifest");

        let unrelated = BTreeSet::from(["other_catalog_asset".to_owned()]);
        assert!(
            !LoadedSeLibrary::contains_any_asset_id(&lib_path, &unrelated)
                .expect("yaml-only check does not open missing wav")
        );
        let wanted = BTreeSet::from(["ok_asset".to_owned()]);
        assert!(LoadedSeLibrary::contains_any_asset_id(&lib_path, &wanted)
            .expect("yaml-only check finds matching id"));

        // With only existing WAV present, load_for_work skips eager SHA-256 while check_library catches it.
        fs::write(
            dir.path().join("assets.yaml"),
            format!("- id: ok_asset\n  path: ok.wav\n  sha256: {wrong_sha}\n"),
        )
        .expect("rewrite assets");
        let fast = LoadedSeLibrary::load_for_work(&lib_path).expect("load_for_work skips full sha");
        assert!(fast.assets.contains_key("ok_asset"));
        let strict = check_library(&lib_path).expect("check_library");
        assert!(!strict.valid);
        assert!(strict.errors.iter().any(|e| e.contains("sha256 mismatch")));
    }

    #[test]
    fn check_and_load_validate_sha_range_duplicates_unknown_keys_and_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_path = root.join("packs/door.wav");
        write_wav(&wav_path, 4_800).expect("write wav");
        let sha = crate::snapshot::hash_path(&wav_path)
            .expect("hash")
            .to_hex();

        let lib_path = root.join("library.yaml");
        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: -34.46\ncategories:\n  door: ドア\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .expect("write lib");
        fs::write(
            root.join("assets.yaml"),
            format!("- id: door_01\n  path: packs/door.wav\n  sha256: {sha}\n  category: door\n"),
        )
        .expect("write assets");
        fs::write(
            root.join("sounds.yaml"),
            "- id: s_door\n  names: [ドア開け, ドア]\n  mode: one_shot\n  asset: door_01\n  range_s: [0.0, 0.1]\n  gain_db: -6.0\n  object: door\n  review_state: unheard\n",
        )
        .expect("write sounds");

        let report = check_library(&lib_path).expect("check");
        assert!(report.valid, "{report:?}");
        assert_eq!(report.asset_count, 1);
        assert_eq!(report.sound_count, 1);
        assert_eq!(report.unheard_count, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.warnings.len(), 1);

        let loaded = LoadedSeLibrary::load(&lib_path).expect("load");
        assert_eq!(loaded.category_display("door"), "ドア");

        fs::write(
            root.join("assets.yaml"),
            format!(
                "- id: door_01\n  path: packs/door.wav\n  sha256: {}\n",
                "00".repeat(32)
            ),
        )
        .expect("write bad sha");
        assert!(LoadedSeLibrary::load(&lib_path).is_err());
        let bad_sha = check_library(&lib_path).expect("check bad sha");
        assert!(!bad_sha.valid);
        assert!(bad_sha.errors.iter().any(|e| e.contains("sha256 mismatch")));

        fs::write(
            root.join("assets.yaml"),
            format!("- id: door_01\n  path: packs/door.wav\n  sha256: {sha}\n"),
        )
        .expect("restore assets");
        fs::write(
            root.join("sounds.yaml"),
            "- id: s1\n  names: [か\u{3099}]\n  mode: one_shot\n  asset: door_01\n  range_s: [0.0, 0.5]\n- id: s2\n  names: [が]\n  mode: one_shot\n  asset: door_01\n",
        )
        .expect("write bad sounds");
        let bad_sound = check_library(&lib_path).expect("check bad sound");
        assert!(!bad_sound.valid);
        assert!(bad_sound.errors.iter().any(|e| e.contains("range_s")));
        assert!(bad_sound
            .errors
            .iter()
            .any(|e| e.contains("duplicate SE sound name")));

        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nunknown_key: 1\nassets: assets.yaml\n",
        )
        .expect("write unknown key");
        assert!(LoadedSeLibrary::load(&lib_path).is_err());
        assert!(!check_library(&lib_path).expect("check unknown").valid);

        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: .nan\nassets: assets.yaml\n",
        )
        .expect("write nan");
        assert!(LoadedSeLibrary::load(&lib_path).is_err());

        #[cfg(unix)]
        {
            #[expect(
                clippy::disallowed_methods,
                reason = "Create a symlink to verify symlink rejection"
            )]
            fn make_symlink(src: &Path, dst: &Path) -> io::Result<()> {
                std::os::unix::fs::symlink(src, dst)
            }
            let link_wav = root.join("packs/link.wav");
            make_symlink(&wav_path, &link_wav).expect("symlink");
            fs::write(
                &lib_path,
                "schema: otohane.se-library.v1\nid: studio\nassets: assets.yaml\n",
            )
            .expect("write lib");
            fs::write(
                root.join("assets.yaml"),
                format!("- id: link\n  path: packs/link.wav\n  sha256: {sha}\n"),
            )
            .expect("write symlink asset");
            assert!(LoadedSeLibrary::load(&lib_path).is_err());
            let sym_report = check_library(&lib_path).expect("check symlink");
            assert!(!sym_report.valid);
            assert!(sym_report.errors.iter().any(|e| e.contains("symlink")));
        }
    }

    #[test]
    fn resolve_labels_matches_normalized_names_and_roundtrips_to_labels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_path = root.join("door.wav");
        write_wav(&wav_path, 4_800).expect("write wav");
        let sha = crate::snapshot::hash_path(&wav_path)
            .expect("hash")
            .to_hex();

        let lib_path = root.join("library.yaml");
        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: -34.46\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .expect("write lib");
        fs::write(
            root.join("assets.yaml"),
            format!("- id: door_01\n  path: door.wav\n  sha256: {sha}\n"),
        )
        .expect("write assets");
        fs::write(
            root.join("sounds.yaml"),
            concat!(
                "- id: s_heard\n",
                "  names: [\"  ドア  開け \"]\n",
                "  mode: one_shot\n",
                "  asset: door_01\n",
                "  range_s: [0.0, 0.1]\n",
                "  gain_db: -6.0\n",
                "  target: door\n",
                "  site: knob\n",
                "  object: door\n",
                "  allow_nonverbal_overlap: true\n",
                "  review_state: heard\n",
                "- id: s_unheard\n",
                "  names: [波]\n",
                "  mode: continuous\n",
                "  asset: door_01\n",
                "  review_state: unheard\n",
                "- id: s_rejected\n",
                "  names: [却下音]\n",
                "  mode: one_shot\n",
                "  asset: door_01\n",
                "  review_state: rejected\n",
            ),
        )
        .expect("write sounds");

        let lib = LoadedSeLibrary::load(&lib_path).expect("load lib");
        let resolved = resolve_labels(
            &[
                "ドア 開け".into(),
                "波".into(),
                "却下音".into(),
                "未登録".into(),
            ],
            std::slice::from_ref(&lib),
        )
        .expect("resolve labels");
        assert_eq!(resolved.unresolved, vec!["却下音", "未登録"]);
        assert_eq!(resolved.unheard.len(), 1);
        assert_eq!(resolved.unheard[0].label, "波");
        assert_eq!(resolved.unheard[0].sound_id, "s_unheard");

        let door = &resolved.labels["ドア 開け"];
        assert_eq!(door.asset.as_deref(), Some("door_01"));
        assert_eq!(door.range_s, Some([0.0, 0.1]));
        assert_eq!(door.gain_db, Some(-6.0));
        assert_eq!(door.gain_reference_lufs, Some(-34.46));
        assert_eq!(door.target.as_deref(), Some("door"));
        assert_eq!(door.site.as_deref(), Some("knob"));
        assert_eq!(door.object.as_deref(), Some("door"));
        assert!(door.allow_nonverbal_overlap);

        let labels_path = root.join("se_labels.yaml");
        fs::write(
            &labels_path,
            serde_yaml::to_string(&resolved.labels).expect("serialize labels"),
        )
        .expect("write labels");
        let loaded_labels =
            Labels::load_with_libraries(&labels_path, root, &[lib]).expect("load with libs");
        let binding = &loaded_labels.bindings["ドア 開け"];
        assert_eq!(binding.gain_reference_lufs, Some(-34.46));
        assert!(binding.allow_nonverbal_overlap);
        let word_gain = binding
            .resolve_word_gain_db(-24.46)
            .expect("resolve gain")
            .expect("some gain");
        assert!((word_gain - 4.0).abs() < 1e-12);
        let Material::Asset(layer) = &binding.material else {
            assert!(matches!(binding.material, Material::Asset(_)));
            return;
        };
        assert_eq!((layer.start, layer.end), (0, 4_800));
    }

    #[test]
    fn check_rejects_flac_invalid_categories_continuous_patterns_and_bad_sound_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_path = root.join("door.wav");
        write_wav(&wav_path, 4_800).expect("write wav");
        let wav_sha = crate::snapshot::hash_path(&wav_path)
            .expect("hash wav")
            .to_hex();
        let flac_path = root.join("click.flac");
        write_minimal_flac(&flac_path).expect("write flac");
        let flac_sha = crate::snapshot::hash_path(&flac_path)
            .expect("hash flac")
            .to_hex();

        let lib_path = root.join("library.yaml");
        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nassets: assets.yaml\n",
        )
        .expect("write lib");
        fs::write(
            root.join("assets.yaml"),
            format!("- id: c\n  path: click.flac\n  sha256: {flac_sha}\n"),
        )
        .expect("write flac asset");
        let flac_report = check_library(&lib_path).expect("check flac");
        assert!(!flac_report.valid);
        assert!(
            flac_report
                .errors
                .iter()
                .any(|e| e.contains("unsupported SE audio format (WAV required)")),
            "{:?}",
            flac_report.errors
        );

        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\ncategories:\n  \"bad cat\": 不正\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .expect("write bad categories");
        fs::write(
            root.join("assets.yaml"),
            format!("- id: door\n  path: door.wav\n  sha256: {wav_sha}\n  category: 環境音\n"),
        )
        .expect("write bad asset cat");
        fs::write(
            root.join("sounds.yaml"),
            concat!(
                "- id: s_ref_no_gain\n",
                "  names: [参照のみ]\n",
                "  mode: one_shot\n",
                "  asset: door\n",
                "  gain_reference_lufs: -23.0\n",
                "- id: s_cont_pat\n",
                "  names: [継続パターン]\n",
                "  mode: continuous\n",
                "  patterns:\n",
                "    - layers:\n",
                "        - asset: door\n",
                "          range_s: [0.0, 0.1]\n",
                "          at_s: 0.0\n",
                "- id: s_neg_zero\n",
                "  names: [負ゼロ]\n",
                "  mode: one_shot\n",
                "  patterns:\n",
                "    - layers:\n",
                "        - asset: door\n",
                "          range_s: [-0.0, 0.1]\n",
                "          at_s: -0.0\n",
                "  after_voice_gap_s: -0.0\n",
                "  after_se_gap_s: -0.0\n",
                "  end_post_roll_s: -0.0\n",
            ),
        )
        .expect("write bad sounds");
        let report = check_library(&lib_path).expect("check bad fields");
        assert!(!report.valid);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("category id \"bad cat\"")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("category \"環境音\"")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("gain_reference_lufs requires gain_db")),
            "{:?}",
            report.errors
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("continuous SE cannot use patterns")),
            "{:?}",
            report.errors
        );
        for field in [
            "after_voice_gap_s",
            "after_se_gap_s",
            "end_post_roll_s",
            "at_s",
            "range_s",
        ] {
            assert!(
                report.errors.iter().any(|e| e.contains(field)),
                "missing error for {field}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn resolve_labels_rejects_conflicting_asset_ids_across_libraries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_a = root.join("lib_a/a.wav");
        let wav_b = root.join("lib_b/b.wav");
        write_wav(&wav_a, 4_800).expect("write a");
        write_wav(&wav_b, 9_600).expect("write b");
        let sha_a = crate::snapshot::hash_path(&wav_a).expect("hash a").to_hex();
        let sha_b = crate::snapshot::hash_path(&wav_b).expect("hash b").to_hex();

        let lib_a_path = root.join("lib_a/library.yaml");
        fs::write(
            &lib_a_path,
            format!(
                "schema: otohane.se-library.v1\nid: lib_a\nassets:\n  - id: shared_id\n    path: a.wav\n    sha256: {sha_a}\n"
            ),
        )
        .expect("write lib_a");
        let lib_b_path = root.join("lib_b/library.yaml");
        fs::write(
            &lib_b_path,
            format!(
                "schema: otohane.se-library.v1\nid: lib_b\nassets:\n  - id: shared_id\n    path: b.wav\n    sha256: {sha_b}\n"
            ),
        )
        .expect("write lib_b");

        let lib_a = LoadedSeLibrary::load(&lib_a_path).expect("load a");
        let lib_b = LoadedSeLibrary::load(&lib_b_path).expect("load b");
        let err = resolve_labels(&["ドア".into()], &[lib_a, lib_b])
            .expect_err("conflicting asset id must error");
        assert!(err.to_string().contains("conflicting SE asset id"), "{err}");
    }

    #[test]
    fn index_directory_preserves_custom_ids_inline_assets_and_nfc_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        let z_wav = audio_dir.join("z_sound.wav");
        let nfd_wav = audio_dir.join("か\u{3099}.wav");
        write_wav(&z_wav, 4_800).expect("write z");
        write_wav(&nfd_wav, 4_800).expect("write nfd");
        let z_sha = crate::snapshot::hash_path(&z_wav).expect("hash z").to_hex();
        let nfd_sha = crate::snapshot::hash_path(&nfd_wav)
            .expect("hash nfd")
            .to_hex();

        let lib_path = dir.path().join("se/library.yaml");
        fs::create_dir_all(dir.path().join("se")).expect("mkdir se");
        fs::write(
            &lib_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: custom_lib\n",
                    "assets:\n",
                    "  - id: a_new\n",
                    "    path: ../audio/z_sound.wav\n",
                    "    sha256: {z_sha}\n",
                    "    category: custom_cat\n",
                    "  - id: ga_custom\n",
                    "    path: ../audio/が.wav\n",
                    "    sha256: {nfd_sha}\n",
                    "    category: jp_cat\n",
                ),
                z_sha = z_sha,
                nfd_sha = nfd_sha,
            ),
        )
        .expect("write inline manifest");

        write_wav(&audio_dir.join("a_new.wav"), 4_800).expect("write colliding new file");
        let report = index_directory(&audio_dir, &lib_path).expect("reindex");
        assert_eq!(report.total_assets, 3);
        assert_eq!(report.added, 1);
        assert_eq!(report.preserved_categories, 2);
        assert_eq!(report.removed, 0);

        let loaded = LoadedSeLibrary::load(&lib_path).expect("load reindexed");
        assert!(loaded.assets.contains_key("a_new"));
        assert!(loaded.assets["a_new"]
            .asset
            .path
            .to_string_lossy()
            .ends_with("z_sound.wav"));
        assert_eq!(
            loaded.assets["a_new"].asset.category.as_deref(),
            Some("custom_cat")
        );
        assert!(loaded.assets.contains_key("ga_custom"));
        assert_eq!(
            loaded.assets["ga_custom"].asset.category.as_deref(),
            Some("jp_cat")
        );
        let new_file_asset = loaded
            .assets
            .values()
            .find(|a| a.asset.path.to_string_lossy().ends_with("a_new.wav"))
            .expect("new file indexed");
        assert_ne!(new_file_asset.asset.id, "a_new");
    }

    #[test]
    fn index_directory_rejects_manifest_assets_and_sounds_path_collisions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        write_wav(&audio_dir.join("bell.wav"), 4_800).expect("write wav");

        let colliding_assets = dir.path().join("fresh/assets.yaml");
        let err = index_directory(&audio_dir, &colliding_assets)
            .expect_err("--out .../assets.yaml must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with assets"), "{err}");
        assert!(!colliding_assets.exists());

        let sounds_dir = dir.path().join("sounds_collision");
        fs::create_dir_all(&sounds_dir).expect("mkdir sounds_collision");
        let colliding_sounds = sounds_dir.join("sounds.yaml");
        let original_sounds_manifest = concat!(
            "schema: otohane.se-library.v1\n",
            "id: bad_sounds\n",
            "assets: assets.yaml\n",
            "sounds: ./sounds.yaml\n",
        );
        fs::write(&colliding_sounds, original_sounds_manifest).expect("write manifest");
        let err = index_directory(&audio_dir, &colliding_sounds)
            .expect_err("--out .../sounds.yaml colliding with sounds must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with sounds"), "{err}");
        assert_eq!(
            fs::read_to_string(&colliding_sounds).expect("read preserved manifest"),
            original_sounds_manifest
        );

        let shared_dir = dir.path().join("assets_sounds_collision");
        fs::create_dir_all(&shared_dir).expect("mkdir shared_dir");
        let shared_lib = shared_dir.join("library.yaml");
        fs::write(
            &shared_lib,
            concat!(
                "schema: otohane.se-library.v1\n",
                "id: bad_shared\n",
                "assets: shared.yaml\n",
                "sounds: sub/../shared.yaml\n",
            ),
        )
        .expect("write shared manifest");
        let err = index_directory(&audio_dir, &shared_lib).expect_err("assets == sounds must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with sounds"), "{err}");
        assert!(!shared_dir.join("shared.yaml").exists());
    }

    #[test]
    fn check_and_load_reject_asset_id_with_reserved_path_prefix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let wav_path = root.join("bell.wav");
        write_wav(&wav_path, 4_800).expect("write wav");
        let sha = crate::snapshot::hash_path(&wav_path)
            .expect("hash wav")
            .to_hex();

        let lib_path = root.join("library.yaml");
        fs::write(
            &lib_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: reserved_prefix\n",
                    "assets:\n",
                    "  - id: 'path:bell'\n",
                    "    path: bell.wav\n",
                    "    sha256: {sha}\n",
                ),
                sha = sha,
            ),
        )
        .expect("write lib");

        let report = check_library(&lib_path).expect("check");
        assert!(!report.valid);
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.contains("asset ID cannot start with reserved prefix 'path:'")),
            "{:?}",
            report.errors
        );
        let err = LoadedSeLibrary::load_for_work(&lib_path)
            .expect_err("load_for_work must reject reserved path: asset ID");
        assert!(
            err.to_string()
                .contains("asset ID cannot start with reserved prefix 'path:'"),
            "{err}"
        );
    }
}
