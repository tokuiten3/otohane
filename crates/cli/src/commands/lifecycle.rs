use crate::workflow::Status;
use otohane_foundation::config::MACHINE_CONFIG_FILE;
use otohane_perception::{
    setup::{machine_home_candidate, RuntimeSourceOverrides},
    setup_machine::{setup_machine, SetupFailure, SetupMode},
};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct InstallOptions {
    verify: bool,
    machine_home: Option<String>,
    offline: bool,
    sources: RuntimeSourceOverrides,
}

impl InstallOptions {
    fn operation(&self) -> &'static str {
        if self.verify {
            "install-verification"
        } else {
            "install"
        }
    }
}

pub(super) fn default_machine_home() -> io::Result<PathBuf> {
    machine_home_candidate(None)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))
}

#[derive(Debug)]
struct InstallFailure {
    operation: &'static str,
    code: String,
    message: String,
    attempt_id: Option<String>,
}
impl InstallFailure {
    fn new(
        operation: &'static str,
        code: &str,
        message: impl Into<String>,
        attempt_id: Option<String>,
    ) -> Self {
        Self {
            operation,
            code: code.into(),
            message: message.into(),
            attempt_id,
        }
    }
    fn to_text(&self) -> String {
        let reason = if self.message.trim().is_empty() {
            "失敗理由が報告されていません"
        } else {
            &self.message
        };
        let separator = if reason.contains('\n') { "\n" } else { " " };
        format!("実行できませんでした:{separator}{reason}\n\n次にすること\n  上の点を直してから、もう一度実行してください。")
    }
    fn to_json(&self) -> Value {
        let mut payload = json!({
            "status": "not_run",
            "operation":self.operation,
            "completed": [],
            "issues": [{
                "severity": "error",
                "code":self.code,
                "message":self.message,
                "impact": "Required module, runtime, and model readiness was not established."
            }],
            "next_actions": ["resolve the reported cause and rerun install"],
        });
        if let Some(attempt) = &self.attempt_id {
            payload["attempt_id"] = json!(attempt);
        }
        payload
    }
}

fn install_machine(
    options: &InstallOptions,
    mut setup: impl FnMut(SetupMode<'_>, &str) -> Result<Value, SetupFailure>,
) -> Result<Value, InstallFailure> {
    let operation = options.operation();
    let home = match &options.machine_home {
        Some(home) => home.clone(),
        None => default_machine_home()
            .map_err(|error| {
                InstallFailure::new(operation, "unsafe_home", error.to_string(), None)
            })?
            .to_string_lossy()
            .into_owned(),
    };
    let result = if options.verify {
        setup(SetupMode::Verify, &home).map(|verified| {
            (
                verified.clone(),
                verified,
                "module, runtime, and model readiness was verified",
            )
        })
    } else {
        let install = SetupMode::Install {
            offline: options.offline,
            sources: &options.sources,
        };
        setup(install, &home).and_then(|installed| {
            Ok((
                installed,
                setup(SetupMode::Verify, &home)?,
                "module, runtime, and model installation completed and was reverified",
            ))
        })
    };
    match result {
        Ok((mut report, verification, completed)) => {
            report["status"] = json!("complete");
            report["operation"] = json!(operation);
            report["completed"] = json!([completed]);
            report["issues"] = json!([]);
            report["next_actions"] = json!(transcription_setup(Path::new(&home)));
            report["verification"] = verification;
            Ok(report)
        }
        Err(SetupFailure::Refused(error)) => Err(InstallFailure::new(
            operation,
            error.kind.code(),
            error.message,
            None,
        )),
        Err(SetupFailure::Failed { reason, attempt_id }) => Err(InstallFailure::new(
            operation,
            "machine_installation_failed",
            reason,
            Some(attempt_id),
        )),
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

fn success_text(payload: &Value) -> String {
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
    Run(InstallOptions),
}

fn parse_install_args(args: &[String]) -> Result<InstallRequest, InstallFailure> {
    let reject = |message: &str| Err(InstallFailure::new("install", "ValueError", message, None));
    let duplicate = |flag: &str| reject(&format!("duplicate {flag} option"));
    let mut words = super::cli_args::ArgCursor::new(args);
    let mut options = InstallOptions::default();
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
                if options.sources.onnx_dir.is_some() {
                    return duplicate(word);
                }
                let Some(dir) = words.value().filter(|value| !value.is_empty()) else {
                    return reject("--onnx-dir is empty; provide a directory or omit the option");
                };
                options.sources.onnx_dir = Some(dir.into());
            }
            "--ort-lib" => {
                if options.sources.ort_lib.is_some() {
                    return duplicate(word);
                }
                let Some(library) = words.value().filter(|value| !value.is_empty()) else {
                    return reject("--ort-lib is empty; provide a file or omit the option");
                };
                options.sources.ort_lib = Some(library.into());
            }
            _ => return Err(InstallFailure::new("install", "usage_error", HELP, None)),
        }
    }
    if options.verify && (options.sources.onnx_dir.is_some() || options.sources.ort_lib.is_some()) {
        return Err(InstallFailure::new(
            options.operation(),
            "usage_error",
            "--onnx-dir and --ort-lib cannot be combined with --verify",
            None,
        ));
    }
    Ok(InstallRequest::Run(options))
}

