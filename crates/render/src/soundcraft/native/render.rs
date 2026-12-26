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
pub use inspection::{
    inspect, EngineInspection, InspectionClip, InspectionSource, InspectionTrack,
};
pub use isolated_se::{IsolatedSeRender, IsolatedSeRenderer};
pub use process::{run, run_with_timeout};
pub use wav::{verify_bus_sum, verify_soundcraft_wav, WavReadback};

use super::session;
use crate::build_cache::RenderCacheContext;
use crate::build_timing::{self, TimingStage};
use bounce::Bounce;
use identity::binary_identity_typed;
use inspection::{check_media_typed, inspect_typed};
use otohane_persistence::move_path;
use otohane_render::projection::session::SessionProjection;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};
use stems::{bounce_components, join_bounce, stem_document, write_stem};
use wav::verify_soundcraft_wav_typed;

#[derive(Debug)]
pub enum SoundcraftError {
    Io {
        source: std::io::Error,
        path: Option<PathBuf>,
    },
    Command {
        code: i32,
        stderr: String,
    },
    Contract(String),
}
impl SoundcraftError {
    pub(super) fn io(source: std::io::Error) -> Self {
        Self::Io { source, path: None }
    }
    pub(super) fn io_path(source: std::io::Error, path: &Path) -> Self {
        Self::Io {
            source,
            path: Some(path.to_path_buf()),
        }
    }
}
impl From<String> for SoundcraftError {
    fn from(s: String) -> Self {
        Self::Contract(s)
    }
}
impl From<&str> for SoundcraftError {
    fn from(s: &str) -> Self {
        Self::Contract(s.into())
    }
}
impl std::fmt::Display for SoundcraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io {
                source,
                path: Some(path),
            } => write!(f, "{}: {source}", path.display()),
            Self::Io { source, .. } => source.fmt(f),
            Self::Command { code, stderr } => {
                write!(f, "SoundCraft command failed ({code}): {stderr}")
            }
            Self::Contract(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for SoundcraftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectionRender {
    pub schema_version: &'static str,
    pub snapshot_sha256: String,
    pub ir_sha256: String,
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

pub struct ProjectionBinding<'a> {
    pub snapshot_sha256: &'a str,
    pub ir_sha256: &'a str,
}

pub fn render_soundcraft_projection(
    projection: &SessionProjection,
    voice_source_id: &str,
    binding: ProjectionBinding<'_>,
    binary: &Path,
    output: &Path,
) -> Result<ProjectionRender, SoundcraftError> {
    render_soundcraft_projection_with_context(
        projection,
        voice_source_id,
        binding,
        binary,
        output,
        None,
    )
}

pub fn render_soundcraft_projection_with_context(
    projection: &SessionProjection,
    voice_source_id: &str,
    binding: ProjectionBinding<'_>,
    binary: &Path,
    output: &Path,
    cache_context: Option<&RenderCacheContext>,
) -> Result<ProjectionRender, SoundcraftError> {
    render_selected_projection(
        projection,
        &BTreeMap::from([(String::new(), voice_source_id.to_owned())]),
        binding,
        binary,
        output,
        cache_context,
    )
}

pub fn render_speaker_projection(
    projection: &SessionProjection,
    speakers: &BTreeMap<String, String>,
    binding: ProjectionBinding<'_>,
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
            .any(|track| track.speaker.as_ref() == Some(speaker) && &track.source_id == source)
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
                    .any(|r| r.track_id == t.track_id && !r.muted && r.frame_count > 0)
            });
        if !audible {
            return Err(format!("missing_active_voice: {speaker}").into());
        }
    }
    render_selected_projection(projection, speakers, binding, binary, output, None)
}

