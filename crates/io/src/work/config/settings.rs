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
    let bytes = crate::settings_hash::canonical_bytes(&payload)?;
    Ok(crate::settings_hash::domain_hash(
        STAGE_ANALYSIS_DOMAIN,
        &bytes,
    ))
}

pub(super) fn v1_analysis_config_for_track(
    raw: &RawWorkV1,
    resolved: &ResolvedSettings,
    track_name: &str,
    decisions: &BTreeMap<String, TrackDecisions>,
) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let effective = |specific: Option<&super::TextOverride>, fallback: &Option<String>| {
        specific
            .cloned()
            .unwrap_or_default()
            .apply(fallback.clone())
    };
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
    let bytes = crate::settings_hash::canonical_bytes(&payload)?;
    Ok(crate::settings_hash::domain_hash(
        TRACK_ANALYSIS_CONFIG_DOMAIN,
        &bytes,
    ))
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
            let sounds: Vec<_> = lib
                .sounds
                .values()
                .map(|sound| {
                    (
                        &sound.id,
                        &sound.names,
                        sound
                            .gain_reference_lufs
                            .map(crate::settings_hash::normalize_zero),
                    )
                })
                .collect();
            (
                &lib.manifest.id,
                lib.manifest
                    .loudness_reference_lufs
                    .map(crate::settings_hash::normalize_zero),
                &lib.manifest.categories,
                assets,
                sounds,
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
    labels: Option<&crate::se::Labels>,
    used_labels: &BTreeSet<String>,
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
    let effective_gain_refs: BTreeMap<&str, Option<f64>> = used_labels
        .iter()
        .map(|name| {
            let gain_ref = labels
                .and_then(|l| l.bindings.get(name))
                .and_then(|b| b.gain_reference_lufs)
                .map(crate::settings_hash::normalize_zero);
            (name.as_str(), gain_ref)
        })
        .collect();
    let local_voice_diff_lu = crate::settings_hash::normalize_zero(resolved.qc.local_voice_diff_lu);
    let bytes = crate::settings_hash::canonical_bytes(&(
        track_name,
        audio_build,
        voices_build,
        overlay,
        mute,
        &resolved.editing,
        local_voice_diff_lu,
        se_overrides,
        se_hash.to_hex(),
        effective_gain_refs,
    ))?;
    Ok(crate::settings_hash::domain_hash(
        V1_TRACK_BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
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
            WorkMode::Final => Ok(crate::settings_hash::domain_hash(
                INPUT_ONLY_SETTINGS_DOMAIN,
                self.config_file_sha256.as_bytes(),
            )),
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod n1_regression_tests {
    use super::*;
    use crate::work::save_track_decisions;

    fn write_wav(path: &Path, frames: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let samples = vec![10_000_i32; frames];
        otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
    }

    #[test]
    fn adding_tr3_or_tr2_decisions_does_not_invalidate_tr1_analysis_config_or_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for track in ["Tr1", "Tr2", "Tr3"] {
            write_wav(&root.join(format!("{track}.wav")), 4_800);
            std::fs::write(root.join(format!("{track}.txt")), "こんにちは。\n").unwrap();
        }
        let write_work = |tracks: &str| {
            std::fs::write(
                root.join("otohane.yaml"),
                format!(
                    "schema: otohane.work.v1\nwork_id: demo\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\ntracks: [{tracks}]\n"
                ),
            )
            .unwrap();
            Work::load(root).unwrap()
        };

        let base = write_work("Tr1, Tr2");
        let base_tr1_cfg = base.analysis_config_for_track("Tr1").unwrap();
        let base_profile = crate::snapshot::ProfileInput::from_work(&base).unwrap();
        let base_tr1_snap = base
            .prepare_track(
                "Tr1",
                crate::work::PrepareOptions {
                    clock_id: 1,
                    profile: base_profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap()
            .snapshot
            .identity();

        let mut tr2_decisions = TrackDecisions::default();
        tr2_decisions.script_bindings.recording_dialogue_sha256 = Some("a".repeat(64));
        save_track_decisions(root, "Tr2", &tr2_decisions).unwrap();

        let with_tr3 = write_work("Tr1, Tr2, Tr3");
        assert_eq!(with_tr3.stage_hashes.analysis, base.stage_hashes.analysis);
        assert_eq!(
            with_tr3.analysis_config_for_track("Tr1").unwrap(),
            base_tr1_cfg
        );
        let new_profile = crate::snapshot::ProfileInput::from_work(&with_tr3).unwrap();
        let new_tr1_snap = with_tr3
            .prepare_track(
                "Tr1",
                crate::work::PrepareOptions {
                    clock_id: 1,
                    profile: new_profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap()
            .snapshot
            .identity();
        assert_eq!(new_tr1_snap, base_tr1_snap);

        let mut tr1_decisions = TrackDecisions::default();
        tr1_decisions.script_bindings.recording_dialogue_sha256 = Some("b".repeat(64));
        save_track_decisions(root, "Tr1", &tr1_decisions).unwrap();
        assert_ne!(
            with_tr3.analysis_config_for_track("Tr1").unwrap(),
            base_tr1_cfg
        );
    }

    #[test]
    fn load_build_work_detects_extends_profile_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let work_dir = root.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        write_wav(&work_dir.join("Tr1.wav"), 4_800);
        std::fs::write(work_dir.join("Tr1.txt"), "こんにちは。\n").unwrap();
        let profile_path = root.join("studio.profile.toml");
        std::fs::write(
            &profile_path,
            "schema = \"otohane.profile.v1\"\n[editing.voice]\noverlay_gain_db = -6.0\n",
        )
        .unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nextends: ../studio.profile.toml\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\ntracks: [Tr1]\n",
        )
        .unwrap();

        let work = Work::load(&work_dir).unwrap();
        let profile = crate::snapshot::ProfileInput::from_work(&work).unwrap();
        let prepared = work
            .prepare_track(
                "Tr1",
                crate::work::PrepareOptions {
                    clock_id: 1,
                    profile,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
            )
            .unwrap();
        assert!(prepared.load_build_work(&work_dir).is_ok());

        std::fs::write(
            &profile_path,
            "schema = \"otohane.profile.v1\"\n[editing.voice]\noverlay_gain_db = -9.0\n",
        )
        .unwrap();
        assert!(prepared.load_build_work(&work_dir).is_err());
    }
}
