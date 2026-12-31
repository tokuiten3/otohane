mod bounce;
mod ears;
mod identity;
mod inspection;
mod isolated_se;
pub mod mix;
mod process;
mod stems;
mod wav;

pub use ears::EarFinding;
pub use identity::BinaryIdentity;
pub use isolated_se::IsolatedSeRenderer;
pub use wav::{verify_bus_sum, WavReadback};

use super::{session, SoundcraftError};
use crate::build_timing::{self, TimingStage};
use crate::projection::session::SessionProjection;
use identity::binary_identity;
use inspection::{check_media, inspect};
use otohane_persistence::move_path;
use otohane_plan::snapshot::ContentHash;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
use stems::{bounce_all, stem_document};

#[derive(Debug, Clone, Serialize)]
pub struct ProjectionRender {
    pub schema_version: &'static str,
    pub snapshot_sha256: ContentHash,
    pub ir_sha256: ContentHash,
    pub soundcraft: BinaryIdentity,
    pub session_sha256: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ear_findings: Vec<EarFinding>,
    pub wavs: std::collections::BTreeMap<String, WavReadback>,
    pub placements: Vec<super::session::Placement>,
    pub media: Vec<super::session::MediaRecord>,
    pub engine_readback: Value,
    pub commands: Vec<Value>,
}

#[derive(Clone, Copy)]
pub struct ProjectionBinding {
    pub snapshot_sha256: ContentHash,
    pub ir_sha256: ContentHash,
}

pub fn render_soundcraft_projection(
    projection: &SessionProjection,
    voice_source_id: &str,
    binding: ProjectionBinding,
    binary: &Path,
    output: &Path,
    voice_timeline_sha256: Option<&str>,
) -> Result<ProjectionRender, SoundcraftError> {
    render_selected_projection(
        projection,
        VoiceSelection::Single(voice_source_id),
        binding,
        binary,
        output,
        voice_timeline_sha256,
    )
}

pub fn render_speaker_projection(
    projection: &SessionProjection,
    speakers: &BTreeMap<String, String>,
    binding: ProjectionBinding,
    binary: &Path,
    output: &Path,
) -> Result<ProjectionRender, SoundcraftError> {
    if speakers.is_empty()
        || speakers.keys().any(|s| {
            s.is_empty()
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })
    {
        return Err("invalid speaker identifier".into());
    }
    if projection.tracks.iter().any(|track| {
        track
            .speaker
            .as_ref()
            .is_none_or(|speaker| !speakers.contains_key(speaker))
    }) || speakers.iter().any(|(speaker, source)| {
        !projection
            .tracks
            .iter()
            .any(|track| track.speaker.as_ref() == Some(speaker) && &track.media_id == source)
    }) {
        return Err("speaker/source selection differs from projection".into());
    }
    for speaker in speakers.keys() {
        let audible = projection
            .tracks
            .iter()
            .filter(|t| t.speaker.as_ref() == Some(speaker) && !t.muted)
            .any(|t| {
                projection
                    .regions
                    .iter()
                    .any(|r| r.track_id == t.track_id && r.frame_count > 0)
            });
        if !audible {
            return Err(format!("missing_active_voice: {speaker}").into());
        }
    }
    render_selected_projection(
        projection,
        VoiceSelection::Speakers(speakers),
        binding,
        binary,
        output,
        None,
    )
}

