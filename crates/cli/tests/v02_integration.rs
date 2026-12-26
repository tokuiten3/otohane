use otohane_audio::media::wave::write_pcm24;
#[cfg(unix)]
use otohane_foundation::config::MACHINE_CONFIG_FILE;
use otohane_foundation::config::{
    params::{resolve_settings, PartialAnalysisParams, PartialEditingParams, PartialQcParams},
    schema::{SE_LABELS_SCHEMA_VERSION, SE_LIBRARY_SCHEMA_VERSION},
    Preset, MACHINE_SCHEMA_VERSION, PROFILE_SCHEMA_VERSION, WORK_SCHEMA_VERSION,
};
use otohane_io::{
    script::{txt::SCRIPT_INSPECT_SCHEMA_VERSION, LineKind, Script},
    se::Labels,
    snapshot::ProfileInput,
    work::{PrepareOptions, Work},
};
use otohane_perception::setup_machine::DOCTOR_SCHEMA_VERSION;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
    decisions::{BindingInput, SourceBinding},
    edit::{
        FindingAcceptance, HeardLineAttribution, SeOverride, TrackDecisions,
        DEFAULT_PEAK_CEILING_DBFS,
    },
    gain_plan::GainOutcome,
    gap_discovery::{self, GapDiscovery, GapOptions, GapReasonKind},
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
        EnvelopeWindow, MethodIdentity, MethodIdentityInput, Observation, ObservationInput,
        ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
    },
    se::{GainDb, SePlacementId},
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, Program, SampleRate, Source},
    timeline::{
        Cal10FadeConfig, ClipRequest, FadeBranch, ItemRequest, RequestedFade, SeamTransition,
        TimelineIr,
    },
};
use otohane_render::gain::{
    measure_track_gain_with_reference_cached, RetainedMeasurementCache, RetainedTrack,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt::Debug,
    fs,
    path::Path,
    process::{Command, Output},
    sync::Arc,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn ensure(cond: bool, message: impl Into<String>) -> TestResult {
    if cond {
        Ok(())
    } else {
        Err(message.into().into())
    }
}

fn ensure_eq<T, U>(left: &T, right: &U, context: &str) -> TestResult
where
    T: PartialEq<U> + Debug,
    U: Debug,
{
    if left == right {
        Ok(())
    } else {
        Err(format!("{context}: left={left:?} != right={right:?}").into())
    }
}

fn ensure_ne<T: PartialEq + Debug>(left: &T, right: &T, context: &str) -> TestResult {
    if left != right {
        Ok(())
    } else {
        Err(format!("{context}: values unexpectedly equal: {left:?}").into())
    }
}

fn run_cli(cwd: Option<&Path>, args: &[&str]) -> TestResult<Output> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_otohane"));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args);
    Ok(cmd.output()?)
}

