use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use crate::util::{invalid, sha256_hex};
use otohane_foundation::config::STATE_DIR;
use otohane_io::{
    build_artifacts::BuildId,
    se::{library::LoadedSeLibrary, Binding, Labels, Layer, Material},
};
use otohane_plan::{
    gain_plan::{quantize, se_mix_gain},
    snapshot::ContentHash,
};
use serde::Serialize;
use serde_json::{json, Value};

use super::{config::extract_work_se_info, state};

mod cache;
mod levels;
mod wav;

pub(super) use cache::Cache;

const MANIFEST: &str = "audition-manifest.json";
const SCHEMA: &str = "otohane.se-audition.v1";
const STANDARD_VOICE_LUFS: f64 = -23.0;

pub(super) struct AuditionRequest {
    pub(super) work: PathBuf,
    pub(super) out: PathBuf,
    pub(super) build_report: Option<PathBuf>,
    pub(super) steps: Vec<f64>,
    pub(super) cache: Option<PathBuf>,
    pub(super) record_verdict: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum MixOrigin {
    PublishedBuild {
        project_id: String,
        build_id: String,
    },
    FrozenGainReference {
        path: PathBuf,
    },
    StandardVoice,
}

#[derive(Serialize)]
struct MixReference {
    #[serde(flatten)]
    origin: MixOrigin,
    voice_median_lufs: f64,
    common_gain_db: f64,
}

impl MixReference {
    fn load_explicit(
        output: &Path,
        projects: &[String],
        build_report: Option<&Path>,
    ) -> io::Result<Self> {
        if let Some(report_path) = build_report {
            return Self::from_build_report(report_path);
        }

        for project in projects {
            let pointer = output.join(STATE_DIR).join(format!("{project}.json"));
            match fs::symlink_metadata(&pointer) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    return Self::from_published_pointer(output, project, &pointer);
                }
                Ok(_) => return Err(invalid("公開状態ファイルの形式が不正です")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }

        let frozen = output.join(STATE_DIR).join("gain-reference.json");
        if let Some(data) = otohane_io::work::load_gain_reference(&frozen)? {
            let common_requested = data.output_lufs - data.voice_median_lufs;
            if !common_requested.is_finite() || !(-30.0..=30.0).contains(&common_requested) {
                return Err(invalid(
                    "gain-reference.json の common_gain_db が許容範囲 [-30, 30] 外です",
                ));
            }
            let common_gain_db = quantize(common_requested).map_err(invalid)?;
            if !(-30.0..=30.0).contains(&common_gain_db) {
                return Err(invalid(
                    "gain-reference.json の common_gain_db が許容範囲 [-30, 30] 外です",
                ));
            }
            return Ok(Self {
                origin: MixOrigin::FrozenGainReference { path: frozen },
                voice_median_lufs: data.voice_median_lufs,
                common_gain_db,
            });
        }

        Ok(Self::standard_voice())
    }

    fn from_build_report(report_path: &Path) -> io::Result<Self> {
        let report_meta = fs::symlink_metadata(report_path)?;
        if report_meta.file_type().is_symlink() || !report_meta.is_file() {
            return Err(invalid(
                "--build-report には通常の build-report.json ファイルを指定してください",
            ));
        }
        if report_path.file_name().and_then(|name| name.to_str()) != Some("build-report.json") {
            return Err(invalid(
                "--build-report は build-report.json である必要があります",
            ));
        }
        let canonical = fs::canonicalize(report_path)?;
        if canonical.file_name().and_then(|name| name.to_str()) != Some("build-report.json") {
            return Err(invalid(
                "--build-report は build-report.json である必要があります",
            ));
        }
        let dir = canonical
            .parent()
            .ok_or_else(|| invalid("--build-report の親ディレクトリがありません"))?;
        let mix_path = dir.join("mix.wav");
        match fs::symlink_metadata(&mix_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(invalid(
                    "指定された --build-report の mix.wav にシンボリックリンクは使えません",
                ));
            }
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return Err(invalid(
                    "指定された --build-report の隣に有効な mix.wav がありません",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid(
                    "指定された --build-report の隣に mix.wav がありません",
                ));
            }
            Err(error) => return Err(error),
        }
        let probe = crate::pass::probe_build(&canonical)?;
        let actual_mix_sha = otohane_io::snapshot::hash_path(&mix_path)?;
        if actual_mix_sha != probe.mix_sha256 {
            return Err(invalid(
                "指定された --build-report の mix.wav が記録された SHA-256 と一致しません",
            ));
        }
        let (build, voice_median_lufs, common_gain_db) = crate::pass::published_gain(&canonical)?;
        let project_id = dir
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("explicit")
            .to_owned();
        Ok(Self {
            origin: MixOrigin::PublishedBuild {
                project_id,
                build_id: build.to_hex(),
            },
            voice_median_lufs,
            common_gain_db,
        })
    }

