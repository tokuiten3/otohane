use super::invalid;
use otohane_foundation::config::ProjectConfig;
use otohane_io::work::profile::{self, load_project, FILE};
use std::sync::Arc;
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(super) fn load(root: &Path, override_path: Option<PathBuf>) -> io::Result<Arc<ProjectConfig>> {
    let home = otohane_foundation::config::machine_home()?;
    let mut config = load_project(root, override_path)?;
    if config.profile.is_none() && config.diff.get("editing").is_some() {
        config.profile = Some(profile::editing_file(&config, &home.join("profiles"))?);
    }
    Ok(config.into())
}

pub(super) const HELP: &str = "config: 作品ごとのプロファイル（otohane.profile.toml）を初期化・検証します。\n  config schema --json\n  config init --preset default|narration|podcast|vocal\n  config validate WORK --json [--expect-hash SHA256]";

pub(super) fn run(args: &[String]) -> io::Result<i32> {
    let (args, expected) = match args {
        [cmd, _, json, flag, hash]
            if cmd == "validate" && json == "--json" && flag == "--expect-hash" =>
        {
            (&args[..3], Some(hash))
        }
        _ => (args, None),
    };
    match args {
        [cmd, root] if cmd == "project-profile" => {
            if let Some(path) = profile::project_profile(Path::new(root))? {
                super::write_stdout(
                    path.canonicalize()?
                        .to_str()
                        .ok_or_else(|| invalid("profile path is not UTF-8"))?,
                );
            }
        }
        [cmd, json] if cmd == "schema" && json == "--json" => {
            let mut schema = profile::schema();
            schema["x-edit-contracts"] = serde_json::json!({"voices":{"schema":"otohane.edit.v4","minProperties":1,"required":["edit","allocations"]},"audio":"otohane.edit.v3"});
            super::write_stdout(&schema.to_string());
        }
        [cmd, preset, name] if cmd == "init" && preset == "--preset" => {
            if !profile::PRESETS.contains(&name.as_str()) {
                return Err(invalid("unknown preset"));
            }
            let mut file = OpenOptions::new().create_new(true).write(true).open(FILE)?;
            writeln!(file, "extends = \"{name}\"")?;
            super::write_stdout(FILE);
        }
        [cmd, root, json] if cmd == "validate" && json == "--json" => {
            let root = Path::new(root);
            if !root.is_dir() {
                return Err(invalid("missing work directory"));
            }
            if !root.join("otohane.yaml").is_file() {
                return Err(invalid("missing otohane.yaml"));
            }
            let config = load_project(root, None)?;
            let (effective, provenance) = profile::effective(root, &config)?;
            if expected.is_some_and(|v| v != &config.hash) {
                return Err(invalid(format!("config hash mismatch: {}", config.hash)));
            }
            super::write_stdout(
                &serde_json::json!({"valid":true,"config_sha256":config.hash,"diff":config.diff,"effective":effective,"provenance":provenance}).to_string(),
            );
        }
        _ => {
            return Err(invalid(
                "config schema --json | config init --preset NAME | config validate WORK --json",
            ))
        }
    }
    Ok(0)
}
