use otohane_foundation::config::MACHINE_CONFIG_FILE;
use otohane_perception::setup_machine::{RuntimeSourceOverrides, SetupFailure};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LifecycleOptions {
    verify: bool,
    machine_home: Option<String>,
    offline: bool,
    onnx_dir: Option<PathBuf>,
    ort_lib: Option<PathBuf>,
}

impl LifecycleOptions {
    fn operation(&self) -> &'static str {
        if self.verify {
            "install-verification"
        } else {
            "install"
        }
    }

    fn sources(&self) -> RuntimeSourceOverrides {
        RuntimeSourceOverrides {
            onnx_dir: self.onnx_dir.clone(),
            ort_lib: self.ort_lib.clone(),
        }
    }
}

pub(super) fn default_machine_home() -> io::Result<PathBuf> {
    otohane_perception::setup_machine::machine_home_candidate(None)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))
}

pub fn exit_code(status: &str) -> i32 {
    match status {
        "complete" => 0,
        "incomplete" => 2,
        "waiting_for_user" => 3,
        _ => 4,
    }
}

fn setup_machine(
    verify: bool,
    offline: bool,
    home: &str,
    sources: &RuntimeSourceOverrides,
) -> Result<Value, SetupFailure> {
    otohane_perception::setup_machine::setup_machine(
        verify,
        offline,
        Some(Path::new(home)),
        None,
        sources,
    )
    .map(|r| r.to_dict())
}

fn error_envelope(
    operation: &str,
    code: &str,
    message: impl Into<String>,
    attempt_id: Option<String>,
) -> Value {
    let mut payload = json!({
        "status": "not_run",
        "operation": operation,
        "completed": [],
        "issues": [{
            "severity": "error",
            "code": code,
            "message": message.into(),
            "impact": "Required module, runtime, and model readiness was not established."
        }],
        "next_actions": ["resolve the reported cause and rerun install"],
    });
    if let Some(attempt) = attempt_id {
        payload["attempt_id"] = json!(attempt);
    }
    payload
}

fn install_machine(
    options: &LifecycleOptions,
    mut setup: impl FnMut(bool, bool, &str, &RuntimeSourceOverrides) -> Result<Value, SetupFailure>,
) -> Value {
    let operation = options.operation();
    let home = match &options.machine_home {
        Some(home) => home.clone(),
        None => match default_machine_home() {
            Ok(path) => path.to_string_lossy().into_owned(),
            Err(error) => {
                return error_envelope(operation, "unsafe_home", error.to_string(), None);
            }
        },
    };
    let verify = options.verify;
    let offline = options.offline;
    let sources = options.sources();
    let result = (|| {
        let installed = setup(verify, offline, &home, &sources)?;
        let verification = if verify {
            installed.clone()
        } else {
            setup(true, false, &home, &RuntimeSourceOverrides::default())?
        };
        Ok::<_, SetupFailure>((installed, verification))
    })();
    match result {
        Ok((mut installed, verification)) => {
            if let Some(obj) = installed.as_object_mut() {
                let completed = if verify {
                    "module, runtime, and model readiness was verified"
                } else {
                    "module, runtime, and model installation completed and was reverified"
                };
                obj.extend([
                    ("status".into(), json!("complete")),
                    ("operation".into(), json!(operation)),
                    ("completed".into(), json!([completed])),
                    ("issues".into(), json!([])),
                    (
                        "next_actions".into(),
                        json!(transcription_setup(Path::new(&home))),
                    ),
                    ("verification".into(), verification),
                ]);
            }
            installed
        }
        Err(SetupFailure::Other(e)) => error_envelope(operation, e.kind.code(), e.message, None),
        Err(SetupFailure::Usage(e)) => {
            error_envelope(operation, &e.code, e.reason.clone(), e.attempt_id.clone())
        }
        Err(SetupFailure::Machine(e)) => error_envelope(
            operation,
            "machine_installation_failed",
            e.reason,
            e.attempt_id,
        ),
    }
}

fn transcription_setup(home: &Path) -> Vec<String> {
    let machine_config = home.join(MACHINE_CONFIG_FILE);
    if machine_config.exists() {
        return Vec::new();
    }
    vec![format!(
        "クラウド ASR やローカル互換サーバーを使う場合は {} に接続先を登録してください（align や pack asr + --asr-transcript のオフライン運用のみなら不要です）。設定例は docs/setup.md にあります。",
        machine_config.display()
    )]
}

