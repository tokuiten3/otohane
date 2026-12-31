use super::{
    config_path, merge_se_library_categories, parse_work_document, read, resolve_v1_se_libraries,
    resolve_v1_settings,
};
use crate::invalid;
use otohane_foundation::config::{ProjectConfig, ResolvedSettings};
use serde_json::Value;
use std::{collections::BTreeMap, io, path::Path};

pub(super) fn project_config_from_resolved(
    resolved: &ResolvedSettings,
    se_categories: BTreeMap<String, String>,
) -> io::Result<ProjectConfig> {
    let hash = crate::settings_hash::settings_hash(
        b"otohane.project-config.v2\0",
        &(resolved, &se_categories),
    )?
    .to_hex();
    ProjectConfig::new(resolved.analysis.clone(), se_categories, hash).map_err(invalid)
}

pub fn effective(root: &Path) -> io::Result<(Value, Value)> {
    let raw = parse_work_document(&read(&config_path(root))?)?;
    let (resolved, provenance, _) = resolve_v1_settings(root, &raw)?;
    let values = serde_json::to_value(&resolved).map_err(invalid)?;
    let prov = serde_json::to_value(&provenance).map_err(invalid)?;
    Ok((values, prov))
}

pub fn load_project(root: &Path) -> io::Result<ProjectConfig> {
    let raw = parse_work_document(&read(&config_path(root))?)?;
    let (resolved, _, _) = resolve_v1_settings(root, &raw)?;
    let lib_paths = resolve_v1_se_libraries(root, &raw)?;
    let loaded_libs = crate::se::library::LoadedSeLibrary::load_all(&lib_paths)?;
    let categories = merge_se_library_categories(&loaded_libs);
    project_config_from_resolved(&resolved, categories)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_bom_configs_parse_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("otohane.yaml"),
            "\u{feff}schema: otohane.work.v1\nwork_id: bom\noutput: build\npreset: narration\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("script.txt"), "hello\n").unwrap();
        std::fs::write(dir.path().join("edit.wav"), b"").unwrap();
        let loaded = load_project(dir.path()).unwrap();
        assert_eq!(loaded.analysis.long_wait_s, 3.0);
        let (values, _) = effective(dir.path()).unwrap();
        assert_eq!(values["preset"], "narration");
        let work = crate::work::Work::load(dir.path()).unwrap();
        assert_eq!(work.work_id, "bom");
    }
}
