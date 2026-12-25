use std::path::{Path, PathBuf};

use otohane_io::work::{Role, Work};
use otohane_plan::{
    snapshot::{AudioIdentity, AudioRole, InputSnapshot},
    time::{ProgramFrame, SourceFrame},
    timeline::{FadeLaw, SeamTransition, TimelineIr, VoiceClip},
};
use otohane_render::projection::session::{
    SessionProjection, VoiceMediaReference, VoiceRegionProjection, VoiceTrackProjection,
    FADE_OUT_TYPE_EQUAL_POWER,
};

pub(crate) fn invalid(reason: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_string())
}

pub(crate) trait RequiredField<T> {
    fn or_invalid(self, reason: &'static str) -> std::io::Result<T>;
}
impl<T> RequiredField<T> for Option<T> {
    fn or_invalid(self, reason: &'static str) -> std::io::Result<T> {
        self.ok_or_else(|| invalid(reason))
    }
}
#[derive(Clone, Copy)]
enum VoiceRole {
    Edit,
    Processed,
    Delivery,
}

impl VoiceRole {
    fn audio_role(self) -> AudioRole {
        match self {
            Self::Edit => AudioRole::Edit,
            Self::Processed => AudioRole::Processed,
            Self::Delivery => AudioRole::Delivery,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Edit => "edit_source",
            Self::Processed => "processed",
            Self::Delivery => "delivery_source",
        }
    }
}

#[derive(Clone)]
pub struct VoiceLane<'a> {
    media: VoiceLaneMedia<'a>,
    role: VoiceRole,
    pub path: PathBuf,
    pub muted: bool,
}

#[derive(Clone)]
pub struct VoiceLaneMedia<'a> {
    pub audio: &'a AudioIdentity,
}

impl<'a> std::ops::Deref for VoiceLane<'a> {
    type Target = VoiceLaneMedia<'a>;

    fn deref(&self) -> &Self::Target {
        &self.media
    }
}

impl<'a> VoiceLane<'a> {
    pub fn audio(&self) -> &'a AudioIdentity {
        self.media.audio
    }

    pub fn role(&self) -> &'static str {
        self.role.name()
    }
}

pub(crate) fn voice_lanes<'a>(
    snapshot: &'a InputSnapshot,
    work_root: &Path,
) -> std::io::Result<Vec<VoiceLane<'a>>> {
    let work = Work::load(work_root)?;
    voice_lanes_for_work(snapshot, &work)
}

pub fn voice_lanes_for_work<'a>(
    snapshot: &'a InputSnapshot,
    work: &Work,
) -> std::io::Result<Vec<VoiceLane<'a>>> {
    let binding = snapshot.source_binding();
    if work.config_sha256 != snapshot.config().to_hex()
        || work.work_id != binding.work_id().as_str()
    {
        return Err(invalid("work settings do not match the input snapshot"));
    }
    let track = work
        .tracks
        .iter()
        .find(|track| track.name == binding.track_id().as_str())
        .or_invalid("work is missing the snapshot track")?;
    let mute_program = work.mute.contains(&Role::Edit);
    let mute_center = work.mute.contains(&Role::Delivery);
    let paths = match &binding.voice().speaker {
        Some(s) => track
            .voices
            .get(s.as_str())
            .or_invalid("missing speaker audio")?,
        None => &track.audio,
    };
    let processed = paths.processed.is_some();
    let mut lanes = Vec::new();
    for (role, path, muted) in [
        (
            VoiceRole::Edit,
            Some(paths.edit.clone()),
            processed || mute_program,
        ),
        (VoiceRole::Processed, paths.processed.clone(), mute_program),
        (VoiceRole::Delivery, paths.delivery.clone(), mute_center),
    ] {
        match (snapshot.audio(role.audio_role()), path) {
            (Some(audio), Some(path)) => lanes.push(VoiceLane {
                media: VoiceLaneMedia { audio },
                role,
                path,
                muted,
            }),
            (None, None) => (),
            _ => {
                return Err(invalid(format!(
                    "missing or unexpected audio source for {}",
                    role.name()
                )))
            }
        }
    }
    Ok(lanes)
}