    fn from_published_pointer(output: &Path, project: &str, pointer: &Path) -> io::Result<Self> {
        let publication: state::Published = crate::util::read_json(pointer)?;
        let build = BuildId::parse_hex(&publication.build_id)?;
        let dir = output.join(project).join(build.to_hex());
        let mix_path = dir.join("mix.wav");
        match fs::symlink_metadata(&mix_path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(invalid(
                    "公開済みの mix.wav にシンボリックリンクは使えません",
                ));
            }
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(invalid("公開済みの mix.wav の形式が不正です")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid("公開済みの mix.wav がありません"));
            }
            Err(error) => return Err(error),
        }
        let report_path = dir.join("build-report.json");
        let probe = crate::pass::probe_build(&report_path)?;
        let actual_mix_sha = otohane_io::snapshot::hash_path(&mix_path)?;
        if actual_mix_sha != probe.mix_sha256 {
            return Err(invalid(
                "公開済みの mix.wav が記録された SHA-256 と一致しません",
            ));
        }
        let (build, voice_median_lufs, common_gain_db) = crate::pass::published_gain(&report_path)?;
        Ok(Self {
            origin: MixOrigin::PublishedBuild {
                project_id: project.to_owned(),
                build_id: build.to_hex(),
            },
            voice_median_lufs,
            common_gain_db,
        })
    }

    fn standard_voice() -> Self {
        Self {
            origin: MixOrigin::StandardVoice,
            voice_median_lufs: STANDARD_VOICE_LUFS,
            common_gain_db: 0.0,
        }
    }
}

struct Use<'a> {
    role: &'a str,
    pattern_number: Option<usize>,
    binding: &'a Binding,
    layers: &'a [Layer],
    cache_key: String,
}

impl<'a> Use<'a> {
    fn new(
        role: &'a str,
        binding: &'a Binding,
        pattern_number: Option<usize>,
        layers: &'a [Layer],
    ) -> Self {
        fn range(layer: &Layer) -> (ContentHash, u64, u64) {
            (layer.asset.sha256, layer.start, layer.end)
        }
        let key = if let Some(number) = pattern_number {
            let composition = layers
                .iter()
                .map(|layer| {
                    (
                        range(layer),
                        layer.at_s.as_str().trim(),
                        layer.gain_db.unwrap_or(0.0) + 0.0,
                    )
                })
                .collect::<Vec<_>>();
            json!([role, number, composition])
        } else {
            let (sha, start, end) = range(&layers[0]);
            json!([sha, start, end, role])
        };
        Self {
            role,
            pattern_number,
            binding,
            layers,
            cache_key: digest(&key),
        }
    }

