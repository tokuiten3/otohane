use super::cli_args::{flag_error, positional_path};
use crate::util::args::{switch, ArgCursor, FlagError};
mod preparation;
use super::{audition_se::run_explicit, config::extract_work_se_info};
use crate::util::{invalid, InvalidResultExt};
use otohane_foundation::config::MachineConfig;
use otohane_io::{
    filesystem::{publish_file, replace_file},
    script::LineKind,
    se::library::{
        check_library, index_directory, resolve_labels, LoadedSeLibrary, ResolvedSeLabelEntry,
        SE_LABELS_SCHEMA_VERSION,
    },
};
use otohane_perception::setup::machine_home_candidate;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) const HELP: &str = "se: se brief WORK [--machine-home DIR] は未割当の確認、se import WAV --label NAME --out DIR は新規下書きの作成。\n  SE庫の生成・検証・台本解決・試聴を行います。\n  otohane se index <DIR> --out <FILE> [--json]\n  otohane se check <LIBRARY> [--json]\n  otohane se resolve <WORK> [--out <FILE>] [--force] [--machine-home DIR] [--json]\n  otohane se audition <WORK> --out <DIR> [--build-report FILE] [--steps DB,...] [--cache FILE] [--record-verdict JSON] [--json]";

fn parse_step_offsets(value: Option<&str>) -> io::Result<Vec<f64>> {
    let mut offsets = Vec::new();
    for part in value.unwrap_or_default().split(',') {
        let offset = part
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|offset| offset.is_finite())
            .ok_or_else(|| invalid("--steps には有限の dB 差をカンマ区切りで指定してください"))?
            + 0.0;
        if offsets.contains(&offset) {
            return Err(invalid(format!(
                "--steps の dB 差が重複しています: {offset}"
            )));
        }
        offsets.push(offset);
    }
    Ok(offsets)
}

#[derive(Clone, Debug, PartialEq)]
enum SeCommand {
    Index {
        dir: PathBuf,
        out: PathBuf,
    },
    Check {
        library: PathBuf,
    },
    Resolve {
        work: PathBuf,
        out: Option<PathBuf>,
        machine_home: Option<PathBuf>,
        force: bool,
    },
    Audition(super::audition_se::AuditionRequest),
}

impl SeCommand {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let sub = cursor.next().ok_or_else(|| invalid(HELP))?;
        if cursor.has_inline_value() {
            return Err(invalid(HELP));
        }

