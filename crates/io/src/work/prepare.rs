use super::{
    hash_analysis_config_for_track, SeLabelGainError, SeLabelGainErrorKind, Track, Work, WorkMode,
};
use crate::{
    invalid,
    observation_cache::ObservationCache,
    script::{BlockKind, CueMode, Script},
    se::{library::LoadedSeLibrary, Binding, CatalogEntry, Labels, Material, SePreparationCache},
    snapshot::VerifiedAudioRegistry,
};
use otohane_foundation::config::{CastMember, ContinuousSeOnset};
use otohane_plan::{
    edit::TrackDecisions,
    se::{GainDb, Pan, SePlacementId},
    snapshot::ContentHash,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

fn hash_se_catalog(
    catalog: Option<&Path>,
    libraries: &[LoadedSeLibrary],
) -> io::Result<Option<ContentHash>> {
    let hash = |path: &Path| crate::snapshot::hash_path(path).map(ContentHash::to_hex);
    if libraries.is_empty() {
        return catalog.map(crate::snapshot::hash_path).transpose();
    }
    let canonical_or_raw = |p: &Path| {
        crate::filesystem::resolve_input(p)
            .and_then(std::fs::canonicalize)
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let mut library_entries = Vec::with_capacity(libraries.len());
    let mut covered_paths = BTreeSet::new();
    for library in libraries {
        covered_paths.insert(canonical_or_raw(&library.manifest_path));
        library_entries.push((
            hash(&library.manifest_path)?,
            library.assets_file().as_deref().map(hash).transpose()?,
            library.sounds_file().as_deref().map(hash).transpose()?,
        ));
    }
    let extra_catalog = match catalog {
        Some(path) if !covered_paths.contains(&canonical_or_raw(path)) => Some(hash(path)?),
        _ => None,
    };
    crate::settings_hash::settings_hash(
        b"otohane.se-libraries-catalog.v1\0",
        &(extra_catalog, library_entries),
    )
    .map(Some)
}

fn collect_anchor_to_cue_ids(
    script_path: &Path,
    cast: Option<&BTreeMap<String, CastMember>>,
    script: &Script,
    cue_ids: &BTreeSet<&str>,
) -> io::Result<BTreeMap<String, String>> {
    if let Some(compiled) = &script.compiled {
        let mut map: BTreeMap<_, _> = cue_ids
            .iter()
            .map(|&id| (id.to_owned(), id.to_owned()))
            .collect();
        for (anchor, id) in &compiled.se_anchors {
            if cue_ids.contains(id.as_str()) {
                map.insert(anchor.clone(), id.clone());
            }
        }
        return Ok(map);
    }
    let inspect = Script::inspect(script_path, cast)?;
    let starts = inspect
        .timeline
        .iter()
        .flat_map(|block| {
            block
                .get("se")
                .into_iter()
                .chain(block["se_events"].as_array().into_iter().flatten())
        })
        .filter(|event| matches!(event["action"].as_str(), Some("once" | "stream_start")));
    let mut map = BTreeMap::new();
    for (event, (line, ..)) in starts.zip(script.se_starts()) {
        if let Some(anchor) = event["anchor_id"].as_str() {
            map.insert(anchor.to_owned(), line.id.clone());
        }
        if let Some(id) = event["id"].as_str() {
            map.entry(id.to_owned()).or_insert_with(|| line.id.clone());
        }
    }
    Ok(map)
}

fn verify_recording_dialogue_fingerprint(
    track: &Track,
    cast: Option<&BTreeMap<String, CastMember>>,
    decisions: Option<&TrackDecisions>,
) -> io::Result<()> {
    let Some(expected) =
        decisions.and_then(|d| d.script_bindings.recording_dialogue_sha256.as_deref())
    else {
        return Ok(());
    };
    let inspected = Script::inspect(&track.script, cast)?;
    let actual = crate::script::txt::dialogue_fingerprint(&inspected);
    if actual != expected {
        return Err(invalid(format!(
            "track {}: post-recording dialogue modification is not permitted (recording_dialogue_sha256 mismatch: expected {expected}, actual {actual})",
            track.name
        )));
    }
    Ok(())
}

#[derive(Default)]
struct SeOverrides {
    placement_gains: BTreeMap<SePlacementId, GainDb>,
    cue_gains: BTreeMap<String, GainDb>,
    label_gains: BTreeMap<String, GainDb>,
    cue_pans: BTreeMap<String, Pan>,
    label_pans: BTreeMap<String, Pan>,
    labels: BTreeSet<String>,
}

impl SeOverrides {
    fn resolve(
        track: &Track,
        cast: Option<&BTreeMap<String, CastMember>>,
        script: &Script,
        decisions: Option<&TrackDecisions>,
    ) -> io::Result<Self> {
        let mut resolved = Self::default();
        let Some(decisions) = decisions.filter(|decisions| !decisions.se_overrides.is_empty())
        else {
            return Ok(resolved);
        };
        let cue_ids: BTreeSet<&str> = script
            .se_starts()
            .map(|(line, ..)| line.id.as_str())
            .collect();
        let anchor_map = collect_anchor_to_cue_ids(&track.script, cast, script, &cue_ids)?;
        let mut placement_cues = BTreeSet::new();
        let mut cues = BTreeSet::new();
        for (key, item) in &decisions.se_overrides {
            let (gain, pan) = super::override_levels(&track.name, key, item)?;
            if let Some((cue, _)) = SePlacementId::cue_and_layer(key) {
                if !cue_ids.contains(cue) {
                    return Err(invalid(format!(
                        "SE gain adjustment names an unknown placement: {key}"
                    )));
                }
                placement_cues.insert(cue.to_owned());
                if let Some(gain) = gain {
                    resolved
                        .placement_gains
                        .insert(SePlacementId::new(key.clone()).map_err(invalid)?, gain);
                }
                resolved.set_cue_pan(track, cue, pan)?;
                continue;
            }
            let cue = item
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
                .or_else(|| cue_ids.contains(key.as_str()).then_some(key));
            if let Some(cue) = cue {
                if !cues.insert(cue.clone()) {
                    return Err(invalid(format!(
                        "track {}: duplicate se_overrides target cue: {cue}",
                        track.name
                    )));
                }
                if let Some(gain) = gain {
                    resolved.cue_gains.insert(cue.clone(), gain);
                }
                resolved.set_cue_pan(track, cue, pan)?;
            } else if item.anchor_id.is_none() {
                let label = crate::se::label(&item.label);
                if label.is_empty() {
                    return Err(invalid(format!(
                        "track {}: se_overrides.{key} has an empty SE label",
                        track.name
                    )));
                }
                if !resolved.labels.insert(label.clone()) {
                    return Err(invalid(format!(
                        "track {}: duplicate se_overrides target label: {label:?}",
                        track.name
                    )));
                }
                if let Some(gain) = gain {
                    resolved.label_gains.insert(label.clone(), gain);
                }
                if let Some(pan) = pan {
                    resolved.label_pans.insert(label, pan);
                }
            } else {
                return Err(invalid(format!(
                    "track {}: se_overrides.{key} names an unknown placement or anchor",
                    track.name
                )));
            }
        }
        if let Some(cue) = cues.intersection(&placement_cues).next() {
            return Err(invalid(format!(
                "track {}: se_overrides mixes placement and cue-level overrides for cue {cue}",
                track.name
            )));
        }
        Ok(resolved)
    }

    fn set_cue_pan(&mut self, track: &Track, cue: &str, pan: Option<Pan>) -> io::Result<()> {
        if let Some(pan) = pan {
            if self.cue_pans.insert(cue.to_owned(), pan).is_some() {
                return Err(invalid(format!(
                    "track {}: conflicting pan overrides for SE cue: {cue}",
                    track.name
                )));
            }
        }
        Ok(())
    }

    fn pans(&self, script: &Script) -> BTreeMap<String, Pan> {
        let mut pans = self.cue_pans.clone();
        for (line, label, _) in script.se_starts() {
            if let Some(&pan) = self.label_pans.get(label) {
                pans.entry(line.id.clone()).or_insert(pan);
            }
        }
        pans
    }
}

fn check_voice_lanes(track: &Track, script: &Script) -> io::Result<()> {
    if !track.voices.is_empty() {
        let expected = script.speakers()?;
        if track.voices.keys().ne(expected.iter()) {
            return Err(invalid(format!(
                "track {}: script speakers {expected:?} differ from voice bindings {:?}",
                track.name,
                track.voices.keys()
            )));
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
    Ok(())
}

#[derive(Default)]
struct BoundCues<'a> {
    labels: BTreeSet<String>,
    bindings: BTreeMap<String, &'a Binding>,
}

fn bind_se_cues<'a>(
    track: &Track,
    script: &Script,
    labels: Option<&'a Labels>,
    overrides: &SeOverrides,
    context: &PreparationContext,
) -> io::Result<BoundCues<'a>> {
    let override_error = |label: &str, kind| {
        SeLabelGainError {
            track: track.name.clone(),
            label: label.to_owned(),
            kind,
        }
        .into_io_error()
    };
    let mut checked_loops = BTreeSet::new();
    let mut bound = BoundCues::default();
    for (line, label, mode) in script.se_starts() {
        let binding = labels
            .and_then(|labels| labels.bindings.get(label))
            .ok_or_else(|| {
                if overrides.labels.contains(label) {
                    override_error(label, SeLabelGainErrorKind::UnknownLabel)
                } else {
                    invalid(format!(
                        "line {}: unbound required SE: {label}",
                        line.line_number
                    ))
                }
            })?;
        bound.labels.insert(label.to_owned());
        bound.bindings.insert(line.id.clone(), binding);
        if *mode == CueMode::Start {
            let Material::Asset(layer) = &binding.material else {
                return Err(invalid(format!(
                    "line {}, {label:?}: continuous SE cannot use one-shot patterns",
                    line.line_number
                )));
            };
            if checked_loops.insert((&layer.asset.id, layer.start, layer.end)) {
                context.se.inspect_loop(layer).map_err(|e| {
                    invalid(format!("行 {} 継続SE「{label}」: {e}", line.line_number))
                })?;
            }
        }
    }
    if let Some(label) = overrides.labels.difference(&bound.labels).next() {
        let known = labels.is_some_and(|labels| labels.bindings.contains_key(label));
        return Err(override_error(
            label,
            if known {
                SeLabelGainErrorKind::UnusedLabel
            } else {
                SeLabelGainErrorKind::UnknownLabel
            },
        ));
    }
    Ok(bound)
}

fn check_reusable_input(
    role: &str,
    current: io::Result<Option<ContentHash>>,
    prepared: Option<ContentHash>,
) -> io::Result<()> {
    let current = current.map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            invalid(format!("prepared {role} disappeared"))
        } else {
            error
        }
    })?;
    if current != prepared {
        return Err(invalid(format!("prepared {role} changed")));
    }
    Ok(())
}

