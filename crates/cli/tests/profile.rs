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
    assert_eq!(
        schema["properties"]["editing"]["properties"]["head_margin_seconds"]["x-unit"],
        "s"
    );
    let init = ["config", "init", "--preset", "podcast"];
    assert!(run(&init).status.success());
    assert!(!run(&init).status.success());
    #[cfg(unix)]
    {
        let link_dir = tempfile::tempdir().unwrap();
        let target = link_dir.path().join("target.toml");
        #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
        std::os::unix::fs::symlink(&target, link_dir.path().join("otohane.profile.toml")).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .current_dir(link_dir.path())
            .args(init)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!target.exists());
    }
    let validate = ["config", "validate", ".", "--json"];
    assert!(!run(&validate).status.success());
    fs::write(dir.path().join("otohane.yaml"), "work_id: demo\nscript: script.txt\noutput: edit\naudio: {edit: voice.wav}\ntracks: [Tr1]\n").unwrap();
    let output = run(&validate);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["effective"]["editing"]["head_margin_seconds"], 0.35);
    assert_eq!(
        value["provenance"]["editing.head_margin_seconds"]["source"],
        "preset"
    );
    assert_eq!(value["provenance"]["extends"]["source"], "profile");
    let hash = value["config_sha256"].as_str().unwrap();
    assert!(
        run(&["config", "validate", ".", "--json", "--expect-hash", hash])
            .status
            .success()
    );
    let yaml = dir.path().join("otohane.yaml");
    let work = fs::read_to_string(&yaml).unwrap();
    fs::write(&yaml, format!("{work}editing_profile: editing.json\n")).unwrap();
    fs::write(
        dir.path().join("editing.json"),
        r#"{"values":{"head_margin_seconds":0.5}}"#,
    )
    .unwrap();
    let custom: serde_json::Value = serde_json::from_slice(&run(&validate).stdout).unwrap();
    assert_eq!(custom["effective"]["editing"]["head_margin_seconds"], 0.5);
    assert_eq!(
        custom["provenance"]["editing.head_margin_seconds"]["source"],
        "editing_profile"
    );
    fs::write(&yaml, work).unwrap();
    fs::write(
        dir.path().join("otohane.profile.toml"),
        "extends='podcast'\ngemini_prompt='Synthetic prompt'",
    )
    .unwrap();
    let path = run(&["config", "project-profile", "."]);
    assert!(path.status.success());
    let profile = otohane_io::work::profile::load_project(
        dir.path(),
        Some(String::from_utf8(path.stdout).unwrap().trim().into()),
    )
    .unwrap();
    let key_path = dir.path().join("key.txt");
    fs::write(&key_path, "placeholder").unwrap();
    let client = otohane_perception::cloud_asr::Client::new(
        &serde_json::json!({
            "asr_provider": "gemini",
            "asr_model": "gemini-4-carbon",
            "api_key_file": key_path,
        }),
        profile.settings.gemini_prompt.as_deref(),
    )
    .unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        client.descriptor()["prompt_sha256"],
        format!("{:x}", Sha256::digest(b"Synthetic prompt"))
    );
    assert!(
        !run(&["config", "validate", ".", "--json", "--expect-hash", hash])
            .status
            .success()
    );
    fs::write(dir.path().join("otohane.profile.toml"), "extends='vocal'").unwrap();
    assert!(
        !run(&["config", "validate", ".", "--json", "--expect-hash", hash])
            .status
            .success()
    );
    fs::write(
        dir.path().join("otohane.profile.toml"),
        "[nonverbal]\npatterns=['(']",
    )
    .unwrap();
    assert!(!run(&validate).status.success());
}

#[test]
fn machine_defaults_are_bound_to_the_project_identity() {
    use otohane_foundation::config::Resource;
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let home = root.join("home");
    let config = home.join("config");
    fs::create_dir_all(&config).unwrap();
    for resource in [Resource::Vocabulary, Resource::EditingProfile] {
        fs::write(config.join(resource.name()), resource.embedded()).unwrap();
    }
    fs::write(root.join("otohane.yaml"), "work_id: demo\nscript: script.txt\noutput: edit\naudio: {edit: voice.wav}\ntracks: [Tr1]\n").unwrap();
    let run = |home: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_otohane"))
            .current_dir(&root)
            .env("OTOHANE_HOME", home)
            .env("HOME", &root)
            .args(["config", "validate", ".", "--json"])
            .output()
            .unwrap()
    };
    let validate = || -> Value {
        let output = run(&home);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let shipped = validate();
    assert_eq!(shipped["diff"], json!({}));

    let mut editing: Value = serde_json::from_slice(Resource::EditingProfile.embedded()).unwrap();
    editing["values"]["head_margin_seconds"] = json!(0.5);
    fs::write(
        config.join(Resource::EditingProfile.name()),
        editing.to_string(),
    )
    .unwrap();
    let edited = validate();
    assert_eq!(edited["effective"]["editing"]["head_margin_seconds"], 0.5);
    assert_ne!(edited["config_sha256"], shipped["config_sha256"]);

    let vocabulary = String::from_utf8(Resource::Vocabulary.embedded().to_vec()).unwrap();
    let customized = format!("{vocabulary}\n'市場' = {{'しじょう'='いちば'}}\n");
    fs::write(config.join(Resource::Vocabulary.name()), customized).unwrap();
    let aliased = validate();
    assert_eq!(
        aliased["effective"]["reading_aliases"]["市場"]["しじょう"],
        "いちば"
    );
    assert_eq!(
        aliased["diff"]["vocabulary"]["reading_aliases"]["市場"]["しじょう"],
        "いちば"
    );
    assert_ne!(aliased["config_sha256"], edited["config_sha256"]);

    assert!(!run(std::path::Path::new("relative")).status.success());
    #[cfg(unix)]
    {
        fs::rename(&home, root.join(".otohane")).unwrap();
        let unset: Value = serde_json::from_slice(&run(std::path::Path::new("")).stdout).unwrap();
        assert_eq!(unset["config_sha256"], aliased["config_sha256"]);
    }
}
