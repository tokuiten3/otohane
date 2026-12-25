use super::{parse_work, read, voice_specs, RawWork, TrackSpec};
use crate::{
    filesystem::resolve_input,
    invalid,
    work::{Work, WorkMode},
};
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

pub(super) fn analysis_config_hash(raw: &RawWork, root: &Path) -> io::Result<ContentHash> {
    let common = raw.audio.clone().unwrap_or_default();
    let effective = |specific: Option<&super::TextOverride>, fallback: &Option<String>| {
        specific
            .cloned()
            .unwrap_or_default()
            .apply(fallback.clone())
    };
    let tracks: Vec<_> = raw
        .tracks
        .iter()
        .map(|spec| {
            let track = match spec {
                TrackSpec::Name(_) => None,
                TrackSpec::Detailed(track) => Some(track.as_ref()),
            };
            let base = common.clone().overlay(track.and_then(|t| t.audio.as_ref()));
            (
                spec.name(),
                effective(track.map(|t| &t.script), &raw.script),
                base.edit,
                base.delivery,
                base.processed,
                base.marker,
                effective(track.map(|t| &t.se_interpretation), &raw.se_interpretation),
            )
        })
        .collect();
    let document = (
        "otohane-work-analysis-v1",
        &raw.work_id,
        tracks,
        &raw.marker_detection,
        &raw.se_labels,
        &raw.editing_profile,
    );
    let voices: Vec<_> = raw
        .tracks
        .iter()
        .map(|spec| voice_specs(&common, raw.speakers.as_deref(), spec))
        .collect();
    let bytes = if voices.iter().all(BTreeMap::is_empty) {
        serde_json::to_vec(&document)
    } else {
        serde_json::to_vec(&("otohane-work-voices-v2", document, voices))
    }
    .map_err(invalid)?;
    let mut hash = Sha256::new();
    hash.update(bytes);
    for (i, source) in super::overlays(root, raw)?.into_iter().enumerate() {
        if let Some(text) = source {
            hash.update([i as u8]);
            hash.update(Sha256::digest(text.as_bytes()));
        }
    }
    let source = super::profile::source_path(root, Some(raw))?
        .map(|path| read(&path))
        .transpose()?;
    let project = super::profile::resolve(source.as_deref().unwrap_or_default())?;
    if source.is_some() || project.diff.get("vocabulary").is_some() {
        hash.update(project.hash);
    }
    if let Some(source) = source {
        hash.update(Sha256::digest(source.as_bytes()));
    }
    if let Some(path) = &raw.editing_profile {
        hash.update(Sha256::digest(
            read(&super::input(root, path, None)?)?.as_bytes(),
        ));
    }
    ContentHash::parse_hex(&format!("{:x}", hash.finalize())).map_err(invalid)
}
pub(crate) fn hash_analysis_config(path: &Path) -> io::Result<ContentHash> {
    let resolved = resolve_input(path)?;
    analysis_config_hash(
        &parse_work(&read(&resolved)?)?,
        resolved.parent().ok_or_else(|| invalid("config parent"))?,
    )
}

const WORK_SETTINGS_DOMAIN: &[u8] = b"otohane-build-work-settings-v1\0";
const BUILD_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-v2\0";
// Intake and final-excerpt inputs skip SE and marker settings, so their builds
// conservatively bind the raw work file instead of a per-track projection.
const INPUT_ONLY_SETTINGS_DOMAIN: &[u8] = b"otohane-build-settings-input-only-v2\0";

fn project_build_work(raw: &RawWork, track_name: &str) -> io::Result<RawWork> {
    let mut projected = raw.clone();
    projected.references.clear();
    let mut found = false;
    let tracks = std::mem::take(&mut projected.tracks);
    for spec in tracks {
        let mut track = spec.into_overrides();
        track.normalize_build_settings();
        if track.track == track_name {
            if std::mem::replace(&mut found, true) {
                return Err(invalid("duplicate track"));
            }
        } else {
            track.clear_foreign_build_settings();
        }
        projected.tracks.push(TrackSpec::Detailed(Box::new(track)));
    }
    if !found {
        return Err(invalid("unknown track"));
    }
    Ok(projected)
}

fn build_work_settings_hash(raw: &RawWork, track_name: &str) -> io::Result<ContentHash> {
    let projected = project_build_work(raw, track_name)?;
    let bytes = crate::settings_hash::canonical_bytes(&(track_name, projected))?;
    Ok(crate::settings_hash::domain_hash(
        WORK_SETTINGS_DOMAIN,
        &bytes,
    ))
}

fn combine_build_settings(work: ContentHash, se: ContentHash) -> io::Result<ContentHash> {
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(work.as_bytes());
    bytes.extend_from_slice(se.as_bytes());
    Ok(crate::settings_hash::domain_hash(
        BUILD_SETTINGS_DOMAIN,
        &bytes,
    ))
}

impl Work {
    pub(crate) fn build_settings_for_track(
        &self,
        track_name: &str,
        labels: Option<&crate::se::Labels>,
        used_labels: &BTreeSet<String>,
    ) -> io::Result<ContentHash> {
        let se = crate::se::build_settings_hash(labels, used_labels)?;
        let base = match &self.mode {
            WorkMode::Edit(raw) => {
                combine_build_settings(build_work_settings_hash(raw, track_name)?, se)?
            }
            _ => crate::settings_hash::domain_hash(
                INPUT_ONLY_SETTINGS_DOMAIN,
                self.config_file_sha256.as_bytes(),
            ),
        };
        if self.project.diff == serde_json::json!({})
            && self.project.profile.is_none()
            && self.project.settings.extends.as_deref() == Some("default")
        {
            return Ok(base);
        }
        combine_build_settings(
            base,
            ContentHash::parse_hex(&self.project.hash).map_err(invalid)?,
        )
    }
}

#[cfg(test)]
mod tests;