fn render_selected_projection(
    projection: &SessionProjection,
    speakers: &BTreeMap<String, String>,
    binding: ProjectionBinding<'_>,
    binary: &Path,
    output: &Path,
    cache_context: Option<&RenderCacheContext>,
) -> Result<ProjectionRender, SoundcraftError> {
    for hash in [binding.snapshot_sha256, binding.ir_sha256] {
        otohane_io::se_rate::sha256_hex(hash, "SoundCraft timeline binding")
            .map_err(|e| e.to_string())?;
    }
    let extent = session::validate_session_inputs(projection)?;
    let mut projection = projection.clone();
    let multi = !speakers.contains_key("");
    let sources: HashSet<_> = if multi {
        projection
            .tracks
            .iter()
            .filter(|t| !t.muted)
            .map(|t| t.source_id.clone())
            .collect()
    } else {
        speakers.values().cloned().collect()
    };
    projection.media.retain(|m| sources.contains(&m.source_id));
    projection.tracks.retain(|t| sources.contains(&t.source_id));
    let tracks: HashSet<_> = projection
        .tracks
        .iter()
        .map(|t| t.track_id.as_str())
        .collect();
    projection
        .regions
        .retain(|r| tracks.contains(r.track_id.as_str()));
    if (!multi && sources.len() != speakers.len())
        || sources.iter().any(|source| {
            projection
                .media
                .iter()
                .filter(|m| &m.source_id == source)
                .count()
                != 1
                || !projection.tracks.iter().any(|t| &t.source_id == source)
        })
    {
        return Err("SoundCraft projection requires one selected voice medium per speaker".into());
    }
    let root = std::path::absolute(output).map_err(SoundcraftError::io)?;
    let parent = root.parent().ok_or("output has no parent")?;
    if root.symlink_metadata().is_ok() {
        return Err("SoundCraft output directory already exists".into());
    }
    std::fs::create_dir_all(parent).map_err(SoundcraftError::io)?;
    let stage = tempfile::Builder::new()
        .prefix(".otohane-soundcraft-")
        .tempdir_in(parent)
        .map_err(SoundcraftError::io)?;
    let binary = session::absolute_typed(
        binary
            .to_str()
            .ok_or("SoundCraft binary path is not UTF-8")?,
    )?;
    let identity = build_timing::measure(TimingStage::SoundcraftBinaryHash, || {
        binary_identity_typed(&binary)
    })?;
    let session = build_timing::measure(TimingStage::SoundcraftSessionWrite, || {
        session::write_projection_session(&projection, &stage.path().join("session"))
    })?;
    let mut inspection = build_timing::measure(TimingStage::SoundcraftInspect, || {
        build_timing::record_process_launch(TimingStage::SoundcraftInspect);
        inspect_typed(&binary, &session)
    })?;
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
    let mut lanes = Vec::new();
    for speaker in speakers.keys().filter(|speaker| !speaker.is_empty()) {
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
        let path = write_stem(stage.path(), &name, &stem_document(&lane, "voice")?)?;
        lanes.push((name, path, stem));
    }
    let (components, lane_runs) = std::thread::scope(|scope| {
        let handles: Vec<_> = lanes
            .iter()
            .map(|(_, path, stem)| {
                let binary = &binary;
                scope.spawn(move || {
                    let output = stem.to_string_lossy();
                    Bounce::new(&output, 0, extent).run(binary, path).map(drop)
                })
            })
            .collect();
        let components = bounce_components(
            &binary,
            &identity.binary_sha256,
            &session,
            stage.path(),
            extent,
            cache_context,
        );
        let lane_runs: Vec<_> = handles.into_iter().map(join_bounce).collect();
        (components, lane_runs)
    });
    let (mut commands, mut wavs) = components?;
    let mut stems = Vec::new();
    for ((name, _, stem), run) in lanes.into_iter().zip(lane_runs) {
        run?;
        commands.push(Bounce::new("", 0, extent).manifest_command(&name));
        wavs.insert(name, verify_soundcraft_wav_typed(&stem, extent)?);
        stems.push(stem);
    }
    if !stems.is_empty() {
        let voice = stage.path().join("voice.wav");
        verify_bus_sum(&voice, &stems)?;
        verify_bus_sum(
            &stage.path().join("mix.wav"),
            &[voice, stage.path().join("se.wav")],
        )?;
    }

    build_timing::measure(TimingStage::SoundcraftMediaVerify, || {
        check_media_typed(&session)
    })?;
    if build_timing::measure(TimingStage::SoundcraftBinaryHash, || {
        binary_identity_typed(&binary)
    })? != identity
    {
        return Err("SoundCraft binary changed during export".into());
    }
    let result = ProjectionRender {
        schema_version: "otohane.soundcraft-program.v2",
        snapshot_sha256: binding.snapshot_sha256.into(),
        ir_sha256: binding.ir_sha256.into(),
        soundcraft: identity,
        session_sha256: session::file_sha256_typed(&session.session_path)?,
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
        session::json_bytes(&serde_json::to_value(&result).map_err(|e| e.to_string())?)?,
    )
    .map_err(SoundcraftError::io)?;
    move_path(stage.path(), &root).map_err(|e| e.to_string())?;
    Ok(result)
}
