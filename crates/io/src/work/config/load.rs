use super::{
    continuous_onset_from_foundation, identifier, load_se_libraries, merge_se_library_categories,
    parse_work_document, profile::project_config_from_resolved, read, resolve_v1_se_libraries,
    resolve_v1_settings, settings::v1_stage_hashes, voice_specs_v1, RawWorkV1, TrackOverridesV1,
    TrackSpecV1,
};
use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
    work::{
        load_gain_reference, load_track_decisions,
        paths::{input, output},
        AudioPaths, PauseBoundsConfig, ReferenceAudio, ReferenceKind, Role, Track, Work, WorkMode,
    },
};
use otohane_foundation::config::STATE_DIR;
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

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
    specs: Vec<super::ReferenceSpec>,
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
            if !ids.insert(spec.id.nfc().collect()) {
                return Err(invalid(format!(
                    "reference {} repeats a track or reference id",
                    spec.id
                )));
            }
            match (spec.kind, spec.track.as_deref()) {
                (Some(ReferenceKind::AlternateTake), Some(track)) if track_ids.contains(track) => {}
                (Some(ReferenceKind::AlternateTake), _) => {
                    return Err(invalid(format!(
                        "reference {}: alternate_take requires a declared track",
                        spec.id
                    )))
                }
                (_, Some(_)) => {
                    return Err(invalid(format!(
                        "reference {}: track is only allowed for alternate_take",
                        spec.id
                    )))
                }
                _ => {}
            }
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