pub struct PreparationContext {
    observation_cache: ObservationCache,
    pub(crate) audio_files: VerifiedAudioRegistry,
    pub(crate) se: SePreparationCache,
}

impl PreparationContext {
    pub fn discover() -> Self {
        Self {
            observation_cache: ObservationCache::discover(),
            audio_files: VerifiedAudioRegistry::default(),
            se: SePreparationCache::default(),
        }
    }

    pub fn observation_cache(&self) -> &ObservationCache {
        &self.observation_cache
    }

    pub fn load_catalog(&self, path: &Path, labels: &Path) -> io::Result<Arc<Vec<CatalogEntry>>> {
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
        for asset in prepared.labels.iter().flat_map(Labels::assets) {
            if seen.insert((&asset.path, &asset.sha256)) {
                self.audio_files.verify(&asset.path, asset.sha256)?;
            }
        }
        Ok(())
    }
}

pub struct PrepareOptions<'a> {
    pub clock_id: u64,
    pub catalog_path: Option<PathBuf>,
    pub catalog: &'a [CatalogEntry],
    pub sync_profile: Option<otohane_dsp::synchronization::SyncProfile>,
}
pub struct PreparedTrack {
    pub project: std::sync::Arc<otohane_foundation::config::ProjectConfig>,
    pub edit_audio: PathBuf,
    pub snapshot: otohane_plan::snapshot::InputSnapshot,
    pub processed_sync: Option<crate::snapshot::ProcessedSyncEvidence>,
    pub script: Script,
    pub labels: Option<Labels>,
    pub continuous_se_onset: ContinuousSeOnset,
    pub se_gain_adjustments: BTreeMap<SePlacementId, GainDb>,
    pub se_label_gain_adjustments: BTreeMap<String, GainDb>,
    pub se_pan_adjustments: BTreeMap<String, Pan>,
    pub build_settings_sha256: ContentHash,
    #[doc(hidden)]
    pub config_file_sha256: ContentHash,
}
impl PreparedTrack {
    pub fn verify_reusable_inputs(
        &self,
        work: &Work,
        track: &Track,
        catalog: Option<&Path>,
    ) -> io::Result<()> {
        use crate::snapshot::hash_path;

        let binding = self.snapshot.source_binding();
        if binding.work_id().as_str() != work.work_id {
            return Err(invalid("prepared work config binding changed"));
        }
        if binding.track_id().as_str() != track.name {
            return Err(invalid("prepared track binding changed"));
        }
        let expected = crate::snapshot::ProfileInput::from_work(work)?;
        let profile = self.snapshot.profile();
        if profile.id().as_str() != expected.id
            || profile.version() != expected.version
            || profile.hash() != expected.hash
        {
            return Err(invalid("prepared profile identity changed"));
        }

        check_reusable_input(
            "work config",
            hash_analysis_config_for_track(&work.config, &track.name).map(Some),
            Some(self.snapshot.config()),
        )?;
        check_reusable_input(
            "script",
            hash_path(&track.script).map(Some),
            Some(self.snapshot.script()),
        )?;
        check_reusable_input(
            "SE labels",
            work.se_labels
                .as_deref()
                .map(crate::se::hash_analysis_labels)
                .transpose(),
            self.snapshot.se_labels(),
        )?;
        check_reusable_input(
            "SE catalog",
            LoadedSeLibrary::load_all(&work.se_libraries)
                .and_then(|libraries| hash_se_catalog(catalog, &libraries)),
            self.snapshot.se_catalog(),
        )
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
    pub fn prepare_lane(
        &self,
        track: &Track,
        options: PrepareOptions<'_>,
        context: &PreparationContext,
    ) -> io::Result<PreparedTrack> {
        use crate::snapshot::{
            load_snapshot, source_media_id, AudioInput, LoadedSnapshot, ProcessedInput,
            ProfileInput, SnapshotInput,
        };
        let item = |role: &str, path: &PathBuf| AudioInput {
            id: source_media_id(&track.project_id, role),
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
        let cast = self.cast();
        let editing = matches!(self.mode, WorkMode::Edit(_));
        let mut script = if editing {
            Script::load_with_cast(&track.script, cast)?
        } else {
            Script::load_without_se(&track.script)?
        };
        check_voice_lanes(track, &script)?;
        let track_decisions = super::load_track_decisions(&self.work_root, &track.name)?;
        verify_recording_dialogue_fingerprint(track, cast, track_decisions.as_ref())?;
        let mut overrides = if editing {
            SeOverrides::resolve(track, cast, &script, track_decisions.as_ref())?
        } else {
            SeOverrides::default()
        };
        let libraries = LoadedSeLibrary::load_all(&self.se_libraries)?;
        let labels = self.load_se_labels(&libraries, options.catalog, context)?;
        let catalog_hash = hash_se_catalog(options.catalog_path.as_deref(), &libraries)?;
        let cues = bind_se_cues(track, &script, labels.as_ref(), &overrides, context)?;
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
                context.audio_files.register_known(
                    verified.info,
                    verified.sha256,
                    &verified.stamp,
                )?;
            } else {
                context.audio_files.verify(&asset.path, asset.sha256)?;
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
                profile: ProfileInput::from_work(self)?,
                se_labels: labels.as_ref().map(|labels| labels.sha256),
                se_assets,
                se_asset_categories: bound_assets
                    .iter()
                    .filter_map(|(id, asset)| Some((id.clone(), asset.category_id.clone()?)))
                    .collect(),
                se_catalog: catalog_hash,
            },
            &context.audio_files,
            &context.observation_cache,
        )?;
        let rate = snapshot.bundle().clock().rate();
        for (cue_id, &binding) in &cues.bindings {
            let Some(&gain) = overrides.cue_gains.get(cue_id) else {
                continue;
            };
            for layer_index in 0..binding.fitted_layers(rate, cue_id)?.len() {
                overrides
                    .placement_gains
                    .insert(SePlacementId::for_layer(cue_id, layer_index), gain);
            }
        }
        let expected_track_config = self.analysis_config_for_track(&track.name)?;
        if snapshot.config() != expected_track_config || snapshot.script().to_hex() != script.sha256
        {
            return Err(invalid("work input changed during loading"));
        }
        for asset in bound_assets.values() {
            if se_asset_hashes.get(&asset.id) != Some(&asset.sha256) {
                return Err(invalid("SE asset changed during loading"));
            }
        }
        let se_pan_adjustments = overrides.pans(&script);
        let build_settings_sha256 =
            self.build_settings_for_track(&track.name, labels.as_ref(), &cues.labels)?;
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
            se_gain_adjustments: overrides.placement_gains,
            se_label_gain_adjustments: overrides.label_gains,
            se_pan_adjustments,
            build_settings_sha256,
            config_file_sha256: self.config_file_sha256,
        })
    }

    fn load_se_labels(
        &self,
        libraries: &[LoadedSeLibrary],
        catalog: &[CatalogEntry],
        context: &PreparationContext,
    ) -> io::Result<Option<Labels>> {
        let library_entries = crate::se::library::collect_library_catalog_entries(libraries)?;
        let mut entries = catalog.to_vec();
        let mut seen: BTreeSet<String> = entries.iter().map(|entry| entry.id.clone()).collect();
        for entry in library_entries {
            if seen.insert(entry.id.clone()) {
                entries.push(entry);
            }
        }
        let Some(path) = &self.se_labels else {
            return Ok(None);
        };
        let mut labels =
            (*Labels::load_in_work_with_cache(path, &self.work_root, &entries, &context.se)?)
                .clone();
        labels.apply_library_gain_references(libraries)?;
        Ok(Some(labels))
    }

    pub fn se_pan_adjustments(
        &self,
        track: &Track,
        script: &Script,
    ) -> io::Result<BTreeMap<String, Pan>> {
        if !matches!(self.mode, WorkMode::Edit(_)) {
            return Ok(BTreeMap::new());
        }
        let decisions = super::load_track_decisions(&self.work_root, &track.name)?;
        Ok(SeOverrides::resolve(track, self.cast(), script, decisions.as_ref())?.pans(script))
    }
}