fn human_report(payload: &Value) -> String {
    fn nonblank_string(value: Option<&Value>) -> Option<&str> {
        value
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
    }
    fn unique_nonblank_issue_messages(issues: Option<&Value>) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        for message in issues
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|issue| nonblank_string(issue.get("message")))
        {
            if !lines.iter().any(|line| line == message) {
                lines.push(message.to_owned());
            }
        }
        lines
    }
    if payload["status"] == "not_run" {
        let reason = nonblank_string(payload.get("message"))
            .map(str::to_owned)
            .or_else(|| {
                let lines = unique_nonblank_issue_messages(payload.get("issues"));
                (!lines.is_empty()).then(|| lines.join("\n"))
            })
            .or_else(|| nonblank_string(payload.get("error")).map(str::to_owned))
            .unwrap_or_else(|| "失敗理由が報告されていません".into());
        let separator = if reason.contains('\n') { "\n" } else { " " };
        return format!(
            "実行できませんでした:{separator}{reason}\n\n次にすること\n  上の点を直してから、もう一度実行してください。"
        );
    }

    let mut report = payload
        .as_object()
        .map(|fields| {
            fields
                .iter()
                .filter(|(key, _)| *key != "next_actions")
                .map(|(key, value)| format!("{key}: {}", report_text(value)))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let actions = payload["next_actions"].as_array().into_iter().flatten();
    for (index, action) in actions.filter_map(Value::as_str).enumerate() {
        report.push_str(if index == 0 {
            "\n\n次にすること\n  "
        } else {
            "\n  "
        });
        report.push_str(action);
    }
    report
}

fn report_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        _ => value.to_string(),
    }
}

pub(super) const HELP: &str = r"otohane install [--offline] [--verify] [--machine-home DIR] [--onnx-dir DIR] [--ort-lib FILE] [--json]
  install: 機器のランタイム・モデル・設定ファイルを準備・検証します。--verify は準備せず検証のみ。
  --offline: ダウンロードなしで準備します。
  --machine-home DIR: 機器設定・ランタイムの置き場 (絶対パス、既定は OTOHANE_HOME、未指定時は ~/.otohane または Windows の %LOCALAPPDATA%\otohane)。
  --onnx-dir DIR: ローカルの Beatrice v4 ONNX モデルディレクトリ（model.onnx と model-manifest.json を含む）を明示指定します。
  --ort-lib FILE: ローカルの ONNX Runtime 共有ライブラリまたはアーカイブを明示指定します。
  --json の status、completed、issues、next_actions で結果を確認します。";

enum InstallRequest {
    Help,
    Run(LifecycleOptions),
}

fn parse_install_args(args: &[String]) -> Result<InstallRequest, Value> {
    let reject = |message: &str| Err(error_envelope("install", "ValueError", message, None));
    let duplicate = |flag: &str| reject(&format!("duplicate {flag} option"));
    let mut words = super::cli_args::ArgCursor::new(args);
    let mut options = LifecycleOptions::default();
    while let Some(word) = words.next() {
        let bare = !words.has_inline_value();
        match word {
            "-h" | "--help" if bare => return Ok(InstallRequest::Help),
            "--verify" if bare => {
                if options.verify {
                    return duplicate(word);
                }
                options.verify = true;
            }
            "--offline" if bare => {
                if options.offline {
                    return duplicate(word);
                }
                options.offline = true;
            }
            "--machine-home" => {
                if options.machine_home.is_some() {
                    return duplicate(word);
                }
                let Some(home) = words.value().filter(|value| !value.is_empty()) else {
                    return reject("--machine-home is empty; name one or omit the option");
                };
                options.machine_home = Some(home.into());
            }
            "--onnx-dir" => {
                if options.onnx_dir.is_some() {
                    return duplicate(word);
                }
                let Some(dir) = words.value().filter(|value| !value.is_empty()) else {
                    return reject("--onnx-dir is empty; provide a directory or omit the option");
                };
                options.onnx_dir = Some(dir.into());
            }
            "--ort-lib" => {
                if options.ort_lib.is_some() {
                    return duplicate(word);
                }
                let Some(library) = words.value().filter(|value| !value.is_empty()) else {
                    return reject("--ort-lib is empty; provide a file or omit the option");
                };
                options.ort_lib = Some(library.into());
            }
            _ => return Err(error_envelope("install", "usage_error", HELP, None)),
        }
    }
    if options.verify && (options.onnx_dir.is_some() || options.ort_lib.is_some()) {
        return Err(error_envelope(
            options.operation(),
            "usage_error",
            "--onnx-dir and --ort-lib cannot be combined with --verify",
            None,
        ));
    }
    Ok(InstallRequest::Run(options))
}

