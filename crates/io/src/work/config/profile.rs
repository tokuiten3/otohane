use super::{
    config_path, input, load_se_libraries, merge_se_library_categories, overlays,
    parse_work_document, read, resolve_v1_se_libraries, resolve_v1_settings, ParsedWork, RawWork,
};
use crate::invalid;
use otohane_foundation::config::{
    ProjectConfig, ResolvedSettings, Vocabulary, VOCABULARY_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const FILE: &str = "otohane.profile.toml";
pub const PRESETS: [&str; 4] = ["default", "narration", "podcast", "vocal"];

pub fn schema() -> Value {
    serde_json::from_str(include_str!("profile.schema.json")).expect("embedded profile schema")
}
fn preset_editing(name: &str, editing: &mut Value) -> io::Result<()> {
    match name {
        "default" => (),
        "narration" => {
            editing["silence_gap_min_seconds"] = json!(2.5);
        }
        "podcast" => {
            editing["head_margin_seconds"] = json!(0.35);
            editing["tail_margin_seconds"] = json!(0.35);
            editing["silence_gap_min_seconds"] = json!(2.0);
        }
        "vocal" => {
            editing["head_margin_seconds"] = json!(1.0);
            editing["tail_margin_seconds"] = json!(1.0);
            editing["silence_gap_min_seconds"] = json!(4.0);
        }
        _ => return Err(invalid(format!("unknown preset {name}"))),
    }
    Ok(())
}
fn checked(section: &str, key: &str, value: &Value, spec: &Value) -> io::Result<()> {
    let valid = match spec["type"].as_str() {
        Some("boolean") => value.is_boolean(),
        Some("integer" | "number") => value.as_f64().is_some_and(|n| {
            n.is_finite()
                && n >= spec["minimum"].as_f64().unwrap_or(f64::MIN)
                && n <= spec["maximum"].as_f64().unwrap_or(f64::MAX)
                && (spec["type"] != "integer" || value.is_u64())
        }),
        _ => false,
    };
    if !valid {
        return Err(invalid(format!(
            "{section}.{key}: unknown key, invalid type or out of range"
        )));
    }
    Ok(())
}

pub fn read_editing_profile(path: &Path) -> io::Result<Value> {
    let validate = || -> io::Result<Value> {
        let doc = otohane_persistence::read_json(path).map_err(invalid)?;
        let specs = schema();
        let fields = specs["properties"]["editing"]["properties"]
            .as_object()
            .expect("editing schema");
        if doc["schema_version"] != "otohane.editing-profile.v1"
            || !doc["profile_id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
            || doc.as_object().map(|m| m.len()) != Some(3)
            || doc["values"].as_object().map(|m| m.len()) != Some(fields.len())
        {
            return Err(invalid(
                "invalid editing profile schema, identity or field count",
            ));
        }
        for (key, spec) in fields {
            checked("editing", key, &doc["values"][key], spec)?;
        }
        Ok(doc)
    };
    validate().map_err(|e| invalid(format!("{}: {e}", path.display())))
}

pub fn resolve(source: &str) -> io::Result<ProjectConfig> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut config = ProjectConfig::parse(source).map_err(invalid)?;
    let s = &mut config.settings;
    if s.gemini_prompt
        .as_ref()
        .is_some_and(|text| text.trim().is_empty())
    {
        return Err(invalid("gemini_prompt is empty"));
    }
    let base = s.extends.get_or_insert_with(|| "default".into());
    let specs = schema();
    for (key, value) in [
        ("local_voice_diff_lu", s.local_voice_diff_lu),
        ("cross_track_diff_lu", s.cross_track_diff_lu),
    ] {
        if let Some(n) = value {
            checked("profile", key, &json!(n), &specs["properties"][key])?;
        }
    }
    let path = otohane_foundation::config::Resource::EditingProfile
        .resolve()
        .map_err(invalid)?;
    let mut editing = read_editing_profile(&path)?;
    preset_editing(base, &mut editing["values"])?;
    let mut diff = json!({});
    let editing_overrides = serde_json::to_value(&s.editing)?;
    for (key, value) in editing_overrides.as_object().expect("settings map") {
        checked(
            "editing",
            key,
            value,
            &specs["properties"]["editing"]["properties"][key],
        )?;
        if editing["values"][key] != *value {
            diff["editing"][key] = value.clone();
        }
        editing["values"][key] = value.clone();
    }
    s.editing = serde_json::from_value(editing["values"].clone())?;
    let empty = serde_json::to_value(otohane_foundation::config::Profile::default())?;
    let overrides = serde_json::to_value(&s)?;
    for (key, val) in overrides.as_object().expect("profile").iter() {
        if !matches!(key.as_str(), "editing" | "extends") && empty[key] != *val {
            diff[key] = val.clone();
        }
    }
    let vocabulary = otohane_foundation::config::load_vocabulary().map_err(invalid)?;
    s.structure
        .retake
        .markers
        .get_or_insert_with(|| vocabulary.retake_markers.clone());
    if !vocabulary.is_shipped() {
        diff["vocabulary"] = json!({
            "retake_markers": vocabulary.retake_markers,
            "reading_aliases": vocabulary.reading_aliases,
        });
    }
    let effective = serde_json::to_value(&s)?;
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&effective)?);
    if !vocabulary.reading_aliases.is_empty() {
        hash.update(serde_json::to_vec(&vocabulary.reading_aliases)?);
    }
    config.diff = diff;
    config.hash = format!("{:x}", hash.finalize());
    config.vocabulary = Some(vocabulary);
    Ok(config)
}