#[cfg(test)]
mod prepare_regression_tests {
    use super::*;
    use crate::test_wav::write_constant;
    use crate::work::test_support::write_track_decisions;
    use otohane_plan::edit::SeOverride;

    #[test]
    fn se_overrides_validate_pan_only_reject_duplicates_and_cover_multi_layer_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_constant(&root.join("Tr1.wav"), 48_000, 10_000);
        write_constant(&root.join("se/a.wav"), 4_800, 10_000);
        write_constant(&root.join("se/b.wav"), 4_800, 10_000);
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
            work.prepare_lane(
                &work.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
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
        write_track_decisions(root, "Tr1", &multi_layer);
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
                .get(&SePlacementId::for_layer(&cue_id, 0)),
            Some(&GainDb::new(-3.0).unwrap())
        );
        assert_eq!(
            prepared
                .se_gain_adjustments
                .get(&SePlacementId::for_layer(&cue_id, 1)),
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
        write_track_decisions(root, "Tr1", &bad_pan_only);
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
        write_track_decisions(root, "Tr1", &duplicate_cue);
        assert!(prepare().is_err());
    }

    #[test]
    fn multi_library_catalog_and_sound_gain_ref_invalidate_hashes_and_reusable_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let lib1 = root.join("lib1");
        let wav1 = lib1.join("a.wav");
        write_constant(&wav1, 4_800, 10_000);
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
        write_constant(&wav2, 4_800, 10_000);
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
        write_constant(&work_dir.join("Tr1.wav"), 48_000, 10_000);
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
        let prepared1 = work1
            .prepare_lane(
                &work1.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
            )
            .unwrap();