fn parse_json_stdout(output: &Output) -> TestResult<Value> {
    if !output.status.success() {
        return Err(format!(
            "command failed ({:?}):\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn write_stereo_tone(path: &Path, frames: usize, freq_hz: f64, amplitude: f64) -> TestResult {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut samples = vec![0i32; frames * 2];
    for frame in 0..frames {
        let phase = (frame as f64) * std::f64::consts::TAU * freq_hz / 48_000.0;
        let sample = (phase.sin() * amplitude * f64::from(i32::MAX)).round() as i32;
        samples[frame * 2] = sample;
        samples[frame * 2 + 1] = sample;
    }
    write_pcm24(path, &samples, 48_000, 2)?;
    Ok(())
}

fn write_mono_tone(path: &Path, frames: usize, amp: i32, spike_amp: Option<i32>) -> TestResult {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut samples: Vec<i32> = (0..frames)
        .map(|frame| {
            let phase = (frame as f64) * std::f64::consts::TAU * 440.0 / 48_000.0;
            (phase.sin() * f64::from(amp)).round() as i32
        })
        .collect();
    if let Some(spike) = spike_amp {
        if let Some(slot) = samples.get_mut(100) {
            *slot = spike;
        }
    }
    write_pcm24(path, &samples, 48_000, 1)?;
    Ok(())
}

struct TwoClipFixture {
    source: Clock<Source>,
    voice: TimelineIr,
    known: DisjointSpans<Source>,
    gap: DisjointSpans<Source>,
}

struct GapFixture {
    snapshot: InputSnapshot,
    asr: Observation,
    envelope: Observation,
    audible: DisjointSpans<Source>,
}

#[test]
fn doctor_reports_capabilities_and_config_schema_covers_all_kinds() -> TestResult {
    let dir = tempfile::tempdir()?;
    let base = dir.path().canonicalize()?;
    let empty_home = base.join("empty_home");
    let empty_home_s = empty_home.to_string_lossy().into_owned();

    let empty_out = run_cli(None, &["doctor", "--machine-home", &empty_home_s, "--json"])?;
    let empty_report = parse_json_stdout(&empty_out)?;
    ensure_eq(
        &empty_report["schema"],
        &DOCTOR_SCHEMA_VERSION,
        "doctor schema",
    )?;
    ensure_eq(&empty_report["home"], &empty_home_s, "doctor home")?;
    ensure_eq(&empty_report["ok"], &false, "empty home ok")?;
    ensure_eq(
        &empty_report["capabilities"]["align"]["ready"],
        &false,
        "align ready",
    )?;
    ensure(
        empty_report["capabilities"]["edit"]["checks"].is_array(),
        "edit capability checks must be an array",
    )?;
    ensure(
        empty_report["capabilities"]["render"]["checks"].is_array(),
        "render capability checks must be an array",
    )?;

    let checks = empty_report["checks"]
        .as_array()
        .ok_or("doctor checks must be an array")?;
    for required in [
        "config_toml",
        "onnx_runtime",
        "ffmpeg",
        "ffprobe",
        "soundcraft",
        "asr",
        "default_se_library",
    ] {
        ensure(
            checks.iter().any(|item| item["name"] == required),
            format!("missing check {required} in {empty_report}"),
        )?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let ready_home = base.join("ready_home");
        let temp_dir = base.join("temp");
        let bin = base.join("bin");
        let onnx_dir = base.join("onnx");
        fs::create_dir_all(&bin)?;
        fs::create_dir_all(&onnx_dir)?;
        fs::create_dir_all(ready_home.join("secrets"))?;
        fs::set_permissions(&ready_home, fs::Permissions::from_mode(0o700))?;
        fs::set_permissions(
            ready_home.join("secrets"),
            fs::Permissions::from_mode(0o700),
        )?;

        for tool in ["ffmpeg", "ffprobe", "soundcraft-cli"] {
            let path = bin.join(tool);
            fs::write(&path, "#!/bin/sh\nexit 0\n")?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }

        let se_lib = base.join("library.yaml");
        fs::write(
            &se_lib,
            "schema: otohane.se-library.v1\nid: synthetic\nassets: []\n",
        )?;

        let key_path = ready_home.join("secrets/openai.key");
        fs::write(&key_path, "synthetic-key-placeholder\n")?;
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))?;

        fs::write(
            ready_home.join(MACHINE_CONFIG_FILE),
            format!(
                "schema = \"{MACHINE_SCHEMA_VERSION}\"\n\n[paths]\nffmpeg = \"{}\"\nsoundcraft = \"{}\"\ndefault_se_library = \"{}\"\n\n[asr]\norder = [\"openai\"]\nwhen_unavailable = \"fail\"\n\n[asr.providers.openai]\nprovider = \"openai\"\nmodel = \"gpt-transcribe\"\napi_key_file = \"{}\"\n",
                bin.join("ffmpeg").display(),
                bin.join("soundcraft-cli").display(),
                se_lib.display(),
                key_path.display()
            ),
        )?;

        let model_path = onnx_dir.join("model.onnx");
        fs::write(&model_path, b"synthetic-onnx-model")?;
        let model_sha = otohane_perception::setup::digest(&model_path)?;
        fs::write(
            onnx_dir.join("model-manifest.json"),
            json!({
                "revision": otohane_perception::setup::CTC_MODEL_REVISION,
                "sha256": model_sha,
                "precision": "fp32",
                "output": "logits",
                "stride": 320
            })
            .to_string(),
        )?;
        let ort_path = base.join("libonnxruntime.dylib");
        fs::write(&ort_path, b"synthetic-ort")?;

        let install_out = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .args(["install", "--machine-home"])
            .arg(&ready_home)
            .arg("--json")
            .env("OTOHANE_CTC_ONNX_DIR", &onnx_dir)
            .env("ORT_DYLIB_PATH", &ort_path)
            .env("OTOHANE_TEMP_ROOT", &temp_dir)
            .env("PATH", &bin)
            .env("OTOHANE_FFMPEG", bin.join("ffmpeg"))
            .output()?;
        let _ = parse_json_stdout(&install_out)?;

        let ready_home_s = ready_home.to_string_lossy().into_owned();
        let ready_out = run_cli(None, &["doctor", "--machine-home", &ready_home_s, "--json"])?;
        let ready_report = parse_json_stdout(&ready_out)?;
        ensure_eq(
            &ready_report["ok"],
            &true,
            &format!("ready doctor: {ready_report}"),
        )?;
        ensure_eq(
            &ready_report["capabilities"]["align"]["ready"],
            &true,
            "ready align",
        )?;
        ensure_eq(
            &ready_report["capabilities"]["edit"]["ready"],
            &true,
            "ready edit",
        )?;
        ensure_eq(
            &ready_report["capabilities"]["render"]["ready"],
            &true,
            "ready render",
        )?;
    }

    for (kind, expected_schema) in [
        ("work", WORK_SCHEMA_VERSION),
        ("profile", PROFILE_SCHEMA_VERSION),
        ("machine", MACHINE_SCHEMA_VERSION),
        ("se-library", SE_LIBRARY_SCHEMA_VERSION),
        ("se-labels", SE_LABELS_SCHEMA_VERSION),
    ] {
        let out = run_cli(None, &["config", "schema", "--kind", kind, "--json"])?;
        let schema = parse_json_stdout(&out)?;
        ensure_eq(
            &schema["properties"]["schema"]["const"],
            &expected_schema,
            &format!("schema kind {kind}"),
        )?;
    }

    Ok(())
}

#[test]
fn init_example_presets_provenance_overwrite_refusal_and_decisions_preservation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;

    let cases: [(&str, &str, Value); 3] = [
        ("narration", "editing.fade.quiet_crossfade_ms", json!(80.0)),
        ("dialogue", "editing.fade.cut_in_ms", json!(35.0)),
        (
            "asmr",
            "editing.fade.nondialogue_crossfade_ms",
            json!(200.0),
        ),
    ];

    for (preset, key, expected_value) in &cases {
        let work_dir = root.join(format!("example_{preset}"));
        let work_s = work_dir.to_string_lossy().into_owned();

        let init_out = run_cli(
            None,
            &[
                "init",
                &work_s,
                "--example",
                "--preset",
                preset,
                "--work-id",
                &format!("sample_{preset}"),
                "--json",
            ],
        )?;
        let init_report = parse_json_stdout(&init_out)?;
        ensure_eq(&init_report["preset"], preset, "init preset")?;
        ensure_eq(&init_report["example"], &true, "init example flag")?;
        for rel in [
            "otohane.yaml",
            "script.txt",
            "recording/Tr1.wav",
            "se/click.wav",
            "se_labels.yaml",
        ] {
            ensure(work_dir.join(rel).is_file(), format!("missing {rel}"))?;
        }

        let show_out = run_cli(None, &["config", "show", &work_s, "--json"])?;
        let shown = parse_json_stdout(&show_out)?;
        ensure_eq(&shown["preset"], preset, "config show preset")?;

        let explain_preset_out = run_cli(None, &["config", "explain", &work_s, key, "--json"])?;
        let explain_preset = parse_json_stdout(&explain_preset_out)?;
        ensure_eq(&explain_preset["value"], expected_value, "preset value")?;
        ensure_eq(&explain_preset["origin"]["kind"], &"preset", "origin kind")?;
        ensure_eq(&explain_preset["origin"]["source"], preset, "origin source")?;

        let explain_default_out = run_cli(
            None,
            &[
                "config",
                "explain",
                &work_s,
                "editing.fade.sounding_crossfade_ms",
                "--json",
            ],
        )?;
        let explain_default = parse_json_stdout(&explain_default_out)?;
        ensure_eq(&explain_default["value"], &json!(7.0), "default value")?;
        ensure_eq(
            &explain_default["origin"]["kind"],
            &"default",
            "default origin kind",
        )?;

        let decision_dir = work_dir.join("decisions");
        fs::create_dir_all(&decision_dir)?;
        let decision_file = decision_dir.join("Tr1.json");
        let sentinel = r#"{"schema":"otohane.decisions.v1","accepted_findings":[]}"#;
        fs::write(&decision_file, sentinel)?;
        let original_yaml = fs::read_to_string(work_dir.join("otohane.yaml"))?;

        let overwrite = run_cli(
            None,
            &["init", &work_s, "--example", "--preset", preset, "--json"],
        )?;
        ensure(
            !overwrite.status.success(),
            "init must refuse overwriting existing otohane.yaml",
        )?;
        ensure_eq(
            &fs::read_to_string(work_dir.join("otohane.yaml"))?,
            &original_yaml,
            "existing otohane.yaml preserved",
        )?;
        ensure_eq(
            &fs::read_to_string(&decision_file)?,
            &sentinel,
            "decisions preserved on overwrite refusal",
        )?;
    }

    let profile_path = root.join("studio.profile.toml");
    fs::write(
        &profile_path,
        format!(
            "schema = \"{PROFILE_SCHEMA_VERSION}\"\n\n[editing.voice]\noverlay_gain_db = -6.0\n"
        ),
    )?;
    let layered = root.join("layered_work");
    fs::create_dir_all(&layered)?;
    fs::write(
        layered.join("otohane.yaml"),
        format!(
            "schema: {WORK_SCHEMA_VERSION}\nwork_id: layered\npreset: narration\nextends: ../studio.profile.toml\nqc:\n  cross_track_diff_lu: 4.0\ntracks:\n  - id: Tr1\n    script: script.txt\n    audio:\n      edit: recording/Tr1.wav\n"
        ),
    )?;
    let layered_s = layered.to_string_lossy().into_owned();

    let from_profile = parse_json_stdout(&run_cli(
        None,
        &[
            "config",
            "explain",
            &layered_s,
            "editing.voice.overlay_gain_db",
            "--json",
        ],
    )?)?;
    ensure_eq(&from_profile["value"], &json!(-6.0), "profile value")?;
    ensure_eq(
        &from_profile["origin"]["kind"],
        &"profile",
        "profile origin",
    )?;

    let from_work = parse_json_stdout(&run_cli(
        None,
        &[
            "config",
            "explain",
            &layered_s,
            "qc.cross_track_diff_lu",
            "--json",
        ],
    )?)?;
    ensure_eq(&from_work["value"], &json!(4.0), "work value")?;
    ensure_eq(&from_work["origin"]["kind"], &"work", "work origin")?;

    let preserve_work = root.join("preserve_decisions");
    fs::create_dir_all(preserve_work.join("script"))?;
    fs::create_dir_all(preserve_work.join("recording"))?;
    fs::create_dir_all(preserve_work.join("decisions"))?;
    fs::write(preserve_work.join("script/Tr1.txt"), "こんにちは。\n")?;
    write_stereo_tone(&preserve_work.join("recording/Tr1.wav"), 4_800, 220.0, 0.1)?;
    let decision_sentinel = r#"{"keep":"existing_human_decisions"}"#;
    let preserved_path = preserve_work.join("decisions/Tr1.json");
    fs::write(&preserved_path, decision_sentinel)?;

    let preserve_s = preserve_work.to_string_lossy().into_owned();
    let detect_out = run_cli(
        None,
        &["init", &preserve_s, "--preset", "narration", "--json"],
    )?;
    let detect_report = parse_json_stdout(&detect_out)?;
    ensure_eq(
        &detect_report["example"],
        &false,
        "detect init example flag",
    )?;
    ensure_eq(
        &fs::read_to_string(&preserved_path)?,
        &decision_sentinel,
        "decisions preserved on detect init",
    )?;

    Ok(())
}

