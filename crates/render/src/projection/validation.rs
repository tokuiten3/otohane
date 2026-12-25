use crate::voice_lanes::invalid;
use otohane_foundation::quoted;
use otohane_render::projection::session::{
    SessionProjection, VoiceTrackProjection, FADE_OUT_TYPE_EQUAL_POWER,
};
use std::collections::{HashMap, HashSet};

fn has_source_role(track: &VoiceTrackProjection) -> bool {
    track.display_name.is_some()
        || track
            .roles
            .iter()
            .any(|role| role == "edit_source" || role == "delivery_source")
}

impl super::session::ProjectedRegion<'_> {
    fn validate(
        &self,
        program_frames: i128,
        media_frames: i128,
        allow_empty: bool,
    ) -> std::io::Result<i128> {
        let id = quoted(self.id);
        if self.source < 0 || self.length < 0 || (self.length == 0 && !allow_empty) {
            return Err(invalid(format!("region {id} has invalid source geometry")));
        }
        let end = self
            .start
            .checked_add(self.length)
            .filter(|&end| self.start >= 0 && end <= program_frames)
            .ok_or_else(|| invalid(format!("region {id} exceeds program timeline")))?;
        if self
            .source
            .checked_add(self.length)
            .is_none_or(|end| end > media_frames)
        {
            return Err(invalid(format!("region {id} exceeds full source")));
        }
        if self.fade_in < 0
            || self.fade_out < 0
            || self
                .fade_in
                .checked_add(self.fade_out)
                .is_none_or(|sum| sum > self.length)
        {
            return Err(invalid(format!("region {id} has fade outside clip length")));
        }
        if !self.gain.is_finite() {
            return Err(invalid(format!("region {id} has non-finite gain")));
        }
        if self.pan != 0.0 {
            return Err(invalid("SE regions require baked center pan"));
        }
        Ok(end)
    }
}