        write_sounds(-24.0);
        assert!(prepared1
            .verify_reusable_inputs(&work1, &work1.tracks[0], None)
            .is_err());
        let work2 = Work::load(&work_dir).unwrap();
        assert_ne!(work2.stage_hashes.build, work1.stage_hashes.build);
        let prepared2 = work2
            .prepare_lane(
                &work2.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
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
    fn anchor_override_after_parallel_cue_targets_the_named_effect() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_constant(&root.join("a.wav"), 4800, 1000);
        write_constant(&root.join("b.wav"), 4800, 1000);
        std::fs::write(
            root.join("Tr1.txt"),
            "葵：あ[SE: 鐘]い\n＋凛：う\n[SE: 扉]{id=d}\n葵：え\n",
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\nwork_id: demo\n",
                "cast: { a: { name: 葵 }, b: { name: 凛 } }\n",
                "script: '{track}.txt'\n",
                "tracks: [{ id: Tr1, voices: { a: { edit: a.wav }, b: { edit: b.wav } } }]\n",
            ),
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let track = &work.tracks[0];
        let script = Script::load_with_cast(&track.script, work.cast()).unwrap();
        let mut decisions = TrackDecisions::default();
        decisions.se_overrides.insert(
            "d".into(),
            SeOverride {
                label: "扉".into(),
                anchor_id: Some("d".into()),
                context_fingerprint: "fp".into(),
                gain_db: Some(-3.0),
                pan: Some(0.5),
            },
        );
        let applied = SeOverrides::resolve(track, work.cast(), &script, Some(&decisions)).unwrap();
        let door = script
            .se_starts()
            .find(|(_, label, _)| *label == "扉")
            .unwrap()
            .0;
        assert_eq!(applied.cue_gains.keys().collect::<Vec<_>>(), [&door.id]);
        assert_eq!(applied.cue_pans[&door.id].value(), 0.5);
    }

