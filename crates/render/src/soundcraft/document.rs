use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct SessionDocument {
    format_version: u32,
    name: String,
    pub sample_rate: u32,
    bit_depth: String,
    frame_rate: String,
    timecode_start: i64,
    tempo: Value,
    pub tracks: Vec<Track>,
    pub sources: Vec<Source>,
    busses: Value,
    outputs: Value,
    markers: Value,
    groups: Value,
    edit: Value,
    pub next_id: i64,
}

impl SessionDocument {
    pub fn new(sources: Vec<Source>, tracks: Vec<Track>, next_id: i64) -> Self {
        Self {
            format_version: 1,
            name: "otohane".into(),
            sample_rate: 48000,
            bit_depth: "Int24".into(),
            frame_rate: "Fps30".into(),
            timecode_start: 0,
            tempo: json!({"tempos":[{"tick":0,"bpm":120.0}],"meters":[{"tick":0,"numerator":4,"denominator":4}]}),
            tracks,
            sources,
            busses: json!([]),
            outputs: json!([{"name":"Out 1-2","first_channel":0,"format":"Stereo"}]),
            markers: json!([]),
            groups: json!([]),
            edit: edit(),
            next_id,
        }
    }
    pub fn mute_except(&mut self, wanted: &HashSet<i64>) {
        for track in &mut self.tracks {
            if track.kind != TrackKind::Master && !wanted.contains(&track.id) {
                track.mixer.mute = true;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Source {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    pub channels: i64,
    pub frames: i64,
    pub sample_rate: i64,
    pub format: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum TrackKind {
    Audio,
    Master,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Track {
    pub id: i64,
    pub name: String,
    pub kind: TrackKind,
    format: String,
    color: [u8; 3],
    height: String,
    pub playlists: [Playlist; 1],
    active_playlist: u32,
    pub mixer: Mixer,
    automation: Value,
    view: String,
    pub comments: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Mixer {
    pub volume_db: f64,
    pub pan: Vec<f64>,
    pub mute: bool,
    solo: bool,
    input: String,
    output: String,
    inserts: Vec<Value>,
    sends: Vec<Value>,
    automation_mode: String,
}
impl Track {
    pub fn new(
        id: i64,
        name: String,
        kind: TrackKind,
        channels: i64,
        volume_db: f64,
        mute: bool,
    ) -> Self {
        let mono = channels == 1;
        let pan = if mono { vec![0.0] } else { vec![-1.0, 1.0] };
        Self {
            id,
            name: name.clone(),
            kind,
            format: if mono { "Mono" } else { "Stereo" }.into(),
            color: [86, 132, 214],
            height: "Medium".into(),
            playlists: [Playlist {
                name,
                clips: vec![],
            }],
            active_playlist: 0,
            mixer: Mixer {
                volume_db,
                pan,
                mute,
                solo: false,
                input: "None".into(),
                output: "Main".into(),
                inserts: vec![Value::Null; 10],
                sends: vec![Value::Null; 10],
                automation_mode: "Read".into(),
            },
            automation: json!([]),
            view: "waveform".into(),
            comments: json!({"otohane_pan":0.0,"mapping":"soundcraft-dual-panner-v1"}).to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Playlist {
    name: String,
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Clip {
    pub id: i64,
    pub name: String,
    pub start: i64,
    pub length: i64,
    pub content: ClipContent,
    pub gain_db: f64,
    pub fade_in: Fade,
    pub fade_out: Fade,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum ClipContent {
    Audio { source: i64, offset: i64 },
}
impl Clip {
    pub fn source(&self) -> i64 {
        let ClipContent::Audio { source, .. } = self.content;
        source
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum FadeShape {
    Linear,
    EqualPower,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Fade {
    pub len: i64,
    pub shape: FadeShape,
    pub curvature: f64,
}
impl Fade {
    pub fn new(len: i64, shape: FadeShape) -> Self {
        Self {
            len,
            shape,
            curvature: 0.0,
        }
    }
}

fn edit() -> Value {
    json!({"tool":"Smart","edit_mode":"Slip","selection":{"start":0,"end":0},"selected_tracks":[],"playhead":0,
        "grid":{"Note":{"value":"Sixteenth","dotted":false,"triplet":false}},"nudge":{"Seconds":1.0},"main_counter":"MinSecs","sub_counter":"Samples",
        "zoom":{"samples_per_px":1024.0,"scroll":0,"waveform_zoom":1.0,"presets":[64.0,256.0,1024.0,4096.0,16384.0]},
        "zoom_toggle":null,"rulers":["min_secs","markers"],"link_timeline_edit":true,"link_track_edit":false,"insertion_follows_playback":false,
        "loop_playback":false,"pre_post_roll":false,"pre_roll":0,"post_roll":0,"tab_to_transient":false,"automation_follows_edit":true,
        "markers_follow_edit":false,"layered_editing":false,"mirrored_midi":false,"click":false,"countoff":false,"countoff_bars":2,
        "midi_merge":false,"record_mode":"normal","loop_record":false,"quickpunch":false,"scrolling":"page","solo_mode":"sip",
        "pre_fader_metering":false,"delay_compensation":true,"keyboard_focus":"commands","timeline_selection":{"start":0,"end":0}})
}