#[test]
fn se_library_lifecycle_tamper_rejection_resolve_and_level1_check() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let audio_dir = root.join("se_audio");
    let door_wav = audio_dir.join("door/open.wav");
    let wind_wav = audio_dir.join("wind.wav");
    write_stereo_tone(&door_wav, 9_600, 330.0, 0.12)?;
    write_stereo_tone(&wind_wav, 9_600, 180.0, 0.08)?;
    let original_door_bytes = fs::read(&door_wav)?;

    let lib_dir = root.join("se_lib");
    let lib_yaml = lib_dir.join("library.yaml");
    let audio_s = audio_dir.to_string_lossy().into_owned();
    let lib_s = lib_yaml.to_string_lossy().into_owned();

    let indexed = parse_json_stdout(&run_cli(
        None,
        &["se", "index", &audio_s, "--out", &lib_s, "--json"],
    )?)?;
    ensure_eq(&indexed["total_assets"], &json!(2), "indexed total")?;
    ensure_eq(&indexed["added"], &json!(2), "indexed added")?;

    let checked = parse_json_stdout(&run_cli(None, &["se", "check", &lib_s, "--json"])?)?;
    ensure_eq(&checked["valid"], &true, "se check valid")?;
    ensure_eq(&checked["asset_count"], &json!(2), "se check count")?;

    write_stereo_tone(&door_wav, 9_600, 660.0, 0.25)?;
    let tampered = run_cli(None, &["se", "check", &lib_s, "--json"])?;
    ensure(
        !tampered.status.success(),
        "se check must reject tampered WAV with SHA-256 mismatch",
    )?;

    fs::write(&door_wav, &original_door_bytes)?;
    let restored = parse_json_stdout(&run_cli(None, &["se", "check", &lib_s, "--json"])?)?;
    ensure_eq(&restored["valid"], &true, "restored se check")?;

    let assets_text = fs::read_to_string(lib_dir.join("assets.yaml"))?;
    let mut asset_ids = Vec::new();
    for line in assets_text.lines() {
        if let Some(id) = line.trim().strip_prefix("- id: ") {
            asset_ids.push(id.trim().to_owned());
        }
    }
    let door_id = asset_ids
        .iter()
        .find(|id| id.contains("open"))
        .ok_or("indexed door asset id not found")?
        .clone();
    let wind_id = asset_ids
        .iter()
        .find(|id| id.contains("wind"))
        .ok_or("indexed wind asset id not found")?
        .clone();

    fs::write(
        lib_dir.join("sounds.yaml"),
        format!(
            "- id: s_door\n  names: [ドア開け]\n  mode: one_shot\n  asset: {door_id}\n  range_s: [0.0, 0.1]\n  gain_db: -6.0\n  object: door\n  review_state: heard\n- id: s_wind\n  names: [風]\n  mode: continuous\n  asset: {wind_id}\n  review_state: unheard\n"
        ),
    )?;
    let updated_manifest = format!("{}sounds: sounds.yaml\n", fs::read_to_string(&lib_yaml)?);
    fs::write(&lib_yaml, updated_manifest)?;

    let lib_with_sounds = parse_json_stdout(&run_cli(None, &["se", "check", &lib_s, "--json"])?)?;
    ensure_eq(&lib_with_sounds["valid"], &true, "lib with sounds valid")?;
    ensure_eq(&lib_with_sounds["sound_count"], &json!(2), "sound count")?;
    ensure_eq(
        &lib_with_sounds["unheard_count"],
        &json!(1),
        "unheard count",
    )?;

    let work_dir = root.join("work_resolve");
    fs::create_dir_all(work_dir.join("script"))?;
    fs::write(
        work_dir.join("script/Tr1.txt"),
        "トラック1：解決確認\n[SE: ドア開け]\nこんにちは。\n[SE: 風、以降]\n[SE: 未登録音]\n[SE: 風、停止]\n",
    )?;
    fs::write(
        work_dir.join("otohane.yaml"),
        format!(
            "schema: {WORK_SCHEMA_VERSION}\nwork_id: se_resolve_demo\nscript: script/{{track}}.txt\nse:\n  libraries: [../se_lib/library.yaml]\ntracks:\n  - id: Tr1\n    audio:\n      edit: recording/Tr1.wav\n"
        ),
    )?;
    let resolved_out_path = work_dir.join("se_labels.yaml");
    let work_s = work_dir.to_string_lossy().into_owned();
    let out_s = resolved_out_path.to_string_lossy().into_owned();

    let resolved = parse_json_stdout(&run_cli(
        None,
        &["se", "resolve", &work_s, "--out", &out_s, "--json"],
    )?)?;
    ensure_eq(&resolved["resolved_count"], &json!(2), "resolved count")?;
    ensure_eq(&resolved["unresolved"], &json!(["未登録音"]), "unresolved")?;
    let unheard = resolved["unheard"]
        .as_array()
        .ok_or("unheard must be an array")?;
    ensure_eq(&unheard.len(), &1usize, "unheard len")?;
    ensure_eq(&unheard[0]["label"], &"風", "unheard label")?;

    let level1_dir = root.join("level1_work");
    let level1_s = level1_dir.to_string_lossy().into_owned();
    let _ = parse_json_stdout(&run_cli(
        None,
        &[
            "init",
            &level1_s,
            "--example",
            "--work-id",
            "level1",
            "--json",
        ],
    )?)?;

    let labels = Labels::load_in_work(&level1_dir.join("se_labels.yaml"), &level1_dir, &[])?;
    ensure(
        labels.bindings.contains_key("クリック"),
        "Level 1 direct path binding missing",
    )?;

    let check_out = run_cli(None, &["check", &level1_s, "--json"])?;
    let check_report = parse_json_stdout(&check_out)?;
    ensure_eq(
        &check_report["status"],
        &"complete",
        &format!("level1 check report: {check_report}"),
    )?;

    Ok(())
}