fn probe_document(root: &Path, name: &str) -> io::Result<(RawWorkV1, TrackSpecV1)> {
    let mut work = parse_work_document(&read(&super::config_path(root))?)?;
    identifier(name)?;
    identifier(&work.work_id)?;
    let mut tracks = std::mem::take(&mut work.tracks)
        .into_iter()
        .filter(|track| track.name() == name);
    let spec = tracks
        .next()
        .ok_or_else(|| invalid("指定したトラックが作品にありません"))?;
    if tracks.next().is_some() {
        return Err(invalid("duplicate track"));
    }
    Ok((work, spec))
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
        let common = work.audio.unwrap_or_default();
        let mut specs = voice_specs_v1(&common, &work.cast, &spec);
        if specs.len() > 1 && (speaker.is_none() || !at_boundary) {
            return Err(invalid(
                "multi-speaker source probe requires speaker and boundary_edge",
            ));
        }
        let selected = match speaker {
            Some(speaker) => Some(
                specs
                    .remove_entry(speaker)
                    .ok_or_else(|| invalid("unknown source speaker"))?,
            ),
            None => specs.into_iter().next(),
        };
        let mut project_id = format!("{}_{name}", work.work_id);
        let paths = match selected {
            Some((speaker, spec)) => {
                project_id = format!("{project_id}:voice:{speaker}");
                spec.resolve(root, name, Some(&speaker))?
            }
            None => common
                .overlay(spec.into_overrides().audio.as_ref())
                .resolve(root, name, None)?,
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
        let config_file_sha256 =
            ContentHash::parse_hex(&format!("{:x}", Sha256::digest(text.as_bytes())))
                .map_err(invalid)?;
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
            ContentHash::from(<[u8; 32]>::from(digest.finalize()))
        } else {
            config_file_sha256
        };
        let work_mode = match mode {
            InputMode::Edit => WorkMode::Edit(Box::new(raw.clone())),
            InputMode::Final { .. } => WorkMode::Final,
        };
        let marker_detection = raw.recording.as_ref().and_then(|r| r.marker_detection);
        if let Some(settings) = marker_detection {
            settings.validate()?;
        }
        if raw.tracks.is_empty() {
            return Err(invalid("tracks is empty"));
        }
        let mut unique = HashSet::new();
        for track in &raw.tracks {
            let normalized: String = track.name().nfc().collect();
            if !unique.insert(normalized) {
                return Err(invalid("duplicate track"));
            }
        }
        let explicit_mute = raw
            .recording
            .as_ref()
            .and_then(|r| r.mute.as_ref())
            .is_some();
        let mute = raw
            .recording
            .as_ref()
            .and_then(|r| r.mute.clone())
            .unwrap_or_else(|| vec![Role::Delivery]);
        if mute.iter().copied().collect::<HashSet<_>>().len() != mute.len() {
            return Err(invalid("duplicate mute role"));
        }
        let common = raw.audio.clone().unwrap_or_default();
        let mut tracks = Vec::new();
        for spec in raw.tracks.clone() {
            let specs = voice_specs_v1(&common, &raw.cast, &spec);
            let TrackOverridesV1 {
                id: name,
                script,
                audio,
                overlay_gain_db,
                ..
            } = spec.into_overrides();
            identifier(&name)?;
            let path = |v: Option<String>| v.map(|s| input(root, &s, Some(&name))).transpose();
            if let InputMode::Final { track, .. } = &mode {
                if *track != name {
                    continue;
                }
            }
            let script =
                path(script.apply(raw.script.clone()))?.ok_or_else(|| invalid("missing script"))?;
            let project_id = format!("{}_{}", raw.work_id, name);
            let (audio, voices) = if let InputMode::Final { audio: master, .. } = &mode {
                (
                    AudioPaths {
                        recording_session: "default".into(),
                        reference_lufs: None,
                        edit: resolve_input(master)?,
                        delivery: None,
                        processed: None,
                        marker: None,
                    },
                    BTreeMap::new(),
                )
            } else {
                let voices = specs
                    .into_iter()
                    .map(|(speaker, spec)| {
                        let audio = spec.resolve(root, &name, Some(&speaker))?;
                        Ok((speaker, audio))
                    })
                    .collect::<io::Result<BTreeMap<_, _>>>()?;
                let audio = match voices.first_key_value() {
                    Some((_, paths)) => paths.clone(),
                    None => common
                        .clone()
                        .overlay(audio.as_ref())
                        .resolve(root, &name, None)?,
                };
                (audio, voices)
            };
            let track = Track {
                project_id,
                script,
                audio,
                speaker: None,
                voices,
                se_gain_adjustments: BTreeMap::new(),
                se_label_gain_adjustments: BTreeMap::new(),
                overlay_gain_db: overlay_gain_db
                    .unwrap_or(resolved_settings.editing.voice.overlay_gain_db),
                name: name.clone(),
            };
            if !matches!(mode, InputMode::Edit) {
                tracks.push(track);
                continue;
            }
            let mut seen = Vec::new();
            for (speaker, paths) in track.audio_bindings() {
                if explicit_mute && mute.contains(&Role::Delivery) && paths.delivery.is_none() {
                    return Err(invalid("mute delivery requires audio.delivery"));
                }
                validate_distinct_roles(&mut seen, speaker, paths)?;
                if paths.marker.is_some() && marker_detection.is_none() {
                    return Err(invalid(format!(
                        "track {name}: audio.marker requires explicit recording.marker_detection settings in otohane.yaml"
                    )));
                }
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
        let loaded_libraries = load_se_libraries(&configured_libraries)?;
        let categories = merge_se_library_categories(&loaded_libraries);
        let project = project_config_from_resolved(&resolved_settings, categories)?;
        let se_libraries = if matches!(mode, InputMode::Edit) {
            configured_libraries
        } else {
            Vec::new()
        };
        let output_dir = output(root, &raw.output)?;
        let mut decisions_by_track = BTreeMap::new();
        for spec in &raw.tracks {
            if let Some(decisions) = load_track_decisions(root, spec.name())? {
                decisions_by_track.insert(spec.name().to_owned(), decisions);
            }
        }
        let gain_ref =
            load_gain_reference(&output_dir.join(STATE_DIR).join("gain-reference.json"))?;
        let stage_hashes = v1_stage_hashes(
            &raw,
            &resolved_settings,
            se_labels.as_deref(),
            &loaded_libraries,
            &decisions_by_track,
            gain_ref.as_ref(),
        )?;
        let discontinuous_pause_s = match (
            resolved_settings.editing.pause.min_s,
            resolved_settings.editing.pause.max_s,
        ) {
            (Some(min_s), Some(max_s)) => Some(PauseBoundsConfig {
                min_s: crate::settings_hash::normalize_zero(min_s),
                max_s: crate::settings_hash::normalize_zero(max_s),
            }),
            _ => None,
        };
        let config_sha256 = stage_hashes.analysis.clone();
        Ok(Self {
            project: project.into(),
            mode: work_mode,
            work_id: raw.work_id,
            config,
            config_sha256,
            config_file_sha256,
            output: output_dir,
            tracks,
            references,
            mute,
            se_labels,
            continuous_se_onset: continuous_onset_from_foundation(
                resolved_settings.editing.se.continuous_onset,
            ),
            discontinuous_pause_s,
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