pub(super) fn source_path(root: &Path, raw: Option<&RawWork>) -> io::Result<Option<PathBuf>> {
    if let Some(file) = raw.and_then(|r| r.project_profile.as_deref()) {
        return input(root, file, None).map(Some);
    }
    let path = root.join(FILE);
    Ok(path.try_exists()?.then_some(path))
}

pub(super) fn project_config_from_resolved(
    resolved: &ResolvedSettings,
    se_category_labels: &BTreeMap<String, String>,
    override_path: Option<PathBuf>,
) -> io::Result<ProjectConfig> {
    let mut profile_settings = otohane_foundation::config::Profile {
        extends: Some(resolved.preset.as_str().to_owned()),
        reading_aliases: resolved.analysis.reading_aliases.clone(),
        se_category_labels: se_category_labels.clone(),
        local_voice_diff_lu: Some(resolved.qc.local_voice_diff_lu),
        cross_track_diff_lu: Some(resolved.qc.cross_track_diff_lu),
        gemini_prompt: resolved.analysis.asr_prompt.clone(),
        ..otohane_foundation::config::Profile::default()
    };
    profile_settings.structure.retake.markers = Some(resolved.analysis.retake_markers.clone());
    profile_settings.nonverbal.labels = resolved.analysis.nonverbal.labels.clone();
    profile_settings.nonverbal.cues = resolved.analysis.nonverbal.cues.clone();
    profile_settings.nonverbal.tokens = resolved.analysis.nonverbal.tokens.clone();
    profile_settings.nonverbal.patterns = resolved.analysis.nonverbal.patterns.clone();

    let toml_source = toml::to_string(&profile_settings).map_err(invalid)?;
    let mut project = ProjectConfig::parse(&toml_source).map_err(invalid)?;
    project.settings.editing.insert(
        "long_wait_s".to_owned(),
        json!(resolved.analysis.long_wait_s),
    );
    project.vocabulary = Some(Arc::new(Vocabulary {
        schema_version: VOCABULARY_SCHEMA_VERSION.to_owned(),
        retake_markers: resolved.analysis.retake_markers.clone(),
        reading_aliases: resolved.analysis.reading_aliases.clone(),
    }));
    project.profile = override_path.map(std::path::absolute).transpose()?;
    project.diff = json!({});
    let mut hash = Sha256::new();
    hash.update(b"otohane.project-config.v2\0");
    hash.update(crate::settings_hash::canonical_bytes(&(
        resolved,
        se_category_labels,
    ))?);
    if let Some(path) = &project.profile {
        hash.update(read(path)?);
    }
    project.hash = format!("{:x}", hash.finalize());
    Ok(project)
}

