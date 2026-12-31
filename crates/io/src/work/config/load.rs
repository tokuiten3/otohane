use super::{
    identifier, merge_se_library_categories, parse_work_document,
    profile::project_config_from_resolved, read, resolve_v1_se_libraries, resolve_v1_settings,
    settings::v1_stage_hashes, RawWorkV1,
};
use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
    work::{
        document::{ReferenceSpec, TrackAudio, TrackOverrides},
        gain_reference_path, load_gain_reference, load_track_decisions,
        paths::{input, output},
        AudioPaths, ReferenceAudio, Role, Track, Work, WorkMode,
    },
};
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
};

fn validate_distinct_roles(
    seen: &mut Vec<(String, PathBuf, u64, u64)>,
    speaker: Option<&String>,
    audio: &AudioPaths,
) -> io::Result<()> {
    for (role, path) in audio.roles() {
        let canonical = std::fs::canonicalize(path)?;
        let metadata = otohane_foundation::platform::file_id(&open_source(path)?)?;
        let role = speaker.map_or_else(|| role.to_owned(), |s| format!("{s}.{role}"));
        for (prior, old, dev, ino) in seen.iter() {
            if canonical == *old || (metadata.0 == *dev && metadata.1 != 0 && metadata.1 == *ino) {
                return Err(invalid(format!(
                    "audio roles {prior} and {role} refer to the same file"
                )));
            }
        }
        seen.push((role, canonical, metadata.0, metadata.1));
    }
    Ok(())
}

fn references(
    root: &Path,
    specs: Vec<ReferenceSpec>,
    tracks: &[Track],
    track_ids: &HashSet<String>,
) -> io::Result<Vec<ReferenceAudio>> {
    let mut ids = track_ids.clone();
    let mut seen: Vec<_> = tracks
        .iter()
        .flat_map(Track::audio_bindings)
        .flat_map(|(_, audio)| {
            audio
                .roles()
                .map(|(_, path)| path.to_owned())
                .collect::<Vec<_>>()
        })
        .map(std::fs::canonicalize)
        .collect::<io::Result<_>>()?;
    specs
        .into_iter()
        .map(|spec| {
            identifier(&spec.id)?;
            if !ids.insert(spec.id.clone()) {
                return Err(invalid(format!(
                    "reference {} repeats a track or reference id",
                    spec.id
                )));
            }
            spec.validate_track(track_ids)?;
            let audio = input(root, &spec.audio, None)?;
            let canonical = std::fs::canonicalize(&audio)?;
            if seen.contains(&canonical) {
                return Err(invalid(format!(
                    "reference {} is also an edited audio file",
                    spec.id
                )));
            }
            seen.push(canonical);
            Ok(ReferenceAudio {
                id: spec.id,
                audio,
                note: spec.note,
                kind: spec.kind,
                track: spec.track,
            })
        })
        .collect()
}

enum InputMode<'a> {
    Edit,
    Final { track: &'a str, audio: &'a Path },
}

pub struct ProbeTrack {
    pub work_id: String,
    pub name: String,
    pub project_id: String,
}

fn probe_document(root: &Path, name: &str) -> io::Result<(RawWorkV1, TrackOverrides)> {
    let work = parse_work_document(&read(&super::config_path(root))?)?;
    identifier(name)?;
    let spec = work
        .track(name, "指定したトラックが作品にありません")?
        .clone();
    Ok((work, spec))
}

fn edit_audio(
    root: &Path,
    name: &str,
    spec: TrackAudio,
) -> io::Result<(AudioPaths, BTreeMap<String, AudioPaths>)> {
    match spec {
        TrackAudio::Single(audio) => Ok((audio.resolve(root, name, None)?, BTreeMap::new())),
        TrackAudio::Voices(specs) => {
            let voices = specs
                .into_iter()
                .map(|(speaker, spec)| {
                    let audio = spec.resolve(root, name, Some(&speaker))?;
                    Ok((speaker, audio))
                })
                .collect::<io::Result<BTreeMap<_, _>>>()?;
            let (_, first) = voices
                .first_key_value()
                .ok_or_else(|| invalid("empty voices"))?;
            Ok((first.clone(), voices))
        }
    }
}

