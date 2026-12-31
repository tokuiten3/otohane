use crate::voice_lanes::VoiceRole;
use otohane_io::timeline_v3::ClipRole;
#[cfg(test)]
pub(crate) mod fixture;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeOutShape {
    Linear,
    EqualPower,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VoiceMediaReference {
    pub media_id: String,
    pub path: String,
    pub content_sha256: String,
    pub frame_count: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceTrackProjection {
    pub speaker: Option<String>,
    pub track_id: String,
    pub media_id: String,
    pub role: VoiceRole,
    pub muted: bool,
    pub gain_db: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SeMediaReference {
    pub media_id: String,
    pub path: String,
    pub content_sha256: String,
    pub frame_count: i64,
    pub sample_rate: u32,
    pub channels: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SeTrackProjection {
    pub track_id: String,
    pub gain_db: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceRegionProjection {
    pub utterance: Option<VoiceRegion>,

    pub region_id: String,
    pub track_id: String,
    pub media_id: String,
    pub program_start_frame: i64,
    pub source_start_frame: i64,
    pub frame_count: i64,
    pub gain_db: f64,
    pub fade_out_frames: i64,
    pub fade_in_frames: i64,
    pub fade_out_shape: FadeOutShape,
}
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceRegion {
    pub block_id: String,
    pub utterance_id: String,
    pub role: ClipRole,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeRegionProjection {
    pub region_id: String,
    pub placement_id: String,
    pub track_id: String,
    pub media_id: String,
    pub program_start_frame: i64,
    pub source_start_frame: i64,
    pub frame_count: i64,
    pub gain_db: f64,
    pub fade_in_frames: i64,
    pub fade_out_frames: i64,
    pub instruction_gain_db: f64,
}

pub(crate) const MAX_SESSION_REGIONS: usize = 0x4000;
pub(crate) const MAX_SESSION_AUDIO_TRACKS: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct SessionProjection {
    pub sample_rate: u32,
    pub media: Vec<VoiceMediaReference>,
    pub tracks: Vec<VoiceTrackProjection>,
    pub regions: Vec<VoiceRegionProjection>,
    pub program_frame_count: i64,
    pub se_media: Vec<SeMediaReference>,
    pub se_tracks: Vec<SeTrackProjection>,
    pub se_regions: Vec<SeRegionProjection>,
    pub global_output_gain_db: f64,
}

#[derive(Clone, Copy)]
pub(crate) struct ProjectedRegion<'a> {
    pub(crate) id: &'a str,
    pub(crate) track: &'a str,
    pub(crate) media: &'a str,
    pub(crate) start: i64,
    pub(crate) source: i64,
    pub(crate) length: i64,
    pub(crate) gain: f64,
    pub(crate) fade_in: i64,
    pub(crate) fade_out: i64,
    pub(crate) fade_out_shape: FadeOutShape,
    pub(crate) se: bool,
}

impl SessionProjection {
    pub(crate) fn all_regions(&self) -> impl Iterator<Item = ProjectedRegion<'_>> {
        self.regions
            .iter()
            .map(|r| ProjectedRegion {
                id: &r.region_id,
                track: &r.track_id,
                media: &r.media_id,
                start: r.program_start_frame,
                source: r.source_start_frame,
                length: r.frame_count,
                gain: r.gain_db,
                fade_in: r.fade_in_frames,
                fade_out: r.fade_out_frames,
                fade_out_shape: r.fade_out_shape,
                se: false,
            })
            .chain(self.se_regions.iter().map(|r| ProjectedRegion {
                id: &r.region_id,
                track: &r.track_id,
                media: &r.media_id,
                start: r.program_start_frame,
                source: r.source_start_frame,
                length: r.frame_count,
                gain: r.gain_db,
                fade_in: r.fade_in_frames,
                fade_out: r.fade_out_frames,
                fade_out_shape: FadeOutShape::Linear,
                se: true,
            }))
    }
}