pub fn project_profile(root: &Path) -> io::Result<Option<PathBuf>> {
    match parse_work_document(&read(&config_path(root))?)? {
        ParsedWork::Legacy(raw) => source_path(root, Some(&raw)),
        ParsedWork::V1(raw) => raw
            .extends
            .as_deref()
            .map(|rel| input(root, rel, None))
            .transpose(),
    }
}

pub fn effective(root: &Path, config: &ProjectConfig) -> io::Result<(Value, Value)> {
    let yaml = config_path(root);
    if yaml.try_exists()? {
        if let ParsedWork::V1(raw) = parse_work_document(&read(&yaml)?)? {
            let (resolved, provenance, _) = resolve_v1_settings(root, &raw)?;
            let values = serde_json::to_value(&resolved).map_err(invalid)?;
            let prov = serde_json::to_value(&provenance).map_err(invalid)?;
            return Ok((values, prov));
        }
    }
    fn describe(
        out: &mut Value,
        path: &str,
        value: &Value,
        supplied: &Value,
        preset: &Value,
        legacy: bool,
    ) -> io::Result<()> {
        if let Some(map) = value.as_object().filter(|m| !m.is_empty()) {
            for (key, v) in map {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                describe(out, &child, v, &supplied[key], &preset[key], legacy)?;
            }
        } else {
            let origin = if !supplied.is_null() {
                "profile"
            } else if legacy
                && matches!(
                    path.split('.').next(),
                    Some("nonverbal" | "reading_aliases" | "se_category_labels")
                )
            {
                "legacy"
            } else if !preset.is_null() && preset != value {
                "preset"
            } else {
                "default"
            };
            out[path] = json!({"source":origin,"sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(value)?))});
        }
        Ok(())
    }
    let supplied = match project_profile(root)? {
        Some(path) => {
            let text = read(&path)?;
            toml::from_str::<Value>(text.strip_prefix('\u{feff}').unwrap_or(&text))
                .map_err(invalid)?
        }
        None => json!({}),
    };
    let mut out = json!({});
    let mut values = serde_json::to_value(&config.settings)?;
    values["reading_aliases"] = json!(
        otohane_foundation::config::vocabulary_for(config)
            .map_err(invalid)?
            .reading_aliases
    );
    let editing_file = match &config.profile {
        Some(path) => {
            let text = read(path)?;
            serde_json::from_str::<Value>(text.strip_prefix('\u{feff}').unwrap_or(&text))
                .map_err(invalid)?
                .get("values")
                .cloned()
        }
        None => None,
    };
    if let Some(editing) = &editing_file {
        values["editing"] = editing.clone();
    }
    let defaults = schema();
    for key in ["local_voice_diff_lu", "cross_track_diff_lu"] {
        if values[key].is_null() {
            values[key] = defaults["properties"][key]["default"].clone();
        }
    }
    describe(
        &mut out,
        "",
        &values,
        &supplied,
        &serde_json::to_value(resolve("")?.settings)?,
        config.diff["legacy"] == true,
    )?;
    if editing_file.is_some() {
        for (path, entry) in out.as_object_mut().expect("provenance map") {
            if path == "editing" || path.starts_with("editing.") {
                entry["source"] = json!("editing_profile");
            }
        }
    }
    Ok((values, out))
}

pub fn load_project(root: &Path, override_path: Option<PathBuf>) -> io::Result<ProjectConfig> {
    let yaml = config_path(root);
    let parsed = yaml
        .try_exists()?
        .then(|| parse_work_document(&read(&yaml)?))
        .transpose()?;
    if let Some(ParsedWork::V1(raw)) = parsed {
        let (resolved, _, _) = resolve_v1_settings(root, &raw)?;
        let lib_paths = resolve_v1_se_libraries(root, &raw)?;
        let loaded_libs = load_se_libraries(&lib_paths)?;
        let categories = merge_se_library_categories(&loaded_libs);
        return project_config_from_resolved(&resolved, &categories, override_path);
    }
    let raw = match parsed {
        Some(ParsedWork::Legacy(raw)) => Some(raw),
        _ => None,
    };
    let path = source_path(root, raw.as_deref())?;
    let mut project = resolve(&path.as_deref().map(read).transpose()?.unwrap_or_default())?;
    let mut hash = Sha256::new();
    hash.update(&project.hash);
    if let Some(raw) = raw.as_deref() {
        let [vocabulary, rules, labels] = overlays(root, raw)?;
        if vocabulary.is_some() || rules.is_some() || labels.is_some() {
            if path.is_some() {
                return Err(invalid("use project_profile or legacy overlays, not both"));
            }
            project
                .legacy(
                    vocabulary.as_deref(),
                    rules.as_deref(),
                    serde_yaml::from_str(
                        labels
                            .as_deref()
                            .map(|s| s.strip_prefix('\u{feff}').unwrap_or(s))
                            .unwrap_or("{}"),
                    )
                    .map_err(invalid)?,
                )
                .map_err(invalid)?;
            project.diff = json!({"legacy":true});
            hash.update(serde_json::to_vec(&project.settings)?);
        }
    }
    project.profile = override_path.map(std::path::absolute).transpose()?.or(raw
        .as_deref()
        .and_then(|r| r.editing_profile.as_deref())
        .map(|p| input(root, p, None))
        .transpose()?);
    if let Some(p) = &project.profile {
        hash.update(read(p)?);
    }
    project.hash = format!("{:x}", hash.finalize());
    Ok(project)
}

pub fn editing_file(config: &ProjectConfig, dir: &Path) -> io::Result<PathBuf> {
    let path = dir.join(format!("{}.json", config.hash));
    let defaults = otohane_foundation::config::Resource::EditingProfile
        .resolve()
        .map_err(invalid)?;
    let mut profile = read_editing_profile(&defaults)?;
    profile["values"] = serde_json::to_value(&config.settings.editing)?;
    let bytes = serde_json::to_vec(&profile)?;
    if std::fs::read(&path).is_ok_and(|data| data == bytes) {
        return Ok(path);
    }
    std::fs::create_dir_all(dir)?;
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::fs::write(tmp.path(), bytes)?;
    tmp.persist(&path).map_err(|e| e.error)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presets_and_overlays_are_bound() {
        let base = resolve("extends='vocal'").unwrap();
        let profile = resolve("extends='vocal'\n[editing]\nhead_margin_seconds=0.5").unwrap();
        assert_eq!(profile.settings.editing["head_margin_seconds"], json!(0.5));
        assert_eq!(profile.settings.editing["tail_margin_seconds"], json!(1.0));
        assert_ne!(base.hash, profile.hash);
        for source in [
            "[nonverbal]\ncategories=['tap']",
            "[se_category_labels]\ntap='Tap'",
            "[reading_aliases]\na={b='c'}",
            "[structure.retake]\nmarkers=['again']",
            "[editing]\ncut_fade_in_ms=12",
        ] {
            assert_ne!(resolve("").unwrap().hash, resolve(source).unwrap().hash);
        }
        for source in [
            "local_voice_diff_lu=nan",
            "cross_track_diff_lu=-1",
            "extends='missing'",
            "[editing]\nunknown=1",
            "[nonverbal]\npatterns=['(']",
            "[split]\nhead_ms=10",
            "[review_listen]\nmodel='example'",
            "[drop_listen]\nprompt='listen'",
        ] {
            assert!(resolve(source).is_err(), "{source}");
        }
    }

    #[test]
    fn utf8_bom_configs_parse_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("otohane.yaml"),
            "\u{feff}work_id: bom\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("script.txt"), "hello\n").unwrap();
        std::fs::write(dir.path().join("edit.wav"), b"").unwrap();
        std::fs::write(
            dir.path().join("otohane.profile.toml"),
            "\u{feff}extends = 'narration'\n",
        )
        .unwrap();
        let loaded = load_project(dir.path(), None).unwrap();
        assert_eq!(loaded.settings.extends.as_deref(), Some("narration"));
        let (values, _) = effective(dir.path(), &loaded).unwrap();
        assert_eq!(values["extends"], "narration");
        let work = crate::work::Work::load(dir.path()).unwrap();
        assert_eq!(work.work_id, "bom");
    }
}
