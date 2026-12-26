use super::{
    config_path, load_se_libraries, merge_se_library_categories, parse_work_document, read,
    resolve_v1_se_libraries, resolve_v1_settings,
};
use crate::invalid;
use otohane_foundation::config::{
    ProjectConfig, ResolvedSettings, Vocabulary, VOCABULARY_SCHEMA_VERSION,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path, sync::Arc};

pub(super) fn project_config_from_resolved(
    resolved: &ResolvedSettings,
    se_categories: &BTreeMap<String, String>,
) -> io::Result<ProjectConfig> {
    let mut profile_settings = otohane_foundation::config::Profile {
        reading_aliases: resolved.analysis.reading_aliases.clone(),
        se_categories: se_categories.clone(),
        local_voice_diff_lu: Some(resolved.qc.local_voice_diff_lu),
        cross_track_diff_lu: Some(resolved.qc.cross_track_diff_lu),
        long_wait_s: Some(resolved.analysis.long_wait_s),
        asr_prompt: resolved.analysis.asr_prompt.clone(),
        ..otohane_foundation::config::Profile::default()
    };
    profile_settings.structure.retake.markers = Some(resolved.analysis.retake_markers.clone());
    profile_settings.nonverbal.labels = resolved.analysis.nonverbal.labels.clone();
    profile_settings.nonverbal.cues = resolved.analysis.nonverbal.cues.clone();
    profile_settings.nonverbal.tokens = resolved.analysis.nonverbal.tokens.clone();
    profile_settings.nonverbal.patterns = resolved.analysis.nonverbal.patterns.clone();

    let toml_source = toml::to_string(&profile_settings).map_err(invalid)?;
    let mut project = ProjectConfig::parse(&toml_source).map_err(invalid)?;
    project.vocabulary = Some(Arc::new(Vocabulary {
        schema_version: VOCABULARY_SCHEMA_VERSION.to_owned(),
        retake_markers: resolved.analysis.retake_markers.clone(),
        reading_aliases: resolved.analysis.reading_aliases.clone(),
    }));
    let mut hash = Sha256::new();
    hash.update(b"otohane.project-config.v2\0");
    hash.update(crate::settings_hash::canonical_bytes(&(
        resolved,
        se_categories,
    ))?);
    project.hash = format!("{:x}", hash.finalize());
    Ok(project)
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
    let loaded_libs = load_se_libraries(&lib_paths)?;
    let categories = merge_se_library_categories(&loaded_libs);
    project_config_from_resolved(&resolved, &categories)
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
        assert_eq!(loaded.settings.long_wait_s, Some(3.0));
        let (values, _) = effective(dir.path()).unwrap();
        assert_eq!(values["preset"], "narration");
        let work = crate::work::Work::load(dir.path()).unwrap();
        assert_eq!(work.work_id, "bom");
    }
}