    #[test]
    fn anchor_overrides_reach_cues_inside_utterances_and_unison_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_constant(&root.join("a.wav"), 48_000, 10_000);
        write_constant(&root.join("b.wav"), 48_000, 10_000);
        write_constant(&root.join("se/a.wav"), 4_800, 10_000);
        std::fs::write(
            root.join("Tr1.txt"),
            concat!(
                "葵：はい[SE: 音]{id=inner-1}、どうぞ。\n\n",
                "二人：せーの[SE: 音]{id=both-1}\n\n",
                "[SE: 音]{id=outer-1}\n",
                "葵：おわり。\n",
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("se_labels.yaml"),
            "schema: otohane.se-labels.v1\nlabels:\n  音: { path: se/a.wav, range_s: [0.0, 0.05] }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "cast:\n",
                "  a: { name: 葵 }\n",
                "  b: { name: 凛 }\n",
                "script: '{track}.txt'\n",
                "se: { labels: se_labels.yaml }\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    voices:\n",
                "      a: { edit: a.wav }\n",
                "      b: { edit: b.wav }\n",
            ),
        )
        .unwrap();
        let gains = [("inner-1", -1.0), ("both-1", -2.0), ("outer-1", -3.0)];
        let mut decisions = TrackDecisions::default();
        for (anchor, gain) in gains {
            decisions.se_overrides.insert(
                format!("cue-{anchor}"),
                SeOverride {
                    label: "音".into(),
                    anchor_id: Some(anchor.into()),
                    context_fingerprint: "fp".into(),
                    gain_db: Some(gain),
                    pan: None,
                },
            );
        }
        write_track_decisions(root, "Tr1", &decisions);

