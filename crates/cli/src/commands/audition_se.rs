use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use crate::util::{invalid, sha256_hex};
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

#[derive(Clone, Debug, PartialEq)]
pub(super) struct AuditionCache {
    pub(super) path: PathBuf,
    pub(super) record_verdict: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct AuditionRequest {
    pub(super) work: PathBuf,
    pub(super) out: PathBuf,
    pub(super) build_report: Option<PathBuf>,
    pub(super) steps: Vec<f64>,
    pub(super) cache: Option<AuditionCache>,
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

struct MixErrors {
    symlink: &'static str,
    not_file: &'static str,
    missing: &'static str,
    digest: &'static str,
}

const EXPLICIT_MIX: MixErrors = MixErrors {
    symlink: "指定された --build-report の mix.wav にシンボリックリンクは使えません",
    not_file: "指定された --build-report の隣に有効な mix.wav がありません",
    missing: "指定された --build-report の隣に mix.wav がありません",
    digest: "指定された --build-report の mix.wav が記録された SHA-256 と一致しません",
};

const PUBLISHED_MIX: MixErrors = MixErrors {
    symlink: "公開済みの mix.wav にシンボリックリンクは使えません",
    not_file: "公開済みの mix.wav の形式が不正です",
    missing: "公開済みの mix.wav がありません",
    digest: "公開済みの mix.wav が記録された SHA-256 と一致しません",
};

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
            let pointer = super::state::TrackPaths {
                output,
                project_id: project,
            }
            .latest();
            match fs::symlink_metadata(&pointer) {
                Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                    return Self::from_published_pointer(output, project, &pointer);
                }
                Ok(_) => return Err(invalid("公開状態ファイルの形式が不正です")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }

        let frozen = otohane_io::work::gain_reference_path(output);
        if let Some(data) = otohane_io::work::load_gain_reference(&frozen)? {
            let common_requested = data.output_lufs - data.voice_median_lufs;
            if !common_requested.is_finite() || !(-30.0..=30.0).contains(&common_requested) {
                return Err(invalid(
                    "gain-reference.json の common_gain_db が許容範囲 [-30, 30] 外です",
                ));
            }
            return Ok(Self {
                origin: MixOrigin::FrozenGainReference { path: frozen },
                voice_median_lufs: data.voice_median_lufs,
                common_gain_db: quantize(common_requested).map_err(invalid)?,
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
        let project_id = dir
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("explicit");
        Self::from_verified_build(&canonical, project_id, &EXPLICIT_MIX)
    }

    fn from_published_pointer(output: &Path, project: &str, pointer: &Path) -> io::Result<Self> {
        let publication: state::Published = crate::util::read_json(pointer)?;
        let build = BuildId::parse_hex(&publication.build_id)?;
        let report = output
            .join(project)
            .join(build.to_hex())
            .join("build-report.json");
        Self::from_verified_build(&report, project, &PUBLISHED_MIX)
    }

    fn from_verified_build(
        report: &Path,
        project_id: &str,
        errors: &MixErrors,
    ) -> io::Result<Self> {
        let mix = report.with_file_name("mix.wav");
        match fs::symlink_metadata(&mix) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(invalid(errors.symlink)),
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(invalid(errors.not_file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid(errors.missing));
            }
            Err(error) => return Err(error),
        }
        let build = crate::pass::probe_build(report)?;
        if otohane_io::snapshot::hash_path(&mix)? != build.mix_sha256 {
            return Err(invalid(errors.digest));
        }
        Ok(Self {
            origin: MixOrigin::PublishedBuild {
                project_id: project_id.to_owned(),
                build_id: build.id.to_hex(),
            },
            voice_median_lufs: build.voice_median_lufs,
            common_gain_db: build.common_gain_db,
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

enum UseMaterial<'a> {
    Asset(&'a Layer),
    Pattern { number: usize, layers: &'a [Layer] },
}
impl<'a> UseMaterial<'a> {
    fn layers(&self) -> &'a [Layer] {
        match self {
            Self::Asset(layer) => std::slice::from_ref(*layer),
            Self::Pattern { layers, .. } => layers,
        }
    }
    fn number(&self) -> Option<usize> {
        match self {
            Self::Asset(_) => None,
            Self::Pattern { number, .. } => Some(*number),
        }
    }
}

struct RenderPass<'a> {
    out: &'a Path,
    prefix: &'a str,
    common_gain_db: f64,
    label_gain_db: f64,
    converted_dir: Option<&'a Path>,
    offsets: &'a [f64],
    assets: &'a mut BTreeMap<ContentHash, levels::AssetLevels>,
}

struct Use<'a> {
    role: &'a str,
    material: UseMaterial<'a>,
    binding: &'a Binding,
    cache_key: String,
}

impl<'a> Use<'a> {
    fn new(role: &'a str, binding: &'a Binding, material: UseMaterial<'a>) -> Self {
        fn range(layer: &Layer) -> (ContentHash, u64, u64) {
            (layer.asset.sha256, layer.start, layer.end)
        }
        let key = match &material {
            UseMaterial::Pattern { number, layers } => {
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
            }
            UseMaterial::Asset(layer) => {
                let (sha, start, end) = range(layer);
                json!([sha, start, end, role])
            }
        };
        Self {
            role,
            material,
            binding,
            cache_key: digest(&key),
        }
    }

    fn render(&self, pass: RenderPass<'_>, fit: Value) -> io::Result<Entry<'a>> {
        let mut entry = Entry {
            label: self.role,
            role: self.role,
            pattern_number: self.material.number(),
            label_gain_db: pass.label_gain_db,
            cache_key: self.cache_key.clone(),
            sources: Vec::new(),
            pattern_audio: None,
            steps: Vec::new(),
            warnings: Vec::new(),
            fit,
        };
        let label_mix = mix_gain_db(pass.common_gain_db, pass.label_gain_db, 0.)?;
        match self.material {
            UseMaterial::Asset(layer) => pass.render_asset(layer, &mut entry)?,
            UseMaterial::Pattern { layers, .. } => {
                pass.render_pattern(layers, label_mix, &mut entry)?
            }
        }
        Ok(entry)
    }
}

fn mix_gain_db(common: f64, label: f64, layer: f64) -> io::Result<f64> {
    se_mix_gain(common, label, layer)
        .map(|gain| gain.db())
        .map_err(invalid)
}

impl RenderPass<'_> {
    fn render_layer<'a>(
        &mut self,
        layer: &'a Layer,
        number: Option<usize>,
        entry: &mut Entry<'a>,
    ) -> io::Result<(Vec<f64>, f64)> {
        let at_s = layer.at_s.as_str().trim().parse::<f64>().map_err(invalid)?;
        let gain_db = layer.gain_db.unwrap_or(0.);
        let gain = mix_gain_db(self.common_gain_db, self.label_gain_db, gain_db)?;
        let (samples, warning) =
            wav::read_source(layer, self.assets, entry.role, entry.pattern_number, number)?;
        entry.warnings.extend(warning);
        let name = number.map(|n| format!("{}-layer-{n:02}", self.prefix));
        let audio = wav::write_pair(
            self.out,
            name.as_deref().unwrap_or(self.prefix),
            &samples,
            layer.asset.rate,
            layer.asset.channels,
            gain,
            None,
        )?;
        entry.sources.push(Source {
            layer_number: number,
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
        Ok((samples, gain))
    }
    fn render_asset<'a>(mut self, layer: &'a Layer, entry: &mut Entry<'a>) -> io::Result<()> {
        let (samples, gain) = self.render_layer(layer, None, entry)?;
        entry.steps = wav::write_steps(
            self.out,
            self.prefix,
            &samples,
            layer.asset.rate,
            layer.asset.channels,
            gain,
            self.offsets,
        )?;
        Ok(())
    }
    fn render_pattern<'a>(
        mut self,
        layers: &'a [Layer],
        label_mix: f64,
        entry: &mut Entry<'a>,
    ) -> io::Result<()> {
        let mut pattern = Vec::new();
        let mut mix = Vec::new();
        for (i, layer) in layers.iter().enumerate() {
            let (samples, gain) = self.render_layer(layer, Some(i + 1), entry)?;
            wav::add_layer(
                &mut pattern,
                layer,
                &samples,
                self.converted_dir,
                &mut mix,
                gain - label_mix,
            )?;
        }
        entry.pattern_audio = Some(wav::write_pair(
            self.out,
            self.prefix,
            &pattern,
            wav::PATTERN_RATE,
            2,
            label_mix,
            Some(&mix),
        )?);
        entry.steps = wav::write_steps(
            self.out,
            self.prefix,
            &mix,
            wav::PATTERN_RATE,
            2,
            label_mix,
            self.offsets,
        )?;
        Ok(())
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
    fit: Value,
}

fn label_uses(labels: Option<&Labels>) -> Vec<Use<'_>> {
    let mut uses = Vec::new();
    for (role, binding) in labels.iter().flat_map(|labels| &labels.bindings) {
        match &binding.material {
            Material::Asset(layer) => {
                uses.push(Use::new(role, binding, UseMaterial::Asset(layer)));
            }
            Material::Patterns(patterns) => {
                uses.extend(patterns.iter().enumerate().map(|(index, layers)| {
                    Use::new(
                        role,
                        binding,
                        UseMaterial::Pattern {
                            number: index + 1,
                            layers,
                        },
                    )
                }));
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

fn resolve_audition_libraries(
    explicit_libraries: &[PathBuf],
    labels_path: &Path,
    machine_home: Option<&Path>,
) -> io::Result<Vec<LoadedSeLibrary>> {
    if !explicit_libraries.is_empty() {
        return LoadedSeLibrary::load_all(explicit_libraries);
    }
    let referenced_assets = Labels::referenced_asset_ids_in(labels_path);
    if referenced_assets.is_empty() {
        return Ok(Vec::new());
    }
    match super::se::default_library(machine_home)? {
        Some(path) if LoadedSeLibrary::contains_any_asset_id(&path, &referenced_assets)? => {
            Ok(vec![LoadedSeLibrary::load_for_work(&path)?])
        }
        _ => Ok(Vec::new()),
    }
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
        &request,
    )
}

struct Pack {
    out: PathBuf,
    audio_rel: String,
    audio_dir: PathBuf,
    manifest: PathBuf,
}
impl Pack {
    fn resolve(out_arg: &Path, generation: &str, protected: &[PathBuf]) -> io::Result<Self> {
        let out = destination(out_arg)?;
        let audio_rel = format!("audio-{generation}");
        let audio_dir = out.join(&audio_rel);
        let manifest = out.join(MANIFEST);
        reject_protected(&out, protected)?;
        reject_protected(&manifest, protected)?;
        if protected.iter().any(|input| input.starts_with(&audio_dir)) {
            return Err(invalid(
                "試聴パックの音声ディレクトリが正本と重なっています",
            ));
        }
        if destination(&audio_dir)? != audio_dir || destination(&manifest)? != manifest {
            return Err(invalid("試聴パックの出力先に別の場所への参照があります"));
        }

        Ok(Self {
            out,
            audio_rel,
            audio_dir,
            manifest,
        })
    }
}

fn execute_audition(
    work_id: &str,
    labels: Option<&Labels>,
    reference: MixReference,
    mut protected: Vec<PathBuf>,
    request: &AuditionRequest,
) -> io::Result<Value> {
    let steps = &request.steps;
    let cache_arg = request.cache.as_ref().map(|cache| cache.path.as_path());
    let record_verdict_arg = request
        .cache
        .as_ref()
        .and_then(|cache| cache.record_verdict.as_deref());
    let common_gain_db = reference.common_gain_db;
    let uses = label_uses(labels);
    let paths: BTreeSet<_> = uses
        .iter()
        .flat_map(|usage| usage.material.layers())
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
    let Pack {
        out,
        audio_rel,
        audio_dir,
        manifest,
    } = Pack::resolve(&request.out, &generation, &protected)?;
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

    let session = match (cache_path.as_deref(), verdicts) {
        (Some(path), Some((_, submitted))) => cache::Session::record(path, submitted)?,
        (path, _) => cache::Session::read(path)?,
    };
    let cache = &session.cache;
    fs::create_dir_all(&out)?;
    let staged = tempfile::tempdir_in(&out)?;
    let staged_audio = staged.path().join(&audio_rel);
    fs::create_dir(&staged_audio)?;
    let converted = uses
        .iter()
        .filter(|usage| usage.material.number().is_some())
        .flat_map(|usage| usage.material.layers())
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
            usage
                .render(
                    RenderPass {
                        out: staged.path(),
                        prefix: &prefix,
                        common_gain_db,
                        label_gain_db,
                        converted_dir,
                        offsets: steps,
                        assets: &mut assets,
                    },
                    cache.fit(&usage.cache_key),
                )
                .map_err(|error| {
                    invalid(format!(
                        "SE {:?}, pattern {:?}: {error}",
                        usage.role,
                        usage.material.number()
                    ))
                })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let warnings: Vec<_> = entries.iter().flat_map(|entry| &entry.warnings).collect();
    let encoded = serde_json::to_value(&entries).map_err(invalid)?;
    let result = json!({
        "schema": SCHEMA,
        "work_id": work_id,
        "mix_reference": reference,
        "entries":encoded,
        "warnings": warnings,
    });
    if !uses.is_empty() {
        publish_generation(&audio_dir, &staged_audio)?;
    }
    session.save()?;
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
    use otohane_foundation::config::STATE_DIR;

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

        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-25.0,"output_lufs":-23.04,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write quantizable ref");
        let reference = MixReference::load_explicit(&output, &[], None).expect("load quantized");
        assert_eq!(reference.common_gain_db, 2.0);

        fs::write(
            state_dir.join("gain-reference.json"),
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-60.0,"output_lufs":-20.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .expect("write out-of-range ref");
        assert!(MixReference::load_explicit(&output, &[], None).is_err());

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
    fn audition_scans_level_one_label_named_labels() {
        assert_references("labels: {asset: bell}\ndoor: {asset: oak}");
    }

    #[test]
    fn audition_scans_assets_despite_nonfinite_gain() {
        assert_references("chime: {asset: bell, gain_db: .nan}\ndoor: {asset: oak}");
    }

    fn assert_references(yaml: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("se_labels.yaml");
        fs::write(&path, yaml).unwrap();
        assert_eq!(
            Labels::referenced_asset_ids_in(&path),
            BTreeSet::from(["bell".into(), "oak".into()])
        );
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
        })
        .expect("run audition");
        let entries = manifest["entries"].as_array().expect("entries");
        let click = entries
            .iter()
            .find(|e| e["label"] == "クリック")
            .expect("click entry");
        assert_eq!(click["label_gain_db"].as_f64(), Some(0.0));
        assert_eq!(
            click["sources"][0]["audio"]["provisional_mix"]["requested_gain_db"].as_f64(),
            Some(0.0)
        );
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
            },
            None,
        )
        .expect("run audition");
        let entries = manifest["entries"].as_array().expect("entries");
        let tap = entries
            .iter()
            .find(|e| e["label"] == "タップ")
            .expect("tap entry");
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
            },
            Some(&machine_home),
        )
        .expect("direct-path-only work must ignore broken machine default library");
        assert_eq!(manifest["entries"].as_array().expect("entries").len(), 1);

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
            },
            Some(&machine_home),
        )
        .expect_err("library-referencing work must consult machine default library");
        assert!(err.kind() == io::ErrorKind::InvalidData, "{err}");
    }
}