#[test]
fn script_inspect_u2_binaural_u2m_cast_and_stream_anchor_separation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;

    let u2_path = root.join("u2.txt");
    fs::write(
        &u2_path,
        "トラック1：定位確認\n【右・密着・有声音囁き】\nおはようございます。\n[SE: クリック]{id=click-1}\n",
    )?;
    let u2_s = u2_path.to_string_lossy().into_owned();

    let u2_json = parse_json_stdout(&run_cli(None, &["script", "inspect", &u2_s, "--json"])?)?;
    ensure_eq(
        &u2_json["schema"],
        &SCRIPT_INSPECT_SCHEMA_VERSION,
        "inspect schema",
    )?;
    ensure_eq(&u2_json["mode"], &"u2", "u2 mode")?;

    let raw_lines = u2_json["raw_lines"]
        .as_array()
        .ok_or("raw_lines must be an array")?;
    ensure(
        raw_lines
            .iter()
            .any(|line| line["raw"] == "【右・密着・有声音囁き】" && line["kind"] == "binaural"),
        "binaural tag must be classified as binaural",
    )?;
    ensure(
        !raw_lines.iter().any(|line| line["kind"] == "performance"),
        "binaural tag must not be misclassified as performance",
    )?;

    let timeline = u2_json["timeline"]
        .as_array()
        .ok_or("timeline must be an array")?;
    let first_utterance = timeline
        .iter()
        .find(|node| node["kind"] == "utterance")
        .ok_or("missing utterance node")?;
    ensure_eq(&first_utterance["binaural"]["angle"], &json!(90), "angle")?;
    ensure_eq(
        &first_utterance["binaural"]["distance_m"],
        &json!(0.1),
        "distance",
    )?;
    ensure_eq(
        &first_utterance["binaural"]["voice"],
        &"voiced_whisper",
        "voice",
    )?;
    ensure_eq(
        &first_utterance["binaural"]["overlap_ok"],
        &false,
        "overlap_ok",
    )?;

    let loaded_u2 = Script::load(&u2_path)?;
    ensure(
        loaded_u2
            .lines
            .iter()
            .any(|line| matches!(line.kind, LineKind::Binaural { .. })),
        "Script::load must produce LineKind::Binaural",
    )?;
    ensure(
        !loaded_u2
            .lines
            .iter()
            .any(|line| matches!(line.kind, LineKind::Performance(_))),
        "Script::load must not misclassify binaural as Performance",
    )?;

    let u2m_path = root.join("u2m.txt");
    fs::write(
        &u2m_path,
        "トラック1：分離確認\n[SE#wind: 風の音、以降]{id=wind-open}\n葵：【正面・中】おはようございます。\n[SE: 扉]{id=door-1}\n凛：【右・近】おはよう！\n[SE#wind: 停止]{id=wind-close}\n",
    )?;
    let u2m_s = u2m_path.to_string_lossy().into_owned();

    let no_cast = parse_json_stdout(&run_cli(None, &["script", "inspect", &u2m_s, "--json"])?)?;
    ensure_eq(&no_cast["mode"], &"u2", "u2m without cast falls back to u2")?;
    ensure_eq(
        &no_cast["cast"]["solo"]["display_name"],
        &"solo",
        "solo cast",
    )?;
    ensure(no_cast["cast"].get("a").is_none(), "no inferred speaker a")?;
    ensure(no_cast["cast"].get("b").is_none(), "no inferred speaker b")?;

    let cast_json = r#"{"a":{"name":"葵","acting":"落ち着いた声"},"b":{"name":"凛"}}"#;
    let with_cast = parse_json_stdout(&run_cli(
        None,
        &["script", "inspect", &u2m_s, "--cast", cast_json, "--json"],
    )?)?;
    ensure_eq(&with_cast["mode"], &"u2m", "u2m with cast")?;
    ensure_eq(
        &with_cast["cast"]["a"]["display_name"],
        &"葵",
        "cast a name",
    )?;
    ensure_eq(
        &with_cast["cast"]["a"]["acting"],
        &"落ち着いた声",
        "cast a acting",
    )?;
    ensure_eq(
        &with_cast["cast"]["b"]["display_name"],
        &"凛",
        "cast b name",
    )?;

    let u2m_timeline = with_cast["timeline"]
        .as_array()
        .ok_or("u2m timeline must be an array")?;
    let wind_start = &u2m_timeline[0]["se"];
    ensure_eq(&wind_start["stream"], &"wind", "wind start stream")?;
    ensure_eq(&wind_start["anchor_id"], &"wind-open", "wind start anchor")?;
    ensure_eq(&wind_start["action"], &"stream_start", "wind start action")?;

    let door_se = &u2m_timeline[2]["se"];
    ensure(
        door_se.get("stream").is_none(),
        "one-shot SE must have no stream",
    )?;
    ensure_eq(&door_se["anchor_id"], &"door-1", "door anchor")?;
    ensure_eq(&door_se["action"], &"once", "door action")?;

    let wind_stop = &u2m_timeline[4]["se"];
    ensure_eq(&wind_stop["stream"], &"wind", "wind stop stream")?;
    ensure_eq(&wind_stop["anchor_id"], &"wind-close", "wind stop anchor")?;
    ensure_eq(&wind_stop["action"], &"stream_stop", "wind stop action")?;

    let duet_work = root.join("duet_work");
    fs::create_dir_all(&duet_work)?;
    fs::write(
        duet_work.join("otohane.yaml"),
        format!(
            "schema: {WORK_SCHEMA_VERSION}\nwork_id: duet\ncast:\n  a: {{ name: \"葵\", acting: \"落ち着いた声\" }}\n  b: {{ name: \"凛\" }}\ntracks:\n  - id: Tr1\n    script: script.txt\n    audio:\n      edit: recording/Tr1.wav\n"
        ),
    )?;
    let duet_s = duet_work.to_string_lossy().into_owned();

    let with_work = parse_json_stdout(&run_cli(
        None,
        &["script", "inspect", &u2m_s, "--work", &duet_s, "--json"],
    )?)?;
    ensure_eq(&with_work["mode"], &"u2m", "u2m with work")?;
    ensure_eq(&with_work["cast"], &with_cast["cast"], "cast parity")?;
    ensure_eq(
        &with_work["timeline"],
        &with_cast["timeline"],
        "timeline parity",
    )?;

    let both_rejected = run_cli(
        None,
        &[
            "script", "inspect", &u2m_s, "--work", &duet_s, "--cast", cast_json, "--json",
        ],
    )?;
    ensure(
        !both_rejected.status.success(),
        "--work and --cast together must fail",
    )?;

    Ok(())
}

