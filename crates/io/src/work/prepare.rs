use super::{
    hash_analysis_config_for_track, ContinuousSeOnset, SeLabelGainError, SeLabelGainErrorKind,
    Track, Work,
};
use crate::{
    invalid, observation_cache::ObservationCache, script::BlockKind, se::SePreparationCache,
    snapshot::VerifiedAudioRegistry,
};
use otohane_plan::{
    se::{GainDb, SePlacementId},
    snapshot::ContentHash,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

fn validate_label_override_usage(
    track_name: &str,
    labels_in_overrides: &BTreeSet<String>,
    labels: Option<&crate::se::Labels>,
    used_labels: &BTreeSet<String>,
) -> io::Result<()> {
    for label in labels_in_overrides {
        let known = labels.is_some_and(|labels| labels.bindings.contains_key(label));
        let kind = if !known {
            Some(SeLabelGainErrorKind::UnknownLabel)
        } else if !used_labels.contains(label) {
            Some(SeLabelGainErrorKind::UnusedLabel)
        } else {
            None
        };
        if let Some(kind) = kind {
            return Err(SeLabelGainError {
                track: track_name.to_owned(),
                label: label.clone(),
                kind,
            }
            .into_io_error());
        }
    }
    Ok(())
}

fn hash_se_catalog(
    catalog: Option<&Path>,
    se_libraries: &[PathBuf],
) -> io::Result<Option<ContentHash>> {
    use crate::se::library::{AssetsSource, LoadedSeLibrary, SoundsSource};

    if se_libraries.is_empty() {
        return catalog.map(crate::snapshot::hash_path).transpose();
    }
    let canonical_or_raw = |p: &Path| {
        crate::filesystem::resolve_input(p)
            .and_then(std::fs::canonicalize)
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut library_entries = Vec::with_capacity(se_libraries.len());
    let mut covered_paths = BTreeSet::new();
    for lib_path in se_libraries {
        let loaded = LoadedSeLibrary::load_for_work(lib_path)?;
        covered_paths.insert(canonical_or_raw(lib_path));
        covered_paths.insert(canonical_or_raw(&loaded.manifest_path));
        let manifest_sha = crate::snapshot::hash_path(&loaded.manifest_path)?.to_hex();
        let assets_sha = match &loaded.manifest.assets {
            AssetsSource::File(rel) => {
                Some(crate::snapshot::hash_path(&loaded.root_dir.join(rel))?.to_hex())
            }
            AssetsSource::Inline(_) => None,
        };
        let sounds_sha = match &loaded.manifest.sounds {
            Some(SoundsSource::File(rel)) => {
                Some(crate::snapshot::hash_path(&loaded.root_dir.join(rel))?.to_hex())
            }
            Some(SoundsSource::Inline(_)) | None => None,
        };
        library_entries.push((manifest_sha, assets_sha, sounds_sha));
    }
    let extra_catalog = match catalog {
        Some(path) if !covered_paths.contains(&canonical_or_raw(path)) => {
            Some(crate::snapshot::hash_path(path)?.to_hex())
        }
        _ => None,
    };
    let bytes = crate::settings_hash::canonical_bytes(&(extra_catalog, library_entries))?;
    Ok(Some(crate::settings_hash::domain_hash(
        b"otohane.se-libraries-catalog.v1\0",
        &bytes,
    )))
}

fn cue_layer_count(
    cue_id: &str,
    binding: &crate::se::Binding,
    rate: otohane_plan::time::SampleRate,
) -> io::Result<usize> {
    match &binding.material {
        crate::se::Material::Asset(_) => Ok(1),
        crate::se::Material::Patterns(patterns) => {
            let candidates = patterns
                .iter()
                .map(|pattern| {
                    pattern
                        .iter()
                        .enumerate()
                        .map(|(index, input)| {
                            let source_rate = otohane_plan::time::SampleRate::new(input.asset.rate)
                                .map_err(invalid)?;
                            let frames = input
                                .end
                                .checked_sub(input.start)
                                .ok_or_else(|| invalid("inverted SE layer source range"))?;
                            let length = otohane_plan::se::resampled_length(
                                i64::try_from(frames).map_err(invalid)?,
                                source_rate,
                                rate,
                            )
                            .map_err(invalid)?;
                            Ok(crate::se_recipe_length::LayerFrames::new(
                                input.at_s.to_frame(rate.hz())?,
                                length,
                                index,
                            ))
                        })
                        .collect::<io::Result<Vec<_>>>()
                })
                .collect::<io::Result<Vec<_>>>()?;
            let to_frames = |seconds: Option<&crate::se::Seconds>| -> io::Result<Option<i64>> {
                seconds
                    .map(|s| i64::try_from(s.to_frame(rate.hz())?).map_err(invalid))
                    .transpose()
            };
            let target = to_frames(binding.default_length_s.as_ref())?;
            let gap = to_frames(binding.repeat_gap_s.as_ref())?;
            let (_, fitted) =
                crate::se_recipe_length::fit_recipe(&candidates, target, gap, rate.hz(), cue_id)?;
            Ok(fitted.len())
        }
    }
}

fn collect_anchor_to_cue_ids(
    script_path: &Path,
    cast: Option<&BTreeMap<String, otohane_foundation::config::CastMember>>,
    script: &crate::script::Script,
) -> io::Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    let inspect = crate::script::Script::inspect(script_path, cast)?;
    let mut se_lines_iter = script.lines.iter().filter(|line| {
        matches!(
            line.kind,
            crate::script::LineKind::Se {
                mode: crate::script::CueMode::OneShot | crate::script::CueMode::Start,
                ..
            }
        )
    });
    let mut inspect_se_anchors = Vec::new();
    for node in &inspect.timeline {
        if let Some(se) = node.get("se") {
            let action = se.get("action").and_then(|v| v.as_str());
            if matches!(action, Some("once" | "stream_start")) {
                let id = se.get("id").and_then(|v| v.as_str()).map(str::to_owned);
                let anchor = se
                    .get("anchor_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
                inspect_se_anchors.push((id, anchor));
            }
        }
        if let Some(events) = node.get("se_events").and_then(|v| v.as_array()) {
            for ev in events {
                let action = ev.get("action").and_then(|v| v.as_str());
                if matches!(action, Some("once" | "stream_start")) {
                    let id = ev.get("id").and_then(|v| v.as_str()).map(str::to_owned);
                    let anchor = ev
                        .get("anchor_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned);
                    inspect_se_anchors.push((id, anchor));
                }
            }
        }
        if let Some(lines) = node.get("lines").and_then(|v| v.as_array()) {
            for line in lines {
                if let Some(events) = line.get("se_events").and_then(|v| v.as_array()) {
                    for ev in events {
                        let action = ev.get("action").and_then(|v| v.as_str());
                        if matches!(action, Some("once" | "stream_start")) {
                            let id = ev.get("id").and_then(|v| v.as_str()).map(str::to_owned);
                            let anchor = ev
                                .get("anchor_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_owned);
                            inspect_se_anchors.push((id, anchor));
                        }
                    }
                }
            }
        }
    }
    for (inspect_id, anchor) in inspect_se_anchors {
        let Some(script_line) = se_lines_iter.next() else {
            break;
        };
        if let Some(anchor_id) = anchor {
            map.insert(anchor_id, script_line.id.clone());
        }
        if let Some(id) = inspect_id {
            map.entry(id).or_insert_with(|| script_line.id.clone());
        }
    }
    Ok(map)
}

struct ResolvedDecisionSeOverrides {
    cue_gains: BTreeMap<String, GainDb>,
    override_labels: BTreeSet<String>,
    cue_pans: BTreeMap<String, otohane_plan::se::Pan>,
    label_pans: BTreeMap<String, otohane_plan::se::Pan>,
}

fn resolve_cue_pans(
    script: &crate::script::Script,
    resolved: &ResolvedDecisionSeOverrides,
) -> BTreeMap<String, otohane_plan::se::Pan> {
    let mut pans = resolved.cue_pans.clone();
    for line in &script.lines {
        if let crate::script::LineKind::Se {
            label,
            mode: crate::script::CueMode::OneShot | crate::script::CueMode::Start,
            ..
        } = &line.kind
        {
            if let Some(&pan) = resolved.label_pans.get(label) {
                pans.entry(line.id.clone()).or_insert(pan);
            }
        }
    }
    pans
}

fn verify_recording_dialogue_fingerprint(
    track: &Track,
    cast: Option<&BTreeMap<String, otohane_foundation::config::CastMember>>,
    decisions: Option<&otohane_plan::edit::TrackDecisions>,
) -> io::Result<()> {
    let Some(expected) =
        decisions.and_then(|d| d.script_bindings.recording_dialogue_sha256.as_deref())
    else {
        return Ok(());
    };
    let inspected = crate::script::Script::inspect(&track.script, cast)?;
    let actual = crate::script::txt::dialogue_fingerprint(&inspected);
    if actual != expected {
        return Err(invalid(format!(
            "track {}: post-recording dialogue modification is not permitted (recording_dialogue_sha256 mismatch: expected {expected}, actual {actual})",
            track.name
        )));
    }
    Ok(())
}

fn apply_decision_se_overrides(
    track: &Track,
    cast: Option<&BTreeMap<String, otohane_foundation::config::CastMember>>,
    script: &crate::script::Script,
    decisions: Option<&otohane_plan::edit::TrackDecisions>,
    se_gain_adjustments: &mut BTreeMap<SePlacementId, GainDb>,
    se_label_gain_adjustments: &mut BTreeMap<String, GainDb>,
) -> io::Result<ResolvedDecisionSeOverrides> {
    let mut resolved = ResolvedDecisionSeOverrides {
        cue_gains: BTreeMap::new(),
        override_labels: se_label_gain_adjustments.keys().cloned().collect(),
        cue_pans: BTreeMap::new(),
        label_pans: BTreeMap::new(),
    };
    let Some(decisions) = decisions else {
        return Ok(resolved);
    };
    if decisions.se_overrides.is_empty() {
        return Ok(resolved);
    }
    let anchor_map = collect_anchor_to_cue_ids(&track.script, cast, script)?;
    let cue_ids: BTreeSet<&str> = script
        .lines
        .iter()
        .filter(|line| {
            matches!(
                line.kind,
                crate::script::LineKind::Se {
                    mode: crate::script::CueMode::OneShot | crate::script::CueMode::Start,
                    ..
                }
            )
        })
        .map(|line| line.id.as_str())
        .collect();
    let mut seen_placements: BTreeSet<String> = BTreeSet::new();
    let mut seen_cues: BTreeSet<String> = BTreeSet::new();
    let mut seen_labels: BTreeSet<String> = BTreeSet::new();
    let mut placement_cues: BTreeSet<String> = BTreeSet::new();
    for (key, item) in &decisions.se_overrides {
        let gain = item
            .gain_db
            .map(|db| {
                GainDb::new(crate::settings_hash::normalize_zero(db)).map_err(|error| {
                    invalid(format!(
                        "track {}: se_overrides.{key} gain: {error}",
                        track.name
                    ))
                })
            })
            .transpose()?;
        let pan = item
            .pan
            .map(|value| {
                otohane_plan::se::Pan::new(crate::settings_hash::normalize_zero(value)).map_err(
                    |error| {
                        invalid(format!(
                            "track {}: se_overrides.{key} pan: {error}",
                            track.name
                        ))
                    },
                )
            })
            .transpose()?;
        let placement_cue = key
            .strip_prefix("se:")
            .and_then(|rest| rest.rsplit_once(':'))
            .filter(|(_, layer)| layer.parse::<usize>().is_ok())
            .map(|(cue, _)| cue);
        if let Some(cue) = placement_cue {
            if !cue_ids.contains(cue) {
                return Err(invalid(format!(
                    "SE gain adjustment names an unknown placement: {key}"
                )));
            }
            if !seen_placements.insert(key.clone()) {
                return Err(invalid(format!(
                    "track {}: duplicate se_overrides target placement: {key}",
                    track.name
                )));
            }
            placement_cues.insert(cue.to_owned());
            if let Some(gain) = gain {
                se_gain_adjustments.insert(SePlacementId::new(key.clone()).map_err(invalid)?, gain);
            }
            if let Some(pan) = pan {
                if resolved.cue_pans.insert(cue.to_owned(), pan).is_some() {
                    return Err(invalid(format!(
                        "track {}: conflicting pan overrides for SE cue: {cue}",
                        track.name
                    )));
                }
            }
            continue;
        }
        let resolved_cue = item
            .anchor_id
            .as_deref()
            .and_then(|anchor| anchor_map.get(anchor))
            .or_else(|| anchor_map.get(key))
            .or_else(|| {
                decisions
                    .script_bindings
                    .se_ids
                    .get(key)
                    .filter(|mapped| cue_ids.contains(mapped.as_str()))
            })
            .cloned()
            .or_else(|| cue_ids.contains(key.as_str()).then(|| key.clone()));
        if let Some(cue_id) = resolved_cue {
            if !seen_cues.insert(cue_id.clone()) {
                return Err(invalid(format!(
                    "track {}: duplicate se_overrides target cue: {cue_id}",
                    track.name
                )));
            }
            if let Some(gain) = gain {
                resolved.cue_gains.insert(cue_id.clone(), gain);
            }
            if let Some(pan) = pan {
                if resolved.cue_pans.insert(cue_id.clone(), pan).is_some() {
                    return Err(invalid(format!(
                        "track {}: conflicting pan overrides for SE cue: {cue_id}",
                        track.name
                    )));
                }
            }
        } else if item.anchor_id.is_none() {
            let norm_label = crate::se::label(&item.label);
            if norm_label.is_empty() {
                return Err(invalid(format!(
                    "track {}: se_overrides.{key} has an empty SE label",
                    track.name
                )));
            }
            if !seen_labels.insert(norm_label.clone()) {
                return Err(invalid(format!(
                    "track {}: duplicate se_overrides target label: {norm_label:?}",
                    track.name
                )));
            }
            resolved.override_labels.insert(norm_label.clone());
            if let Some(gain) = gain {
                se_label_gain_adjustments.insert(norm_label.clone(), gain);
            }
            if let Some(pan) = pan {
                resolved.label_pans.insert(norm_label, pan);
            }
        } else {
            return Err(invalid(format!(
                "track {}: se_overrides.{key} names an unknown placement or anchor",
                track.name
            )));
        }
    }
    for cue in &seen_cues {
        if placement_cues.contains(cue) {
            return Err(invalid(format!(
                "track {}: se_overrides mixes placement and cue-level overrides for cue {cue}",
                track.name
            )));
        }
    }
    Ok(resolved)
}

pub struct PreparationContext {
    observation_cache: ObservationCache,
    pub(crate) audio_files: VerifiedAudioRegistry,
    pub(crate) se: SePreparationCache,
}

impl PreparationContext {
    pub fn new(cache: Option<ObservationCache>) -> Self {
        Self {
            observation_cache: cache.unwrap_or_else(ObservationCache::discover),
            audio_files: VerifiedAudioRegistry::default(),
            se: SePreparationCache::default(),
        }
    }

    pub fn observation_cache(&self) -> &ObservationCache {
        &self.observation_cache
    }

    pub fn load_catalog(
        &self,
        path: &Path,
        labels: &Path,
    ) -> io::Result<Arc<Vec<crate::se::CatalogEntry>>> {
        self.se.catalog(path, labels)
    }

    pub fn verified_sources(&self) -> &VerifiedAudioRegistry {
        &self.audio_files
    }

    pub fn verify_track_audio(
        &self,
        track: &Track,
        snapshot: &otohane_plan::snapshot::InputSnapshot,
    ) -> io::Result<()> {
        use otohane_plan::snapshot::AudioRole;
        for (role, path) in [
            (AudioRole::Edit, Some(&track.audio.edit)),
            (AudioRole::Delivery, track.audio.delivery.as_ref()),
            (AudioRole::Processed, track.audio.processed.as_ref()),
            (AudioRole::Marker, track.audio.marker.as_ref()),
        ] {
            if let (Some(path), Some(audio)) = (path, snapshot.audio(role)) {
                self.audio_files.verify(path, audio.sha256())?;
            }
        }
        Ok(())
    }

    pub fn verify_se_assets(&self, prepared: &PreparedTrack) -> io::Result<()> {
        let mut seen = BTreeSet::new();
        for asset in prepared.labels.iter().flat_map(crate::se::Labels::assets) {
            if seen.insert((&asset.path, &asset.sha256)) {
                self.audio_files.verify(
                    &asset.path,
                    ContentHash::parse_hex(&asset.sha256).map_err(invalid)?,
                )?;
            }
        }
        Ok(())
    }
}

pub struct PrepareOptions<'a> {
    pub clock_id: u64,
    pub profile: crate::snapshot::ProfileInput,
    pub catalog_path: Option<PathBuf>,
    pub catalog: &'a [crate::se::CatalogEntry],
    pub sync_profile: Option<otohane_dsp::synchronization::SyncProfile>,
}
pub struct PreparedTrack {
    pub project: std::sync::Arc<otohane_foundation::config::ProjectConfig>,
    pub edit_audio: PathBuf,
    pub snapshot: otohane_plan::snapshot::InputSnapshot,
    pub processed_sync: Option<crate::snapshot::ProcessedSyncEvidence>,
    pub script: crate::script::Script,
    pub labels: Option<crate::se::Labels>,
    pub continuous_se_onset: ContinuousSeOnset,
    pub se_gain_adjustments: BTreeMap<SePlacementId, GainDb>,
    pub se_label_gain_adjustments: BTreeMap<String, GainDb>,
    pub se_pan_adjustments: BTreeMap<String, otohane_plan::se::Pan>,
    pub build_settings_sha256: ContentHash,
    #[doc(hidden)]
    pub config_file_sha256: ContentHash,
}
impl PreparedTrack {
    pub fn verify_reusable_inputs(
        &self,
        work: &Work,
        track: &Track,
        profile: &crate::snapshot::ProfileInput,
        catalog: Option<&Path>,
    ) -> io::Result<()> {
        use crate::snapshot::hash_path;
        use otohane_plan::snapshot::ContentHash;

        let binding = self.snapshot.source_binding();
        if binding.work_id().as_str() != work.work_id {
            return Err(invalid("prepared work config binding changed"));
        }
        if binding.track_id().as_str() != track.name {
            return Err(invalid("prepared track binding changed"));
        }
        let expected_profile = self.snapshot.profile();
        if expected_profile.id().as_str() != profile.id
            || expected_profile.version() != profile.version
            || expected_profile.hash() != profile.hash
        {
            return Err(invalid("prepared profile identity changed"));
        }

        let verify = |role: &str,
                      path: Option<&Path>,
                      expected: Option<ContentHash>,
                      allow_missing: bool,
                      hash: fn(&Path) -> io::Result<ContentHash>| {
            let actual = match path.map(hash).transpose() {
                Ok(hash) => hash,
                Err(error) if error.kind() == io::ErrorKind::NotFound && allow_missing => None,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Err(invalid(format!("prepared {role} disappeared")));
                }
                Err(error) => return Err(error),
            };
            if actual != expected {
                return Err(invalid(format!("prepared {role} changed")));
            }
            Ok(())
        };
        let actual_config = match hash_analysis_config_for_track(&work.config, &track.name) {
            Ok(hash) => hash,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid("prepared work config disappeared"));
            }
            Err(error) => return Err(error),
        };
        if actual_config != self.snapshot.config() {
            return Err(invalid("prepared work config changed"));
        }
        verify(
            "script",
            Some(&track.script),
            Some(self.snapshot.script()),
            false,
            hash_path,
        )?;
        verify(
            "SE labels",
            work.se_labels.as_deref(),
            self.snapshot.se_labels(),
            false,
            crate::se::hash_analysis_labels,
        )?;
        let actual_catalog = match hash_se_catalog(catalog, &work.se_libraries) {
            Ok(hash) => hash,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(invalid("prepared SE catalog disappeared"));
            }
            Err(error) => return Err(error),
        };
        if actual_catalog != self.snapshot.se_catalog() {
            return Err(invalid("prepared SE catalog changed"));
        }
        Ok(())
    }

    pub fn load_build_work(&self, root: &Path) -> io::Result<Work> {
        let work = Work::load(root)?;
        if work.config_file_sha256 != self.config_file_sha256 {
            return Err(invalid("work settings changed during build preparation"));
        }
        Ok(work)
    }

    pub fn se_asset(&self, id: &str) -> Option<&crate::se::Asset> {
        self.labels.as_ref()?.assets().find(|asset| asset.id == id)
    }
}

