use super::{
    parse_work_document, read, resolve_v1_settings, voice_specs_v1, RawWorkV1, TrackSpecV1,
};
use crate::{
    filesystem::resolve_input,
    invalid,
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
const STAGE_EDIT_DOMAIN: &[u8] = b"otohane.stage-hash.edit.v1\0";
const STAGE_BUILD_DOMAIN: &[u8] = b"otohane.stage-hash.build.v1\0";
const STAGE_QC_DOMAIN: &[u8] = b"otohane.stage-hash.qc.v1\0";
const V1_TRACK_BUILD_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-v3-track\0";
const INPUT_ONLY_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-input-only-v2\0";

pub(super) fn v1_analysis_hash(
    root: &Path,
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let effective = |specific: Option<&super::TextOverride>, fallback: &Option<String>| {
        specific
            .cloned()
            .unwrap_or_default()
            .apply(fallback.clone())
    };
    let mut tracks = Vec::with_capacity(raw.tracks.len());
    for spec in &raw.tracks {
        let track = match spec {
            TrackSpecV1::Name(_) => None,
            TrackSpecV1::Detailed(track) => Some(track.as_ref()),
        };
        let id = spec.name();
        let script = effective(track.map(|t| &t.script), &raw.script);
        let voices_map = voice_specs_v1(&common, &raw.cast, spec);
        let (audio_analysis, voices_analysis) = if voices_map.is_empty() {
            let base = common.clone().overlay(track.and_then(|t| t.audio.as_ref()));
            (Some((base.edit, base.marker)), BTreeMap::new())
        } else {
            let per_speaker = voices_map
                .into_iter()
                .map(|(speaker, audio)| (speaker, (audio.edit, audio.marker)))
                .collect();
            (None, per_speaker)
        };
        let recording_dialogue_sha256 = load_track_decisions(root, id)?
            .and_then(|decisions| decisions.script_bindings.recording_dialogue_sha256);
        tracks.push((
            id,
            script,
            audio_analysis,
            voices_analysis,
            recording_dialogue_sha256,
        ));
    }
    let marker_detection = raw.recording.as_ref().and_then(|r| r.marker_detection);
    let payload = (
        &raw.work_id,
        &raw.cast,
        tracks,
        marker_detection,
        &resolved.analysis,
    );
    let bytes = crate::settings_hash::canonical_bytes(&payload)?;
    Ok(crate::settings_hash::domain_hash(
        STAGE_ANALYSIS_DOMAIN,
        &bytes,
    ))
}

pub(super) fn v1_stage_hashes(
    root: &Path,
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
    se_labels_path: Option<&Path>,
    loaded_libraries: &[crate::se::library::LoadedSeLibrary],
    decisions: &BTreeMap<String, TrackDecisions>,
    gain_reference: Option<&GainReference>,
) -> io::Result<StageHashes> {
    let analysis_hash = v1_analysis_hash(root, raw, resolved)?;

    let mut edit_tracks = Vec::with_capacity(raw.tracks.len());
    for spec in &raw.tracks {
        let id = spec.name();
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
    let edit_bytes = crate::settings_hash::canonical_bytes(&(analysis_hash.to_hex(), edit_tracks))?;
    let edit_hash = crate::settings_hash::domain_hash(STAGE_EDIT_DOMAIN, &edit_bytes);

    let common = raw.audio.clone().unwrap_or_default();
    let mut build_tracks = Vec::with_capacity(raw.tracks.len());
    for spec in &raw.tracks {
        let track = match spec {
            TrackSpecV1::Name(_) => None,
            TrackSpecV1::Detailed(track) => Some(track.as_ref()),
        };
        let id = spec.name();
        let voices_map = voice_specs_v1(&common, &raw.cast, spec);
        let (audio_build, voices_build) = if voices_map.is_empty() {
            let base = common.clone().overlay(track.and_then(|t| t.audio.as_ref()));
            (
                Some((
                    base.processed,
                    base.delivery,
                    base.reference_lufs
                        .map(crate::settings_hash::normalize_zero),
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
                            audio
                                .reference_lufs
                                .map(crate::settings_hash::normalize_zero),
                            audio.recording_session,
                        ),
                    )
                })
                .collect();
            (None, per_speaker)
        };
        let overlay = crate::settings_hash::normalize_zero(
            track
                .and_then(|t| t.overlay_gain_db)
                .unwrap_or(resolved.editing.voice.overlay_gain_db),
        );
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
                .map(|item| (&item.asset.id, &item.asset.sha256, &item.asset.category))
                .collect();
            (
                &lib.manifest.id,
                lib.manifest
                    .loudness_reference_lufs
                    .map(crate::settings_hash::normalize_zero),
                &lib.manifest.categories,
                assets,
            )
        })
        .collect();
    let build_bytes = crate::settings_hash::canonical_bytes(&(
        edit_hash.to_hex(),
        build_tracks,
        mute,
        &resolved.editing,
        se_labels_hash,
        se_library_fingerprints,
        gain_reference,
    ))?;
    let build_hash = crate::settings_hash::domain_hash(STAGE_BUILD_DOMAIN, &build_bytes);

    let qc_bytes = crate::settings_hash::canonical_bytes(&(build_hash.to_hex(), &resolved.qc))?;
    let qc_hash = crate::settings_hash::domain_hash(STAGE_QC_DOMAIN, &qc_bytes);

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
) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let mut found = None;
    for spec in &raw.tracks {
        if spec.name() == track_name {
            if found.is_some() {
                return Err(invalid("duplicate track"));
            }
            found = Some(spec);
        }
    }
    let spec = found.ok_or_else(|| invalid("unknown track"))?;
    let track = match spec {
        TrackSpecV1::Name(_) => None,
        TrackSpecV1::Detailed(track) => Some(track.as_ref()),
    };
    let voices_map = voice_specs_v1(&common, &raw.cast, spec);
    let (audio_build, voices_build) = if voices_map.is_empty() {
        let base = common.clone().overlay(track.and_then(|t| t.audio.as_ref()));
        (
            Some((
                base.processed,
                base.delivery,
                base.reference_lufs
                    .map(crate::settings_hash::normalize_zero),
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
                        audio
                            .reference_lufs
                            .map(crate::settings_hash::normalize_zero),
                        audio.recording_session,
                    ),
                )
            })
            .collect();
        (None, per_speaker)
    };
    let overlay = crate::settings_hash::normalize_zero(
        track
            .and_then(|t| t.overlay_gain_db)
            .unwrap_or(resolved.editing.voice.overlay_gain_db),
    );
    let mute = raw
        .recording
        .as_ref()
        .and_then(|r| r.mute.clone())
        .unwrap_or_else(|| vec![Role::Delivery]);
    let se_overrides = load_track_decisions(root, track_name)?
        .filter(|d| !d.se_overrides.is_empty())
        .map(|d| d.se_overrides_canonical_bytes().map_err(invalid))
        .transpose()?;
    let bytes = crate::settings_hash::canonical_bytes(&(
        track_name,
        audio_build,
        voices_build,
        overlay,
        mute,
        &resolved.editing,
        se_overrides,
        se_hash.to_hex(),
    ))?;
    Ok(crate::settings_hash::domain_hash(
        V1_TRACK_BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
}

pub(crate) fn hash_analysis_config(path: &Path) -> io::Result<ContentHash> {
    let resolved = resolve_input(path)?;
    let root = resolved.parent().ok_or_else(|| invalid("config parent"))?;
    let raw = parse_work_document(&read(&resolved)?)?;
    let (settings, _, _) = resolve_v1_settings(root, &raw)?;
    v1_analysis_hash(root, &raw, &settings)
}

impl Work {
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
            ),
            WorkMode::Final => Ok(crate::settings_hash::domain_hash(
                INPUT_ONLY_SETTINGS_DOMAIN,
                self.config_file_sha256.as_bytes(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;
