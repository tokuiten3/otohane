use otohane_foundation::config::{
    AsrProviderEntry, AsrProviderKind, PROFILE_SCHEMA_VERSION, WORK_SCHEMA_VERSION,
};
use std::{fs, process::Command};

#[test]
fn agent_configuration_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_otohane"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };

    let schema = run(&["config", "schema", "--json"]);
    assert!(schema.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert_eq!(schema["properties"]["schema"]["const"], WORK_SCHEMA_VERSION);

    let profile_schema = run(&["config", "schema", "--kind", "profile", "--json"]);
    assert!(profile_schema.status.success());
    let profile_schema: serde_json::Value = serde_json::from_slice(&profile_schema.stdout).unwrap();
    assert_eq!(
        profile_schema["properties"]["schema"]["const"],
        PROFILE_SCHEMA_VERSION
    );

    assert!(!run(&["config", "init", "--preset", "narration"])
        .status
        .success());
    assert!(!run(&["config", "project-profile", "."]).status.success());

    let validate = ["config", "validate", ".", "--json"];
    assert!(!run(&validate).status.success());

    fs::write(
        dir.path().join("studio.profile.toml"),
        "schema = \"otohane.profile.v1\"\n\n[analysis]\nasr_prompt = \"Synthetic prompt\"\n\n[editing.fade]\ncut_in_ms = 60.0\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: demo\npreset: narration\nextends: studio.profile.toml\nscript: script.txt\noutput: edit\naudio: {edit: voice.wav}\ntracks: [Tr1]\n",
    )
    .unwrap();

    let output = run(&validate);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["schema"], WORK_SCHEMA_VERSION);
    assert_eq!(value["effective"]["editing"]["fade"]["cut_in_ms"], 60.0);
    assert_eq!(
        value["effective"]["editing"]["fade"]["quiet_crossfade_ms"],
        80.0
    );
    assert_eq!(
        value["effective"]["analysis"]["asr_prompt"],
        "Synthetic prompt"
    );
    let hash = value["config_sha256"].as_str().unwrap();
    assert!(
        run(&["config", "validate", ".", "--json", "--expect-hash", hash])
            .status
            .success()
    );

    let profile = otohane_io::work::profile::load_project(dir.path()).unwrap();
    let client = otohane_perception::cloud_asr::Client::new(
        &AsrProviderEntry {
            provider: AsrProviderKind::Gemini,
            model: "gemini-4-carbon".into(),
            api_key_file: None,
            base_url: None,
            thinking_level: None,
        },
        Some(dir.path().join("key.txt")),
        profile.settings.asr_prompt.as_deref(),
    )
    .unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        client.descriptor()["prompt_sha256"],
        format!("{:x}", Sha256::digest(b"Synthetic prompt"))
    );

    let explain = run(&["config", "explain", ".", "editing.fade.cut_in_ms", "--json"]);
    assert!(explain.status.success());
    let explain: serde_json::Value = serde_json::from_slice(&explain.stdout).unwrap();
    assert_eq!(explain["origin"]["kind"], "profile");

    fs::write(
        dir.path().join("studio.profile.toml"),
        "schema = \"otohane.profile.v1\"\n\n[analysis.nonverbal]\npatterns = ['(']\n",
    )
    .unwrap();
    assert!(!run(&validate).status.success());
}
