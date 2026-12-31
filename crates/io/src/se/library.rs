mod index;

pub use index::{index_directory, IndexReport};

use super::{
    cache::{probe_wav, StableText},
    label,
    paths::{parent_dir, reject_symlink, resolve_relative_no_symlink},
    CatalogEntry, SpatialRole,
};
use crate::{audio::StableSource, invalid, snapshot::hash_file, yaml::strip_bom};
use otohane_plan::snapshot::ContentHash;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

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

#[derive(Clone, Debug)]
pub struct LoadedSeLibrary {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub manifest: SeLibraryManifest,
    pub assets: BTreeMap<String, CatalogEntry>,
    pub sounds: BTreeMap<String, SeLibrarySound>,
    pub name_index: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SeLibraryCheckReport {
    pub valid: bool,
    pub asset_count: usize,
    pub sound_count: usize,
    pub unheard_count: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ResolvedSeLabelEntry {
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

impl LoadedSeLibrary {
    pub fn load_for_work(manifest_path: &Path) -> io::Result<Self> {
        let (report, loaded) = inspect_library(manifest_path, false)?;
        loaded.ok_or_else(|| invalid(report.errors.join("; ")))
    }

    pub fn load_all(manifest_paths: &[PathBuf]) -> io::Result<Vec<Self>> {
        manifest_paths
            .iter()
            .map(|path| Self::load_for_work(path))
            .collect()
    }

    pub fn contains_any_asset_id(
        manifest_path: &Path,
        wanted: &BTreeSet<String>,
    ) -> io::Result<bool> {
        if wanted.is_empty() {
            return Ok(false);
        }
        let file = ManifestFile::open(manifest_path)?;
        let assets = match file.parse().map_err(invalid)?.assets {
            AssetsSource::Inline(list) => list,
            AssetsSource::File(rel) => read_yaml_list(
                &resolve_relative_no_symlink(&file.root_dir, &rel)?,
                "assets",
            )?,
        };
        Ok(assets.iter().any(|asset| wanted.contains(&asset.id)))
    }

    pub(crate) fn assets_file(&self) -> Option<PathBuf> {
        match &self.manifest.assets {
            AssetsSource::File(rel) => Some(self.root_dir.join(rel)),
            AssetsSource::Inline(_) => None,
        }
    }

    pub(crate) fn sounds_file(&self) -> Option<PathBuf> {
        match &self.manifest.sounds {
            Some(SoundsSource::File(rel)) => Some(self.root_dir.join(rel)),
            Some(SoundsSource::Inline(_)) | None => None,
        }
    }

    pub(super) fn usable_sound(&self, name: &str) -> Option<&SeLibrarySound> {
        self.name_index
            .get(name)
            .and_then(|id| self.sounds.get(id))
            .filter(|sound| sound.review_state != SeReviewState::Rejected)
    }
}

struct ManifestFile {
    text: StableText,
    path: PathBuf,
    root_dir: PathBuf,
}

impl ManifestFile {
    fn open(path: &Path) -> io::Result<Self> {
        reject_symlink(path)?;
        let text = StableText::read(path)?;
        let path = text.stamp.path().to_path_buf();
        Ok(Self {
            text,
            root_dir: parent_dir(&path).to_path_buf(),
            path,
        })
    }

    fn parse(&self) -> Result<SeLibraryManifest, serde_yaml::Error> {
        serde_yaml::from_str(strip_bom(&self.text.text))
    }
}

pub fn collect_library_catalog_entries(
    libraries: &[LoadedSeLibrary],
) -> io::Result<Vec<CatalogEntry>> {
    let mut seen: BTreeMap<&str, (&str, &str, PathBuf)> = BTreeMap::new();
    let mut entries = Vec::new();
    for library in libraries {
        for (id, asset) in &library.assets {
            let canonical_path =
                fs::canonicalize(&asset.path).unwrap_or_else(|_| asset.path.clone());
            if let Some((prev_lib, prev_sha, prev_path)) = seen.get(id.as_str()) {
                if *prev_sha != asset.sha256 || *prev_path != canonical_path {
                    return Err(invalid(format!(
                        "conflicting SE asset id {id:?} across libraries {prev_lib:?} and {:?}",
                        library.manifest.id
                    )));
                }
                continue;
            }
            seen.insert(id, (&library.manifest.id, &asset.sha256, canonical_path));
            entries.push(asset.clone());
        }
    }
    Ok(entries)
}

pub fn check_library(manifest_path: &Path) -> io::Result<SeLibraryCheckReport> {
    Ok(inspect_library(manifest_path, true)?.0)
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
        let Some((library, sound)) = libraries
            .iter()
            .find_map(|library| Some((library, library.usable_sound(&name)?)))
        else {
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

        let inherited_reference = sound.gain_db.and(library.manifest.loudness_reference_lufs);

        labels.insert(
            name,
            ResolvedSeLabelEntry {
                asset: sound.asset.clone(),
                range_s: sound.range_s,
                patterns: sound.patterns.clone(),
                gain_db: sound.gain_db,
                gain_reference_lufs: sound.gain_reference_lufs.or(inherited_reference),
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

fn inspect_library(
    manifest_path: &Path,
    verify_asset_digests: bool,
) -> io::Result<(SeLibraryCheckReport, Option<LoadedSeLibrary>)> {
    let file = ManifestFile::open(manifest_path)?;
    let manifest = match file.parse() {
        Ok(manifest) => manifest,
        Err(err) => {
            let report = SeLibraryCheckReport {
                errors: vec![format!("invalid SE library manifest: {err}")],
                ..SeLibraryCheckReport::default()
            };
            return Ok((report, None));
        }
    };
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    validate_manifest(&manifest, &mut errors);

    let root_dir = file.root_dir;
    let (raw_assets, assets_dir) = match &manifest.assets {
        AssetsSource::Inline(list) => Ok((list.clone(), root_dir.clone())),
        AssetsSource::File(rel) => read_list_file(&root_dir, rel, "assets"),
    }
    .unwrap_or_else(|message| {
        errors.push(message);
        Default::default()
    });
    let raw_sounds = match &manifest.sounds {
        None => Ok(Vec::new()),
        Some(SoundsSource::Inline(list)) => Ok(list.clone()),
        Some(SoundsSource::File(rel)) => {
            read_list_file(&root_dir, rel, "sounds").map(|(sounds, _)| sounds)
        }
    }
    .unwrap_or_else(|message| {
        errors.push(message);
        Default::default()
    });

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
        match resolve_asset(&raw, &assets_dir, verify_asset_digests) {
            Ok(asset) => {
                assets.insert(raw.id, asset);
            }
            Err(message) => errors.push(format!("SE asset {:?}: {message}", raw.id)),
        }
    }

    let mut sounds = BTreeMap::new();
    let mut name_index = BTreeMap::new();
    let mut unheard_count = 0;
    for sound in raw_sounds {
        if sound.id.trim().is_empty() {
            errors.push("SE sound id must not be empty".to_owned());
            continue;
        }
        if sounds.contains_key(&sound.id) {
            errors.push(format!("duplicate SE sound id: {:?}", sound.id));
            continue;
        }
        index_names(&sound, &mut name_index, &mut errors);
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

    file.text.stamp.verify_current()?;

    let report = SeLibraryCheckReport {
        valid: errors.is_empty(),
        asset_count: assets.len(),
        sound_count: sounds.len(),
        unheard_count,
        errors,
        warnings,
    };
    let loaded = report.valid.then_some(LoadedSeLibrary {
        manifest_path: file.path,
        root_dir,
        manifest,
        assets,
        sounds,
        name_index,
    });
    Ok((report, loaded))
}

fn validate_manifest(manifest: &SeLibraryManifest, errors: &mut Vec<String>) {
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
}

fn read_list_file<T: DeserializeOwned>(
    root_dir: &Path,
    rel: &Path,
    kind: &str,
) -> Result<(Vec<T>, PathBuf), String> {
    let file = resolve_relative_no_symlink(root_dir, rel)
        .map_err(|err| format!("invalid {kind} path {}: {err}", rel.display()))?;
    let list = read_yaml_list(&file, kind)
        .map_err(|err| format!("failed to read {kind} {}: {err}", rel.display()))?;
    Ok((list, parent_dir(&file).to_path_buf()))
}

fn resolve_asset(
    raw: &SeLibraryAsset,
    base_dir: &Path,
    verify_digest: bool,
) -> Result<CatalogEntry, String> {
    let shown_path = raw.path.display();
    let expected = ContentHash::parse_hex(&raw.sha256)
        .map_err(|err| format!("invalid sha256 {:?}: {err}", raw.sha256))?;
    let path = resolve_relative_no_symlink(base_dir, &raw.path)
        .map_err(|err| format!("invalid path {shown_path}: {err}"))?;
    let mut source =
        StableSource::open(&path).map_err(|err| format!("cannot open {shown_path}: {err}"))?;
    let info = probe_wav(&mut source).map_err(|err| err.to_string())?;
    if verify_digest {
        let actual = hash_file(source.file())
            .and_then(|hash| source.verify().map(|()| hash))
            .map_err(|err| format!("failed to hash {shown_path}: {err}"))?;
        if actual != expected {
            return Err(format!(
                "sha256 mismatch for {shown_path} (expected {}, actual {})",
                expected.to_hex(),
                actual.to_hex()
            ));
        }
    }
    Ok(CatalogEntry {
        id: raw.id.clone(),
        category_id: raw.category.clone(),
        path,
        sha256: expected.to_hex(),
        rate: info.sample_rate,
        channels: info.channels,
        frames: info.frames,
    })
}

fn index_names(
    sound: &SeLibrarySound,
    name_index: &mut BTreeMap<String, String>,
    errors: &mut Vec<String>,
) {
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
}

fn validate_sound_fields(
    sound: &SeLibrarySound,
    assets: &BTreeMap<String, CatalogEntry>,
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

fn validate_range_s(range: [f64; 2], asset: &CatalogEntry, context: &str) -> Result<(), String> {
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
    let start_frame = super::time::seconds_to_frame(&start_str, asset.rate)
        .map_err(|e| format!("{context}: invalid range_s start {start}: {e}"))?;
    let end_frame = super::time::DecimalSeconds::parse(&end_str)
        .and_then(|sec| sec.rounded_frame(asset.rate, Some(asset.frames)))
        .map_err(|e| format!("{context}: invalid range_s end {end}: {e}"))?;
    if start_frame >= end_frame || end_frame > asset.frames {
        return Err(format!(
            "{context}: range_s [{start}, {end}] is outside asset {:?} duration {:.6}s ({} frames)",
            asset.id,
            asset.frames as f64 / f64::from(asset.rate),
            asset.frames
        ));
    }
    Ok(())
}

fn is_valid_category_id(category: &str) -> bool {
    !category.is_empty()
        && category
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn read_yaml_list<T: DeserializeOwned>(path: &Path, kind: &str) -> io::Result<Vec<T>> {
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

        fs::write(
            root.join("assets.yaml"),
            format!(
                "- id: door_01\n  path: packs/door.wav\n  sha256: {}\n",
                "00".repeat(32)
            ),
        )
        .expect("write bad sha");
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
        assert!(LoadedSeLibrary::load_for_work(&lib_path).is_err());
        assert!(!check_library(&lib_path).expect("check unknown").valid);

        fs::write(
            &lib_path,
            "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: .nan\nassets: assets.yaml\n",
        )
        .expect("write nan");
        assert!(LoadedSeLibrary::load_for_work(&lib_path).is_err());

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
            assert!(LoadedSeLibrary::load_for_work(&lib_path).is_err());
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
                "- id: s_knocks\n",
                "  names: [ノック]\n",
                "  mode: one_shot\n",
                "  patterns:\n",
                "    - layers:\n",
                "        - {asset: door_01, range_s: [0.0, 0.05], at_s: 0.0}\n",
                "        - {asset: door_01, range_s: [0.05, 0.1], at_s: 0.2, gain_db: -3.0}\n",
                "  review_state: heard\n",
                "- id: s_rejected\n",
                "  names: [却下音]\n",
                "  mode: one_shot\n",
                "  asset: door_01\n",
                "  review_state: rejected\n",
            ),
        )
        .expect("write sounds");

        let lib = LoadedSeLibrary::load_for_work(&lib_path).expect("load lib");
        let resolved = resolve_labels(
            &[
                "ドア 開け".into(),
                "波".into(),
                "却下音".into(),
                "ノック".into(),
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

        assert_eq!(
            serde_json::to_value(&resolved.labels["ノック"]).expect("serialize patterns"),
            serde_json::json!({"patterns": [{"layers": [
                {"asset": "door_01", "range_s": [0.0, 0.05], "at_s": 0.0},
                {"asset": "door_01", "range_s": [0.05, 0.1], "at_s": 0.2, "gain_db": -3.0}
            ]}]})
        );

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
            .word_gain_db(-24.46)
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
    fn check_reports_every_fault_in_document_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write_wav(&root.join("ok.wav"), 4_800).expect("write wav");
        fs::write(root.join("click.wav"), b"fLaC\x80\x00\x00\x22").expect("write flac");
        let sha = crate::snapshot::hash_path(&root.join("ok.wav"))
            .expect("hash")
            .to_hex();
        let zeros = "0".repeat(64);
        let library = root.join("library.yaml");
        fs::write(
            &library,
            format!(
                concat!(
                    "schema: other\n",
                    "id: ' '\n",
                    "loudness_reference_lufs: .inf\n",
                    "categories: {{'bad cat': ''}}\n",
                    "sounds: missing.yaml\n",
                    "assets:\n",
                    "  - {{id: ' ', path: ok.wav, sha256: {sha}}}\n",
                    "  - {{id: ok, path: ok.wav, sha256: {sha}, category: other}}\n",
                    "  - {{id: ok, path: ok.wav, sha256: {sha}}}\n",
                    "  - {{id: hex, path: ok.wav, sha256: abc, category: 音}}\n",
                    "  - {{id: gone, path: gone.wav, sha256: {sha}}}\n",
                    "  - {{id: flac, path: click.wav, sha256: {sha}}}\n",
                    "  - {{id: other, path: ok.wav, sha256: {zeros}}}\n",
                ),
                sha = sha,
                zeros = zeros,
            ),
        )
        .expect("write library");
        let report = check_library(&library).expect("check");
        let shown = root.display();
        assert_eq!(
            report.errors,
            [
                "unsupported SE library schema \"other\", expected \"otohane.se-library.v1\"".to_owned(),
                "SE library id must not be empty".to_owned(),
                "loudness_reference_lufs must be a finite number".to_owned(),
                "SE library category id \"bad cat\" must match ASCII [A-Za-z0-9._-]+".to_owned(),
                "SE library category mapping must have non-empty value: \"bad cat\" => \"\"".to_owned(),
                format!("invalid sounds path missing.yaml: {shown}/missing.yaml: no matching entry"),
                "SE asset id must not be empty".to_owned(),
                "duplicate SE asset id: \"ok\"".to_owned(),
                "SE asset \"hex\": category \"音\" must match ASCII [A-Za-z0-9._-]+".to_owned(),
                "SE asset \"hex\": invalid sha256 \"abc\": Invalid(\"invalid SHA256\")".to_owned(),
                format!("SE asset \"gone\": invalid path gone.wav: {shown}/gone.wav: no matching entry"),
                format!("SE asset \"flac\": unsupported SE audio format (WAV required): {shown}/click.wav"),
                format!("SE asset \"other\": sha256 mismatch for ok.wav (expected {zeros}, actual {sha})"),
            ]
        );
        assert_eq!(
            report.warnings,
            ["SE asset \"ok\": category \"other\" is not defined in library categories"]
        );
        assert_eq!((report.asset_count, report.sound_count), (1, 0));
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
        fs::write(&flac_path, b"fLaC\x80\x00\x00\x22").expect("write flac");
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

        let lib_a = LoadedSeLibrary::load_for_work(&lib_a_path).expect("load a");
        let lib_b = LoadedSeLibrary::load_for_work(&lib_b_path).expect("load b");
        let err = resolve_labels(&["ドア".into()], &[lib_a, lib_b])
            .expect_err("conflicting asset id must error");
        assert!(err.to_string().contains("conflicting SE asset id"), "{err}");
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