#[test]
fn stage_hashes_do_not_cross_invalidate_across_qc_acceptance_and_se_overrides() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();

    write_mono_tone(&root.join("Tr1.wav"), 48_000, i32::MAX / 16, None)?;
    write_mono_tone(&root.join("se/door.wav"), 4_800, i32::MAX / 32, None)?;
    fs::write(
        root.join("Tr1.txt"),
        "こんにちは。\n[SE: ドア]{id=door-1}\n",
    )?;
    fs::write(
        root.join("se_labels.yaml"),
        format!(
            "schema: {SE_LABELS_SCHEMA_VERSION}\nlabels:\n  ドア: {{ path: se/door.wav, gain_db: -4.0 }}\n"
        ),
    )?;

    let write_yaml = |extra: &str| -> TestResult {
        fs::write(
            root.join("otohane.yaml"),
            format!(
                "schema: {WORK_SCHEMA_VERSION}\nwork_id: hash_demo\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\nse: {{ labels: se_labels.yaml }}\ntracks: [{{ id: Tr1 }}]\n{extra}"
            ),
        )?;
        Ok(())
    };

    write_yaml("")?;
    let base = Work::load(root)?;
    let base_hashes = base.stage_hashes.clone();

    write_yaml("qc:\n  local_voice_diff_lu: 9.0\n")?;
    let qc_changed = Work::load(root)?;
    ensure_eq(
        &qc_changed.stage_hashes.analysis,
        &base_hashes.analysis,
        "qc change keeps analysis",
    )?;
    ensure_eq(
        &qc_changed.stage_hashes.edit,
        &base_hashes.edit,
        "qc change keeps edit",
    )?;
    ensure_eq(
        &qc_changed.stage_hashes.build,
        &base_hashes.build,
        "qc change keeps build",
    )?;
    ensure_ne(
        &qc_changed.stage_hashes.qc,
        &base_hashes.qc,
        "qc change moves qc",
    )?;

    write_yaml("")?;
    fs::create_dir_all(root.join("decisions"))?;
    let decisions_path = root.join("decisions/Tr1.json");
    let mut decisions = TrackDecisions::default();
    decisions.accepted_findings.push(FindingAcceptance {
        finding_id: "voice.seam.0".into(),
        fingerprint: "aa".repeat(32),
        reason: "verified".into(),
    });
    decisions.heard_lines.push(HeardLineAttribution {
        line_id: "pending:1".into(),
        segment_id: "seg-1".into(),
        heard: "こんにちは".into(),
        note: "clear".into(),
    });
    fs::write(&decisions_path, serde_json::to_vec_pretty(&decisions)?)?;

    let with_accepted = Work::load(root)?;
    ensure_eq(
        &with_accepted.stage_hashes,
        &base_hashes,
        "accepted findings keep all hashes",
    )?;

    decisions.se_overrides.insert(
        "door-1".into(),
        SeOverride {
            label: "ドア".into(),
            anchor_id: Some("door-1".into()),
            context_fingerprint: "fp-1".into(),
            gain_db: Some(-3.0),
            pan: None,
        },
    );
    fs::write(&decisions_path, serde_json::to_vec_pretty(&decisions)?)?;

    let with_se_override = Work::load(root)?;
    ensure_eq(
        &with_se_override.stage_hashes.analysis,
        &base_hashes.analysis,
        "se_overrides keeps analysis",
    )?;
    ensure_eq(
        &with_se_override.stage_hashes.edit,
        &base_hashes.edit,
        "se_overrides keeps edit",
    )?;
    ensure_ne(
        &with_se_override.stage_hashes.build,
        &base_hashes.build,
        "se_overrides moves build",
    )?;
    ensure_ne(
        &with_se_override.stage_hashes.qc,
        &base_hashes.qc,
        "se_overrides moves qc",
    )?;

    let profile = ProfileInput::from_work(&with_se_override)?;
    let prepared_before = with_se_override.prepare_track(
        "Tr1",
        PrepareOptions {
            clock_id: 1,
            profile: profile.clone(),
            catalog_path: None,
            catalog: &[],
            sync_profile: None,
        },
    )?;
    let se_line = prepared_before
        .script
        .lines
        .iter()
        .find(|line| matches!(line.kind, LineKind::Se { .. }))
        .ok_or("missing SE line")?;
    let placement_id =
        SePlacementId::new(format!("se:{}:0", se_line.id)).map_err(|err| format!("{err:?}"))?;
    let expected_gain = GainDb::new(-3.0).map_err(|err| format!("{err:?}"))?;
    ensure_eq(
        &prepared_before.se_gain_adjustments.get(&placement_id),
        &Some(&expected_gain),
        "se override applied",
    )?;
    let build_settings_before = prepared_before.build_settings_sha256;

    decisions.accepted_findings.push(FindingAcceptance {
        finding_id: "voice.seam.1".into(),
        fingerprint: "bb".repeat(32),
        reason: "verified-2".into(),
    });
    fs::write(&decisions_path, serde_json::to_vec_pretty(&decisions)?)?;

    let after_second_accept = Work::load(root)?;
    ensure_eq(
        &after_second_accept.stage_hashes,
        &with_se_override.stage_hashes,
        "second acceptance keeps build hash",
    )?;
    let prepared_after = after_second_accept.prepare_track(
        "Tr1",
        PrepareOptions {
            clock_id: 1,
            profile,
            catalog_path: None,
            catalog: &[],
            sync_profile: None,
        },
    )?;
    ensure_eq(
        &prepared_after.build_settings_sha256,
        &build_settings_before,
        "accepted_findings keeps build_settings_sha256",
    )?;

    Ok(())
}