pub(crate) fn voice_projection(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    lanes: &[VoiceLane<'_>],
) -> std::io::Result<SessionProjection> {
    let mut project = SessionProjection {
        sample_rate: i128::from(ir.clock().rate().hz()),
        media: Vec::new(),
        tracks: Vec::new(),
        regions: Vec::new(),
        program_frame_count: i128::from(ir.length()),
        se_media: Vec::new(),
        se_tracks: Vec::new(),
        se_regions: Vec::new(),
        global_output_gain_db: 0.0,
    };

    let mut clips = Vec::new();
    for (index, item) in ir.items().iter().enumerate() {
        let Some(clip) = item.voice() else { continue };
        if clip.material().bundle() != snapshot.bundle() {
            return Err(invalid("timeline IR belongs to another input bundle"));
        }
        clips.push((clip, voice_geometry(clip, index, ir)?));
    }
    for lane in lanes {
        let audio = lane.audio;
        let source_id = audio.media().id().as_str().to_owned();
        let role = lane.role();
        let display_name =
            (audio.role() == AudioRole::Processed).then(|| format!("PROCESSED｜{source_id}"));
        let track_id = format!("voice-{role}");
        project.media.push(VoiceMediaReference {
            media_id: source_id.clone(),
            source_id: source_id.clone(),
            path: lane
                .path
                .to_str()
                .or_invalid("media path is not UTF-8")?
                .into(),
            content_sha256: audio.sha256().to_hex(),
            frame_count: i128::from(audio.media().frames()),
        });
        project.tracks.push(VoiceTrackProjection {
            speaker: None,
            track_id: track_id.clone(),
            source_id: source_id.clone(),
            roles: vec![role.into()],
            display_name,
            muted: lane.muted,
            gain_db: 0.0,
        });
        for (clip, geometry) in &clips {
            project.regions.push(VoiceRegionProjection {
                utterance: None,
                region_id: format!("{track_id}:{}", clip.id()),
                track_id: track_id.clone(),
                media_id: source_id.clone(),
                program_start_frame: i128::from(geometry.program_start.value()),
                source_start_frame: i128::from(geometry.source_start.value()),
                frame_count: i128::from(geometry.frames),
                display_name: Some(clip.id().into()),
                gain_db: clip.gain().db(),
                muted: false,
                fade_out_frames: i128::from(geometry.fade_out),
                fade_in_frames: i128::from(geometry.fade_in),
                fade_out_type: geometry.fade_type,
            });
        }
    }
    Ok(project)
}

struct VoiceGeometry {
    program_start: ProgramFrame,
    source_start: SourceFrame,
    frames: i64,
    fade_in: i64,
    fade_out: i64,
    fade_type: i32,
}

fn voice_geometry(
    clip: &VoiceClip,
    index: usize,
    ir: &TimelineIr,
) -> std::io::Result<VoiceGeometry> {
    let mut program_start = clip.program().start();
    let mut program_end = clip.program().end();
    let mut source_start = clip.source().start();
    let mut source_end = clip.source().end();
    let (mut fade_in, mut fade_out, mut fade_type) = (0, 0, 0);
    let previous = index.checked_sub(1).and_then(|index| ir.seams().get(index));
    if let Some(previous) = previous {
        match previous.transition {
            SeamTransition::None | SeamTransition::Ramps { right: None, .. } => {}
            SeamTransition::Ramps {
                right: Some(fade), ..
            } => {
                if fade.law != FadeLaw::Linear {
                    return Err(invalid("the session cannot encode this incoming fade law"));
                }
                fade_in = fade.range.len();
            }
            SeamTransition::Crossfade(fade) => {
                program_start = fade.program.end();
                source_start = fade.right_read.end();
            }
        }
    }
    if let Some(next) = ir.seams().get(index) {
        match next.transition {
            SeamTransition::None | SeamTransition::Ramps { left: None, .. } => {}
            SeamTransition::Ramps {
                left: Some(fade), ..
            } => {
                if fade.law != FadeLaw::Linear {
                    return Err(invalid("the session cannot encode this outgoing fade law"));
                }
                fade_out = fade.range.len();
            }
            SeamTransition::Crossfade(fade) => {
                if fade.law != FadeLaw::EqualPower {
                    return Err(invalid("the session cannot encode a linear crossfade"));
                }
                program_end = fade.program.end();
                source_end = fade.left_read.end();
                fade_out = fade.program.len();
                fade_type = FADE_OUT_TYPE_EQUAL_POWER;
            }
        }
    }
    let frames = program_end.value() - program_start.value();
    // The incoming region can consist entirely of the source read by the preceding crossfade.
    if frames < 0 || (frames == 0 && !previous.is_some_and(|seam| seam.explicit_crossfade)) {
        return Err(invalid(format!(
            "voice region for {} has no carrier frames",
            clip.id()
        )));
    }
    if source_end.value() - source_start.value() != frames {
        return Err(invalid(format!(
            "voice region for {} has inconsistent carrier geometry",
            clip.id()
        )));
    }
    Ok(VoiceGeometry {
        program_start,
        source_start,
        frames,
        fade_in,
        fade_out,
        fade_type,
    })
}

#[cfg(test)]
mod tests;
