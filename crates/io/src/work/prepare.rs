use super::{
    hash_analysis_config, ContinuousSeOnset, SeLabelGainError, SeLabelGainErrorKind, Track, Work,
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

fn validate_label_gain_usage(
    track_name: &str,
    label_gains: &BTreeMap<String, GainDb>,
    labels: Option<&crate::se::Labels>,
    used_labels: &BTreeSet<String>,
) -> io::Result<()> {
    for label in label_gains.keys() {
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

fn apply_library_gain_references(
    labels: &mut crate::se::Labels,
    libraries: &[crate::se::library::LoadedSeLibrary],
) {
    for (label_name, binding) in &mut labels.bindings {
        if binding.gain_reference_lufs.is_some() {
            continue;
        }
        let first_asset_id = match &binding.material {
            crate::se::Material::Asset(layer) => Some(layer.asset.id.as_str()),
            crate::se::Material::Patterns(patterns) => patterns
                .first()
                .and_then(|layers| layers.first())
                .map(|layer| layer.asset.id.as_str()),
        };
        if first_asset_id.is_some_and(|id| id.starts_with("path:")) {
            continue;
        }
        let mut sound_ref = None;
        let mut library_ref = None;
        for library in libraries {
            if sound_ref.is_none() {
                if let Some(sound_id) = library.name_index.get(label_name) {
                    if let Some(sound) = library.sounds.get(sound_id) {
                        sound_ref = sound.gain_reference_lufs;
                        if library_ref.is_none() {
                            library_ref = library.manifest.loudness_reference_lufs;
                        }
                    }
                }
            }
            if library_ref.is_none() {
                if let Some(asset_id) = first_asset_id {
                    if library.assets.contains_key(asset_id) {
                        library_ref = library.manifest.loudness_reference_lufs;
                    }
                }
            }
        }
        binding.gain_reference_lufs = crate::se::library::resolve_gain_reference_lufs(
            binding.gain_reference_lufs,
            sound_ref,
            library_ref,
        );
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

fn apply_decision_se_overrides(
    work_root: &Path,
    track: &Track,
    cast: Option<&BTreeMap<String, otohane_foundation::config::CastMember>>,
    script: &crate::script::Script,
    se_gain_adjustments: &mut BTreeMap<SePlacementId, GainDb>,
    se_label_gain_adjustments: &mut BTreeMap<String, GainDb>,
) -> io::Result<()> {
    let Some(decisions) = super::load_track_decisions(work_root, &track.name)? else {
        return Ok(());
    };
    if decisions.se_overrides.is_empty() {
        return Ok(());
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
    for (key, item) in &decisions.se_overrides {
        let Some(db) = item.gain_db else {
            continue;
        };
        let gain = GainDb::new(crate::settings_hash::normalize_zero(db)).map_err(|error| {
            invalid(format!(
                "track {}: se_overrides.{key} gain: {error}",
                track.name
            ))
        })?;
        let is_placement_id = key
            .strip_prefix("se:")
            .and_then(|rest| rest.rsplit_once(':'))
            .is_some_and(|(_, layer)| layer.parse::<usize>().is_ok());
        if is_placement_id {
            se_gain_adjustments.insert(SePlacementId::new(key.clone()).map_err(invalid)?, gain);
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
            se_gain_adjustments.insert(
                SePlacementId::new(format!("se:{cue_id}:0")).map_err(invalid)?,
                gain,
            );
        } else if item.anchor_id.is_none() {
            let norm_label = crate::se::label(&item.label);
            if norm_label.is_empty() {
                return Err(invalid(format!(
                    "track {}: se_overrides.{key} has an empty SE label",
                    track.name
                )));
            }
            se_label_gain_adjustments.insert(norm_label, gain);
        } else {
            return Err(invalid(format!(
                "track {}: se_overrides.{key} names an unknown placement or anchor",
                track.name
            )));
        }
    }
    Ok(())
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
        verify(
            "work config",
            Some(&work.config),
            Some(self.snapshot.config()),
            false,
            hash_analysis_config,
        )?;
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
        let effective_catalog = catalog.or_else(|| work.se_libraries.first().map(PathBuf::as_path));
        verify(
            "SE catalog",
            effective_catalog,
            self.snapshot.se_catalog(),
            false,
            hash_path,
        )?;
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
        let mut se_gain_adjustments = track.se_gain_adjustments.clone();
        let mut se_label_gain_adjustments = track.se_label_gain_adjustments.clone();
        if matches!(self.mode, super::WorkMode::Edit(_)) {
            apply_decision_se_overrides(
                &self.work_root,
                track,
                cast,
                &script,
                &mut se_gain_adjustments,
                &mut se_label_gain_adjustments,
            )?;
        }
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
        let mut entries: Vec<crate::se::CatalogEntry> = options.catalog.to_vec();
        let mut seen_entries: BTreeSet<String> = entries.iter().map(|e| e.id.clone()).collect();
        for lib in &loaded_libraries {
            for entry in lib.catalog_entries() {
                if seen_entries.insert(entry.id.clone()) {
                    entries.push(entry);
                }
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
            apply_library_gain_references(labels, &loaded_libraries);
        }
        let effective_catalog_path = options
            .catalog_path
            .or_else(|| self.se_libraries.first().cloned());
        let mut checked_loops = std::collections::BTreeSet::new();
        let mut used_labels = BTreeSet::new();
        for line in &script.lines {
            if let LineKind::Se { label, mode, .. } = &line.kind {
                if *mode == CueMode::Stop {
                    continue;
                }
                let binding = labels
                    .as_ref()
                    .and_then(|labels| labels.bindings.get(label))
                    .ok_or_else(|| {
                        if se_label_gain_adjustments.contains_key(label) {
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
        validate_label_gain_usage(
            &track.name,
            &se_label_gain_adjustments,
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
            None,
        )?;
        if snapshot.config().to_hex() != self.config_sha256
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
            build_settings_sha256,
            config_file_sha256: self.config_file_sha256,
        })
    }
}