        let work = Work::load(root).unwrap();
        let prepared = work
            .prepare_lane(
                &work.tracks[0].lanes()[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
            )
            .unwrap();
        let applied: Vec<_> = Script::load_with_cast(&root.join("Tr1.txt"), work.cast())
            .unwrap()
            .lines
            .iter()
            .filter(|line| matches!(line.kind, crate::script::LineKind::Se { .. }))
            .map(|line| {
                let placement = SePlacementId::new(format!("se:{}:0", line.id)).unwrap();
                prepared.se_gain_adjustments[&placement].db()
            })
            .collect();
        assert_eq!(applied, gains.map(|(_, gain)| gain));
        assert_eq!(prepared.se_gain_adjustments.len(), gains.len());
    }

    #[test]
    fn prepare_track_stores_cue_over_label_pan_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_constant(&root.join("Tr1.wav"), 48_000, 10_000);
        write_constant(&root.join("se/a.wav"), 4_800, 10_000);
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
        write_track_decisions(root, "Tr1", &decisions);

        let work = Work::load(root).unwrap();
        let prepared = work
            .prepare_lane(
                &work.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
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
        write_constant(&root.join("Tr1.wav"), 48_000, 10_000);
        write_constant(&root.join("se/a.wav"), 4_800, 10_000);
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

        let inspected = Script::inspect(&root.join("Tr1.txt"), None).unwrap();
        let fingerprint = crate::script::txt::dialogue_fingerprint(&inspected);
        let mut decisions = TrackDecisions::default();
        decisions.script_bindings.recording_dialogue_sha256 = Some(fingerprint);
        write_track_decisions(root, "Tr1", &decisions);

        let prepare = || {
            let work = Work::load(root).unwrap();
            work.prepare_lane(
                &work.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
            )
        };

        assert!(prepare().is_ok());

        std::fs::write(root.join("Tr1.txt"), "こんにちは。\n[SE: 音]\nまたね。\n").unwrap();
        assert!(prepare().is_ok());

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