fn preset_fade_config(preset: Preset) -> TestResult<(Cal10FadeConfig, f64)> {
    let (settings, _) = resolve_settings(
        preset,
        None,
        None,
        (
            &PartialAnalysisParams::default(),
            &PartialEditingParams::default(),
            &PartialQcParams::default(),
        ),
        vec!["リテイク".into()],
    )?;
    let fade = &settings.editing.fade;
    Ok((
        Cal10FadeConfig {
            cut_in_ms: fade.cut_in_ms,
            cut_out_ms: fade.cut_out_ms,
            quiet_crossfade_ms: fade.quiet_crossfade_ms,
            nondialogue_crossfade_ms: fade.nondialogue_crossfade_ms,
            sounding_crossfade_ms: fade.sounding_crossfade_ms,
        },
        settings.analysis.long_wait_s,
    ))
}

fn build_synthetic_two_clip_timeline() -> TestResult<TwoClipFixture> {
    let rate = SampleRate::new(48_000).map_err(|err| format!("{err:?}"))?;
    let source = Clock::<Source>::new(1, rate).map_err(|err| format!("{err:?}"))?;
    let program = Clock::<Program>::new(2, rate).map_err(|err| format!("{err:?}"))?;
    let edit = MediaAsset::new(
        MediaId::new("edit").map_err(|err| format!("{err:?}"))?,
        rate,
        60_000,
        Channels::Mono,
    )
    .map_err(|err| format!("{err:?}"))?;
    let bundle = ChannelBundle::new(source, edit, None, None).map_err(|err| format!("{err:?}"))?;
    let span = |(start, end)| {
        SourceRange::from_values(source, start, end).map_err(|err| format!("{err:?}"))
    };
    let known =
        DisjointSpans::new(source, vec![span((0, 60_000))?]).map_err(|err| format!("{err:?}"))?;
    let gap = DisjointSpans::new(source, vec![span((20_000, 30_000))?])
        .map_err(|err| format!("{err:?}"))?;
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle,
            gap.clone(),
            gap.clone(),
            gap.clone(),
        )
        .map_err(|err| format!("{err:?}"))?,
    );
    let left = ItemRequest::Voice(
        ClipRequest::new(
            "left",
            material.clone(),
            span((10_000, 20_000))?,
            GainDb::unity(),
        )
        .map_err(|err| format!("{err:?}"))?,
    );
    let right = ItemRequest::Voice(
        ClipRequest::new("right", material, span((30_000, 40_000))?, GainDb::unity())
            .map_err(|err| format!("{err:?}"))?,
    );
    let voice = TimelineIr::new(program, vec![left, right], vec![], vec![])
        .map_err(|err| format!("{err:?}"))?;
    Ok(TwoClipFixture {
        source,
        voice,
        known,
        gap,
    })
}

