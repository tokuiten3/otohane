use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
struct LifecycleOptions {
    verify: bool,
    machine_home: Option<String>,
    offline: bool,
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

use otohane_perception::setup_machine::SetupFailure;

fn setup_machine(verify: bool, offline: bool, home: &str) -> Result<Value, SetupFailure> {
    otohane_perception::setup_machine::setup_machine(verify, offline, Some(Path::new(home)), None)
        .map(|r| r.to_dict())
}

fn lock_machine_mutation(home: &Path) -> Result<otohane_persistence::ExclusiveLock, String> {
    otohane_persistence::durable_mkdirs(home, 0o700).map_err(|e| e.to_string())?;
    otohane_perception::setup_machine::require_private_directory(home, "OTOHANE_HOME")
        .map_err(|e| e.message)?;
    otohane_persistence::exclusive_lock(home.join("machine-mutation.lock"), true)
        .map_err(|e| e.to_string())
}

fn install_machine(
    options: &LifecycleOptions,
    mut setup: impl FnMut(bool, bool, &str) -> Result<Value, SetupFailure>,
) -> Value {
    let home = match &options.machine_home {
        Some(home) => home.clone(),
        None => match default_machine_home() {
            Ok(path) => path.to_string_lossy().into_owned(),
            Err(error) => {
                return json!({"status": "not_run", "error": "unsafe_home", "message": error.to_string()});
            }
        },
    };
    let verify = options.verify;
    let offline = options.offline;
    let result = (|| {
        let installed = setup(verify, offline, &home)?;
        let verification = if verify {
            installed.clone()
        } else {
            setup(true, false, &home)?
        };
        Ok::<_, SetupFailure>((installed, verification))
    })();
    let failure = |reason: String, attempt: Option<String>| {
        json!({
            "status": "not_run",
            "operation": "install",
            "completed": [],
            "issues": [{
                "severity": "error",
                "code": "machine_installation_failed",
                "message": reason,
                "impact": "Required module, runtime, and model readiness was not established."
            }],
            "next_actions": ["resolve the reported cause and rerun install"],
            "attempt_id": attempt
        })
    };
    match result {
        Ok((mut installed, verification)) => {
            if let Some(obj) = installed.as_object_mut() {
                let (operation, completed) = if verify {
                    (
                        "install-verification",
                        "module, runtime, and model readiness was verified",
                    )
                } else {
                    (
                        "install",
                        "module, runtime, and model installation completed and was reverified",
                    )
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
        Err(SetupFailure::Other(e)) => {
            json!({"status": "not_run", "error": e.kind, "message": e.message})
        }
        Err(SetupFailure::Usage(e)) => failure(e.reason.clone(), e.attempt_id.clone()),
        Err(SetupFailure::Machine(e)) => failure(e.reason, e.attempt_id),
    }
}

fn transcription_setup(home: &Path) -> Vec<String> {
    transcription_setup_with(
        home,
        std::env::var_os("OTOHANE_PERCEPTION_CONFIG").as_deref(),
    )
}

fn transcription_setup_with(home: &Path, configured_env: Option<&OsStr>) -> Vec<String> {
    let perception_config = home.join("perception.json");
    let configured =
        configured_env.is_some_and(|value| !value.is_empty()) || perception_config.exists();
    if configured {
        return Vec::new();
    }
    vec![format!(
        "クラウド ASR やローカル互換サーバーを使う場合は {} に接続先を登録してください（align や pack asr + --asr-transcript のオフライン運用のみなら不要です）。設定例は docs/setup.md にあります。",
        perception_config.display()
    )]
}

fn install_local(options: &LifecycleOptions) -> Value {
    let _lock = if options.verify {
        None
    } else {
        let home = match &options.machine_home {
            Some(home) => PathBuf::from(home),
            None => match default_machine_home() {
                Ok(path) => path,
                Err(error) => {
                    return json!({"status": "not_run", "error": "unsafe_home", "message": error.to_string()});
                }
            },
        };
        if !home.is_absolute() {
            return json!({"status": "not_run", "error": "unsafe_home", "message": "machine home must be absolute"});
        }
        match lock_machine_mutation(&home) {
            Ok(lock) => Some(lock),
            Err(message) => {
                return json!({"status": "not_run", "error": "machine_installation_failed", "message": message})
            }
        }
    };
    install_machine(options, setup_machine)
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

pub(super) const HELP: &str = r"otohane install [--offline] [--verify] [--machine-home DIR] [--json]
  install: 機器のランタイム・モデル・設定ファイルを準備・検証します。--verify は準備せず検証のみ。
  --offline: ダウンロードなしで準備します。
  --machine-home: 機器設定・ランタイムの置き場 (絶対パス、既定は OTOHANE_HOME、未指定時は ~/.otohane または Windows の %LOCALAPPDATA%\otohane)。
  --json の status、completed、issues、next_actions で結果を確認します。";

pub(super) fn dispatch(args: &[String]) -> Option<i32> {
    let mut words = super::util::ArgCursor::new(args);
    let mut json_output = words.peek() == Some("--json");
    if json_output {
        words.next();
    }
    if words.next()? != "install" {
        return None;
    }
    let mut options = LifecycleOptions::default();
    let payload = loop {
        let Some(word) = words.next() else {
            break match crate::pass::prepare_resources()
                .map_err(|error| ("RuntimeError", error.to_string()))
            {
                Err((kind, message)) => {
                    json!({"status": "not_run", "error": kind, "message": message})
                }
                Ok(()) => install_local(&options),
            };
        };
        let bare = !words.has_inline_value();
        match word {
            "-h" | "--help" if bare => {
                super::write_stdout(HELP);
                return Some(0);
            }
            "--json" if bare => json_output = true,
            "--verify" if bare => options.verify = true,
            "--offline" if bare => options.offline = true,
            "--machine-home" => match words.value() {
                Some(value) => options.machine_home = Some(value.into()),
                None => {
                    break json!({"status": "not_run", "error": "ValueError", "message": "--machine-home is empty; name one or omit the option"})
                }
            },
            _ => break json!({"status": "not_run", "error": "usage_error", "message": HELP}),
        }
    };
    let report = if json_output {
        payload.to_string()
    } else {
        human_report(&payload)
    };
    super::write_stdout(&report);
    Some(exit_code(payload["status"].as_str().unwrap_or("not_run")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn install_reverifies_and_propagates_failure() {
        use otohane_perception::setup_machine::{SetupFailure, SetupMachineError};
        let calls = RefCell::new(Vec::new());
        let setup = |fail_verify, verify, offline, home: &str| {
            calls.borrow_mut().push((verify, offline, home.to_owned()));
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
            ..Default::default()
        };
        let report = install_machine(&options, |v, o, h| setup(false, v, o, h));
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
                (false, true, "/tmp/home".into()),
                (true, false, "/tmp/home".into())
            ]
        );
        let report = install_machine(&options, |v, o, h| setup(true, v, o, h));
        assert_eq!(report["issues"][0]["message"], "broken");
        assert_eq!(report["attempt_id"], "id");
        assert_eq!(
            human_report(&report),
            "実行できませんでした: broken\n\n次にすること\n  上の点を直してから、もう一度実行してください。"
        );
    }

    #[test]
    fn install_asks_for_a_transcription_api_until_one_is_registered() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("secrets")).unwrap();
        let key = home.path().join("secrets/openai.key");
        let perception = home.path().join("perception.json");
        let report = human_report(
            &json!({"status": "complete", "next_actions": [format!("write {}", perception.display())]}),
        );
        assert_eq!(
            report,
            format!(
                "status: complete\n\n次にすること\n  write {}",
                perception.display()
            )
        );
        std::fs::write(&key, "key").unwrap();
        let actions = transcription_setup_with(home.path(), None);
        assert_eq!(actions.len(), 1);
        assert!(actions[0].contains("perception.json"), "{actions:?}");
        assert!(actions[0].contains("docs/setup.md"), "{actions:?}");
        assert!(!transcription_setup_with(home.path(), Some(OsStr::new(""))).is_empty());
        assert!(
            transcription_setup_with(home.path(), Some(OsStr::new("/tmp/perception.json")))
                .is_empty()
        );
        std::fs::write(&perception, "{}").unwrap();
        assert!(transcription_setup_with(home.path(), None).is_empty());
    }
}