        match sub {
            "index" => {
                let mut dir: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                while let Some(word) = cursor.next() {
                    match word {
                        "--out" => {
                            let value = cursor.single(word, &out).map_err(flag_error)?;
                            out = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(flag_error(FlagError::Unknown(flag)))
                        }
                        positional => {
                            positional_path(&mut dir, positional)?;
                        }
                    }
                }
                let dir = dir.ok_or_else(|| invalid(HELP))?;
                let out = out.ok_or_else(|| invalid("--out が必要です"))?;
                Ok(Self::Index { dir, out })
            }
            "check" => {
                let mut library: Option<PathBuf> = None;
                while let Some(word) = cursor.next() {
                    if word.starts_with('-') {
                        return Err(invalid(format!("未対応の引数 {word}")));
                    }
                    positional_path(&mut library, word)?;
                }
                let library = library.ok_or_else(|| invalid(HELP))?;
                Ok(Self::Check { library })
            }
            "resolve" => {
                let mut work: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                let mut machine_home: Option<PathBuf> = None;
                let mut force = false;
                while let Some(word) = cursor.next() {
                    let bare = !cursor.has_inline_value();
                    match word {
                        "--force" if bare => {
                            switch(word, &mut force).map_err(flag_error)?;
                        }
                        "--out" => {
                            let value = cursor.single(word, &out).map_err(flag_error)?;
                            out = Some(PathBuf::from(value));
                        }
                        "--machine-home" => {
                            let value = cursor.single(word, &machine_home).map_err(flag_error)?;
                            machine_home = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(flag_error(FlagError::Unknown(flag)))
                        }
                        positional => {
                            positional_path(&mut work, positional)?;
                        }
                    }
                }
                let work = work.ok_or_else(|| invalid(HELP))?;
                Ok(Self::Resolve {
                    work,
                    out,
                    machine_home,
                    force,
                })
            }
            "audition" => {
                let mut work: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                let mut build_report: Option<PathBuf> = None;
                let mut steps: Option<Vec<f64>> = None;
                let mut cache: Option<PathBuf> = None;
                let mut record_verdict: Option<PathBuf> = None;

                while let Some(word) = cursor.next() {
                    match word {
                        "--out" => {
                            let value = cursor.single(word, &out).map_err(flag_error)?;
                            out = Some(PathBuf::from(value));
                        }
                        "--build-report" => {
                            let value = cursor.single(word, &build_report).map_err(flag_error)?;
                            build_report = Some(PathBuf::from(value));
                        }
                        "--steps" => {
                            if steps.is_some() {
                                return Err(invalid("引数が重複しています --steps"));
                            }
                            steps = Some(parse_step_offsets(cursor.next())?);
                        }
                        "--cache" => {
                            let value = cursor.single(word, &cache).map_err(flag_error)?;
                            cache = Some(PathBuf::from(value));
                        }
                        "--record-verdict" => {
                            let value = cursor.single(word, &record_verdict).map_err(flag_error)?;
                            record_verdict = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(flag_error(FlagError::Unknown(flag)))
                        }
                        positional => {
                            positional_path(&mut work, positional)?;
                        }
                    }
                }
                let work = work.ok_or_else(|| invalid(HELP))?;
                let out = out.ok_or_else(|| invalid("--out が必要です"))?;
                if record_verdict.is_some() && cache.is_none() {
                    return Err(invalid("--record-verdict には --cache が必要です"));
                }
                Ok(Self::Audition(super::audition_se::AuditionRequest {
                    work,
                    out,
                    build_report,
                    steps: steps.unwrap_or_default(),
                    cache: cache.map(|path| super::audition_se::AuditionCache {
                        path,
                        record_verdict,
                    }),
                }))
            }
            _ => Err(invalid(HELP)),
        }
    }
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    if matches!(args.first().map(String::as_str), Some("brief" | "import")) {
        return preparation::run(args);
    }
    match SeCommand::parse(args)? {
        SeCommand::Index { dir, out } => {
            let report = index_directory(&dir, &out)?;
            serde_json::to_value(&report).or_invalid()
        }
        SeCommand::Check { library } => {
            let report = check_library(&library)?;
            if !report.valid {
                return Err(invalid(format!(
                    "SE library check failed ({} error(s)): {}",
                    report.errors.len(),
                    report.errors.join("; ")
                )));
            }
            serde_json::to_value(&report).or_invalid()
        }
        SeCommand::Resolve {
            work,
            out,
            machine_home,
            force,
        } => run_resolve(&work, out.as_deref(), machine_home.as_deref(), force),
        SeCommand::Audition(request) => run_explicit(request),
    }
}

