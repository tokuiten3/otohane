mod load;
pub use load::ProbeTrack;
pub mod profile;
mod settings;
use super::paths::input;
use super::{
    document::{validate_finite_ref, AudioSpec, ReferenceSpec, TrackAudio, TrackOverrides},
    AudioPaths, Role,
};
use crate::{filesystem::open_source, invalid};
use otohane_foundation::config::{
    params::{
        resolve_settings, PartialAnalysisParams, PartialEditingParams, PartialQcParams,
        ProfileDocument, SettingsLayer,
    },
    CastMember, ConfigProvenance, MachineConfig, Preset, ResolvedSettings, ValueOrigin,
    WORK_SCHEMA_VERSION,
};
use serde::Deserialize;
pub(crate) use settings::hash_analysis_config_for_track;
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
};

fn read(path: &Path) -> io::Result<String> {
    let mut s = String::new();
    open_source(path)?.read_to_string(&mut s)?;
    Ok(s)
}

impl AudioSpec {
    fn resolve(self, root: &Path, track: &str, speaker: Option<&str>) -> io::Result<AudioPaths> {
        let resolve = |role: Option<String>| {
            role.map(|value| {
                let value = match speaker {
                    Some(name) => value.replace("{speaker}", name),
                    None => value,
                };
                input(root, &value, Some(track))
            })
            .transpose()
        };
        Ok(AudioPaths {
            recording_session: self.recording_session.unwrap_or_else(|| "default".into()),
            reference_lufs: self.reference_lufs,
            edit: resolve(self.edit)?.ok_or_else(|| invalid("missing audio.edit"))?,
            delivery: resolve(self.delivery)?,
            processed: resolve(self.processed)?,
            marker: resolve(self.marker)?,
        })
    }
}

