use super::{
    identifier, parse_work, read, settings::analysis_config_hash, voice_specs, TrackOverrides,
};
use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
    work::{
        paths::{input, output},
        AudioPaths, AuditionWork, PauseBoundsConfig, Profile, ReferenceAudio, ReferenceKind, Role,
        Track, Work, WorkMode,
    },
};
use otohane_plan::{
    se::{GainDb, SePlacementId},
    snapshot::ContentHash,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

impl AuditionWork {
    pub fn load(root: &Path) -> io::Result<Self> {
        let raw = parse_work(&read(&super::config_path(root))?)?;
        identifier(&raw.work_id)?;
        if raw.tracks.is_empty() {
            return Err(invalid("tracks is empty"));
        }
        let mut projects = Vec::new();
        let mut unique = HashSet::new();
        for spec in raw.tracks {
            let name = spec.name();
            identifier(name)?;
            if !unique.insert(name.nfc().collect::<String>()) {
                return Err(invalid("duplicate track"));
            }
            projects.push(format!("{}_{name}", raw.work_id));
        }
        Ok(Self {
            work_id: raw.work_id,
            output: output(root, &raw.output)?,
            projects,
            se_labels: raw
                .se_labels
                .map(|path| input(root, &path, None))
                .transpose()?,
        })
    }
}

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
    Intake { selected: &'a [String] },
}

impl Work {
    pub fn probe_track(
        root: &Path,
        name: &str,
        source: bool,
    ) -> io::Result<(String, String, Option<PathBuf>)> {
        Self::probe_voice(root, name, source, None, None)
    }

    pub fn probe_voice(
        root: &Path,
        name: &str,
        source: bool,
        speaker: Option<&str>,
        edge: Option<&str>,
    ) -> io::Result<(String, String, Option<PathBuf>)> {
        if edge.is_some_and(|e| !matches!(e, "start" | "end")) {
            return Err(invalid("invalid boundary_edge"));
        }
        let mut project = None;
        let raw = parse_work(&read(&super::config_path(root))?)?;
        identifier(&raw.work_id)?;
        identifier(name)?;
        let mut tracks = raw.tracks.into_iter().filter(|track| track.name() == name);
        let spec = tracks
            .next()
            .ok_or_else(|| invalid("指定したトラックが作品にありません"))?;
        if tracks.next().is_some() {
            return Err(invalid("duplicate track"));
        }
        let edit = if source {
            let common = raw.audio.unwrap_or_default();
            let specs = voice_specs(&common, raw.speakers.as_deref(), &spec);
            if specs.len() > 1 && (speaker.is_none() || edge.is_none()) {
                return Err(invalid(
                    "multi-speaker source probe requires speaker and boundary_edge",
                ));
            }
            let selected = match speaker {
                Some(s) => Some((
                    s.to_owned(),
                    specs
                        .get(s)
                        .ok_or_else(|| invalid("unknown source speaker"))?
                        .clone(),
                )),
                None => specs.into_iter().next(),
            };
            let paths = match selected {
                Some((speaker, spec)) => {
                    project = Some(format!("{}_{name}:voice:{speaker}", raw.work_id));
                    spec.resolve(root, name, Some(&speaker), true)?
                }
                None => common
                    .overlay(spec.into_overrides().audio.as_ref())
                    .resolve(root, name, None, true)?,
            };
            Some(paths.edit)
        } else {
            None
        };
        let project_id = project.unwrap_or_else(|| format!("{}_{name}", raw.work_id));
        Ok((raw.work_id, project_id, edit))
    }

    pub fn load(root: &Path) -> io::Result<Self> {
        Self::load_inputs(root, InputMode::Edit)
    }
    pub fn load_final_excerpt(root: &Path, track: &str, audio: &Path) -> io::Result<Self> {
        Self::load_inputs(root, InputMode::Final { track, audio })
    }
    pub fn load_for_intake(root: &Path, selected: &[String]) -> io::Result<Self> {
        Self::load_inputs(root, InputMode::Intake { selected })
    }
    pub fn is_intake(&self) -> bool {
        matches!(self.mode, WorkMode::Intake)
    }
    fn load_inputs(root: &Path, mode: InputMode<'_>) -> io::Result<Self> {
        let config = resolve_input(&super::config_path(root))?;
        let text = read(&config)?;
        let config_file_sha256 =
            ContentHash::parse_hex(&format!("{:x}", Sha256::digest(text.as_bytes())))
                .map_err(invalid)?;
        let raw = parse_work(&text)?;
        let work_mode = match mode {
            InputMode::Edit => WorkMode::Edit(Box::new(raw.clone())),
            InputMode::Intake { .. } => WorkMode::Intake,
            InputMode::Final { .. } => WorkMode::Final,
        };
        let normalized_pause = raw.discontinuous_pause_s.map(|bounds| PauseBoundsConfig {
            min_s: crate::settings_hash::normalize_zero(bounds.min_s),
            max_s: crate::settings_hash::normalize_zero(bounds.max_s),
        });
        if let Some(PauseBoundsConfig { min_s, max_s }) = normalized_pause {
            if !min_s.is_finite() || !max_s.is_finite() || min_s < 0.0 || max_s < min_s {
                return Err(invalid(
                    "discontinuous_pause_s requires finite 0 <= min_s <= max_s",
                ));
            }
        }
        let config_sha256 = analysis_config_hash(&raw, root)?.to_hex();
        identifier(&raw.work_id)?;
        let intake = matches!(mode, InputMode::Intake { .. });
        if !intake {
            if let Some(settings) = raw.marker_detection {
                settings.validate()?;
            }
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
        let mut tracks = Vec::new();
        let explicit_mute = raw.mute.is_some();
        let mute = raw.mute.unwrap_or_else(|| vec![Role::Delivery]);
        if mute.iter().copied().collect::<HashSet<_>>().len() != mute.len() {
            return Err(invalid("duplicate mute role"));
        }
        let common = raw.audio.unwrap_or_default();
        for spec in raw.tracks {
            let specs = voice_specs(&common, raw.speakers.as_deref(), &spec);
            let TrackOverrides {
                track: name,
                script,
                audio,
                se_interpretation,
                se_gain_adjustments_db,
                se_label_gain_adjustments_db,
                overlay_gain_db,
                ..
            } = spec.into_overrides();
            identifier(&name)?;
            let path = |v: Option<String>| v.map(|s| input(root, &s, Some(&name))).transpose();
            match &mode {
                InputMode::Final { track, .. } if *track != name => continue,
                InputMode::Intake { selected }
                    if !selected.is_empty() && !selected.iter().any(|s| s == &name) =>
                {
                    continue
                }
                _ => {}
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
                        let audio = spec.resolve(root, &name, Some(&speaker), intake)?;
                        Ok((speaker, audio))
                    })
                    .collect::<io::Result<BTreeMap<_, _>>>()?;
                let audio = match voices.first_key_value() {
                    Some((_, paths)) => paths.clone(),
                    None => common
                        .clone()
                        .overlay(audio.as_ref())
                        .resolve(root, &name, None, intake)?,
                };
                (audio, voices)
            };
            let mut track = Track {
                project_id,
                script,
                audio,
                speaker: None,
                voices,
                se_interpretation: None,
                se_gain_adjustments: BTreeMap::new(),
                se_label_gain_adjustments: BTreeMap::new(),
                overlay_gain_db: overlay_gain_db.or(raw.overlay_gain_db).unwrap_or(0.0),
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
                if paths.marker.is_some() && raw.marker_detection.is_none() {
                    return Err(invalid(format!("track {name}: audio.marker requires explicit marker_detection settings in otohane.yaml")));
                }
            }
            if se_interpretation
                .apply(raw.se_interpretation.clone())
                .is_some()
            {
                return Err(super::super::unsupported_interpretation());
            }
            track.se_gain_adjustments = se_gain_adjustments_db
                .into_iter()
                .map(|(placement, db)| {
                    let gain =
                        GainDb::new(crate::settings_hash::normalize_zero(db)).map_err(|error| {
                            invalid(format!("track {name}: SE gain for {placement:?}: {error}"))
                        })?;
                    Ok((SePlacementId::new(placement).map_err(invalid)?, gain))
                })
                .collect::<io::Result<BTreeMap<_, _>>>()?;
            track.se_label_gain_adjustments = se_label_gain_adjustments_db
                .into_iter()
                .map(|(label, db)| {
                    let gain = GainDb::new(db).map_err(|error| {
                        invalid(format!(
                            "track {name}: SE label gain for {label:?}: {error}"
                        ))
                    })?;
                    Ok((label, gain))
                })
                .collect::<io::Result<BTreeMap<_, _>>>()?;
            tracks.push(track);
        }
        let roles: Vec<_> = tracks
            .iter()
            .flat_map(Track::audio_bindings)
            .map(|(_, audio)| audio)
            .collect();
        let processed_count = roles.iter().filter(|a| a.processed.is_some()).count();
        if processed_count != 0 && processed_count != roles.len() {
            return Err(invalid(
                "audio.processed must be specified for all tracks or none",
            ));
        }
        let references = references(root, raw.references, &tracks, &unique)?;
        let profile = if intake {
            Profile::DistributedDefault
        } else {
            match raw.editing_profile {
                Some(p) => Profile::Explicit(input(root, &p, None)?),
                None => Profile::DistributedDefault,
            }
        };
        let se_labels = raw
            .se_labels
            .filter(|_| matches!(mode, InputMode::Edit))
            .map(|s| input(root, &s, None))
            .transpose()?;
        Ok(Self {
            project: super::profile::load_project(root, None)?.into(),
            mode: work_mode,
            work_id: raw.work_id,
            config,
            config_sha256,
            config_file_sha256,
            output: output(root, &raw.output)?,
            tracks,
            references,
            mute,
            se_labels,
            continuous_se_onset: raw.continuous_se_onset,
            profile,
            discontinuous_pause_s: normalized_pause,
            marker_detection: if intake { None } else { raw.marker_detection },
        })
    }
}