fn build_synthetic_gap_inputs() -> TestResult<GapFixture> {
    let rate = SampleRate::new(1_000).map_err(|err| format!("{err:?}"))?;
    let clock = Clock::<Source>::new(1, rate).map_err(|err| format!("{err:?}"))?;
    let frames = 10_000i64;
    let sha = ContentHash::from([1_u8; 32]);
    let raw = BindingInput {
        work_id: "work".into(),
        track_id: "Tr1".into(),
        source_id: "edit".into(),
        sha256: sha.to_hex(),
        clock,
        frame_count: frames,
    };
    let edit = MediaAsset::new(
        MediaId::new("edit").map_err(|err| format!("{err:?}"))?,
        rate,
        frames,
        Channels::Stereo,
    )
    .map_err(|err| format!("{err:?}"))?;
    let audio = vec![
        AudioIdentity::new(AudioRole::Edit, edit.clone(), sha, clock)
            .map_err(|err| format!("{err:?}"))?,
    ];
    let snapshot = InputSnapshot::new(InputSnapshotInput {
        identity: ContentHash::from([3_u8; 32]),
        source: SourceBinding::parse(raw).map_err(|err| format!("{err:?}"))?,
        bundle: ChannelBundle::new(clock, edit, None, None).map_err(|err| format!("{err:?}"))?,
        audio,
        config: ContentHash::from([4_u8; 32]),
        script: ContentHash::from([5_u8; 32]),
        profile: VersionedContent::new(
            "profile".into(),
            "v1".into(),
            ContentHash::from([6_u8; 32]),
        )
        .map_err(|err| format!("{err:?}"))?,
        se_labels: None,
        se_catalog: None,
    })
    .map_err(|err| format!("{err:?}"))?;
    let extent = SourceRange::from_values(clock, 0, frames).map_err(|err| format!("{err:?}"))?;
    let segments = [(0_i64, 1_000_i64), (5_000, 6_000)];
    let audible_ranges = segments
        .iter()
        .map(|&(s, e)| SourceRange::from_values(clock, s, e))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| format!("{err:?}"))?;
    let audible = DisjointSpans::new(clock, audible_ranges).map_err(|err| format!("{err:?}"))?;

    let make_obs =
        |id: &str, value: ObservationValue, params: &[(&str, &str)]| -> TestResult<Observation> {
            let mut parameters = BTreeMap::new();
            for &(k, v) in params {
                parameters.insert(k.to_owned(), v.to_owned());
            }
            let method = MethodIdentity::new(MethodIdentityInput {
                implementation: VersionedContent::new(
                    id.into(),
                    "v1".into(),
                    ContentHash::from([7_u8; 32]),
                )
                .map_err(|err| format!("{err:?}"))?,
                parameters,
                parameters_hash: ContentHash::from([8_u8; 32]),
                models: BTreeMap::new(),
                runtime: VersionedContent::new(
                    "runtime".into(),
                    "v1".into(),
                    ContentHash::from([9_u8; 32]),
                )
                .map_err(|err| format!("{err:?}"))?,
                provider: "synthetic".into(),
            })
            .map_err(|err| format!("{err:?}"))?;
            let obs = Observation::new(
                ObservationInput {
                    id: id.into(),
                    snapshot_id: snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Edit,
                        media_id: Some(snapshot.bundle().edit().id().clone()),
                        range: extent,
                    },
                    method: Some(method),
                    origin: Some(ObservationOrigin::Live),
                    provenance: None,
                    state: ObservationState::Observed(value),
                },
                &snapshot,
            )
            .map_err(|err| format!("{err:?}"))?;
            Ok(obs)
        };

    let asr_segments = segments
        .iter()
        .map(|&(start, end)| {
            Ok(AsrSegment {
                position: AsrPositionEvidence::ProviderVerified,
                range: SourceRange::from_values(clock, start, end)
                    .map_err(|err| format!("{err:?}"))?,
                text: "声".into(),
            })
        })
        .collect::<TestResult<Vec<_>>>()?;
    let asr = make_obs(
        "asr",
        ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            coverage: DisjointSpans::new(clock, vec![extent]).map_err(|err| format!("{err:?}"))?,
            segments: asr_segments,
            unaligned: Vec::new(),
        }),
        &[],
    )?;

    let mut windows = Vec::new();
    let step = 500i64;
    let mut start = 0i64;
    while start < extent.len() {
        let end = (start + step).min(extent.len());
        let range =
            SourceRange::from_values(clock, start, end).map_err(|err| format!("{err:?}"))?;
        let rms = if audible
            .intersects(range)
            .map_err(|err| format!("{err:?}"))?
        {
            0.1
        } else {
            0.0001
        };
        windows.push(EnvelopeWindow {
            range,
            channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
        });
        start = end;
    }
    let step_s = step.to_string();
    let envelope = make_obs(
        "env",
        ObservationValue::Envelope(AcousticEnvelope { windows }),
        &[("window_samples", &step_s), ("hop_samples", &step_s)],
    )?;
    Ok(GapFixture {
        snapshot,
        asr,
        envelope,
        audible,
    })
}

fn full_track_ir(snapshot: &InputSnapshot) -> TestResult<TimelineIr> {
    let bundle = snapshot.bundle().clone();
    let clock = bundle.clock();
    let program = Clock::<Program>::new(9, clock.rate()).map_err(|err| format!("{err:?}"))?;
    let empty = DisjointSpans::empty(clock);
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle.clone(),
            empty.clone(),
            empty.clone(),
            empty,
        )
        .map_err(|err| format!("{err:?}"))?,
    );
    let clip = ClipRequest::new("voice", material, bundle.extent(), GainDb::unity())
        .map_err(|err| format!("{err:?}"))?;
    Ok(
        TimelineIr::new(program, vec![ItemRequest::Voice(clip)], vec![], vec![])
            .map_err(|err| format!("{err:?}"))?,
    )
}