fn check_track_audio(
    track: &Track,
    require_delivery: bool,
    detect_markers: bool,
) -> io::Result<()> {
    let mut seen = Vec::new();
    for (speaker, paths) in track.audio_bindings() {
        if require_delivery && paths.delivery.is_none() {
            return Err(invalid("mute delivery requires audio.delivery"));
        }
        validate_distinct_roles(&mut seen, speaker, paths)?;
        if paths.marker.is_some() && !detect_markers {
            return Err(invalid(format!(
                "track {}: audio.marker requires explicit recording.marker_detection settings in otohane.yaml",
                track.name
            )));
        }
    }
    Ok(())
}

impl Work {
    pub fn probe_track(root: &Path, name: &str) -> io::Result<ProbeTrack> {
        let (work, _) = probe_document(root, name)?;
        Ok(ProbeTrack {
            project_id: format!("{}_{name}", work.work_id),
            work_id: work.work_id,
            name: name.to_owned(),
        })
    }

    pub fn probe_voice(
        root: &Path,
        name: &str,
        speaker: Option<&str>,
        at_boundary: bool,
    ) -> io::Result<(ProbeTrack, PathBuf)> {
        let (work, spec) = probe_document(root, name)?;
        let mut project_id = format!("{}_{name}", work.work_id);
        let unknown = || invalid("unknown source speaker");
        let paths = match work.track_audio(&spec) {
            TrackAudio::Single(audio) => {
                if speaker.is_some() {
                    return Err(unknown());
                }
                audio.resolve(root, name, None)?
            }
            TrackAudio::Voices(mut voices) => {
                if voices.len() > 1 && (speaker.is_none() || !at_boundary) {
                    return Err(invalid(
                        "multi-speaker source probe requires speaker and boundary_edge",
                    ));
                }
                let (speaker, audio) = match speaker {
                    Some(speaker) => voices.remove_entry(speaker),
                    None => voices.pop_first(),
                }
                .ok_or_else(unknown)?;
                project_id = format!("{project_id}:voice:{speaker}");
                audio.resolve(root, name, Some(&speaker))?
            }
        };
        let track = ProbeTrack {
            work_id: work.work_id,
            name: name.to_owned(),
            project_id,
        };
        Ok((track, paths.edit))
    }

    pub fn load(root: &Path) -> io::Result<Self> {
        Self::load_inputs(root, InputMode::Edit)
    }

    pub fn load_final_excerpt(root: &Path, track: &str, audio: &Path) -> io::Result<Self> {
        Self::load_inputs(root, InputMode::Final { track, audio })
    }

    fn load_inputs(root: &Path, mode: InputMode<'_>) -> io::Result<Self> {
        let config = resolve_input(&super::config_path(root))?;
        let text = read(&config)?;
        let config_file_sha256 = ContentHash::of(&text);
        let raw = parse_work_document(&text)?;
        Self::load_v1(root, config, config_file_sha256, raw, mode)
    }