    fn mix_gain_db(
        &self,
        common_gain_db: f64,
        label_gain_db: f64,
        layer_gain_db: f64,
    ) -> io::Result<f64> {
        se_mix_gain(common_gain_db, label_gain_db, layer_gain_db)
            .map(|gain| gain.db())
            .map_err(invalid)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The audition compares independent source, placement and output parameters"
    )]
    fn render(
        &self,
        out: &Path,
        prefix: &str,
        common_gain_db: f64,
        label_gain_db: f64,
        converted_dir: Option<&Path>,
        offsets: &[f64],
        assets: &mut BTreeMap<ContentHash, levels::AssetLevels>,
    ) -> io::Result<Entry<'a>> {
        let mut sources = Vec::new();
        let mut pattern = Vec::new();
        let mut warnings = Vec::new();
        let mut steps = Vec::new();
        let label_mix_db = self.mix_gain_db(common_gain_db, label_gain_db, 0.0)?;
        let mut pattern_mix = self.pattern_number.is_some().then(Vec::new);
        for (i, layer) in self.layers.iter().enumerate() {
            let at_s = layer.at_s.as_str().trim().parse::<f64>().map_err(invalid)?;
            let gain_db = layer.gain_db.unwrap_or(0.0);
            let layer_mix_db = self.mix_gain_db(common_gain_db, label_gain_db, gain_db)?;
            let layer_number = self.pattern_number.map(|_| i + 1);
            let (samples, warning) =
                wav::read_source(layer, assets, self.role, self.pattern_number, layer_number)?;
            warnings.extend(warning);
            let name = match self.pattern_number {
                Some(_) => format!("{prefix}-layer-{:02}", i + 1),
                None => prefix.to_owned(),
            };
            let audio = wav::write_pair(
                out,
                &name,
                &samples,
                layer.asset.rate,
                layer.asset.channels,
                layer_mix_db,
                None,
            )?;
            if self.pattern_number.is_some() {
                let provisional = pattern_mix
                    .as_mut()
                    .map(|mix| (mix, layer_mix_db - label_mix_db));
                wav::add_layer(
                    &mut pattern,
                    layer,
                    &samples,
                    gain_db,
                    converted_dir,
                    provisional,
                )?;
            } else {
                steps = wav::write_steps(
                    out,
                    prefix,
                    &samples,
                    layer.asset.rate,
                    layer.asset.channels,
                    layer_mix_db,
                    offsets,
                )?;
            }
            sources.push(Source {
                layer_number,
                asset_id: &layer.asset.id,
                asset_path: &layer.asset.path,
                asset_sha256: layer.asset.sha256,
                source_start_frames: layer.start,
                source_end_frames: layer.end,
                source_sample_rate: layer.asset.rate,
                at_s,
                layer_gain_db: gain_db,
                audio,
            });
        }
        let pattern_audio = if self.pattern_number.is_some() {
            let pair = wav::write_pair(
                out,
                prefix,
                &pattern,
                wav::PATTERN_RATE,
                2,
                label_mix_db,
                pattern_mix.as_deref(),
            )?;
            steps = wav::write_steps(
                out,
                prefix,
                pattern_mix.as_deref().unwrap_or(&pattern),
                wav::PATTERN_RATE,
                2,
                label_mix_db,
                offsets,
            )?;
            Some(pair)
        } else {
            None
        };
        Ok(Entry {
            label: self.role,
            role: self.role,
            pattern_number: self.pattern_number,
            label_gain_db,
            cache_key: self.cache_key.clone(),
            sources,
            pattern_audio,
            steps,
            warnings,
        })
    }
}

#[derive(Serialize)]
struct Source<'a> {
    layer_number: Option<usize>,
    asset_id: &'a str,
    asset_path: &'a Path,
    asset_sha256: ContentHash,
    source_start_frames: u64,
    source_end_frames: u64,
    source_sample_rate: u32,
    at_s: f64,
    layer_gain_db: f64,
    audio: wav::Pair,
}

#[derive(Serialize)]
struct Entry<'a> {
    label: &'a str,
    role: &'a str,
    pattern_number: Option<usize>,
    label_gain_db: f64,
    cache_key: String,
    sources: Vec<Source<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pattern_audio: Option<wav::Pair>,
    steps: Vec<wav::Step>,
    warnings: Vec<levels::SliceWarning>,
}

fn label_uses(labels: Option<&Labels>) -> Vec<Use<'_>> {
    let mut uses = Vec::new();
    for (role, binding) in labels.iter().flat_map(|labels| &labels.bindings) {
        match &binding.material {
            Material::Asset(layer) => {
                uses.push(Use::new(role, binding, None, std::slice::from_ref(layer)));
            }
            Material::Patterns(patterns) => {
                uses.extend(
                    patterns
                        .iter()
                        .enumerate()
                        .map(|(index, layers)| Use::new(role, binding, Some(index + 1), layers)),
                );
            }
        }
    }
    uses
}