#[test]
fn presets_change_cal10_and_gap_discovery_outputs_and_n1_gain_reference_enforces_peak() -> TestResult
{
    let (default_fade, default_wait) = preset_fade_config(Preset::Default)?;
    let (narration_fade, narration_wait) = preset_fade_config(Preset::Narration)?;
    let (dialogue_fade, dialogue_wait) = preset_fade_config(Preset::Dialogue)?;
    let (asmr_fade, asmr_wait) = preset_fade_config(Preset::Asmr)?;

    let TwoClipFixture {
        source,
        voice,
        known,
        gap,
    } = build_synthetic_two_clip_timeline()?;
    let empty = DisjointSpans::empty(source);

    let default_outside = voice
        .with_cal10_script_joins_and_config(
            &known,
            &gap,
            &empty,
            &[],
            &BTreeSet::new(),
            &default_fade,
        )
        .map_err(|err| format!("{err:?}"))?;
    let asmr_outside = voice
        .with_cal10_script_joins_and_config(&known, &gap, &empty, &[], &BTreeSet::new(), &asmr_fade)
        .map_err(|err| format!("{err:?}"))?;
    ensure_eq(
        &default_outside.seams()[0]
            .choice
            .map(|c| (c.branch, c.requested)),
        &Some((
            FadeBranch::OutsideDialogue,
            RequestedFade::Crossfade { frames: 8_688 },
        )),
        "default outside fade",
    )?;
    ensure_eq(
        &asmr_outside.seams()[0]
            .choice
            .map(|c| (c.branch, c.requested)),
        &Some((
            FadeBranch::OutsideDialogue,
            RequestedFade::Crossfade { frames: 9_600 },
        )),
        "asmr outside fade",
    )?;

    let blocks_outside = DisjointSpans::new(
        source,
        vec![SourceRange::from_values(source, 23_000, 23_100).map_err(|err| format!("{err:?}"))?],
    )
    .map_err(|err| format!("{err:?}"))?;
    let default_quiet = voice
        .with_cal10_script_joins_and_config(
            &known,
            &gap,
            &blocks_outside,
            &[],
            &BTreeSet::new(),
            &default_fade,
        )
        .map_err(|err| format!("{err:?}"))?;
    let narration_quiet = voice
        .with_cal10_script_joins_and_config(
            &known,
            &gap,
            &blocks_outside,
            &[],
            &BTreeSet::new(),
            &narration_fade,
        )
        .map_err(|err| format!("{err:?}"))?;
    ensure_eq(
        &default_quiet.seams()[0]
            .choice
            .map(|c| (c.branch, c.requested)),
        &Some((
            FadeBranch::QuietHandles,
            RequestedFade::Crossfade { frames: 4_608 },
        )),
        "default quiet crossfade",
    )?;
    ensure_eq(
        &narration_quiet.seams()[0]
            .choice
            .map(|c| (c.branch, c.requested)),
        &Some((
            FadeBranch::QuietHandles,
            RequestedFade::Crossfade { frames: 3_840 },
        )),
        "narration quiet crossfade",
    )?;

    let blocked_handle = DisjointSpans::new(
        source,
        vec![SourceRange::from_values(source, 29_999, 30_000).map_err(|err| format!("{err:?}"))?],
    )
    .map_err(|err| format!("{err:?}"))?;
    let default_ramps = voice
        .with_cal10_script_joins_and_config(
            &known,
            &known,
            &blocked_handle,
            &[],
            &BTreeSet::new(),
            &default_fade,
        )
        .map_err(|err| format!("{err:?}"))?;
    let dialogue_ramps = voice
        .with_cal10_script_joins_and_config(
            &known,
            &known,
            &blocked_handle,
            &[],
            &BTreeSet::new(),
            &dialogue_fade,
        )
        .map_err(|err| format!("{err:?}"))?;
    let ramp_lengths = |ir: &TimelineIr| match ir.seams()[0].transition {
        SeamTransition::Ramps {
            left: Some(left),
            right: Some(right),
        } => Some((left.range.len(), right.range.len())),
        _ => None,
    };
    ensure_eq(
        &ramp_lengths(&default_ramps),
        &Some((3_264, 2_304)),
        "default ramps",
    )?;
    ensure_eq(
        &ramp_lengths(&dialogue_ramps),
        &Some((2_400, 1_680)),
        "dialogue ramps",
    )?;

    let GapFixture {
        snapshot: gap_snapshot,
        asr,
        envelope,
        audible,
    } = build_synthetic_gap_inputs()?;
    let gap_empty = DisjointSpans::empty(gap_snapshot.bundle().clock());
    let long_wait_ranges = |discovery: &GapDiscovery| -> Vec<(i64, i64)> {
        discovery
            .reasons
            .iter()
            .flat_map(|reason| &reason.candidates)
            .filter(|candidate| candidate.kind == GapReasonKind::LongWait)
            .filter_map(|candidate| {
                discovery
                    .candidates
                    .iter()
                    .find(|entry| entry.id == candidate.candidate_id)
                    .map(|entry| (entry.start, entry.end))
            })
            .collect()
    };

    let run_gap = |wait_s: f64| -> TestResult<Vec<(i64, i64)>> {
        let discovery = gap_discovery::build(
            &gap_snapshot,
            &asr,
            &envelope,
            &audible,
            &gap_empty,
            GapOptions {
                long_wait_s: Some(wait_s),
                ..Default::default()
            },
        )
        .map_err(|err| format!("{err:?}"))?;
        Ok(long_wait_ranges(&discovery))
    };

    ensure(run_gap(default_wait)?.is_empty(), "default gap empty")?;
    ensure(run_gap(asmr_wait)?.is_empty(), "asmr gap empty")?;
    ensure_eq(
        &run_gap(narration_wait)?,
        &vec![(1_000, 5_000), (6_000, 10_000)],
        "narration long wait",
    )?;
    ensure_eq(
        &run_gap(dialogue_wait)?,
        &vec![(1_000, 5_000), (6_000, 10_000)],
        "dialogue long wait",
    )?;

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write_mono_tone(&root.join("Tr1.wav"), 48_000, i32::MAX / 16, None)?;
    write_mono_tone(&root.join("Tr2.wav"), 48_000, i32::MAX / 20, None)?;
    write_mono_tone(
        &root.join("Tr3.wav"),
        48_000,
        i32::MAX / 32,
        Some((i32::MAX / 4) * 3),
    )?;
    for track in ["Tr1", "Tr2", "Tr3"] {
        fs::write(root.join(format!("{track}.txt")), "あいうえお\n")?;
    }
    fs::write(
        root.join("otohane.yaml"),
        format!(
            "schema: {WORK_SCHEMA_VERSION}\nwork_id: n1_gain_demo\nediting:\n  voice:\n    target_lufs: -23.0\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\ntracks:\n  - id: Tr1\n  - id: Tr2\n  - id: Tr3\n"
        ),
    )?;

    let work = Work::load(root)?;
    let profile = ProfileInput::from_work(&work)?;
    let prep = |name: &str, clock_id: u64| -> TestResult<_> {
        Ok(work.prepare_track(
            name,
            PrepareOptions {
                clock_id,
                profile: profile.clone(),
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
        )?)
    };

    let session = RetainedMeasurementCache::default();
    let tr1 = prep("Tr1", 1)?;
    let ir1 = full_track_ir(&tr1.snapshot)?;
    let first = measure_track_gain_with_reference_cached(
        &work,
        &RetainedTrack {
            snapshot: &tr1.snapshot,
            ir: &ir1,
        },
        -23.0,
        None,
        None,
        &session,
        None,
    )?;
    let frozen = first
        .reference
        .ok_or("first track must freeze GainReference")?;
    ensure_eq(&frozen.output_lufs, &-23.0, "frozen output_lufs")?;
    ensure_eq(
        &frozen.peak_ceiling_dbfs,
        &DEFAULT_PEAK_CEILING_DBFS,
        "frozen peak_ceiling_dbfs",
    )?;

    work.save_gain_reference(&frozen)?;
    let loaded = work
        .load_gain_reference()?
        .ok_or("saved GainReference must reload")?;
    ensure_eq(&loaded, &frozen, "reloaded GainReference")?;

    let tr2 = prep("Tr2", 2)?;
    let ir2 = full_track_ir(&tr2.snapshot)?;
    let second = measure_track_gain_with_reference_cached(
        &work,
        &RetainedTrack {
            snapshot: &tr2.snapshot,
            ir: &ir2,
        },
        -23.0,
        Some(&loaded),
        None,
        &session,
        None,
    )?;
    let GainOutcome::Ready(plan2) = second.outcome else {
        return Err(format!(
            "expected GainOutcome::Ready for Tr2, got {:?}",
            second.outcome
        )
        .into());
    };
    ensure_eq(
        &plan2.median_lufs,
        &loaded.voice_median_lufs,
        "Tr2 median matches frozen reference",
    )?;

    let tr3 = prep("Tr3", 3)?;
    let ir3 = full_track_ir(&tr3.snapshot)?;
    let overflow = measure_track_gain_with_reference_cached(
        &work,
        &RetainedTrack {
            snapshot: &tr3.snapshot,
            ir: &ir3,
        },
        -23.0,
        Some(&loaded),
        None,
        &session,
        None,
    );
    let err = match overflow {
        Ok(outcome) => {
            return Err(format!(
                "expected gain_reference_unreachable for Tr3, got {:?}",
                outcome.outcome
            )
            .into());
        }
        Err(err) => err,
    };
    ensure(
        err.to_string().contains("gain_reference_unreachable"),
        format!("unexpected error for Tr3: {err}"),
    )?;

    Ok(())
}
