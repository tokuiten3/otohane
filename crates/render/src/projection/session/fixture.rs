use super::*;
use otohane_io::timeline_v3::ClipRole;
use std::path::Path;

pub(crate) fn project(frames: i64) -> SessionProjection {
    SessionProjection {
        sample_rate: 48000,
        media: vec![],
        tracks: vec![],
        regions: vec![],
        program_frame_count: frames,
        se_media: vec![],
        se_tracks: vec![],
        se_regions: vec![],
        global_output_gain_db: 0.0,
    }
}

impl SessionProjection {
    pub(crate) fn add_voice(
        &mut self,
        track: &str,
        media: &str,
        path: &Path,
        hash: &str,
        range: std::ops::Range<i64>,
        turn: Option<(&str, ClipRole)>,
    ) {
        self.media.push(VoiceMediaReference {
            media_id: media.into(),
            path: path.to_str().unwrap().into(),
            content_sha256: hash.into(),
            frame_count: self.program_frame_count,
        });
        self.tracks.push(VoiceTrackProjection {
            speaker: turn.map(|_| track.into()),
            track_id: track.into(),
            media_id: media.into(),
            role: VoiceRole::Edit,
            muted: false,
            gain_db: 0.0,
        });
        self.regions.push(VoiceRegionProjection {
            utterance: turn.map(|(id, role)| VoiceRegion {
                block_id: "b0001".into(),
                utterance_id: id.into(),
                role,
            }),
            region_id: format!("r{track}"),
            track_id: track.into(),
            media_id: media.into(),
            program_start_frame: range.start,
            source_start_frame: 0,
            frame_count: range.end - range.start,
            gain_db: 0.0,
            fade_out_frames: 0,
            fade_in_frames: 0,
            fade_out_shape: FadeOutShape::Linear,
        });
    }

    pub(crate) fn add_effect(
        &mut self,
        track: &str,
        media: &str,
        path: &Path,
        hash: &str,
        frames: i64,
    ) {
        self.se_media.push(SeMediaReference {
            media_id: media.into(),
            path: path.to_str().unwrap().into(),
            content_sha256: hash.into(),
            frame_count: frames,
            sample_rate: 48000,
            channels: 2,
        });
        self.se_tracks.push(SeTrackProjection {
            track_id: track.into(),
            gain_db: 0.0,
        });
    }
}
pub(crate) fn effect(
    track: &str,
    media: &str,
    placement: &str,
    id: &str,
    range: std::ops::Range<i64>,
) -> SeRegionProjection {
    SeRegionProjection {
        region_id: id.into(),
        placement_id: placement.into(),
        track_id: track.into(),
        media_id: media.into(),
        program_start_frame: range.start,
        source_start_frame: 0,
        frame_count: range.end - range.start,
        gain_db: 0.0,
        fade_in_frames: 0,
        fade_out_frames: 0,
        instruction_gain_db: 0.0,
    }
}
