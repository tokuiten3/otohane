use super::{parse_work_document, read, resolve_v1_settings, RawWorkV1};
use crate::{
    filesystem::resolve_input,
    invalid,
    settings_hash::{domain_hash, settings_hash},
    work::{load_track_decisions, Role, Work, WorkMode},
};
use otohane_foundation::config::{ResolvedSettings, StageHashes};
use otohane_plan::{
    edit::{GainReference, ScriptBindings, TrackDecisions},
    snapshot::ContentHash,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

const STAGE_ANALYSIS_DOMAIN: &[u8] = b"otohane.stage-hash.analysis.v1\0";
const TRACK_ANALYSIS_CONFIG_DOMAIN: &[u8] = b"otohane.track-analysis-config.v1\0";
const STAGE_EDIT_DOMAIN: &[u8] = b"otohane.stage-hash.edit.v1\0";
const STAGE_BUILD_DOMAIN: &[u8] = b"otohane.stage-hash.build.v1\0";
const STAGE_QC_DOMAIN: &[u8] = b"otohane.stage-hash.qc.v1\0";
const V1_TRACK_BUILD_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-v3-track\0";
const INPUT_ONLY_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-input-only-v2\0";

pub(super) fn v1_analysis_hash(
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
) -> io::Result<ContentHash> {
    let marker_detection = raw.recording.as_ref().and_then(|r| r.marker_detection);
    let payload = (
        &raw.work_id,
        &raw.cast,
        marker_detection,
        &resolved.analysis,
    );
    settings_hash(STAGE_ANALYSIS_DOMAIN, &payload)
}

pub(super) fn v1_analysis_config_for_track(
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
    track_name: &str,
    decisions: &BTreeMap<String, TrackDecisions>,
) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let mut found = None;
    for track in &raw.tracks {
        if track.id == track_name {
            if found.is_some() {
                return Err(invalid("duplicate track"));
            }
            found = Some(track);
        }
    }
    let track = found.ok_or_else(|| invalid("unknown track"))?;
    let script = track.script.clone().apply(raw.script.clone());
    let voices_map = track.voice_specs(&common, &raw.cast);
    let (audio_analysis, voices_analysis) = if voices_map.is_empty() {
        let base = common.clone().overlay(track.audio.as_ref());
        (Some((base.edit, base.marker)), BTreeMap::new())
    } else {
        let per_speaker = voices_map
            .into_iter()
            .map(|(speaker, audio)| (speaker, (audio.edit, audio.marker)))
            .collect();
        (None, per_speaker)
    };
    let recording_dialogue_sha256 = decisions
        .get(track_name)
        .and_then(|d| d.script_bindings.recording_dialogue_sha256.as_deref());
    let marker_detection = raw.recording.as_ref().and_then(|r| r.marker_detection);
    let payload = (
        &raw.work_id,
        &raw.cast,
        marker_detection,
        &resolved.analysis,
        (
            track_name,
            script,
            audio_analysis,
            voices_analysis,
            recording_dialogue_sha256,
        ),
    );
    settings_hash(TRACK_ANALYSIS_CONFIG_DOMAIN, &payload)
}

pub(super) fn v1_stage_hashes(
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
    se_labels_path: Option<&Path>,
    loaded_libraries: &[crate::se::library::LoadedSeLibrary],
    decisions: &BTreeMap<String, TrackDecisions>,
    gain_reference: Option<&GainReference>,
) -> io::Result<StageHashes> {
    let analysis_hash = v1_analysis_hash(raw, resolved)?;

    let mut edit_tracks = Vec::with_capacity(raw.tracks.len());
    for track in &raw.tracks {
        let id = track.id.as_str();
        let decision = decisions.get(id);
        let ledger_bytes = decision
            .filter(|d| d.ledger.is_some())
            .map(|d| d.ledger_canonical_bytes().map_err(invalid))
            .transpose()?;
        let bindings_bytes = decision
            .filter(|d| d.script_bindings != ScriptBindings::default())
            .map(|d| d.script_bindings_canonical_bytes().map_err(invalid))
            .transpose()?;
        edit_tracks.push((id, ledger_bytes, bindings_bytes));
    }
    let edit_hash = settings_hash(STAGE_EDIT_DOMAIN, &(analysis_hash.to_hex(), edit_tracks))?;

    let common = raw.audio.clone().unwrap_or_default();
    let mut build_tracks = Vec::with_capacity(raw.tracks.len());
    for track in &raw.tracks {
        let id = track.id.as_str();
        let voices_map = track.voice_specs(&common, &raw.cast);
        let (audio_build, voices_build) = if voices_map.is_empty() {
            let base = common.clone().overlay(track.audio.as_ref());
            (
                Some((
                    base.processed,
                    base.delivery,
                    base.reference_lufs,
                    base.recording_session,
                )),
                BTreeMap::new(),
            )
        } else {
            let per_speaker = voices_map
                .into_iter()
                .map(|(speaker, audio)| {
                    (
                        speaker,
                        (
                            audio.processed,
                            audio.delivery,
                            audio.reference_lufs,
                            audio.recording_session,
                        ),
                    )
                })
                .collect();
            (None, per_speaker)
        };
        let overlay = track
            .overlay_gain_db
            .unwrap_or(resolved.editing.voice.overlay_gain_db);
        let se_overrides = decisions
            .get(id)
            .filter(|d| !d.se_overrides.is_empty())
            .map(|d| d.se_overrides_canonical_bytes().map_err(invalid))
            .transpose()?;
        build_tracks.push((id, audio_build, voices_build, overlay, se_overrides));
    }
    let mute = raw
        .recording
        .as_ref()
        .and_then(|r| r.mute.clone())
        .unwrap_or_else(|| vec![Role::Delivery]);
    let se_labels_hash = se_labels_path
        .map(crate::snapshot::hash_path)
        .transpose()?
        .map(|hash| hash.to_hex());
    let se_library_fingerprints: Vec<_> = loaded_libraries
        .iter()
        .map(|lib| {
            let assets: Vec<_> = lib
                .assets
                .values()
                .map(|item| (&item.id, &item.sha256, &item.category_id))
                .collect();
            let sounds: Vec<_> = lib
                .sounds
                .values()
                .map(|sound| (&sound.id, &sound.names, sound.gain_reference_lufs))
                .collect();
            (
                &lib.manifest.id,
                lib.manifest.loudness_reference_lufs,
                &lib.manifest.categories,
                assets,
                sounds,
            )
        })
        .collect();
    let build_hash = settings_hash(
        STAGE_BUILD_DOMAIN,
        &(
            edit_hash.to_hex(),
            build_tracks,
            mute,
            &resolved.editing,
            se_labels_hash,
            se_library_fingerprints,
            gain_reference,
        ),
    )?;
    let qc_hash = settings_hash(STAGE_QC_DOMAIN, &(build_hash.to_hex(), &resolved.qc))?;

    Ok(StageHashes {
        analysis: analysis_hash.to_hex(),
        edit: edit_hash.to_hex(),
        build: build_hash.to_hex(),
        qc: qc_hash.to_hex(),
    })
}