pub(super) fn pending_labels(labels: &Labels, cache: &Cache) -> Vec<String> {
    label_uses(Some(labels))
        .into_iter()
        .filter(|usage| !cache.has_owner_verdict(&usage.cache_key))
        .map(|usage| usage.role)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn digest(value: &Value) -> String {
    sha256_hex(value.to_string())
}

fn destination(path: &Path) -> io::Result<PathBuf> {
    let path = otohane_foundation::tempspace::machine_temp::absolute(path).map_err(invalid)?;
    let (ancestor, resolved) = crate::util::canonicalize_existing_ancestor(&path, |path| {
        crate::util::if_present(fs::symlink_metadata(path))?
            .map(|_| fs::canonicalize(path))
            .transpose()
    })?
    .ok_or_else(|| invalid("出力先を解決できません"))?;
    let suffix = path.strip_prefix(ancestor).map_err(invalid)?;
    Ok(if suffix.as_os_str().is_empty() {
        resolved
    } else {
        resolved.join(suffix)
    })
}

fn reject_protected(path: &Path, protected: &[PathBuf]) -> io::Result<()> {
    if protected.iter().any(|input| path.starts_with(input)) {
        return Err(invalid(format!(
            "作品・素材の正本には書き込めません: {}",
            path.display()
        )));
    }
    Ok(())
}

fn referenced_label_asset_ids(labels_path: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let Ok(mut file) = otohane_io::filesystem::open_source(labels_path) else {
        return ids;
    };
    let mut text = String::new();
    if io::Read::read_to_string(&mut file, &mut text).is_err() {
        return ids;
    }
    let Ok(value) = otohane_io::yaml::parse_yaml_to_json(&text) else {
        return ids;
    };
    let Some(root_map) = value.as_object() else {
        return ids;
    };
    let entries = root_map
        .get("labels")
        .and_then(Value::as_object)
        .unwrap_or(root_map);
    for entry in entries.values() {
        let Some(map) = entry.as_object() else {
            continue;
        };
        if let Some(id) = map.get("asset").and_then(Value::as_str) {
            ids.insert(id.to_owned());
        }
        if let Some(patterns) = map.get("patterns").and_then(Value::as_array) {
            for pattern in patterns {
                if let Some(layers) = pattern
                    .as_object()
                    .and_then(|m| m.get("layers"))
                    .and_then(Value::as_array)
                {
                    for layer in layers {
                        if let Some(id) = layer
                            .as_object()
                            .and_then(|m| m.get("asset"))
                            .and_then(Value::as_str)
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

fn resolve_audition_libraries(
    explicit_libraries: &[PathBuf],
    labels_path: &Path,
    machine_home: Option<&Path>,
) -> io::Result<Vec<LoadedSeLibrary>> {
    if !explicit_libraries.is_empty() {
        return explicit_libraries
            .iter()
            .map(|path| LoadedSeLibrary::load_for_work(path))
            .collect();
    }
    let referenced_assets = referenced_label_asset_ids(labels_path);
    if referenced_assets.is_empty() {
        return Ok(Vec::new());
    }
    let lib_paths = super::se::resolve_library_paths(explicit_libraries, machine_home)?;
    let mut libraries = Vec::new();
    for path in &lib_paths {
        if LoadedSeLibrary::contains_any_asset_id(path, &referenced_assets)? {
            libraries.push(LoadedSeLibrary::load_for_work(path)?);
        }
    }
    Ok(libraries)
}

pub(super) fn run_explicit(request: AuditionRequest) -> io::Result<Value> {
    run_explicit_with_machine_home(request, None)
}

fn run_explicit_with_machine_home(
    request: AuditionRequest,
    machine_home: Option<&Path>,
) -> io::Result<Value> {
    let info = extract_work_se_info(&request.work, true)?;
    let mut protected = vec![info.root.clone(), destination(&info.output)?];
    let labels = if let Some(labels_path) = &info.se_labels {
        protected.push(labels_path.clone());
        let libraries = resolve_audition_libraries(&info.se_libraries, labels_path, machine_home)?;
        for library in &libraries {
            protected.push(library.root_dir.clone());
        }
        Some(Labels::load_with_libraries(
            labels_path,
            &info.root,
            &libraries,
        )?)
    } else {
        None
    };
    let projects: Vec<String> = info
        .tracks
        .iter()
        .map(|track| format!("{}_{}", info.work_id, track.id))
        .collect();
    let reference =
        MixReference::load_explicit(&info.output, &projects, request.build_report.as_deref())?;
    execute_audition(
        &info.work_id,
        labels.as_ref(),
        reference,
        protected,
        &request.out,
        &request.steps,
        request.cache.as_deref(),
        request.record_verdict.as_deref(),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Audition execution binds independent work, label, reference, cache, and output inputs"
)]
fn execute_audition(
    work_id: &str,
    labels: Option<&Labels>,
    reference: MixReference,
    mut protected: Vec<PathBuf>,
    out_arg: &Path,
    steps: &[f64],
    cache_arg: Option<&Path>,
    record_verdict_arg: Option<&Path>,
) -> io::Result<Value> {
    let common_gain_db = reference.common_gain_db;
    let uses = label_uses(labels);
    let paths: BTreeSet<_> = uses
        .iter()
        .flat_map(|usage| usage.layers)
        .map(|layer| &layer.asset.path)
        .collect();
    for path in paths {
        protected.push(fs::canonicalize(path)?);
    }

    let label_gains = uses
        .iter()
        .map(|usage| {
            usage
                .binding
                .word_gain_db(reference.voice_median_lufs)
                .map(|gain| gain.unwrap_or(0.0))
                .map_err(|error| invalid(format!("SE {:?}: {error}", usage.role)))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let gains: Vec<_> = uses
        .iter()
        .zip(&label_gains)
        .map(|(usage, gain)| {
            if usage.binding.gain_reference_lufs.is_some() {
                json!([usage.cache_key, gain, "referenced"])
            } else {
                json!([usage.cache_key, gain])
            }
        })
        .collect();
    let generation = if steps.is_empty() {
        digest(&json!([SCHEMA, common_gain_db, gains]))
    } else {
        digest(&json!([SCHEMA, common_gain_db, gains, steps]))
    };
    let out = destination(out_arg)?;
    let audio_rel = format!("audio-{generation}");
    let audio_dir = out.join(&audio_rel);
    let manifest = out.join(MANIFEST);
    reject_protected(&out, &protected)?;
    reject_protected(&manifest, &protected)?;
    if protected.iter().any(|input| input.starts_with(&audio_dir)) {
        return Err(invalid(
            "試聴パックの音声ディレクトリが正本と重なっています",
        ));
    }
    if destination(&audio_dir)? != audio_dir || destination(&manifest)? != manifest {
        return Err(invalid("試聴パックの出力先に別の場所への参照があります"));
    }

    let verdicts = record_verdict_arg
        .map(|path| {
            let path = fs::canonicalize(path)?;
            if path == manifest || path.starts_with(&audio_dir) {
                return Err(invalid("判定 JSON と試聴パックの出力先が重なっています"));
            }
            let keys: BTreeSet<_> = uses.iter().map(|usage| usage.cache_key.as_str()).collect();
            Ok((path.clone(), cache::read_verdicts(&path, &keys)?))
        })
        .transpose()?;
    let cache_path = cache_arg.map(destination).transpose()?;
    if let Some(path) = &cache_path {
        if path == &manifest
            || path.starts_with(&audio_dir)
            || out.starts_with(path)
            || verdicts
                .as_ref()
                .is_some_and(|(verdict_path, _)| path == verdict_path)
        {
            return Err(invalid("--cache が他の入出力と重なっています"));
        }
        if verdicts.is_some() {
            reject_protected(path, &protected)?;
        }
    }

    let mut update = if let (Some(path), Some((_, verdicts))) = (&cache_path, verdicts) {
        let mut update = cache::CacheUpdate::open(path)?;
        update.cache.record(verdicts);
        Some(update)
    } else {
        None
    };
    let read_only;
    let cache = if let Some(update) = update.as_mut() {
        &update.cache
    } else {
        read_only = cache::Cache::load(cache_path.as_deref())?;
        &read_only
    };

    fs::create_dir_all(&out)?;
    let staged = tempfile::tempdir_in(&out)?;
    let staged_audio = staged.path().join(&audio_rel);
    fs::create_dir(&staged_audio)?;
    let converted = uses
        .iter()
        .filter(|usage| usage.pattern_number.is_some())
        .flat_map(|usage| usage.layers)
        .any(|layer| layer.asset.rate != wav::PATTERN_RATE)
        .then(|| {
            tempfile::Builder::new()
                .prefix(".otohane-audition-src-")
                .tempdir_in(&out)
        })
        .transpose()?;
    let converted_dir = converted.as_ref().map(tempfile::TempDir::path);
    let mut assets = BTreeMap::new();
    let entries = uses
        .iter()
        .zip(label_gains)
        .enumerate()
        .map(|(index, (usage, label_gain_db))| {
            let prefix = format!("{audio_rel}/{:03}", index + 1);
            let entry = usage
                .render(
                    staged.path(),
                    &prefix,
                    common_gain_db,
                    label_gain_db,
                    converted_dir,
                    steps,
                    &mut assets,
                )
                .map_err(|error| {
                    invalid(format!(
                        "SE {:?}, pattern {:?}: {error}",
                        usage.role, usage.pattern_number
                    ))
                })?;
            let mut value = serde_json::to_value(entry).map_err(invalid)?;
            value["fit"] = cache.fit(&usage.cache_key);
            Ok(value)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let warnings: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry["warnings"].as_array())
        .flatten()
        .collect();
    let result = json!({
        "schema": SCHEMA,
        "work_id": work_id,
        "mix_reference": reference,
        "entries": entries,
        "warnings": warnings,
    });
    if !uses.is_empty() {
        publish_generation(&audio_dir, &staged_audio)?;
    }
    if let Some(update) = update {
        update.save()?;
    }
    crate::util::write_json(&manifest, &result)?;
    Ok(result)
}

fn publish_generation(out: &Path, staged: &Path) -> io::Result<()> {
    fn inventory(root: &Path) -> io::Result<BTreeMap<PathBuf, String>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![root.to_owned()];
        while let Some(directory) = dirs.pop() {
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                let path = entry.path();
                if kind.is_file() {
                    let relative = path.strip_prefix(root).map_err(invalid)?;
                    files.insert(
                        relative.to_owned(),
                        otohane_persistence::sha256_stable_file(&path)?,
                    );
                } else if kind.is_dir() {
                    dirs.push(path);
                } else {
                    return Err(invalid("SE 試聴の世代に通常ファイル以外の項目があります"));
                }
            }
        }
        Ok(files)
    }
    let expected = inventory(staged)?;
    let published = match fs::symlink_metadata(out) {
        Ok(metadata) if metadata.is_dir() => true,
        Ok(_) => return Err(invalid("SE 試聴の世代の出力先が使用中です")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if !published {
        match otohane_io::filesystem::publish_directory(out, |stage| {
            for entry in fs::read_dir(staged)? {
                let entry = entry?;
                fs::rename(entry.path(), stage.join(entry.file_name()))?;
            }
            Ok(())
        }) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    if !fs::symlink_metadata(out)?.is_dir() || inventory(out)? != expected {
        return Err(invalid("SE 試聴の既存世代の WAV が生成結果と一致しません"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_mix_reference_uses_frozen_gain_reference_without_mtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("build");
        let state_dir = output.join(STATE_DIR);
        fs::create_dir_all(&state_dir).expect("mkdir state");
        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-30.0,"output_lufs":-23.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write gain-reference");

        let reference = MixReference::load_explicit(&output, &["demo_Tr1".to_owned()], None)
            .expect("load explicit reference");
        assert!((reference.voice_median_lufs - (-30.0)).abs() < 1e-12);
        assert!((reference.common_gain_db - 7.0).abs() < 1e-12);
        assert!(matches!(
            reference.origin,
            MixOrigin::FrozenGainReference { .. }
        ));
    }

    #[test]
    fn frozen_gain_reference_quantizes_checks_range_and_schema() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path().join("build");
        let state_dir = output.join(STATE_DIR);
        fs::create_dir_all(&state_dir).expect("mkdir state");

        // Quantizes common gain to 0.1 dB matching gain_plan::quantize.
        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-25.0,"output_lufs":-23.04,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write quantizable ref");
        let reference = MixReference::load_explicit(&output, &[], None).expect("load quantized");
        assert_eq!(reference.common_gain_db, 2.0);

        // Rejects common_gain_db outside [-30, 30].
        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-60.0,"output_lufs":-20.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write out-of-range ref");
        assert!(MixReference::load_explicit(&output, &[], None).is_err());

        // Rejects invalid schema / peak_ceiling_dbfs > 0.
        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"voice_median_lufs":-30.0,"output_lufs":-23.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write missing schema");
        assert!(MixReference::load_explicit(&output, &[], None).is_err());
    }

    fn seal_build(dir: &Path, build_id: &str) -> PathBuf {
        fs::create_dir_all(dir).expect("mkdir build");
        let report = serde_json::to_vec_pretty(&json!({
            "build_id": build_id,
            "snapshot_sha256": "1".repeat(64),
            "analysis_id": "2".repeat(64),
            "timeline_sha256": "3".repeat(64),
            "decisions_sha256": "4".repeat(64),
            "gain": {
                "median_lufs": -25.0,
                "common_gain_db": 2.0,
                "tracks": {}
            },
            "status": "complete",
            "reasons": [],
            "checks": {},
            "output_wav_sha256": {
                "mix": "0".repeat(64)
            }
        }))
        .expect("serialize report");
        let path = dir.join("build-report.json");
        fs::write(&path, &report).expect("write report");
        fs::write(dir.join("build-report.sha256"), sha256_hex(&report)).expect("write seal");
        path
    }

    #[cfg(unix)]
    #[expect(
        clippy::disallowed_methods,
        reason = "Create symlinks to verify that mix references reject them"
    )]
    fn make_symlink(src: &Path, dst: &Path) {
        std::os::unix::fs::symlink(src, dst).expect("symlink");
    }

    #[test]
    fn mix_reference_rejects_an_unusable_mix_beside_the_build_report() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = dir.path();
        let build_id = "a".repeat(64);
        let build_dir = output.join("proj").join(&build_id);
        let report = seal_build(&build_dir, &build_id);
        let state_dir = output.join(STATE_DIR);
        fs::create_dir_all(&state_dir).expect("mkdir state");
        fs::write(
            state_dir.join("proj.json"),
            json!({"build_id": build_id, "analysis_id": build_id, "analysis_root": "analysis", "edit_ledger": "decisions"})
                .to_string(),
        )
        .expect("write pointer");
        let errors = || {
            [Some(report.as_path()), None].map(|build_report| {
                MixReference::load_explicit(output, &["proj".to_owned()], build_report)
                    .err()
                    .expect("unusable mix.wav must fail")
                    .to_string()
            })
        };
        let mix = build_dir.join("mix.wav");
        assert_eq!(
            errors(),
            [
                "指定された --build-report の隣に mix.wav がありません",
                "公開済みの mix.wav がありません",
            ]
        );
        fs::create_dir(&mix).expect("mkdir mix");
        assert_eq!(
            errors(),
            [
                "指定された --build-report の隣に有効な mix.wav がありません",
                "公開済みの mix.wav の形式が不正です",
            ]
        );
        fs::remove_dir(&mix).expect("rmdir mix");
        fs::write(&mix, b"tampered").expect("write mix");
        assert_eq!(
            errors(),
            [
                "指定された --build-report の mix.wav が記録された SHA-256 と一致しません",
                "公開済みの mix.wav が記録された SHA-256 と一致しません",
            ]
        );
        #[cfg(unix)]
        {
            let real = output.join("real.wav");
            fs::rename(&mix, &real).expect("move mix");
            make_symlink(&real, &mix);
            assert_eq!(
                errors(),
                [
                    "指定された --build-report の mix.wav にシンボリックリンクは使えません",
                    "公開済みの mix.wav にシンボリックリンクは使えません",
                ]
            );
        }
    }

    #[test]
    fn build_report_reference_rejects_a_wrong_filename_and_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let wrong_name = dir.path().join("other.json");
        fs::write(&wrong_name, "{}").expect("write wrong name");
        let err = MixReference::load_explicit(dir.path(), &[], Some(&wrong_name))
            .err()
            .expect("wrong filename must fail");
        assert_eq!(
            err.to_string(),
            "--build-report は build-report.json である必要があります"
        );
        #[cfg(unix)]
        {
            let link = dir.path().join("build-report.json");
            make_symlink(&wrong_name, &link);
            let err = MixReference::load_explicit(dir.path(), &[], Some(&link))
                .err()
                .expect("symlinked report must fail");
            assert_eq!(
                err.to_string(),
                "--build-report には通常の build-report.json ファイルを指定してください"
            );
        }
    }

    #[test]
    fn audition_inherits_library_gain_reference_and_quantizes_mix_gain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let lib_dir = root.join("se_lib");
        fs::create_dir_all(&lib_dir).expect("mkdir lib");
        let wav_path = lib_dir.join("click.wav");
        let samples: Vec<i32> = (0..4_800)
            .map(|i| {
                ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                    * 0.1
                    * f64::from(i32::MAX)) as i32
            })
            .collect();
        otohane_audio::media::wave::write_pcm24(&wav_path, &samples, 48_000, 1).expect("write wav");
        let sha = otohane_io::snapshot::hash_path(&wav_path)
            .expect("hash wav")
            .to_hex();
        fs::write(
            lib_dir.join("library.yaml"),
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: studio\n",
                    "loudness_reference_lufs: -33.0\n",
                    "assets:\n",
                    "  - id: click\n",
                    "    path: click.wav\n",
                    "    sha256: {sha}\n",
                ),
                sha = sha,
            ),
        )
        .expect("write lib");

        let work = root.join("work");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::write(work.join("script/Tr1.txt"), "[SE: クリック]\n").expect("write script");
        fs::write(
            work.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  クリック:\n",
                "    asset: click\n",
                "    gain_db: -10.0\n",
                "  未参照:\n",
                "    path: ../se_lib/click.wav\n",
                "    gain_db: -6.04\n",
            ),
        )
        .expect("write labels");
        fs::write(
            work.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: script/{track}.txt\n",
                "se:\n",
                "  libraries: [../se_lib/library.yaml]\n",
                "  labels: se_labels.yaml\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: recording/Tr1.wav\n",
            ),
        )
        .expect("write work");

        let out = root.join("audition_out");
        let manifest = run_explicit(AuditionRequest {
            work,
            out,
            build_report: None,
            steps: vec![0.0],
            cache: None,
            record_verdict: None,
        })
        .expect("run audition");
        let entries = manifest["entries"].as_array().expect("entries");
        let click = entries
            .iter()
            .find(|e| e["label"] == "クリック")
            .expect("click entry");
        // Standard voice median = -23.0, inherited library ref = -33.0 => -10.0 + (-23.0 - -33.0) = 0.0 dB.
        assert_eq!(click["label_gain_db"].as_f64(), Some(0.0));
        assert_eq!(
            click["sources"][0]["audio"]["provisional_mix"]["requested_gain_db"].as_f64(),
            Some(0.0)
        );
        // Unreferenced direct path gain -6.04 is quantized via se_mix_gain to -6.0 dB.
        let unref = entries
            .iter()
            .find(|e| e["label"] == "未参照")
            .expect("unref entry");
        assert_eq!(
            unref["sources"][0]["audio"]["provisional_mix"]["requested_gain_db"].as_f64(),
            Some(-6.0)
        );
    }

    #[test]
    fn audition_half_way_gain_rounding_matches_single_se_mix_gain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let work = root.join("work");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::create_dir_all(work.join("se")).expect("mkdir se");
        fs::create_dir_all(work.join("build").join(STATE_DIR)).expect("mkdir state");

        let wav_path = work.join("se/tap.wav");
        let samples: Vec<i32> = (0..4_800)
            .map(|i| {
                ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                    * 0.1
                    * f64::from(i32::MAX)) as i32
            })
            .collect();
        otohane_audio::media::wave::write_pcm24(&wav_path, &samples, 48_000, 1).expect("write wav");
        fs::write(work.join("script/Tr1.txt"), "[SE: タップ]\n").expect("write script");
        fs::write(
            work.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  タップ:\n",
                "    path: se/tap.wav\n",
                "    gain_db: -0.05\n",
            ),
        )
        .expect("write labels");
        fs::write(
            work.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "output: build\n",
                "script: script/{track}.txt\n",
                "se:\n",
                "  labels: se_labels.yaml\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: recording/Tr1.wav\n",
            ),
        )
        .expect("write work");
        // Common gain = +1.0 dB (-23.0 - (-24.0)).
        fs::write(
            work.join("build").join(STATE_DIR).join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-24.0,"output_lufs":-23.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write gain-reference");

        let out = root.join("audition_out");
        let manifest = run_explicit_with_machine_home(
            AuditionRequest {
                work,
                out,
                build_report: None,
                steps: vec![0.0],
                cache: None,
                record_verdict: None,
            },
            None,
        )
        .expect("run audition");
        let entries = manifest["entries"].as_array().expect("entries");
        let tap = entries
            .iter()
            .find(|e| e["label"] == "タップ")
            .expect("tap entry");
        // word -0.05 + layer 0.0 + common +1.0 = +0.95 -> +1.0 dB (single se_mix_gain round).
        assert_eq!(
            tap["sources"][0]["audio"]["provisional_mix"]["requested_gain_db"].as_f64(),
            Some(1.0)
        );
    }

    #[test]
    fn audition_skips_unrelated_broken_machine_default_library_for_direct_path_only_work() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");

        let machine_home = root.join("machine_home");
        fs::create_dir_all(&machine_home).expect("mkdir machine_home");
        let broken_lib = machine_home.join("broken-library.yaml");
        fs::write(&broken_lib, "schema: invalid\n::not: [valid yaml\n").expect("write broken lib");
        fs::write(
            machine_home.join(otohane_foundation::config::MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = '{}'\n",
                broken_lib.display()
            ),
        )
        .expect("write machine config");

        let work = root.join("work");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::create_dir_all(work.join("se")).expect("mkdir se");
        let wav_path = work.join("se/direct.wav");
        let samples: Vec<i32> = (0..4_800)
            .map(|i| {
                ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                    * 0.1
                    * f64::from(i32::MAX)) as i32
            })
            .collect();
        otohane_audio::media::wave::write_pcm24(&wav_path, &samples, 48_000, 1).expect("write wav");
        fs::write(work.join("script/Tr1.txt"), "[SE: 直接]\n").expect("write script");
        fs::write(
            work.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  直接:\n",
                "    path: se/direct.wav\n",
                "    gain_db: -6.0\n",
            ),
        )
        .expect("write labels");
        fs::write(
            work.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: script/{track}.txt\n",
                "se:\n",
                "  labels: se_labels.yaml\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: recording/Tr1.wav\n",
            ),
        )
        .expect("write work");

        let out = root.join("audition_out");
        let manifest = run_explicit_with_machine_home(
            AuditionRequest {
                work: work.clone(),
                out,
                build_report: None,
                steps: vec![0.0],
                cache: None,
                record_verdict: None,
            },
            Some(&machine_home),
        )
        .expect("direct-path-only work must ignore broken machine default library");
        assert_eq!(manifest["entries"].as_array().expect("entries").len(), 1);

        // Contrast: a work that DOES reference a library asset ID attempts to read the default library and fails on the broken file.
        fs::write(
            work.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  直接:\n",
                "    asset: missing_lib_asset\n",
                "    gain_db: -6.0\n",
            ),
        )
        .expect("write asset labels");
        let err = run_explicit_with_machine_home(
            AuditionRequest {
                work,
                out: root.join("audition_out_err"),
                build_report: None,
                steps: vec![0.0],
                cache: None,
                record_verdict: None,
            },
            Some(&machine_home),
        )
        .expect_err("library-referencing work must consult machine default library");
        assert!(err.kind() == io::ErrorKind::InvalidData, "{err}");
    }
}