fn run_resolve(
    work_dir: &Path,
    out: Option<&Path>,
    machine_home: Option<&Path>,
    force: bool,
) -> io::Result<Value> {
    let info = extract_work_se_info(work_dir, false)?;
    let mut extracted = BTreeSet::new();

    for track in &info.tracks {
        let script = info
            .track_script(track)?
            .ok_or_else(|| invalid(format!("track {} is missing script path", track.id)))?;
        for line in &script.lines {
            if let LineKind::Se { label, .. } = &line.kind {
                if !label.trim().is_empty() {
                    extracted.insert(label.clone());
                }
            }
        }
    }

    let library_paths = if info.se_libraries.is_empty() {
        default_library(machine_home)?.into_iter().collect()
    } else {
        info.se_libraries
    };
    let libraries = LoadedSeLibrary::load_all(&library_paths)?;

    let script_labels: Vec<String> = extracted.into_iter().collect();
    let report = resolve_labels(&script_labels, &libraries)?;

    let mut warnings = Vec::new();
    if libraries.is_empty() {
        if !script_labels.is_empty() {
            warnings.push(
                "no SE libraries are loaded; configure se.libraries in otohane.yaml or paths.default_se_library in config.toml for automatic label resolution".to_owned(),
            );
        }
    } else if libraries.iter().all(|lib| lib.sounds.is_empty()) {
        warnings.push(
            "loaded SE libraries have 0 sounds entries; automatic label resolution requires sounds: entries in sounds.yaml / library.yaml (otohane se index only creates assets.yaml)".to_owned(),
        );
    }

    if let Some(path) = out {
        write_resolved_labels_yaml(path, &report.labels, force)?;
    }

    let library_summaries: Vec<Value> = libraries
        .iter()
        .map(|lib| {
            json!({
                "id": lib.manifest.id,
                "path": lib.manifest_path,
            })
        })
        .collect();

    let mut payload = json!({
        "schema": "otohane.se-resolve.v1",
        "work": info.root,
        "libraries": library_summaries,
        "script_labels": script_labels,
        "resolved_count": report.labels.len(),
        "unresolved": report.unresolved,
        "unheard": report.unheard,
        "warnings": warnings,
        "labels": report.labels,
    });
    if let Some(out_path) = out {
        payload["out"] = json!(out_path);
    }
    Ok(payload)
}

pub(super) fn default_library(machine_home: Option<&Path>) -> io::Result<Option<PathBuf>> {
    let home = match machine_home_candidate(machine_home) {
        Ok(home) => home,
        Err(err) => {
            if machine_home.is_some() {
                return Err(invalid(err));
            }
            return Ok(None);
        }
    };
    let Some(machine_cfg) = MachineConfig::load_from_home(&home).or_invalid()? else {
        return Ok(None);
    };
    Ok(machine_cfg.se_library_path(&home).ok().flatten())
}

fn write_resolved_labels_yaml(
    path: &Path,
    labels: &BTreeMap<String, ResolvedSeLabelEntry>,
    force: bool,
) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct ResolvedLabelsDoc<'a> {
        schema: &'static str,
        labels: &'a BTreeMap<String, ResolvedSeLabelEntry>,
    }

    let replace = check_output(path, force)?;
    let doc = ResolvedLabelsDoc {
        schema: SE_LABELS_SCHEMA_VERSION,
        labels,
    };
    publish_labels(path, &doc, replace)
}

