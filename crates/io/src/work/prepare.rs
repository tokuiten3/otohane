use super::{
    hash_analysis_config, ContinuousSeOnset, Profile, SeLabelGainError, SeLabelGainErrorKind,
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

fn validate_label_gain_usage(
    track: &Track,
    labels: Option<&crate::se::Labels>,
    used_labels: &BTreeSet<String>,
) -> io::Result<()> {
    for label in track.se_label_gain_adjustments.keys() {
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
                track: track.name.clone(),
                label: label.clone(),
                kind,
            }
            .into_io_error());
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
    pub vocabulary: crate::se_vocabulary::Vocabulary,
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
        {
            return Err(invalid("prepared editing profile identity changed"));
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
        if self
            .script
            .compiled
            .as_ref()
            .is_some_and(|doc| doc["variant"] == "editing")
        {
            crate::script::Script::load(&track.script)?;
        }
        verify(
            "editing profile",
            Some(&profile.path),
            Some(expected_profile.hash()),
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
        verify(
            "SE catalog",
            catalog,
            self.snapshot.se_catalog(),
            false,
            hash_path,
        )?;
        if let Some(catalog) = catalog.filter(|_| {
            self.labels
                .as_ref()
                .is_some_and(|labels| !labels.bindings.is_empty())
        }) {
            verify(
                "SE vocabulary",
                Some(&catalog.with_file_name("vocabulary.yaml")),
                self.vocabulary.hash,
                true,
                hash_path,
            )?;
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
        if track.se_interpretation.is_some() {
            return Err(super::unsupported_interpretation());
        }
        if let Profile::Explicit(path) = &self.profile {
            if std::fs::canonicalize(path)? != std::fs::canonicalize(&options.profile.path)? {
                return Err(invalid("profile provenance does not match configured path"));
            }
        }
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
        let mut script = if !matches!(self.mode, super::WorkMode::Edit(_)) {
            Script::load_without_se(&track.script)?
        } else {
            Script::load(&track.script)?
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
        for placement in track.se_gain_adjustments.keys() {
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
        let loaded_catalog = options
            .catalog_path
            .as_deref()
            .zip(self.se_labels.as_deref())
            .map(|(catalog, labels)| context.se.loaded_catalog(options.catalog, catalog, labels))
            .transpose()?
            .flatten();
        let labels = self
            .se_labels
            .as_deref()
            .map(|path| {
                if let Some(loaded) = &loaded_catalog {
                    Labels::load_verified(&loaded.labels, options.catalog, &context.se)
                } else {
                    Labels::load_with_cache(path, options.catalog, &context.se)
                }
            })
            .transpose()?
            .map(|labels| (*labels).clone());
        if options.catalog_path.is_none() && labels.as_ref().is_some_and(|l| !l.bindings.is_empty())
        {
            return Err(invalid("SE catalog is required for se_labels"));
        }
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
                        if track.se_label_gain_adjustments.contains_key(label) {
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
        validate_label_gain_usage(track, labels.as_ref(), &used_labels)?;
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
            let verified = context.se.verified_asset(asset)?;
            let hash = ContentHash::parse_hex(&verified.asset.sha256).map_err(invalid)?;
            context
                .audio_files
                .register_known(verified.info, hash, &verified.stamp)?;
        }
        let vocabulary = options
            .catalog_path
            .as_deref()
            .filter(|_| !bound_assets.is_empty())
            .map(crate::se_vocabulary::Vocabulary::load)
            .transpose()?
            .unwrap_or_default();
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
                se_catalog: options.catalog_path,
            },
            vocabulary.hash,
            &context.audio_files,
            &context.observation_cache,
            loaded_catalog
                .as_ref()
                .zip(labels.as_ref())
                .map(|(_, labels)| ContentHash::parse_hex(&labels.sha256))
                .transpose()
                .map_err(invalid)?,
            loaded_catalog.as_ref().map(|catalog| catalog.sha256),
        )?;
        if let Some(catalog) = &loaded_catalog {
            catalog.verify_current()?;
        }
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
            vocabulary,
            snapshot,
            processed_sync,
            script,
            labels,
            continuous_se_onset: self.continuous_se_onset,
            se_gain_adjustments: track.se_gain_adjustments.clone(),
            se_label_gain_adjustments: track.se_label_gain_adjustments.clone(),
            build_settings_sha256,
            config_file_sha256: self.config_file_sha256,
        })
    }
}
