use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use super::util::sha256_hex;
use otohane_foundation::config::STATE_DIR;
use otohane_io::{
    build_artifacts::BuildId,
    se::{self, library::LoadedSeLibrary, Binding, Labels, Layer, Material},
    work::AuditionWork,
};
use otohane_plan::gain_plan::{se_mix_gain, VOCABULARY_REFERENCE_LUFS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{arguments::Arguments, config::extract_work_se_info, invalid, recording, state};

mod cache;
mod levels;
mod wav;

pub(super) use cache::Cache;

const MANIFEST: &str = "audition-manifest.json";
const SCHEMA: &str = "otohane.se-audition.v1";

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

#[derive(Deserialize)]
struct GainReferenceFile {
    voice_median_lufs: f64,
    output_lufs: f64,
}

impl MixReference {
    fn load(work: &AuditionWork) -> io::Result<Self> {
        let mut builds = Vec::new();
        for project in &work.projects {
            let path = work
                .output
                .join(".otohane-v2")
                .join(format!("{project}.json"));
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() => {
                    builds.push((metadata.modified()?, project, path))
                }
                Ok(_) => return Err(invalid("公開状態ファイルの形式が不正です")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        builds.sort_unstable();
        if let Some((_, project, path)) = builds.pop() {
            return Self::from_published_pointer(&work.output, project, &path);
        }
        Ok(Self::standard_voice())
    }

    fn load_explicit(
        output: &Path,
        projects: &[String],
        build_report: Option<&Path>,
    ) -> io::Result<Self> {
        if let Some(report_path) = build_report {
            return Self::from_build_report(report_path);
        }

        for project in projects {
            for state_dir in [STATE_DIR, ".otohane-v2"] {
                let pointer = output.join(state_dir).join(format!("{project}.json"));
                match fs::symlink_metadata(&pointer) {
                    Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                        return Self::from_published_pointer(output, project, &pointer);
                    }
                    Ok(_) => return Err(invalid("公開状態ファイルの形式が不正です")),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }

        let frozen = output.join(STATE_DIR).join("gain-reference.json");
        match fs::symlink_metadata(&frozen) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                let data: GainReferenceFile = state::read_json(&frozen)?;
                if !data.voice_median_lufs.is_finite() || !data.output_lufs.is_finite() {
                    return Err(invalid("gain-reference.json に非有限の音量値があります"));
                }
                return Ok(Self {
                    origin: MixOrigin::FrozenGainReference { path: frozen },
                    voice_median_lufs: data.voice_median_lufs,
                    common_gain_db: data.output_lufs - data.voice_median_lufs,
                });
            }
            Ok(_) => return Err(invalid("gain-reference.json の形式が不正です")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        Ok(Self::standard_voice())
    }

    fn from_build_report(report_path: &Path) -> io::Result<Self> {
        let canonical = fs::canonicalize(report_path)?;
        let dir = canonical
            .parent()
            .ok_or_else(|| invalid("--build-report の親ディレクトリがありません"))?;
        if !dir.join("mix.wav").is_file() {
            return Err(invalid(
                "指定された --build-report の隣に mix.wav がありません",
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
        let publication: state::Published = state::read_json(pointer)?;
        let build = BuildId::parse_hex(&publication.build_id)?;
        let dir = output.join(project).join(build.to_hex());
        if !dir.join("mix.wav").is_file() {
            return Err(invalid("公開済みの mix.wav がありません"));
        }
        let (build, voice_median_lufs, common_gain_db) =
            crate::pass::published_gain(&dir.join("build-report.json"))?;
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
            voice_median_lufs: VOCABULARY_REFERENCE_LUFS,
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
        fn range(layer: &Layer) -> (&str, u64, u64) {
            (&layer.asset.sha256, layer.start, layer.end)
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
        if self.binding.vocabulary_gain_db.is_some() {
            return se_mix_gain(common_gain_db, label_gain_db, layer_gain_db)
                .map(|gain| gain.db())
                .map_err(invalid);
        }
        Ok(label_gain_db + common_gain_db + layer_gain_db)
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
        assets: &mut BTreeMap<String, levels::AssetLevels>,
    ) -> io::Result<Entry<'a>> {
        let mut sources = Vec::new();
        let mut pattern = Vec::new();
        let mut warnings = Vec::new();
        let mut steps = Vec::new();
        let label_mix_db = self.mix_gain_db(common_gain_db, label_gain_db, 0.0)?;
        let mut pattern_mix = (self.binding.vocabulary_gain_db.is_some()
            && self.pattern_number.is_some())
        .then(Vec::new);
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
                asset_sha256: &layer.asset.sha256,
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
    asset_sha256: &'a str,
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
    let (ancestor, resolved) = super::util::canonicalize_existing_ancestor(&path, |path| {
        super::util::if_present(fs::symlink_metadata(path))?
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

pub(super) fn run_explicit(request: AuditionRequest) -> io::Result<Value> {
    let info = extract_work_se_info(&request.work)?;
    if info.is_v1 {
        let mut protected = vec![info.root.clone(), destination(&info.output)?];
        let labels = if let Some(labels_path) = &info.se_labels {
            protected.push(labels_path.clone());
            let lib_paths = super::se::resolve_library_paths(&info.se_libraries, None)?;
            let libraries = lib_paths
                .iter()
                .map(|path| LoadedSeLibrary::load(path))
                .collect::<io::Result<Vec<_>>>()?;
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
        return execute_audition(
            &info.work_id,
            labels.as_ref(),
            reference,
            protected,
            &request.out,
            &request.steps,
            request.cache.as_deref(),
            request.record_verdict.as_deref(),
        );
    }

    let root = fs::canonicalize(&request.work)?;
    let (work, labels, protected) = load_legacy_work(&root)?;
    let reference = MixReference::load_explicit(
        &work.output,
        &work.projects,
        request.build_report.as_deref(),
    )?;
    execute_audition(
        &work.work_id,
        labels.as_ref(),
        reference,
        protected,
        &request.out,
        &request.steps,
        request.cache.as_deref(),
        request.record_verdict.as_deref(),
    )
}

pub(super) fn run(args: Arguments) -> io::Result<Value> {
    let root = fs::canonicalize(&args.work)?;
    let (work, labels, protected) = load_legacy_work(&root)?;
    let reference = MixReference::load(&work)?;
    let out = args
        .out
        .as_deref()
        .ok_or_else(|| invalid("--out が必要です"))?;
    execute_audition(
        &work.work_id,
        labels.as_ref(),
        reference,
        protected,
        out,
        &args.steps,
        args.cache.as_deref(),
        args.record_verdict.as_deref(),
    )
}

fn load_legacy_work(root: &Path) -> io::Result<(AuditionWork, Option<Labels>, Vec<PathBuf>)> {
    let work = AuditionWork::load(root)?;
    let mut protected = vec![root.to_path_buf(), destination(&work.output)?];
    let labels = if let Some(path) = &work.se_labels {
        protected.push(fs::canonicalize(path)?);
        let (catalog, embedded) = recording::audition_catalog()?;
        let assets = match catalog {
            Some(catalog) => {
                let catalog = otohane_io::filesystem::resolve_input(&catalog)?;
                let canonical = fs::canonicalize(&catalog)?;
                let parent = canonical
                    .parent()
                    .ok_or_else(|| invalid("work.se_catalog にはカタログのファイルを指定します"))?;
                protected.push(parent.to_owned());
                se::load_catalog(&catalog, path)?
            }
            None => embedded,
        };
        let labels = Labels::load(path, &assets)?;
        Some(labels)
    } else {
        None
    };
    Ok((work, labels, protected))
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
            if usage.binding.vocabulary_gain_db.is_some() {
                json!([usage.cache_key, gain, "vocabulary"])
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
    state::write_json(&manifest, &result)?;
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
            r#"{"voice_median_lufs":-30.0,"output_lufs":-23.0,"peak_ceiling_dbfs":-1.0}"#,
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
    fn explicit_mix_reference_rejects_missing_mix_next_to_build_report() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = dir.path().join("build-report.json");
        fs::write(&report, "{}").expect("write report");
        let err = MixReference::load_explicit(dir.path(), &[], Some(&report))
            .err()
            .expect("missing mix.wav must fail");
        assert!(err.to_string().contains("mix.wav"), "{err}");
    }
}
