use super::{
    continuous_onset_from_foundation, continuous_onset_to_foundation, default_retake_markers,
    identifier, load_se_libraries, merge_se_library_categories, parse_work_document,
    profile::project_config_from_resolved,
    read, resolve_v1_se_libraries, resolve_v1_settings,
    settings::{analysis_config_hash, legacy_stage_hashes, v1_stage_hashes},
    voice_specs, voice_specs_v1, ParsedWork, RawWork, RawWorkV1, TrackOverrides, TrackOverridesV1,
};
use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
    work::{
        load_gain_reference, load_track_decisions,
        paths::{input, output},
        AudioPaths, AuditionWork, PauseBoundsConfig, Profile, ReferenceAudio, ReferenceKind, Role,
        Track, Work, WorkMode,
    },
};
use otohane_foundation::config::{
    ConfigProvenance, PauseParams, Preset, ResolvedSettings, STATE_DIR,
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
        let parsed = parse_work_document(&read(&super::config_path(root))?)?;
        let (work_id, output_str, track_names, se_labels_str) = match parsed {
            ParsedWork::Legacy(raw) => {
                let names: Vec<String> = raw.tracks.iter().map(|t| t.name().to_owned()).collect();
                (raw.work_id, raw.output, names, raw.se_labels)
            }
            ParsedWork::V1(raw) => {
                let names: Vec<String> = raw.tracks.iter().map(|t| t.name().to_owned()).collect();
                let labels = raw.se.and_then(|se| se.labels);
                (raw.work_id, raw.output, names, labels)
            }
        };
        identifier(&work_id)?;
        if track_names.is_empty() {
            return Err(invalid("tracks is empty"));
        }
        let mut projects = Vec::new();
        let mut unique = HashSet::new();
        for name in track_names {
            identifier(&name)?;
            if !unique.insert(name.nfc().collect::<String>()) {
                return Err(invalid("duplicate track"));
            }
            projects.push(format!("{work_id}_{name}"));
        }
        Ok(Self {
            work_id,
            output: output(root, &output_str)?,
            projects,
            se_labels: se_labels_str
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
        let parsed = parse_work_document(&read(&super::config_path(root))?)?;
        identifier(name)?;
        let (work_id, edit) = match parsed {
            ParsedWork::Legacy(raw) => {
                identifier(&raw.work_id)?;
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
                (raw.work_id, edit)
            }
            ParsedWork::V1(raw) => {
                identifier(&raw.work_id)?;
                let mut tracks = raw.tracks.into_iter().filter(|track| track.name() == name);
                let spec = tracks
                    .next()
                    .ok_or_else(|| invalid("指定したトラックが作品にありません"))?;
                if tracks.next().is_some() {
                    return Err(invalid("duplicate track"));
                }
                let edit = if source {
                    let common = raw.audio.unwrap_or_default();
                    let specs = voice_specs_v1(&common, &raw.cast, &spec);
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
                (raw.work_id, edit)
            }
        };
        let project_id = project.unwrap_or_else(|| format!("{work_id}_{name}"));
        Ok((work_id, project_id, edit))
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
        match parse_work_document(&text)? {
            ParsedWork::Legacy(raw) => {
                Self::load_legacy(root, config, config_file_sha256, *raw, mode)
            }
            ParsedWork::V1(raw) => Self::load_v1(root, config, config_file_sha256, *raw, mode),
        }
    }

    fn load_v1(
        root: &Path,
        config: PathBuf,
        config_file_sha256: ContentHash,
        raw: RawWorkV1,
        mode: InputMode<'_>,
    ) -> io::Result<Self> {
        let (resolved_settings, provenance, _) = resolve_v1_settings(root, &raw)?;
        let work_mode = match mode {
            InputMode::Edit => WorkMode::Edit(ParsedWork::V1(Box::new(raw.clone()))),
            InputMode::Intake { .. } => WorkMode::Intake,
            InputMode::Final { .. } => WorkMode::Final,
        };
        let intake = matches!(mode, InputMode::Intake { .. });
        let marker_detection = raw.recording.as_ref().and_then(|r| r.marker_detection);
        if !intake {
            if let Some(settings) = marker_detection {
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
            let track = Track {
                project_id,
                script,
                audio,
                speaker: None,
                voices,
                se_interpretation: None,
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
        let se_libraries = if matches!(mode, InputMode::Edit) {
            resolve_v1_se_libraries(root, &raw)?
        } else {
            Vec::new()
        };
        let loaded_libraries = load_se_libraries(&se_libraries)?;
        let categories = merge_se_library_categories(&loaded_libraries);
        let project = project_config_from_resolved(&resolved_settings, &categories, None)?;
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
            root,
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
            profile: Profile::DistributedDefault,
            discontinuous_pause_s,
            marker_detection: if intake { None } else { marker_detection },
            resolved_settings,
            provenance,
            stage_hashes,
            cast: raw.cast,
            se_libraries,
            work_root: root.to_path_buf(),
            schema_v1: true,
        })
    }

    fn load_legacy(
        root: &Path,
        config: PathBuf,
        config_file_sha256: ContentHash,
        raw: RawWork,
        mode: InputMode<'_>,
    ) -> io::Result<Self> {
        let work_mode = match mode {
            InputMode::Edit => WorkMode::Edit(ParsedWork::Legacy(Box::new(raw.clone()))),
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
        let project = super::profile::load_project(root, None)?;
        let mut resolved_settings =
            ResolvedSettings::from_preset(Preset::Default, default_retake_markers()?);
        if let Some(markers) = &project.settings.structure.retake.markers {
            resolved_settings.analysis.retake_markers = markers.clone();
        }
        resolved_settings.analysis.asr_prompt = project.settings.gemini_prompt.clone();
        resolved_settings.analysis.reading_aliases = project.settings.reading_aliases.clone();
        resolved_settings.analysis.nonverbal.labels = project.settings.nonverbal.labels.clone();
        resolved_settings.analysis.nonverbal.cues = project.settings.nonverbal.cues.clone();
        resolved_settings.analysis.nonverbal.tokens = project.settings.nonverbal.tokens.clone();
        resolved_settings.analysis.nonverbal.patterns = project.settings.nonverbal.patterns.clone();
        resolved_settings.editing.pause = match normalized_pause {
            Some(PauseBoundsConfig { min_s, max_s }) => PauseParams {
                min_s: Some(min_s),
                max_s: Some(max_s),
            },
            None => PauseParams::default(),
        };
        resolved_settings.editing.voice.overlay_gain_db = raw.overlay_gain_db.unwrap_or(0.0);
        resolved_settings.editing.se.continuous_onset =
            continuous_onset_to_foundation(raw.continuous_se_onset);
        if let Some(limit) = project.settings.local_voice_diff_lu {
            resolved_settings.qc.local_voice_diff_lu = limit;
        }
        if let Some(limit) = project.settings.cross_track_diff_lu {
            resolved_settings.qc.cross_track_diff_lu = limit;
        }
        let stage_hashes = legacy_stage_hashes(&config_sha256, &resolved_settings)?;
        Ok(Self {
            project: project.into(),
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
            resolved_settings,
            provenance: ConfigProvenance::default(),
            stage_hashes,
            cast: BTreeMap::new(),
            se_libraries: Vec::new(),
            work_root: root.to_path_buf(),
            schema_v1: false,
        })
    }
}
