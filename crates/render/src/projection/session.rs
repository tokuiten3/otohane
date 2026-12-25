use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceMediaReference {
    pub media_id: String,
    pub source_id: String,
    pub path: String,
    pub content_sha256: String,
    pub frame_count: i128,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceTrackProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    pub track_id: String,
    pub source_id: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub gain_db: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeMediaReference {
    pub media_id: String,
    pub placement_id: String,
    pub path: String,
    pub content_sha256: String,
    pub frame_count: i128,
    pub sample_rate: i128,
    pub channels: i128,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeTrackProjection {
    pub track_id: String,
    pub display_name: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub pan: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceRegionProjection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance: Option<VoiceRegion>,

    pub region_id: String,
    pub track_id: String,
    pub media_id: String,
    pub program_start_frame: i128,
    pub source_start_frame: i128,
    pub frame_count: i128,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub fade_out_frames: i128,
    #[serde(default)]
    pub fade_in_frames: i128,
    #[serde(default)]
    pub fade_out_type: i32,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceRegion {
    pub block_id: String,
    pub utterance_id: String,
    pub role: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeRegionProjection {
    pub region_id: String,
    pub placement_id: String,
    pub track_id: String,
    pub media_id: String,
    pub program_start_frame: i128,
    pub source_start_frame: i128,
    pub frame_count: i128,
    pub gain_db: f64,
    pub pan: f64,
    pub fade_in_frames: i128,
    pub fade_out_frames: i128,
    #[serde(default)]
    pub instruction_gain_db: f64,
    #[serde(default)]
    pub muted: bool,
}

pub const MAX_SESSION_REGIONS: usize = 0x4000;
pub const MAX_SESSION_AUDIO_TRACKS: usize = 32;
pub(crate) const FADE_OUT_TYPE_EQUAL_POWER: i32 = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionProjection {
    pub sample_rate: i128,
    pub media: Vec<VoiceMediaReference>,
    pub tracks: Vec<VoiceTrackProjection>,
    pub regions: Vec<VoiceRegionProjection>,
    pub program_frame_count: i128,
    #[serde(default)]
    pub se_media: Vec<SeMediaReference>,
    #[serde(default)]
    pub se_tracks: Vec<SeTrackProjection>,
    #[serde(default)]
    pub se_regions: Vec<SeRegionProjection>,
    #[serde(default)]
    pub global_output_gain_db: f64,
}

pub(crate) struct ProjectedRegion<'a> {
    pub(crate) id: &'a str,
    pub(crate) track: &'a str,
    pub(crate) media: &'a str,
    pub(crate) start: i128,
    pub(crate) source: i128,
    pub(crate) length: i128,
    pub(crate) pan: f64,
    pub(crate) gain: f64,
    pub(crate) muted: bool,
    pub(crate) fade_in: i128,
    pub(crate) fade_out: i128,
    pub(crate) fade_type: i32,
    pub(crate) placement: Option<&'a str>,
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
                pan: 0.0,
                gain: r.gain_db,
                muted: r.muted,
                fade_in: r.fade_in_frames,
                fade_out: r.fade_out_frames,
                fade_type: r.fade_out_type,
                placement: None,
            })
            .chain(self.se_regions.iter().map(|r| ProjectedRegion {
                id: &r.region_id,
                track: &r.track_id,
                media: &r.media_id,
                start: r.program_start_frame,
                source: r.source_start_frame,
                length: r.frame_count,
                pan: r.pan,
                gain: r.gain_db,
                muted: r.muted,
                fade_in: r.fade_in_frames,
                fade_out: r.fade_out_frames,
                fade_type: 0,
                placement: Some(&r.placement_id),
            }))
    }
}