fn v1_build_settings_for_track(
    root: &Path,
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
    track_name: &str,
    se_hash: ContentHash,
    labels: Option<&crate::se::Labels>,
    used_labels: &BTreeSet<String>,
) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let mut found = None;
    for track in &raw.tracks {
        if track.id == track_name {
            if found.is_some() {
                return Err(invalid("duplicate track"));
            }
            found = Some(track);
        }
    }
    let track = found.ok_or_else(|| invalid("unknown track"))?;
    let voices_map = track.voice_specs(&common, &raw.cast);
    let (audio_build, voices_build) = if voices_map.is_empty() {
        let base = common.clone().overlay(track.audio.as_ref());
        (
            Some((
                base.processed,
                base.delivery,
                base.reference_lufs,
                base.recording_session,
            )),
            BTreeMap::new(),
        )
    } else {
        let per_speaker = voices_map
            .into_iter()
            .map(|(speaker, audio)| {
                (
                    speaker,
                    (
                        audio.processed,
                        audio.delivery,
                        audio.reference_lufs,
                        audio.recording_session,
                    ),
                )
            })
            .collect();
        (None, per_speaker)
    };
    let overlay = track
        .overlay_gain_db
        .unwrap_or(resolved.editing.voice.overlay_gain_db);
    let mute = raw
        .recording
        .as_ref()
        .and_then(|r| r.mute.clone())
        .unwrap_or_else(|| vec![Role::Delivery]);
    let se_overrides = load_track_decisions(root, track_name)?
        .filter(|d| !d.se_overrides.is_empty())
        .map(|d| d.se_overrides_canonical_bytes().map_err(invalid))
        .transpose()?;
    let effective_gain_refs: BTreeMap<&str, Option<f64>> = used_labels
        .iter()
        .map(|name| {
            let gain_ref = labels
                .and_then(|l| l.bindings.get(name))
                .and_then(|b| b.gain_reference_lufs);
            (name.as_str(), gain_ref)
        })
        .collect();
    settings_hash(
        V1_TRACK_BUILD_SETTINGS_DOMAIN,
        &(
            track_name,
            audio_build,
            voices_build,
            overlay,
            mute,
            &resolved.editing,
            resolved.qc.local_voice_diff_lu,
            se_overrides,
            se_hash.to_hex(),
            effective_gain_refs,
        ),
    )
}

pub(crate) fn hash_analysis_config_for_track(
    path: &Path,
    track_name: &str,
) -> io::Result<ContentHash> {
    let resolved = resolve_input(path)?;
    let root = resolved.parent().ok_or_else(|| invalid("config parent"))?;
    let raw = parse_work_document(&read(&resolved)?)?;
    let (settings, _, _) = resolve_v1_settings(root, &raw)?;
    let mut decisions = BTreeMap::new();
    if let Some(loaded) = load_track_decisions(root, track_name)? {
        decisions.insert(track_name.to_owned(), loaded);
    }
    v1_analysis_config_for_track(&raw, &settings, track_name, &decisions)
}

impl Work {
    pub fn analysis_config_for_track(&self, track_name: &str) -> io::Result<ContentHash> {
        match &self.mode {
            WorkMode::Edit(raw) => {
                let mut decisions = BTreeMap::new();
                if let Some(loaded) = load_track_decisions(&self.work_root, track_name)? {
                    decisions.insert(track_name.to_owned(), loaded);
                }
                v1_analysis_config_for_track(raw, &self.resolved_settings, track_name, &decisions)
            }
            WorkMode::Final => hash_analysis_config_for_track(&self.config, track_name),
        }
    }

    pub(crate) fn build_settings_for_track(
        &self,
        track_name: &str,
        labels: Option<&crate::se::Labels>,
        used_labels: &BTreeSet<String>,
    ) -> io::Result<ContentHash> {
        let se = crate::se::build_settings_hash(labels, used_labels)?;
        match &self.mode {
            WorkMode::Edit(raw) => v1_build_settings_for_track(
                &self.work_root,
                raw,
                &self.resolved_settings,
                track_name,
                se,
                labels,
                used_labels,
            ),
            WorkMode::Final => Ok(domain_hash(
                INPUT_ONLY_SETTINGS_DOMAIN,
                self.config_file_sha256.as_bytes(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