pub fn is_identifier(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub(super) fn identifier(s: &str) -> io::Result<()> {
    if !is_identifier(s) {
        return Err(invalid("invalid identifier"));
    }
    Ok(())
}

fn config_path(root: &Path) -> PathBuf {
    root.join("otohane.yaml")
}

fn default_v1_output() -> String {
    "build".to_owned()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SeSpec {
    libraries: Vec<String>,
    labels: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RecordingSpec {
    mute: Option<Vec<Role>>,
    marker_detection: Option<crate::observations::MarkerSettings>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TrackSpecV1 {
    Name(String),
    Detailed(Box<TrackOverrides>),
}

fn track_entries<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TrackOverrides>, D::Error> {
    Ok(Vec::<TrackSpecV1>::deserialize(d)?
        .into_iter()
        .map(|entry| match entry {
            TrackSpecV1::Name(id) => id.into(),
            TrackSpecV1::Detailed(track) => *track,
        })
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWorkV1 {
    #[serde(rename = "schema")]
    _schema: serde::de::IgnoredAny,
    work_id: String,
    #[serde(default = "default_v1_output")]
    output: String,
    #[serde(default)]
    preset: Preset,
    #[serde(default)]
    extends: Option<String>,
    #[serde(default)]
    cast: BTreeMap<String, CastMember>,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    audio: Option<AudioSpec>,
    #[serde(default)]
    se: Option<SeSpec>,
    #[serde(default)]
    recording: Option<RecordingSpec>,
    #[serde(default)]
    analysis: PartialAnalysisParams,
    #[serde(default)]
    editing: PartialEditingParams,
    #[serde(default)]
    qc: PartialQcParams,
    #[serde(deserialize_with = "track_entries")]
    tracks: Vec<TrackOverrides>,
    #[serde(default)]
    references: Vec<ReferenceSpec>,
}

impl RawWorkV1 {
    fn track(&self, name: &str, not_found: &str) -> io::Result<&TrackOverrides> {
        let mut tracks = self.tracks.iter().filter(|track| track.id == name);
        let track = tracks.next().ok_or_else(|| invalid(not_found))?;
        if tracks.next().is_some() {
            return Err(invalid("duplicate track"));
        }
        Ok(track)
    }
    fn track_audio(&self, track: &TrackOverrides) -> TrackAudio {
        track.track_audio(
            self.audio.as_ref().unwrap_or(&AudioSpec::default()),
            &self.cast,
        )
    }
    fn mute(&self) -> Vec<Role> {
        self.recording
            .as_ref()
            .and_then(|r| r.mute.clone())
            .unwrap_or_else(|| vec![Role::Delivery])
    }
    fn marker_detection(&self) -> Option<crate::observations::MarkerSettings> {
        self.recording.as_ref().and_then(|r| r.marker_detection)
    }
}

pub(super) fn parse_work_document(text: &str) -> io::Result<RawWorkV1> {
    let text = crate::yaml::strip_bom(text);
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    let mapping = syntax
        .as_mapping()
        .ok_or_else(|| invalid("expected YAML mapping"))?;
    let schema = mapping
        .get(serde_yaml::Value::String("schema".into()))
        .and_then(serde_yaml::Value::as_str)
        .ok_or_else(|| invalid(format!("missing schema: {WORK_SCHEMA_VERSION}")))?;
    if schema != WORK_SCHEMA_VERSION {
        return Err(invalid(format!("unsupported work schema: {schema}")));
    }
    let mut raw: RawWorkV1 = serde_yaml::from_value(syntax).map_err(invalid)?;
    identifier(&raw.work_id)?;
    for (key, member) in &raw.cast {
        identifier(key)?;
        if member.name.trim().is_empty() {
            return Err(invalid(format!("cast.{key}.name must be non-empty")));
        }
        if member
            .acting
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(invalid(format!("cast.{key}.acting must be non-empty")));
        }
    }
    if let Some(audio) = &raw.audio {
        validate_finite_ref("audio", audio.reference_lufs)?;
    }
    for track in &mut raw.tracks {
        identifier(&track.id)?;
        track.validate(&raw.cast, identifier)?;
        track.overlay_gain_db = track
            .overlay_gain_db
            .map(crate::settings_hash::normalize_zero);
    }
    Ok(raw)
}

pub(super) fn resolve_v1_settings(
    root: &Path,
    raw: &RawWorkV1,
) -> io::Result<(ResolvedSettings, ConfigProvenance, Option<PathBuf>)> {
    let profile_path = raw
        .extends
        .as_deref()
        .map(|rel| {
            let resolved = input(root, rel, None)?;
            Ok::<_, io::Error>(std::fs::canonicalize(&resolved).unwrap_or(resolved))
        })
        .transpose()?;
    let profile_doc = profile_path
        .as_deref()
        .map(|path| ProfileDocument::load(path).map_err(invalid))
        .transpose()?;
    let raw_work_path = config_path(root);
    let work_path = crate::filesystem::resolve_input(&raw_work_path)
        .and_then(std::fs::canonicalize)
        .unwrap_or(raw_work_path);
    let (settings, provenance) = resolve_settings(
        raw.preset,
        profile_path
            .as_deref()
            .zip(profile_doc.as_ref())
            .map(|(path, doc)| doc.layer(path)),
        SettingsLayer {
            origin: ValueOrigin::Work(work_path),
            analysis: &raw.analysis,
            editing: &raw.editing,
            qc: &raw.qc,
        },
    )
    .map_err(invalid)?;
    Ok((settings, provenance, profile_path))
}

pub(super) fn resolve_v1_se_libraries(root: &Path, raw: &RawWorkV1) -> io::Result<Vec<PathBuf>> {
    if let Some(se) = &raw.se {
        if !se.libraries.is_empty() {
            return se
                .libraries
                .iter()
                .map(|rel| input(root, rel, None))
                .collect();
        }
    }
    let Some(labels_rel) = raw.se.as_ref().and_then(|se| se.labels.as_deref()) else {
        return Ok(Vec::new());
    };
    let Ok(labels_path) = input(root, labels_rel, None) else {
        return Ok(Vec::new());
    };
    let referenced_assets = crate::se::Labels::referenced_asset_ids_in(&labels_path);
    if referenced_assets.is_empty() {
        return Ok(Vec::new());
    }
    let Ok(home) = otohane_foundation::config::machine_home() else {
        return Ok(Vec::new());
    };
    let Some(machine) = MachineConfig::load_from_home(&home).map_err(invalid)? else {
        return Ok(Vec::new());
    };
    let Some(default_lib) = machine.se_library_path(&home).ok().flatten() else {
        return Ok(Vec::new());
    };
    match crate::filesystem::resolve_input(&default_lib) {
        Ok(resolved) if resolved.is_file() => {
            open_source(&resolved)?;
            if crate::se::library::LoadedSeLibrary::contains_any_asset_id(
                &resolved,
                &referenced_assets,
            )? {
                Ok(vec![resolved])
            } else {
                Ok(Vec::new())
            }
        }
        Ok(_) => Err(invalid(format!(
            "default_se_library is not a file: {}",
            default_lib.display()
        ))),
        Err(error) => Err(error),
    }
}

pub(super) fn merge_se_library_categories(
    libraries: &[crate::se::library::LoadedSeLibrary],
) -> BTreeMap<String, String> {
    let mut categories = BTreeMap::new();
    for library in libraries {
        for (key, value) in &library.manifest.categories {
            if !key.trim().is_empty() && !value.trim().is_empty() {
                categories
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    categories
}

#[cfg(test)]
mod config_regression_tests {
    use super::*;
    use crate::test_wav::write_constant;
    use crate::work::Work;

    #[test]
    fn load_final_excerpt_matches_load_project_hash_with_se_library_categories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lib_dir = root.join("se_lib");
        let wav_path = lib_dir.join("rain.wav");
        write_constant(&wav_path, 4_800, 10_000);
        let sha = crate::snapshot::hash_path(&wav_path).unwrap().to_hex();
        std::fs::write(
            lib_dir.join("assets.yaml"),
            format!("- id: rain\n  path: rain.wav\n  sha256: {sha}\n  category: amb\n"),
        )
        .unwrap();
        std::fs::write(
            lib_dir.join("library.yaml"),
            "schema: otohane.se-library.v1\nid: lib1\ncategories:\n  amb: 環境音\nassets: assets.yaml\n",
        )
        .unwrap();

        let work_dir = root.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        write_constant(&work_dir.join("Tr1.wav"), 4_800, 10_000);
        write_constant(&work_dir.join("final.wav"), 4_800, 10_000);
        std::fs::write(work_dir.join("Tr1.txt"), "こんにちは。\n").unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\nse:\n  libraries: [../se_lib/library.yaml]\ntracks: [Tr1]\n",
        )
        .unwrap();

        let project = profile::load_project(&work_dir).unwrap();
        let final_work =
            Work::load_final_excerpt(&work_dir, "Tr1", &work_dir.join("final.wav")).unwrap();
        assert_eq!(final_work.project.hash, project.hash);
        assert!(final_work.se_libraries.is_empty());
    }

    #[test]
    fn probing_selects_a_speaker_before_resolving_any_audio() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("otohane.yaml"),
            r#"schema: otohane.work.v1
work_id: demo
audio: {edit: missing.wav}
tracks: [Solo, {id: Pair, voices: {a: {}, b: {}}}]
"#,
        )
        .unwrap();
        for (track, boundary, expected) in [
            ("Solo", true, "unknown source speaker"),
            (
                "Pair",
                false,
                "multi-speaker source probe requires speaker and boundary_edge",
            ),
            ("Pair", true, "unknown source speaker"),
        ] {
            let Err(error) = Work::probe_voice(root, track, Some("unknown"), boundary) else {
                panic!("unexpected probe success")
            };
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn malformed_work_documents_keep_their_parse_errors() {
        for (yaml, message) in [
            (
                "tracks: [Tr1]\nbogus: 1",
                concat!(
                    "unknown field `bogus`, expected one of `schema`, `work_id`, `output`, `preset`, ",
                    "`extends`, `cast`, `script`, `audio`, `se`, `recording`, `analysis`, `editing`, ",
                    "`qc`, `tracks`, `references`"
                ),
            ),
            (
                "tracks: [{ id: Tr1, bogus: 1 }]",
                "data did not match any variant of untagged enum TrackSpecV1",
            ),
            ("cast: {}", "missing field `tracks`"),
            ("tracks: ['b c']", "invalid identifier"),
            (
                "tracks: [{ id: Tr1, voices_template: {} }]",
                "voices_template requires cast or voices",
            ),
            (
                "tracks: [{ id: Tr1, audio: { reference_lufs: .nan } }]",
                "track Tr1.audio: reference_lufs must be finite",
            ),
        ] {
            assert_eq!(
                parse_work_document(&format!("schema: otohane.work.v1\nwork_id: demo\n{yaml}\n"))
                    .unwrap_err()
                    .to_string(),
                message
            );
        }
    }

    #[test]
    fn resolve_v1_se_libraries_returns_empty_when_no_labels_and_no_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Tr1.txt"), "こんにちは。\n").unwrap();
        std::fs::write(root.join("Tr1.wav"), b"").unwrap();
        let raw = parse_work_document(
            "schema: otohane.work.v1\nwork_id: demo\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\ntracks: [Tr1]\n",
        )
        .unwrap();
        assert!(resolve_v1_se_libraries(root, &raw).unwrap().is_empty());
    }
}