pub(super) fn run(args: &[String], json: bool) -> i32 {
    let payload = match parse_install_args(args) {
        Ok(InstallRequest::Help) => {
            super::write_stdout(HELP);
            return 0;
        }
        Ok(InstallRequest::Run(options)) => match crate::pass::prepare_resources() {
            Ok(()) => install_machine(&options, setup_machine),
            Err(error) => {
                error_envelope(options.operation(), "RuntimeError", error.to_string(), None)
            }
        },
        Err(payload) => payload,
    };
    let report = if json {
        payload.to_string()
    } else {
        human_report(&payload)
    };
    super::write_stdout(&report);
    exit_code(payload["status"].as_str().unwrap_or("not_run"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn install_reverifies_and_propagates_failure_with_explicit_sources() {
        use otohane_perception::setup_machine::{SetupFailure, SetupMachineError};
        let calls = RefCell::new(Vec::new());
        let setup = |fail_verify, verify, offline, home: &str, sources: &RuntimeSourceOverrides| {
            calls
                .borrow_mut()
                .push((verify, offline, home.to_owned(), sources.clone()));
            if verify && fail_verify {
                Err(SetupFailure::Machine(Box::new(SetupMachineError::new(
                    "failure",
                    "broken",
                    Some("id".into()),
                    None,
                ))))
            } else {
                Ok(json!({
                    "attempt_id": if verify { "verification" } else { "installation" },
                    "status": "complete",
                    "profiles": []
                }))
            }
        };
        let options = LifecycleOptions {
            offline: true,
            machine_home: Some("/tmp/home".into()),
            onnx_dir: Some(PathBuf::from("/tmp/onnx")),
            ort_lib: Some(PathBuf::from("/tmp/libort.dylib")),
            ..Default::default()
        };
        let report = install_machine(&options, |v, o, h, s| setup(false, v, o, h, s));
        assert_eq!(report["status"], "complete");
        assert_eq!(report["verification"]["attempt_id"], "verification");
        let text = human_report(&report);
        assert!(
            text.contains("module, runtime, and model installation completed"),
            "{text}"
        );
        assert_eq!(
            *calls.borrow(),
            [
                (
                    false,
                    true,
                    "/tmp/home".into(),
                    RuntimeSourceOverrides {
                        onnx_dir: Some(PathBuf::from("/tmp/onnx")),
                        ort_lib: Some(PathBuf::from("/tmp/libort.dylib")),
                    }
                ),
                (
                    true,
                    false,
                    "/tmp/home".into(),
                    RuntimeSourceOverrides::default()
                )
            ]
        );
        let report = install_machine(&options, |v, o, h, s| setup(true, v, o, h, s));
        assert_eq!(report["issues"][0]["message"], "broken");
        assert_eq!(report["attempt_id"], "id");
        assert_eq!(
            human_report(&report),
            "実行できませんでした: broken\n\n次にすること\n  上の点を直してから、もう一度実行してください。"
        );
    }

    #[test]
    fn install_parses_onnx_dir_and_ort_lib_flags() {
        let parsed = parse_install_args(&words(&[
            "--offline",
            "--machine-home",
            "/abs/home",
            "--onnx-dir",
            "/abs/onnx",
            "--ort-lib=/abs/libort.dylib",
        ]));
        let Ok(InstallRequest::Run(options)) = parsed else {
            panic!("expected install options");
        };
        assert!(options.offline);
        assert_eq!(options.machine_home.as_deref(), Some("/abs/home"));
        assert_eq!(options.onnx_dir, Some(PathBuf::from("/abs/onnx")));
        assert_eq!(options.ort_lib, Some(PathBuf::from("/abs/libort.dylib")));

        for (bad, message) in [
            (
                &["--machine-home="][..],
                "--machine-home is empty; name one or omit the option",
            ),
            (
                &["--onnx-dir="],
                "--onnx-dir is empty; provide a directory or omit the option",
            ),
            (
                &["--ort-lib="],
                "--ort-lib is empty; provide a file or omit the option",
            ),
            (
                &["--onnx-dir", "a", "--onnx-dir", "b"],
                "duplicate --onnx-dir option",
            ),
            (
                &["--ort-lib", "a", "--ort-lib", "b"],
                "duplicate --ort-lib option",
            ),
            (&["--verify", "--verify"], "duplicate --verify option"),
            (&["--offline", "--offline"], "duplicate --offline option"),
            (
                &["--verify", "--onnx-dir", "/abs/onnx"],
                "--onnx-dir and --ort-lib cannot be combined with --verify",
            ),
            (
                &["--verify", "--ort-lib", "/abs/libort.dylib"],
                "--onnx-dir and --ort-lib cannot be combined with --verify",
            ),
            (&["--unknown"], HELP),
        ] {
            let payload = parse_install_args(&words(bad))
                .err()
                .unwrap_or_else(|| panic!("expected error for {bad:?}"));
            assert_eq!(payload["status"], "not_run");
            assert!(payload["operation"].is_string());
            assert!(payload["completed"].is_array());
            assert_eq!(payload["issues"][0]["message"], message);
            assert!(payload["next_actions"].is_array());
        }
        assert!(HELP.contains("--onnx-dir"));
        assert!(HELP.contains("--ort-lib"));
    }

    #[test]
    fn install_asks_for_a_transcription_api_until_one_is_registered() {
        let home = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(home.path().join("secrets")).expect("mkdir secrets");
        let key = home.path().join("secrets/openai.key");
        let machine_config = home.path().join(MACHINE_CONFIG_FILE);
        let report = human_report(
            &json!({"status": "complete", "next_actions": [format!("write {}", machine_config.display())]}),
        );
        assert_eq!(
            report,
            format!(
                "status: complete\n\n次にすること\n  write {}",
                machine_config.display()
            )
        );
        std::fs::write(&key, "key").expect("write key");
        let actions = transcription_setup(home.path());
        assert_eq!(actions.len(), 1);
        assert!(actions[0].contains(MACHINE_CONFIG_FILE), "{actions:?}");
        assert!(actions[0].contains("docs/setup.md"), "{actions:?}");
        std::fs::write(&machine_config, "schema = \"otohane.machine.v1\"\n")
            .expect("write config.toml");
        assert!(transcription_setup(home.path()).is_empty());
    }
}