pub(super) fn run(args: &[String], json: bool) -> i32 {
    let result = match parse_install_args(args) {
        Ok(InstallRequest::Help) => {
            super::write_stdout(HELP);
            return 0;
        }
        Ok(InstallRequest::Run(options)) => install_machine(&options, |mode, home| {
            setup_machine(mode, Some(Path::new(home)), None).map(|r| r.to_dict())
        }),
        Err(failure) => Err(failure),
    };
    let (status, report) = match result {
        Ok(payload) => (
            Status::Complete,
            if json {
                payload.to_string()
            } else {
                success_text(&payload)
            },
        ),
        Err(failure) => (
            Status::NotRun,
            if json {
                failure.to_json().to_string()
            } else {
                failure.to_text()
            },
        ),
    };
    super::write_stdout(&report);
    status.exit_code()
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
        let calls = RefCell::new(Vec::new());
        let setup = |fail_verify, mode: SetupMode<'_>, home: &str| {
            let install = match mode {
                SetupMode::Verify => None,
                SetupMode::Install { offline, sources } => Some((offline, sources.clone())),
            };
            let verify = install.is_none();
            calls.borrow_mut().push((install, home.to_owned()));
            if verify && fail_verify {
                Err(SetupFailure::Failed {
                    reason: "broken".into(),
                    attempt_id: "id".into(),
                })
            } else {
                Ok(json!({
                    "attempt_id": if verify { "verification" } else { "installation" },
                    "status": "complete",
                    "profiles": []
                }))
            }
        };
        let options = InstallOptions {
            offline: true,
            machine_home: Some("/tmp/home".into()),
            sources: RuntimeSourceOverrides {
                onnx_dir: Some(PathBuf::from("/tmp/onnx")),
                ort_lib: Some(PathBuf::from("/tmp/libort.dylib")),
            },
            ..Default::default()
        };
        let report = install_machine(&options, |mode, home| setup(false, mode, home)).unwrap();
        assert_eq!(report["status"], "complete");
        assert_eq!(report["verification"]["attempt_id"], "verification");
        let text = success_text(&report);
        assert!(
            text.contains("module, runtime, and model installation completed"),
            "{text}"
        );
        assert_eq!(
            *calls.borrow(),
            [
                (
                    Some((
                        true,
                        RuntimeSourceOverrides {
                            onnx_dir: Some(PathBuf::from("/tmp/onnx")),
                            ort_lib: Some(PathBuf::from("/tmp/libort.dylib")),
                        }
                    )),
                    "/tmp/home".into(),
                ),
                (None, "/tmp/home".into())
            ]
        );
        let failure = install_machine(&options, |mode, home| setup(true, mode, home)).unwrap_err();
        let report = failure.to_json();
        assert_eq!(report["issues"][0]["message"], "broken");
        assert_eq!(report["attempt_id"], "id");
        assert_eq!(
            failure.to_text(),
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
        assert_eq!(options.sources.onnx_dir, Some(PathBuf::from("/abs/onnx")));
        assert_eq!(
            options.sources.ort_lib,
            Some(PathBuf::from("/abs/libort.dylib"))
        );

        assert!(matches!(
            parse_install_args(&words(&["--offline", "--help"])),
            Ok(InstallRequest::Help)
        ));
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
                .unwrap_or_else(|| panic!("expected error for {bad:?}"))
                .to_json();
            assert_eq!(payload["status"], "not_run");
            let conflict = message.contains("cannot be combined");
            assert_eq!(
                payload["operation"],
                if conflict {
                    "install-verification"
                } else {
                    "install"
                }
            );
            assert_eq!(
                payload["issues"][0]["code"],
                if conflict || message == HELP {
                    "usage_error"
                } else {
                    "ValueError"
                }
            );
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
        let report = success_text(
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