#[derive(Clone, Copy)]
enum VoiceSelection<'a> {
    Single(&'a str),
    Speakers(&'a BTreeMap<String, String>),
}
fn select_voices(
    projection: &SessionProjection,
    selection: VoiceSelection<'_>,
) -> Result<SessionProjection, SoundcraftError> {
    let mut projection = projection.clone();
    let sources: HashSet<_> = match selection {
        VoiceSelection::Speakers(_) => projection
            .tracks
            .iter()
            .filter(|t| !t.muted)
            .map(|t| t.media_id.clone())
            .collect(),
        VoiceSelection::Single(source) => HashSet::from([source.to_owned()]),
    };
    projection.media.retain(|m| sources.contains(&m.media_id));
    projection.tracks.retain(|t| sources.contains(&t.media_id));
    let tracks: HashSet<_> = projection
        .tracks
        .iter()
        .map(|t| t.track_id.as_str())
        .collect();
    projection
        .regions
        .retain(|r| tracks.contains(r.track_id.as_str()));
    if sources.iter().any(|source| {
        projection
            .media
            .iter()
            .filter(|m| &m.media_id == source)
            .count()
            != 1
            || !projection.tracks.iter().any(|t| &t.media_id == source)
    }) {
        return Err("SoundCraft projection requires one selected voice medium per speaker".into());
    }

    Ok(projection)
}
fn hide_host_paths(inspection: &mut Value) {
    inspection["path"] = json!("session/program.scraft");
    if let Some(sources) = inspection["sources"].as_array_mut() {
        for source in sources {
            if let Some(name) = source["path"]
                .as_str()
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .and_then(Path::file_name)
            {
                source["path"] = json!(name.to_string_lossy());
            }
        }
    }
}
fn render_selected_projection(
    projection: &SessionProjection,
    selection: VoiceSelection<'_>,
    binding: ProjectionBinding,
    binary: &Path,
    output: &Path,
    voice_timeline_sha256: Option<&str>,
) -> Result<ProjectionRender, SoundcraftError> {
    let extent = session::validate_session_inputs(projection)?;
    let projection = select_voices(projection, selection)?;
    let root = std::path::absolute(output)?;
    let parent = root.parent().ok_or("output has no parent")?;
    if root.symlink_metadata().is_ok() {
        return Err("SoundCraft output directory already exists".into());
    }
    std::fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".otohane-soundcraft-")
        .tempdir_in(parent)?;
    if binary.to_str().is_none() {
        return Err("SoundCraft binary path is not UTF-8".into());
    }
    let binary = session::absolute(binary)?;
    let identity = build_timing::measure(TimingStage::SoundcraftBinaryHash, || {
        binary_identity(&binary)
    })?;
    let session = build_timing::measure(TimingStage::SoundcraftSessionWrite, || {
        session::write_projection_session(&projection, &stage.path().join("session"))
    })?;
    let mut inspection = build_timing::measure(TimingStage::SoundcraftInspect, || {
        build_timing::record_process_launch(TimingStage::SoundcraftInspect);
        inspect(&binary, &session)
    })?;
    hide_host_paths(&mut inspection);
    let mut lanes = Vec::new();
    let mut stems = Vec::new();
    if let VoiceSelection::Speakers(speakers) = selection {
        for speaker in speakers.keys() {
            let tracks = projection
                .tracks
                .iter()
                .filter(|t| t.speaker.as_ref() == Some(speaker))
                .map(|t| &t.track_id)
                .collect::<HashSet<_>>();
            let mut lane = session.clone();
            lane.placements
                .retain(|p| tracks.contains(&p.track_id) && p.component == "voice");
            let name = format!("voice_{speaker}");
            let stem = stage.path().join(format!("{name}.wav"));
            stems.push(stem);
            lanes.push((name, stem_document(&lane, "voice")?));
        }
    }
    let (commands, wavs) = bounce_all(
        &binary,
        &identity.binary_sha256,
        &session,
        lanes,
        stage.path(),
        extent,
        voice_timeline_sha256,
    )?;
    if !stems.is_empty() {
        let voice = stage.path().join("voice.wav");
        verify_bus_sum(&voice, &stems)?;
        verify_bus_sum(
            &stage.path().join("mix.wav"),
            &[voice, stage.path().join("se.wav")],
        )?;
    }

    build_timing::measure(TimingStage::SoundcraftMediaVerify, || check_media(&session))?;
    if build_timing::measure(TimingStage::SoundcraftBinaryHash, || {
        binary_identity(&binary)
    })? != identity
    {
        return Err("SoundCraft binary changed during export".into());
    }
    let result = ProjectionRender {
        schema_version: "otohane.soundcraft-program.v2",
        snapshot_sha256: binding.snapshot_sha256,
        ir_sha256: binding.ir_sha256,
        soundcraft: identity,
        session_sha256: session::file_sha256(&session.session_path)?,
        ear_findings: if stems.is_empty() {
            vec![]
        } else {
            ears::measure(&projection, stage.path(), &wavs)?
        },
        wavs,
        placements: session.placements,
        media: session.media,
        engine_readback: inspection,
        commands,
    };
    std::fs::write(
        stage.path().join("render-manifest.json"),
        session::json_bytes(&serde_json::to_value(&result)?)?,
    )?;
    move_path(stage.path(), &root).map_err(|e| e.to_string())?;
    Ok(result)
}