    fn load_v1(
        root: &Path,
        config: PathBuf,
        config_file_sha256: ContentHash,
        raw: RawWorkV1,
        mode: InputMode<'_>,
    ) -> io::Result<Self> {
        let (resolved_settings, provenance, profile_path) = resolve_v1_settings(root, &raw)?;
        let config_file_sha256 = if let Some(profile) = profile_path.as_deref() {
            let profile_text = read(profile)?;
            let mut digest = Sha256::new();
            digest.update(b"otohane.work-config-files.v1\0");
            digest.update(config_file_sha256.as_bytes());
            digest.update(Sha256::digest(profile_text.as_bytes()));
            ContentHash::from(digest)
        } else {
            config_file_sha256
        };
        let work_mode = match mode {
            InputMode::Edit => WorkMode::Edit(Box::new(raw.clone())),
            InputMode::Final { .. } => WorkMode::Final,
        };
        let marker_detection = raw.marker_detection();
        if let Some(settings) = marker_detection {
            settings.validate()?;
        }
        if raw.tracks.is_empty() {
            return Err(invalid("tracks is empty"));
        }
        let mut unique = HashSet::new();
        for track in &raw.tracks {
            if !unique.insert(track.id.clone()) {
                return Err(invalid("duplicate track"));
            }
        }
        let explicit_mute = raw
            .recording
            .as_ref()
            .and_then(|r| r.mute.as_ref())
            .is_some();
        let mute = raw.mute();
        if mute.iter().copied().collect::<HashSet<_>>().len() != mute.len() {
            return Err(invalid("duplicate mute role"));
        }
        let require_delivery = explicit_mute && mute.contains(&Role::Delivery);
        let mut tracks = Vec::new();
        for spec in &raw.tracks {
            let name = &spec.id;
            if matches!(&mode,InputMode::Final{track,..} if *track!=name) {
                continue;
            }
            let script = spec
                .script
                .clone()
                .apply(raw.script.clone())
                .ok_or_else(|| invalid("missing script"))?;
            let script = input(root, &script, Some(name))?;
            let (audio, voices) = match &mode {
                InputMode::Final { audio, .. } => (
                    AudioPaths {
                        recording_session: "default".into(),
                        reference_lufs: None,
                        edit: resolve_input(audio)?,
                        delivery: None,
                        processed: None,
                        marker: None,
                    },
                    BTreeMap::new(),
                ),
                InputMode::Edit => edit_audio(root, name, raw.track_audio(spec))?,
            };
            let track = Track {
                project_id: format!("{}_{name}", raw.work_id),
                script,
                audio,
                speaker: None,
                voices,
                overlay_gain_db: spec
                    .overlay_gain_db
                    .unwrap_or(resolved_settings.editing.voice.overlay_gain_db),
                name: name.clone(),
            };
            if matches!(mode, InputMode::Edit) {
                check_track_audio(&track, require_delivery, marker_detection.is_some())?;
            }
            tracks.push(track);
        }
        let references = references(root, raw.references.clone(), &tracks, &unique)?;
        let se_labels = raw
            .se
            .as_ref()
            .and_then(|se| se.labels.as_ref())
            .filter(|_| matches!(mode, InputMode::Edit))
            .map(|s| input(root, s, None))
            .transpose()?;
        let configured_libraries = resolve_v1_se_libraries(root, &raw)?;
        let loaded_libraries =
            crate::se::library::LoadedSeLibrary::load_all(&configured_libraries)?;
        let categories = merge_se_library_categories(&loaded_libraries);
        let project = project_config_from_resolved(&resolved_settings, categories)?;
        let se_libraries = if matches!(mode, InputMode::Edit) {
            configured_libraries
        } else {
            Vec::new()
        };
        let output_dir = output(root, &raw.output)?;
        let mut decisions_by_track = BTreeMap::new();
        for track in &raw.tracks {
            if let Some(decisions) = load_track_decisions(root, &track.id)? {
                decisions_by_track.insert(track.id.clone(), decisions);
            }
        }
        let gain_ref = load_gain_reference(&gain_reference_path(&output_dir))?;
        let stage_hashes = v1_stage_hashes(
            &raw,
            &resolved_settings,
            se_labels.as_deref(),
            &loaded_libraries,
            &decisions_by_track,
            gain_ref.as_ref(),
        )?;
        Ok(Self {
            project: project.into(),
            mode: work_mode,
            work_id: raw.work_id,
            config,
            config_file_sha256,
            output: output_dir,
            tracks,
            references,
            mute,
            se_labels,

            marker_detection,
            resolved_settings,
            provenance,
            stage_hashes,
            cast: raw.cast,
            se_libraries,
            work_root: root.to_path_buf(),
        })
    }
}