impl Work {
    pub fn prepare_track(
        &self,
        track_name: &str,
        options: PrepareOptions<'_>,
    ) -> io::Result<PreparedTrack> {
        let context = PreparationContext::new(None);
        self.prepare_track_with_context(track_name, options, &context)
    }

    pub fn prepare_track_with_context(
        &self,
        track_name: &str,
        options: PrepareOptions<'_>,
        context: &PreparationContext,
    ) -> io::Result<PreparedTrack> {
        let track = self
            .tracks
            .iter()
            .find(|t| t.name == track_name)
            .ok_or_else(|| invalid("unknown track"))?;
        self.prepare_lane(track, options, context)
    }

    pub fn prepare_lane(
        &self,
        track: &Track,
        options: PrepareOptions<'_>,
        context: &PreparationContext,
    ) -> io::Result<PreparedTrack> {
        let track_name = &track.name;
        use crate::{
            script::{CueMode, LineKind, Script},
            se::{Labels, Material},
            snapshot::{load_snapshot, AudioInput, LoadedSnapshot, ProcessedInput, SnapshotInput},
        };
        let item = |role: &str, path: &PathBuf| AudioInput {
            id: format!("{}:{role}", track.project_id),
            path: path.clone(),
        };
        let processed = match (&track.audio.processed, options.sync_profile) {
            (Some(path), Some(sync_profile)) => Some(ProcessedInput {
                audio: item("processed", path),
                sync_profile,
            }),
            (Some(_), None) => {
                return Err(invalid(
                    "processed audio requires a calibrated synchronization profile",
                ))
            }
            (None, Some(_)) => {
                return Err(invalid(
                    "synchronization profile supplied without processed audio",
                ))
            }
            (None, None) => None,
        };
        let cast = (!self.cast.is_empty()).then_some(&self.cast);
        let mut script = if !matches!(self.mode, super::WorkMode::Edit(_)) {
            Script::load_without_se(&track.script)?
        } else {
            Script::load_with_cast(&track.script, cast)?
        };
        if !track.voices.is_empty() {
            let expected = script.speakers()?;
            if track.voices.keys().ne(expected.iter()) {
                return Err(invalid(format!("track {track_name}: script speakers {expected:?} differ from voice bindings {:?}", track.voices.keys())));
            }
            if track.speaker.is_none() && track.voices.len() > 1 {
                return Err(invalid(
                    "multiple voice bindings require per-speaker timeline preparation",
                ));
            }
        }
        if track.speaker.is_none()
            && script.compiled.as_ref().is_some_and(|doc| {
                doc.input_blocks().any(|(kind, _)| {
                    matches!(
                        kind,
                        BlockKind::ParallelGroup | BlockKind::Unison | BlockKind::BedStart
                    )
                })
            })
        {
            return Err(invalid(
                "parallel, unison and bed rendering requires per-speaker voice lanes",
            ));
        }
        let track_decisions = super::load_track_decisions(&self.work_root, &track.name)?;
        verify_recording_dialogue_fingerprint(track, cast, track_decisions.as_ref())?;
        let mut se_gain_adjustments = track.se_gain_adjustments.clone();
        let mut se_label_gain_adjustments = track.se_label_gain_adjustments.clone();
        let decision_overrides = if matches!(self.mode, super::WorkMode::Edit(_)) {
            apply_decision_se_overrides(
                track,
                cast,
                &script,
                track_decisions.as_ref(),
                &mut se_gain_adjustments,
                &mut se_label_gain_adjustments,
            )?
        } else {
            ResolvedDecisionSeOverrides {
                cue_gains: BTreeMap::new(),
                override_labels: se_label_gain_adjustments.keys().cloned().collect(),
                cue_pans: BTreeMap::new(),
                label_pans: BTreeMap::new(),
            }
        };
        for placement in se_gain_adjustments.keys() {
            let cue = placement
                .as_str()
                .strip_prefix("se:")
                .and_then(|id| id.rsplit_once(':'))
                .filter(|(_, layer)| layer.parse::<usize>().is_ok())
                .map(|(cue, _)| cue);
            if !script.lines.iter().any(|line| {
                Some(line.id.as_str()) == cue
                    && matches!(
                        line.kind,
                        LineKind::Se {
                            mode: CueMode::Start | CueMode::OneShot,
                            ..
                        }
                    )
            }) {
                return Err(invalid(format!(
                    "SE gain adjustment names an unknown placement: {}",
                    placement.as_str()
                )));
            }
        }
        let loaded_libraries = super::config::load_se_libraries(&self.se_libraries)?;
        let library_entries =
            crate::se::library::collect_library_catalog_entries(&loaded_libraries)?;
        let mut entries: Vec<crate::se::CatalogEntry> = options.catalog.to_vec();
        let mut seen_entries: BTreeSet<String> = entries.iter().map(|e| e.id.clone()).collect();
        for entry in library_entries {
            if seen_entries.insert(entry.id.clone()) {
                entries.push(entry);
            }
        }
        let mut labels = self
            .se_labels
            .as_deref()
            .map(|path| {
                Labels::load_in_work_with_cache(path, &self.work_root, &entries, &context.se)
            })
            .transpose()?
            .map(|labels| (*labels).clone());
        if let Some(labels) = &mut labels {
            labels.apply_library_gain_references(&loaded_libraries)?;
        }
        let effective_catalog_path = options
            .catalog_path
            .clone()
            .or_else(|| self.se_libraries.first().cloned());
        let catalog_hash = hash_se_catalog(options.catalog_path.as_deref(), &self.se_libraries)?;
        let mut checked_loops = std::collections::BTreeSet::new();
        let mut used_labels = BTreeSet::new();
        let mut cue_labels: BTreeMap<String, String> = BTreeMap::new();
        for line in &script.lines {
            if let LineKind::Se { label, mode, .. } = &line.kind {
                if *mode == CueMode::Stop {
                    continue;
                }
                let binding = labels
                    .as_ref()
                    .and_then(|labels| labels.bindings.get(label))
                    .ok_or_else(|| {
                        if decision_overrides.override_labels.contains(label) {
                            SeLabelGainError {
                                track: track.name.clone(),
                                label: label.clone(),
                                kind: SeLabelGainErrorKind::UnknownLabel,
                            }
                            .into_io_error()
                        } else {
                            invalid(format!(
                                "line {}: unbound required SE: {label}",
                                line.line_number
                            ))
                        }
                    })?;
                used_labels.insert(label.clone());
                cue_labels.insert(line.id.clone(), label.clone());
                if *mode == CueMode::Start {
                    let Material::Asset(layer) = &binding.material else {
                        return Err(invalid(format!(
                            "line {}, {label:?}: continuous SE cannot use one-shot patterns",
                            line.line_number
                        )));
                    };
                    if checked_loops.insert((&layer.asset.id, layer.start, layer.end)) {
                        crate::se::inspect_loop_cached(layer, &context.se).map_err(|e| {
                            invalid(format!("行 {} 継続SE「{label}」: {e}", line.line_number))
                        })?;
                    }
                }
            }
        }
        validate_label_override_usage(
            &track.name,
            &decision_overrides.override_labels,
            labels.as_ref(),
            &used_labels,
        )?;
        let bound_assets: BTreeMap<_, _> = labels
            .iter()
            .flat_map(Labels::assets)
            .map(|asset| (asset.id.clone(), asset))
            .collect();
        let se_assets = bound_assets
            .values()
            .map(|a| AudioInput {
                id: a.id.clone(),
                path: a.path.clone(),
            })
            .collect();
        for asset in bound_assets.values() {
            if let Ok(verified) = context.se.verified_asset(asset) {
                let hash = ContentHash::parse_hex(&verified.asset.sha256).map_err(invalid)?;
                context
                    .audio_files
                    .register_known(verified.info, hash, &verified.stamp)?;
            } else {
                let hash = ContentHash::parse_hex(&asset.sha256).map_err(invalid)?;
                context.audio_files.verify(&asset.path, hash)?;
            }
        }
        let LoadedSnapshot {
            snapshot,
            processed_sync,
            se_asset_hashes,
        } = load_snapshot(
            &SnapshotInput {
                work_id: self.work_id.clone(),
                track_id: track.name.clone(),
                clock_id: options.clock_id,
                edit: item("edit", &track.audio.edit),
                delivery: track.audio.delivery.as_ref().map(|p| item("delivery", p)),
                processed,
                marker: track.audio.marker.as_ref().map(|p| item("marker", p)),
                config: self.config.clone(),
                script: track.script.clone(),
                profile: options.profile,
                se_labels: self.se_labels.clone(),
                se_assets,
                se_asset_categories: bound_assets
                    .iter()
                    .filter_map(|(id, asset)| Some((id.clone(), asset.category_id.clone()?)))
                    .collect(),
                se_catalog: effective_catalog_path,
            },
            &context.audio_files,
            &context.observation_cache,
            labels
                .as_ref()
                .map(|labels| ContentHash::parse_hex(&labels.sha256))
                .transpose()
                .map_err(invalid)?,
            catalog_hash,
        )?;
        let rate = snapshot.bundle().clock().rate();
        for (cue_id, &gain) in &decision_overrides.cue_gains {
            let count = match (cue_labels.get(cue_id), labels.as_ref()) {
                (Some(label_name), Some(labels)) => match labels.bindings.get(label_name) {
                    Some(binding) => cue_layer_count(cue_id, binding, rate)?,
                    None => 1,
                },
                _ => 1,
            };
            for layer_index in 0..count {
                se_gain_adjustments.insert(
                    SePlacementId::new(format!("se:{cue_id}:{layer_index}")).map_err(invalid)?,
                    gain,
                );
            }
        }
        let expected_track_config = self.analysis_config_for_track(&track.name)?;
        if snapshot.config() != expected_track_config
            || snapshot.script().to_hex() != script.sha256
            || snapshot.se_labels().map(|h| h.to_hex()) != labels.as_ref().map(|l| l.sha256.clone())
        {
            return Err(invalid("work input changed during loading"));
        }
        for asset in bound_assets.values() {
            if se_asset_hashes
                .get(&asset.id)
                .map(|hash| hash.to_hex())
                .as_deref()
                != Some(asset.sha256.as_str())
            {
                return Err(invalid("SE asset changed during loading"));
            }
        }
        let se_pan_adjustments = resolve_cue_pans(&script, &decision_overrides);
        let build_settings_sha256 =
            self.build_settings_for_track(&track.name, labels.as_ref(), &used_labels)?;
        if let Some(speaker) = &track.speaker {
            script.retain_voice(speaker)?;
        }
        Ok(PreparedTrack {
            project: self.project.clone(),
            edit_audio: track.audio.edit.clone(),
            snapshot,
            processed_sync,
            script,
            labels,
            continuous_se_onset: self.continuous_se_onset,
            se_gain_adjustments,
            se_label_gain_adjustments,
            se_pan_adjustments,
            build_settings_sha256,
            config_file_sha256: self.config_file_sha256,
        })
    }