pub fn validate_projection(p: &SessionProjection) -> std::io::Result<()> {
    if p.sample_rate <= 0 {
        return Err(invalid("projection sample_rate must be positive"));
    }
    if p.program_frame_count <= 0 {
        return Err(invalid("projection program_frame_count must be positive"));
    }
    if p.media.is_empty() || p.tracks.is_empty() {
        return Err(invalid("session projection requires media and tracks"));
    }
    let media: HashMap<_, _> = p.media.iter().map(|m| (m.media_id.as_str(), m)).collect();
    let sources: HashMap<_, _> = p.media.iter().map(|m| (m.source_id.as_str(), m)).collect();
    let tracks: HashMap<_, _> = p.tracks.iter().map(|t| (t.track_id.as_str(), t)).collect();
    let se_media: HashMap<_, _> = p
        .se_media
        .iter()
        .map(|m| (m.media_id.as_str(), m))
        .collect();
    let se_tracks: HashSet<_> = p.se_tracks.iter().map(|t| t.track_id.as_str()).collect();
    if media.len() != p.media.len() || sources.len() != p.media.len() {
        return Err(invalid(
            "projection media IDs and source IDs must be unique",
        ));
    }
    if tracks.len() != p.tracks.len() {
        return Err(invalid("projection track IDs must be unique"));
    }
    if media.keys().any(|id| se_media.contains_key(id)) {
        return Err(invalid("voice and SE media IDs must be disjoint"));
    }
    if tracks.keys().any(|id| se_tracks.contains(id)) {
        return Err(invalid("voice and SE track IDs must be disjoint"));
    }
    if se_media.len() != p.se_media.len() {
        return Err(invalid("projection SE media IDs must be unique"));
    }
    if se_tracks.len() != p.se_tracks.len() {
        return Err(invalid("projection SE track IDs must be unique"));
    }
    let regions: HashSet<_> = p.regions.iter().map(|r| r.region_id.as_str()).collect();
    let se_regions: HashSet<_> = p.se_regions.iter().map(|r| r.region_id.as_str()).collect();
    if regions.len() != p.regions.len() {
        return Err(invalid("projection region IDs must be unique"));
    }
    if se_regions.len() != p.se_regions.len() {
        return Err(invalid("projection SE region IDs must be unique"));
    }
    if !regions.is_disjoint(&se_regions) {
        return Err(invalid("voice and SE region IDs must be disjoint"));
    }
    let mut edit_by_speaker = HashMap::new();
    let mut source_owners = HashMap::new();
    for t in &p.tracks {
        let owner = t.speaker.as_deref();
        if source_owners
            .insert(&t.source_id, owner)
            .is_some_and(|old| old != owner)
        {
            return Err(invalid("voice source has multiple speakers"));
        }
        if t.roles.iter().any(|r| r == "edit_source")
            && edit_by_speaker
                .insert(owner, &t.source_id)
                .is_some_and(|old| old != &t.source_id)
        {
            return Err(invalid(
                "projection requires exactly one edit-source media identity per speaker",
            ));
        }
    }
    if p.tracks
        .iter()
        .any(|t| !edit_by_speaker.contains_key(&t.speaker.as_deref()))
        || (edit_by_speaker.len() > 1 && edit_by_speaker.contains_key(&None))
    {
        return Err(invalid(
            "projection requires exactly one edit-source media identity per speaker",
        ));
    }
    for m in &p.media {
        if m.frame_count <= 0 {
            return Err(invalid(format!(
                "media {} has non-positive length",
                quoted(&m.media_id)
            )));
        }
        if !p.tracks.iter().any(|t| t.source_id == m.source_id) {
            return Err(invalid(format!(
                "media {} is not bound to a source track",
                quoted(&m.media_id)
            )));
        }
    }
    for t in &p.tracks {
        if !sources.contains_key(t.source_id.as_str()) {
            return Err(invalid(format!(
                "track {} references unknown source",
                quoted(&t.track_id)
            )));
        }
        if !has_source_role(t) {
            return Err(invalid(format!(
                "track {} has no output source role",
                quoted(&t.track_id)
            )));
        }
        if !t.gain_db.is_finite() {
            return Err(invalid(format!(
                "track {} has non-finite gain",
                quoted(&t.track_id)
            )));
        }
    }
    for t in &p.se_tracks {
        if t.pan != 0.0 {
            return Err(invalid("SE tracks require center pan"));
        }
        if !t.gain_db.is_finite() {
            return Err(invalid(format!(
                "track {} has non-finite gain",
                quoted(&t.track_id)
            )));
        }
    }
    if !p.global_output_gain_db.is_finite() {
        return Err(invalid("global output gain must be finite"));
    }
    for m in &p.se_media {
        if m.sample_rate != p.sample_rate {
            return Err(invalid("SE media sample rate differs from voice"));
        }
        if m.frame_count <= 0 {
            return Err(invalid(format!(
                "media {} has non-positive length",
                quoted(&m.media_id)
            )));
        }
    }
    let mut spans = Vec::new();
    let mut used = HashSet::new();
    for r in p.all_regions() {
        let frames = if r.placement.is_some() {
            se_media
                .get(r.media)
                .filter(|_| se_tracks.contains(r.track))
                .map(|m| m.frame_count)
        } else {
            media
                .get(r.media)
                .filter(|m| {
                    tracks
                        .get(r.track)
                        .is_some_and(|t| t.source_id == m.source_id)
                })
                .map(|m| m.frame_count)
        }
        .ok_or_else(|| invalid(format!("region {} has inconsistent bindings", quoted(r.id))))?;
        let end = r.validate(p.program_frame_count, frames, r.placement.is_none())?;
        spans.push((r.track, r.start, r.id, end));
        used.insert(r.media);
    }
    if p.se_regions
        .iter()
        .any(|r| !r.instruction_gain_db.is_finite())
    {
        return Err(invalid("SE region has non-finite instruction gain"));
    }
    if used.len() != media.len() + se_media.len() {
        return Err(invalid("every media item must be reachable from a region"));
    }
    if p.regions.iter().any(|region| region.frame_count == 0) {
        let mut voice: Vec<_> = p.regions.iter().collect();
        voice.sort_unstable_by_key(|region| {
            (
                region.track_id.as_str(),
                region.program_start_frame,
                region.frame_count > 0,
                region.region_id.as_str(),
            )
        });
        for (index, region) in voice
            .iter()
            .enumerate()
            .filter(|(_, region)| region.frame_count == 0)
        {
            let preceding = index.checked_sub(1).map(|previous| voice[previous]);
            if !preceding.is_some_and(|left| {
                left.track_id == region.track_id
                    && left.media_id == region.media_id
                    && !left.muted
                    && !region.muted
                    && left.fade_out_type == FADE_OUT_TYPE_EQUAL_POWER
                    && left.fade_out_frames > 0
                    && left.program_start_frame + left.frame_count == region.program_start_frame
                    && left.fade_out_frames <= region.source_start_frame
            }) {
                return Err(invalid(format!(
                    "region {} has no incoming crossfade",
                    quoted(&region.region_id)
                )));
            }
        }
    }
    spans.sort_unstable_by_key(|&(track, start, id, end)| (track, start, end > start, id));
    for pair in spans.windows(2) {
        if pair[0].0 == pair[1].0 && pair[0].3 > pair[1].1 {
            return Err(invalid("unintended same-track overlap in projection"));
        }
    }
    Ok(())
}