fn check_output(path: &Path, force: bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "symlink is not allowed: {}",
                    path.display()
                )));
            }
            if !force {
                return Err(invalid(format!(
                    "output file already exists: {}; write to a new file (e.g. se_labels.resolved.yaml) to review diffs first, or pass --force to overwrite",
                    path.display()
                )));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn publish_labels(path: &Path, doc: &impl serde::Serialize, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let content = otohane_io::yaml::format_yaml(doc)?;
    if replace {
        replace_file(path, parent, |file| file.write_all(content.as_bytes()))
    } else {
        publish_file(path, |file| file.write_all(content.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_se_commands() {
        let idx =
            SeCommand::parse(&words(&["index", "audio", "--out", "lib.yaml"])).expect("se index");
        assert_eq!(
            idx,
            SeCommand::Index {
                dir: PathBuf::from("audio"),
                out: PathBuf::from("lib.yaml"),
            }
        );
        let res = SeCommand::parse(&words(&[
            "resolve",
            "work",
            "--out",
            "se_labels.resolved.yaml",
            "--force",
        ]))
        .expect("se resolve with force");
        assert_eq!(
            res,
            SeCommand::Resolve {
                work: PathBuf::from("work"),
                out: Some(PathBuf::from("se_labels.resolved.yaml")),
                machine_home: None,
                force: true,
            }
        );
        assert!(SeCommand::parse(&words(&["resolve", "work", "--force", "--force"])).is_err());
        assert!(SeCommand::parse(&words(&["resolve", "work", "--force=true"])).is_err());
        let aud = SeCommand::parse(&words(&[
            "audition",
            "work",
            "--out",
            "out",
            "--build-report",
            "rep.json",
            "--steps",
            "-6,0,6",
        ]))
        .expect("se audition");
        assert!(matches!(
            aud,
            SeCommand::Audition(request) if request.build_report.is_some()
        ));
        assert!(SeCommand::parse(&words(&[
            "audition",
            "work",
            "--out",
            "out",
            "--record-verdict",
            "v.json"
        ]))
        .is_err());
    }
    #[test]
    fn step_offsets_accept_signed_finite_values_and_reject_invalid_lists() {
        assert_eq!(
            parse_step_offsets(Some("-6, -0, +6, 12.5")).unwrap(),
            [-6.0, 0.0, 6.0, 12.5]
        );
        for invalid in [
            None,
            Some(""),
            Some("0,"),
            Some("NaN"),
            Some("inf"),
            Some("0,-0"),
        ] {
            assert!(parse_step_offsets(invalid).is_err(), "{invalid:?}");
        }
    }
    use otohane_audio::media::wave::write_pcm24;
    use otohane_foundation::config::MACHINE_CONFIG_FILE;
    use otohane_io::se::Labels;

    use crate::util::args::words;

    fn write_test_wav(path: &Path, frames: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir wav parent");
        }
        let mut samples = vec![0i32; frames * 2];
        for i in 0..frames {
            let v = ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                * 0.1
                * f64::from(i32::MAX)) as i32;
            samples[i * 2] = v;
            samples[i * 2 + 1] = v;
        }
        write_pcm24(path, &samples, 48_000, 2).expect("write wav");
    }

    #[test]
    fn se_index_and_check_validate_library_and_report_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("audio");
        write_test_wav(&audio.join("door/open.wav"), 4_800);
        write_test_wav(&audio.join("rain.wav"), 9_600);

        let lib_yaml = dir.path().join("lib/library.yaml");
        let audio_s = audio.to_string_lossy().into_owned();
        let lib_s = lib_yaml.to_string_lossy().into_owned();

        let indexed = run(&words(&["index", &audio_s, "--out", &lib_s])).expect("se index");
        assert_eq!(indexed["total_assets"], 2);
        assert_eq!(indexed["added"], 2);

        let checked = run(&words(&["check", &lib_s])).expect("se check");
        assert_eq!(checked["valid"], true);
        assert_eq!(checked["asset_count"], 2);

        let assets_path = dir.path().join("lib/assets.yaml");
        let broken = fs::read_to_string(&assets_path)
            .expect("read assets")
            .replace("sha256: ", "sha256: 0");
        fs::write(&assets_path, broken).expect("corrupt sha");
        let err = run(&words(&["check", &lib_s])).expect_err("broken library must fail");
        assert!(err.to_string().contains("SE library check failed"), "{err}");
    }

    #[test]
    fn se_resolve_extracts_labels_writes_roundtrip_yaml_and_supports_machine_default_library() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let lib_dir = root.join("se_lib");
        let wav_path = lib_dir.join("packs/door.wav");
        write_test_wav(&wav_path, 9_600);
        let sha = otohane_io::snapshot::hash_path(&wav_path)
            .expect("hash wav")
            .to_hex();

        let lib_yaml = lib_dir.join("library.yaml");
        fs::write(
            &lib_yaml,
            "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: -34.46\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .expect("write lib");
        fs::write(
            lib_dir.join("assets.yaml"),
            format!("- id: door_01\n  path: packs/door.wav\n  sha256: {sha}\n"),
        )
        .expect("write assets");
        fs::write(
            lib_dir.join("sounds.yaml"),
            "\
- id: s_door
  names: [ドア開け]
  mode: one_shot
  asset: door_01
  range_s: [0.0, 0.1]
  gain_db: -6.0
  object: door
  review_state: heard
- id: s_wind
  names: [風]
  mode: continuous
  asset: door_01
  review_state: unheard
",
        )
        .expect("write sounds");

        let work = root.join("work");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::write(
            work.join("script/Tr1.txt"),
            "トラック1：テスト\n[SE: ドア開け]\nこんにちは。\n[SE: 風、以降]\n[SE: 未登録音]\n[SE: 風、停止]\n",
        )
        .expect("write script");
        fs::write(
            work.join("otohane.yaml"),
            "\
schema: otohane.work.v1
work_id: demo
script: script/{track}.txt
se:
  libraries: [../se_lib/library.yaml]
tracks:
  - id: Tr1
    audio:
      edit: recording/Tr1.wav
",
        )
        .expect("write otohane.yaml");

        let out_labels = work.join("se_labels.yaml");
        let work_s = work.to_string_lossy().into_owned();
        let out_s = out_labels.to_string_lossy().into_owned();

        let report = run(&words(&["resolve", &work_s, "--out", &out_s])).expect("se resolve");
        let brief = run(&words(&["brief", &work_s])).unwrap();
        assert_eq!(brief["cues"].as_array().unwrap().len(), 3);
        assert_eq!(brief["cues"][0]["state"], "library_candidate");
        assert_eq!(brief["cues"][1]["state"], "library_candidate_unheard");
        assert_eq!(report["resolved_count"], 2);
        assert_eq!(report["unresolved"], json!(["未登録音"]));
        assert_eq!(report["unheard"].as_array().expect("unheard").len(), 1);
        assert_eq!(report["unheard"][0]["label"], "風");

        let lib = LoadedSeLibrary::load_for_work(&lib_yaml).expect("load lib");
        let reloaded =
            Labels::load_with_libraries(&out_labels, &work, &[lib]).expect("roundtrip labels");
        assert!(reloaded.bindings.contains_key("ドア開け"));
        assert!(reloaded.bindings.contains_key("風"));
        assert_eq!(
            reloaded.bindings["ドア開け"].gain_reference_lufs,
            Some(-34.46)
        );

        let home = root.join("machine_home");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::write(
            home.join(MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = '{}'\n",
                lib_yaml.display()
            ),
        )
        .expect("write config.toml");

        let work2 = root.join("work2");
        fs::create_dir_all(work2.join("script")).expect("mkdir script2");
        fs::write(work2.join("script/Tr1.txt"), "[SE: ドア開け]\n").expect("write script2");
        fs::write(
            work2.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo2\nscript: script/{track}.txt\ntracks: [Tr1]\n",
        )
        .expect("write yaml2");
        let work2_s = work2.to_string_lossy().into_owned();
        let home_s = home.to_string_lossy().into_owned();
        let fallback = run(&words(&["resolve", &work2_s, "--machine-home", &home_s]))
            .expect("resolve via default_se_library");
        assert_eq!(fallback["resolved_count"], 1);
        assert!(fallback["unresolved"].as_array().expect("empty").is_empty());
    }

    #[test]
    fn se_audition_runs_on_example_work_without_mtime_guessing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("example_work");
        let work_s = work.to_string_lossy().into_owned();
        super::super::init::run(&words(&[&work_s, "--example"])).expect("init example");

        let out = dir.path().join("audition_out");
        let out_s = out.to_string_lossy().into_owned();
        let manifest = run(&words(&[
            "audition", &work_s, "--out", &out_s, "--steps", "-3,0,3",
        ]))
        .expect("se audition");
        assert_eq!(manifest["schema"], "otohane.se-audition.v1");
        assert_eq!(manifest["mix_reference"]["kind"], "standard_voice");
        assert_eq!(manifest["entries"].as_array().expect("entries").len(), 1);
        assert_eq!(manifest["entries"][0]["label"], "クリック");
        assert_eq!(
            manifest["entries"][0]["steps"]
                .as_array()
                .expect("steps")
                .len(),
            3
        );
        assert!(out.join("audition-manifest.json").is_file());

        let cache_key = manifest["entries"][0]["cache_key"]
            .as_str()
            .expect("cache key");
        let verdict_path = dir.path().join("verdict.json");
        let cache_path = dir.path().join("audition-cache.json");
        fs::write(
            &verdict_path,
            json!({
                "schema": "otohane.se-audition-verdicts.v1",
                "verdicts": [{
                    "cache_key": cache_key,
                    "authority": "owner",
                    "verdict": "verified"
                }]
            })
            .to_string(),
        )
        .expect("write verdict");
        let verdict_s = verdict_path.to_string_lossy().into_owned();
        let cache_s = cache_path.to_string_lossy().into_owned();
        let recorded = run(&words(&[
            "audition",
            &work_s,
            "--out",
            &out_s,
            "--steps",
            "-3,0,3",
            "--cache",
            &cache_s,
            "--record-verdict",
            &verdict_s,
        ]))
        .expect("record verdict");
        assert_eq!(recorded["entries"][0]["fit"]["status"], "verified");
        assert!(cache_path.is_file());
    }

    #[test]
    fn se_resolve_roundtrips_yaml_1_2_tricky_scalars_and_help_documents_machine_home() {
        assert!(HELP.contains("[--machine-home DIR]"));
        assert!(HELP.contains("[--force]"));

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let lib_dir = root.join("se_lib");
        let wav_path = lib_dir.join("packs/click.wav");
        write_test_wav(&wav_path, 9_600);
        let sha = otohane_io::snapshot::hash_path(&wav_path)
            .expect("hash wav")
            .to_hex();

        let lib_yaml = lib_dir.join("library.yaml");
        fs::write(
            &lib_yaml,
            "schema: otohane.se-library.v1\nid: studio\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .expect("write lib");
        fs::write(
            lib_dir.join("assets.yaml"),
            format!("- id: \"0x10\"\n  path: packs/click.wav\n  sha256: {sha}\n"),
        )
        .expect("write assets");
        fs::write(
            lib_dir.join("sounds.yaml"),
            concat!(
                "- id: s1\n",
                "  names: [\"0x10\", \"0o10\", \".inf\", \"+.inf\", \"-.inf\", \".nan\"]\n",
                "  mode: one_shot\n",
                "  asset: \"0x10\"\n",
                "  range_s: [0.0, 0.1]\n",
                "  gain_db: -6.0\n",
                "  object: \"0o77\"\n",
                "  review_state: heard\n",
            ),
        )
        .expect("write sounds");

        let work = root.join("work");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::write(
            work.join("script/Tr1.txt"),
            "[SE: 0x10]\n[SE: 0o10]\n[SE: .inf]\n[SE: +.inf]\n[SE: -.inf]\n[SE: .nan]\n",
        )
        .expect("write script");
        fs::write(
            work.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: script/{track}.txt\n",
                "se:\n",
                "  libraries: [../se_lib/library.yaml]\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: recording/Tr1.wav\n",
            ),
        )
        .expect("write otohane.yaml");

        let out_labels = work.join("se_labels.yaml");
        let work_s = work.to_string_lossy().into_owned();
        let out_s = out_labels.to_string_lossy().into_owned();
        let report = run(&words(&["resolve", &work_s, "--out", &out_s])).expect("se resolve");
        assert_eq!(report["resolved_count"], 6);

        let lib = LoadedSeLibrary::load_for_work(&lib_yaml).expect("load lib");
        let reloaded = Labels::load_with_libraries(&out_labels, &work, &[lib])
            .expect("YAML 1.2 scalars must round-trip into Labels");
        for key in ["0x10", "0o10", ".inf", "+.inf", "-.inf", ".nan"] {
            assert!(
                reloaded.bindings.contains_key(key),
                "missing round-tripped key {key:?}"
            );
            assert_eq!(
                reloaded.bindings[key]
                    .physical
                    .get("object")
                    .map(String::as_str),
                Some("0o77")
            );
        }
    }

    #[test]
    #[cfg(unix)]
    #[expect(
        clippy::disallowed_methods,
        reason = "Verify that output checks reject dangling symlinks"
    )]
    fn resolve_refuses_dangling_output_symlinks_even_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.yaml");
        std::os::unix::fs::symlink("missing", &path).unwrap();
        for force in [false, true] {
            assert_eq!(
                check_output(&path, force).unwrap_err().to_string(),
                format!("symlink is not allowed: {}", path.display())
            );
        }
    }

    #[test]
    fn resolve_preserves_output_created_after_check() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.yaml");
        let replace = check_output(&path, false).unwrap();
        fs::write(&path, "concurrent output").unwrap();
        let result = publish_labels(&path, &"replacement", replace);
        assert_eq!(fs::read_to_string(&path).unwrap(), "concurrent output");
        result.unwrap_err();
    }

    #[test]
    fn se_resolve_refuses_overwrite_without_force_and_warns_when_library_has_no_sounds() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");

        let audio = root.join("audio");
        write_test_wav(&audio.join("click.wav"), 4_800);
        let lib_yaml = root.join("se_lib/library.yaml");
        let audio_s = audio.to_string_lossy().into_owned();
        let lib_s = lib_yaml.to_string_lossy().into_owned();
        run(&words(&["index", &audio_s, "--out", &lib_s])).expect("se index");

        let work = root.join("demo");
        let work_s = work.to_string_lossy().into_owned();
        super::super::init::run(&words(&[&work_s, "--example"])).expect("init example");

        let yaml_path = work.join("otohane.yaml");
        let yaml_with_lib = fs::read_to_string(&yaml_path)
            .expect("read otohane.yaml")
            .replace(
                "se:\n  labels: se_labels.yaml\n",
                "se:\n  libraries: [../se_lib/library.yaml]\n  labels: se_labels.yaml\n",
            );
        fs::write(&yaml_path, yaml_with_lib).expect("add se library");

        let existing_labels = work.join("se_labels.yaml");
        let original_content = fs::read_to_string(&existing_labels).expect("read original labels");
        let existing_s = existing_labels.to_string_lossy().into_owned();

        let err = run(&words(&["resolve", &work_s, "--out", &existing_s]))
            .expect_err("existing --out must fail without --force");
        assert!(
            err.to_string().contains("output file already exists"),
            "{err}"
        );
        assert!(err.to_string().contains("--force"), "{err}");
        assert_eq!(
            fs::read_to_string(&existing_labels).expect("reread untouched labels"),
            original_content
        );

        let draft_out = work.join("se_labels.resolved.yaml");
        let draft_s = draft_out.to_string_lossy().into_owned();
        let draft_report =
            run(&words(&["resolve", &work_s, "--out", &draft_s])).expect("resolve draft");
        assert_eq!(draft_report["resolved_count"], 0);
        let warnings = draft_report["warnings"].as_array().expect("warnings array");
        assert_eq!(warnings.len(), 1);
        let warning_text = warnings[0].as_str().expect("warning string");
        assert!(warning_text.contains("sounds"), "{warning_text}");
        assert!(warning_text.contains("assets.yaml"), "{warning_text}");
        assert!(draft_out.is_file());

        let forced = run(&words(&[
            "resolve",
            &work_s,
            "--out",
            &existing_s,
            "--force",
        ]))
        .expect("resolve with --force overwrites");
        assert_eq!(forced["resolved_count"], 0);
        assert_ne!(
            fs::read_to_string(&existing_labels).expect("read overwritten labels"),
            original_content
        );
    }
}