    pub fn se_pan_adjustments(
        &self,
        track: &Track,
        script: &crate::script::Script,
    ) -> io::Result<BTreeMap<String, otohane_plan::se::Pan>> {
        if !matches!(self.mode, super::WorkMode::Edit(_)) {
            return Ok(BTreeMap::new());
        }
        let cast = (!self.cast.is_empty()).then_some(&self.cast);
        let track_decisions = super::load_track_decisions(&self.work_root, &track.name)?;
        let mut gains = BTreeMap::new();
        let mut label_gains = BTreeMap::new();
        let resolved = apply_decision_se_overrides(
            track,
            cast,
            script,
            track_decisions.as_ref(),
            &mut gains,
            &mut label_gains,
        )?;
        Ok(resolve_cue_pans(script, &resolved))
    }
}

#[cfg(test)]
mod prepare_regression_tests {
    use super::*;
    use crate::work::save_track_decisions;
    use otohane_plan::edit::{SeOverride, TrackDecisions};

    fn write_wav(path: &Path, frames: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let samples = vec![10_000_i32; frames];
        otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
    }

    #[test]
    fn se_overrides_validate_pan_only_reject_duplicates_and_cover_multi_layer_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_wav(&root.join("Tr1.wav"), 48_000);
        write_wav(&root.join("se/a.wav"), 4_800);
        write_wav(&root.join("se/b.wav"), 4_800);
        std::fs::write(
            root.join("Tr1.txt"),
            "こんにちは。\n[SE: 複合]{id=combo-1}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  複合:\n",
                "    patterns:\n",
                "      - layers:\n",
                "          - { path: se/a.wav, range_s: [0.0, 0.05], at_s: 0.0 }\n",
                "          - { path: se/b.wav, range_s: [0.0, 0.05], at_s: 0.02 }\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "se: { labels: se_labels.yaml }\n",
                "tracks: [Tr1]\n",
            ),
        )
        .unwrap();

        let prepare = || {
            let work = Work::load(root).unwrap();
            let profile = crate::snapshot::ProfileInput::from_work(&work).unwrap();
            work.prepare_track(
                "Tr1",
                PrepareOptions {
                    clock_id: 1,
                    profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
        };

        let mut multi_layer = TrackDecisions::default();
        multi_layer.se_overrides.insert(
            "combo-1".into(),
            SeOverride {
                label: "複合".into(),
                anchor_id: Some("combo-1".into()),
                context_fingerprint: "fp-1".into(),
                gain_db: Some(-3.0),
                pan: Some(0.5),
            },
        );
        save_track_decisions(root, "Tr1", &multi_layer).unwrap();
        let prepared = prepare().unwrap();
        let cue_id = prepared
            .script
            .lines
            .iter()
            .find(|line| matches!(line.kind, crate::script::LineKind::Se { .. }))
            .unwrap()
            .id
            .clone();
        assert_eq!(
            prepared
                .se_gain_adjustments
                .get(&SePlacementId::new(format!("se:{cue_id}:0")).unwrap()),
            Some(&GainDb::new(-3.0).unwrap())
        );
        assert_eq!(
            prepared
                .se_gain_adjustments
                .get(&SePlacementId::new(format!("se:{cue_id}:1")).unwrap()),
            Some(&GainDb::new(-3.0).unwrap())
        );
        let work = Work::load(root).unwrap();
        let pans = work
            .se_pan_adjustments(&work.tracks[0], &prepared.script)
            .unwrap();
        assert_eq!(pans.get(&cue_id).map(|p| p.value()), Some(0.5));
        assert_eq!(prepared.se_pan_adjustments, pans);

        let mut bad_pan_only = TrackDecisions::default();
        bad_pan_only.se_overrides.insert(
            "missing-anchor".into(),
            SeOverride {
                label: "複合".into(),
                anchor_id: Some("missing-anchor".into()),
                context_fingerprint: "fp-2".into(),
                gain_db: None,
                pan: Some(-0.25),
            },
        );
        save_track_decisions(root, "Tr1", &bad_pan_only).unwrap();
        assert!(prepare().is_err());

        let mut duplicate_cue = TrackDecisions::default();
        duplicate_cue.se_overrides.insert(
            "k1".into(),
            SeOverride {
                label: "複合".into(),
                anchor_id: Some("combo-1".into()),
                context_fingerprint: "fp-1".into(),
                gain_db: Some(-2.0),
                pan: None,
            },
        );
        duplicate_cue.se_overrides.insert(
            "k2".into(),
            SeOverride {
                label: "複合".into(),
                anchor_id: Some("combo-1".into()),
                context_fingerprint: "fp-2".into(),
                gain_db: Some(-4.0),
                pan: None,
            },
        );
        save_track_decisions(root, "Tr1", &duplicate_cue).unwrap();
        assert!(prepare().is_err());
    }

    #[test]
    fn multi_library_catalog_and_sound_gain_ref_invalidate_hashes_and_reusable_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let lib1 = root.join("lib1");
        let wav1 = lib1.join("a.wav");
        write_wav(&wav1, 4_800);
        let sha1 = crate::snapshot::hash_path(&wav1).unwrap().to_hex();
        std::fs::write(
            lib1.join("assets.yaml"),
            format!("- id: a1\n  path: a.wav\n  sha256: {sha1}\n"),
        )
        .unwrap();
        std::fs::write(
            lib1.join("library.yaml"),
            "schema: otohane.se-library.v1\nid: lib1\nassets: assets.yaml\n",
        )
        .unwrap();

        let lib2 = root.join("lib2");
        let wav2 = lib2.join("b.wav");
        write_wav(&wav2, 4_800);
        let sha2 = crate::snapshot::hash_path(&wav2).unwrap().to_hex();
        std::fs::write(
            lib2.join("assets.yaml"),
            format!("- id: b1\n  path: b.wav\n  sha256: {sha2}\n"),
        )
        .unwrap();
        let write_sounds = |gain_ref: f64| {
            std::fs::write(
                lib2.join("sounds.yaml"),
                format!(
                    "- id: door_sound\n  names: [ドア]\n  mode: one_shot\n  asset: b1\n  range_s: [0.0, 0.05]\n  gain_db: -4.0\n  gain_reference_lufs: {gain_ref}\n"
                ),
            )
            .unwrap();
        };
        write_sounds(-28.0);
        std::fs::write(
            lib2.join("library.yaml"),
            "schema: otohane.se-library.v1\nid: lib2\nassets: assets.yaml\nsounds: sounds.yaml\n",
        )
        .unwrap();

        let work_dir = root.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        write_wav(&work_dir.join("Tr1.wav"), 48_000);
        std::fs::write(work_dir.join("Tr1.txt"), "こんにちは。\n[SE: ドア]\n").unwrap();
        std::fs::write(
            work_dir.join("se_labels.yaml"),
            "schema: otohane.se-labels.v1\nlabels:\n  ドア: { asset: b1, range_s: [0.0, 0.05], gain_db: -4.0 }\n",
        )
        .unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "se:\n",
                "  libraries: [../lib1/library.yaml, ../lib2/library.yaml]\n",
                "  labels: se_labels.yaml\n",
                "tracks: [Tr1]\n",
            ),
        )
        .unwrap();

        let work1 = Work::load(&work_dir).unwrap();
        let profile1 = crate::snapshot::ProfileInput::from_work(&work1).unwrap();
        let prepared1 = work1
            .prepare_track(
                "Tr1",
                PrepareOptions {
                    clock_id: 1,
                    profile: profile1.clone(),
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap();

        write_sounds(-24.0);
        assert!(prepared1
            .verify_reusable_inputs(&work1, &work1.tracks[0], &profile1, None)
            .is_err());
        let work2 = Work::load(&work_dir).unwrap();
        assert_ne!(work2.stage_hashes.build, work1.stage_hashes.build);
        let profile2 = crate::snapshot::ProfileInput::from_work(&work2).unwrap();
        let prepared2 = work2
            .prepare_track(
                "Tr1",
                PrepareOptions {
                    clock_id: 1,
                    profile: profile2,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap();
        assert_ne!(
            prepared2.snapshot.se_catalog(),
            prepared1.snapshot.se_catalog()
        );
        assert_ne!(
            prepared2.build_settings_sha256,
            prepared1.build_settings_sha256
        );
    }

    #[test]
    fn prepare_track_stores_cue_over_label_pan_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_wav(&root.join("Tr1.wav"), 48_000);
        write_wav(&root.join("se/a.wav"), 4_800);
        std::fs::write(
            root.join("Tr1.txt"),
            "こんにちは。\n[SE: 音]{id=cue-1}\n[SE: 音]{id=cue-2}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  音:\n",
                "    path: se/a.wav\n",
                "    range_s: [0.0, 0.05]\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "se: { labels: se_labels.yaml }\n",
                "tracks: [Tr1]\n",
            ),
        )
        .unwrap();

        let mut decisions = TrackDecisions::default();
        decisions.se_overrides.insert(
            "label-oto".into(),
            SeOverride {
                label: "音".into(),
                anchor_id: None,
                context_fingerprint: "fp-label".into(),
                gain_db: None,
                pan: Some(-0.4),
            },
        );
        decisions.se_overrides.insert(
            "cue-1".into(),
            SeOverride {
                label: "音".into(),
                anchor_id: Some("cue-1".into()),
                context_fingerprint: "fp-cue".into(),
                gain_db: None,
                pan: Some(0.6),
            },
        );
        save_track_decisions(root, "Tr1", &decisions).unwrap();

        let work = Work::load(root).unwrap();
        let profile = crate::snapshot::ProfileInput::from_work(&work).unwrap();
        let prepared = work
            .prepare_track(
                "Tr1",
                PrepareOptions {
                    clock_id: 1,
                    profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap();
        let se_ids: Vec<String> = prepared
            .script
            .lines
            .iter()
            .filter(|line| matches!(line.kind, crate::script::LineKind::Se { .. }))
            .map(|line| line.id.clone())
            .collect();
        assert_eq!(se_ids.len(), 2);
        assert_eq!(
            prepared
                .se_pan_adjustments
                .get(&se_ids[0])
                .map(|p| p.value()),
            Some(0.6)
        );
        assert_eq!(
            prepared
                .se_pan_adjustments
                .get(&se_ids[1])
                .map(|p| p.value()),
            Some(-0.4)
        );
    }

    #[test]
    fn prepare_track_rejects_mutated_dialogue_when_recording_fingerprint_is_bound() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_wav(&root.join("Tr1.wav"), 48_000);
        write_wav(&root.join("se/a.wav"), 4_800);
        std::fs::write(root.join("Tr1.txt"), "こんにちは。\nまたね。\n").unwrap();
        std::fs::write(
            root.join("se_labels.yaml"),
            concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  音:\n",
                "    path: se/a.wav\n",
                "    range_s: [0.0, 0.05]\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "se: { labels: se_labels.yaml }\n",
                "tracks: [Tr1]\n",
            ),
        )
        .unwrap();

        let inspected = crate::script::Script::inspect(&root.join("Tr1.txt"), None).unwrap();
        let fingerprint = crate::script::txt::dialogue_fingerprint(&inspected);
        let mut decisions = TrackDecisions::default();
        decisions.script_bindings.recording_dialogue_sha256 = Some(fingerprint);
        save_track_decisions(root, "Tr1", &decisions).unwrap();

        let prepare = || {
            let work = Work::load(root).unwrap();
            let profile = crate::snapshot::ProfileInput::from_work(&work).unwrap();
            work.prepare_track(
                "Tr1",
                PrepareOptions {
                    clock_id: 1,
                    profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
        };

        // Matching dialogue succeeds.
        assert!(prepare().is_ok());

        // Adding SE cue without changing dialogue still succeeds.
        std::fs::write(root.join("Tr1.txt"), "こんにちは。\n[SE: 音]\nまたね。\n").unwrap();
        assert!(prepare().is_ok());

        // Mutating recorded dialogue text fails with InvalidData.
        std::fs::write(root.join("Tr1.txt"), "こんばんは。\n[SE: 音]\nまたね。\n").unwrap();
        let err = match prepare() {
            Ok(_) => panic!("expected prepare_track to reject mutated dialogue"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(
            err.to_string().contains("recording_dialogue_sha256"),
            "{err}"
        );
    }
}
