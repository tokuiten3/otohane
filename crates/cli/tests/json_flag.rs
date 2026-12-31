use std::process::Command;

fn run(cwd: &std::path::Path, args: &[&str]) -> (Option<i32>, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_otohane"))
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run otohane");
    (
        output.status.code(),
        String::from_utf8(output.stdout).expect("UTF-8 stdout"),
        String::from_utf8(output.stderr).expect("UTF-8 stderr"),
    )
}

#[test]
fn json_selects_the_report_format_from_any_position() {
    let dir = tempfile::tempdir().unwrap();
    let pretty = run(dir.path(), &["config", "schema"]);
    let compact = run(dir.path(), &["config", "schema", "--json"]);
    assert_eq!((pretty.0, compact.0), (Some(0), Some(0)));
    let value: serde_json::Value = serde_json::from_str(&compact.1).unwrap();
    assert_eq!(compact.1, format!("{value}\n"));
    assert_eq!(pretty.1, format!("{value:#}\n"));
    for args in [
        ["--json", "config", "schema"],
        ["config", "--json", "schema"],
    ] {
        assert_eq!(run(dir.path(), &args), compact);
    }

    let install = run(dir.path(), &["--json", "install", "--unknown"]);
    assert_eq!(install.0, Some(4));
    assert_eq!(
        install,
        run(dir.path(), &["install", "--unknown", "--json"])
    );
    let payload: serde_json::Value = serde_json::from_str(&install.1).unwrap();
    assert_eq!(payload["issues"][0]["code"], "usage_error");
}

#[test]
fn repeated_and_valued_json_flags_are_rejected_for_every_command() {
    let dir = tempfile::tempdir().unwrap();
    for command in ["install", "align", "config", "attest", "build"] {
        let (code, stdout, _) = run(dir.path(), &[command, "--json", "--json"]);
        assert_eq!(code, Some(4));
        let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(report["error"], "引数が重複しています --json");

        let (code, _, stderr) = run(dir.path(), &[command, "--json=true"]);
        assert_eq!(code, Some(4));
        assert_eq!(stderr, "未対応の引数 --json\n");
    }
}

#[test]
fn config_validate_requires_json() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run(dir.path(), &["init", "work", "--example"]).0, Some(0));
    let (code, _, stderr) = run(dir.path(), &["config", "validate", "work"]);
    assert_eq!(code, Some(4));
    assert!(stderr.starts_with("config: "), "{stderr}");
    let validate = ["config", "validate", "work", "--json"];
    assert_eq!(run(dir.path(), &validate).0, Some(0));
}

#[test]
fn asr_pack_tolerates_an_inline_json_word_on_mp4() {
    let dir = tempfile::tempdir().unwrap();
    let pack = ["pack", "asr", "missing", "--track", "Tr1"];
    let usage = run(dir.path(), &[&pack[..], &["--mp4=x"]].concat());
    let accepted = run(dir.path(), &[&pack[..], &["--mp4=--json"]].concat());
    assert!(usage.2.contains("pack asr"), "{}", usage.2);
    assert_eq!(accepted, run(dir.path(), &[&pack[..], &["--mp4"]].concat()));
    assert_ne!(accepted, usage);
}
