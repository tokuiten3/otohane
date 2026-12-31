use super::document::{
    Clip, ClipContent, Fade, FadeShape, SessionDocument, Source, Track, TrackKind,
};
use super::SoundcraftError;
use crate::projection::session::SessionProjection;
use crate::projection::session::{FadeOutShape, ProjectedRegion};
use crate::projection::validation::validate_projection;
use otohane_foundation::quoted;
use otohane_foundation::tempspace::expand_current_user;
use otohane_persistence::file_identity;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn file_sha256(path: &Path) -> Result<String, SoundcraftError> {
    otohane_persistence::sha256_stable_file(path).map_err(|error| match error {
        otohane_persistence::Error::Io(io) => SoundcraftError::io_path(io, path),
        other => other.to_string().into(),
    })
}

pub fn json_bytes(value: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}
pub const TRACK_GAIN_DB: std::ops::RangeInclusive<f64> = -144.0..=12.0;
pub const CLIP_GAIN_DB: std::ops::RangeInclusive<f64> = -144.0..=48.0;
pub(super) fn gain(
    value: f64,
    name: &str,
    range: std::ops::RangeInclusive<f64>,
) -> Result<f64, String> {
    if !value.is_finite() || !range.contains(&value) {
        return Err(format!("{name} is outside SoundCraft's supported range"));
    }
    Ok(value)
}
pub(super) fn validate_session_inputs(projection: &SessionProjection) -> Result<i64, String> {
    validate_projection(projection).map_err(|e| e.to_string())?;
    if projection.sample_rate != 48000 {
        return Err("SoundCraft program requires 48000 Hz without resampling".into());
    }
    let extent = projection.program_frame_count;
    if extent >= 1 << 53 {
        return Err("program extent must be a bounded integer sample".into());
    }
    if extent > 48000 * 4 * 3600 {
        return Err("SoundCraft bounce is limited to four hours".into());
    }
    Ok(extent)
}
fn validate_gains(projection: &SessionProjection) -> Result<(), String> {
    for t in &projection.tracks {
        gain(t.gain_db, "track volume", TRACK_GAIN_DB)?;
    }
    for t in &projection.se_tracks {
        gain(t.gain_db, "track volume", TRACK_GAIN_DB)?;
    }
    for db in projection
        .regions
        .iter()
        .map(|r| r.gain_db)
        .chain(projection.se_regions.iter().map(|r| r.gain_db))
    {
        gain(db, "clip gain", CLIP_GAIN_DB)?;
    }
    gain(
        projection.global_output_gain_db,
        "output volume",
        TRACK_GAIN_DB,
    )?;
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaRecord {
    pub media_id: String,
    pub path: String,
    pub content_sha256: String,
    pub sample_rate: i64,
    pub channels: i64,
    pub frame_count: i64,
    pub source_id: String,
    pub id: i64,
}
#[derive(Debug, Clone, Serialize)]
pub struct Segment {
    pub clip_id: i64,
    pub start: i64,
    pub offset: i64,
    pub length: i64,
    pub fade_in: i64,
    pub fade_out: i64,
    pub parent_region_id: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct Placement {
    pub component: String,
    pub region_id: String,
    pub track_id: String,
    pub media_id: String,
    pub clip_id: i64,
    pub soundcraft_track_id: i64,
    pub original_start: i64,
    pub original_offset: i64,
    pub original_length: i64,
    pub start: i64,
    pub offset: i64,
    pub length: i64,
    pub fade_in: i64,
    pub fade_out: i64,
    pub pan: f64,
    pub segments: Vec<Segment>,
}
#[derive(Debug, Clone)]
pub(super) struct SoundcraftSession {
    pub session_path: PathBuf,
    pub document: SessionDocument,
    pub placements: Vec<Placement>,
    pub media: Vec<MediaRecord>,
}

pub(super) fn verify_soundcraft_session(
    session: &SoundcraftSession,
) -> Result<(), SoundcraftError> {
    let bytes = std::fs::read(&session.session_path)
        .map_err(|e| SoundcraftError::io_path(e, &session.session_path))?;
    let document: serde_json::Value = serde_json::from_slice(&bytes)?;
    if document != serde_json::to_value(&session.document)? {
        return Err("SoundCraft session readback mismatch".into());
    }
    Ok(())
}

pub(super) fn absolute(path: &Path) -> Result<PathBuf, SoundcraftError> {
    let expanded = expand_current_user(path).map_err(|e| SoundcraftError::io_path(e, path))?;
    std::fs::canonicalize(expanded).map_err(|e| SoundcraftError::io_path(e, path))
}
fn file_format(info: &otohane_audio::media::audio_io::SoundInfo) -> Result<&'static str, String> {
    match info.container.name() {
        "WAV" | "WAVEX" => Ok("Wav"),
        "AIFF" => Ok("Aiff"),
        "FLAC" => Ok("Flac"),
        format => Err(format!("unsupported referenced audio format: {format}")),
    }
}
fn preflight_media(
    p: &SessionProjection,
) -> Result<(Vec<MediaRecord>, Vec<Source>), SoundcraftError> {
    let mut media = Vec::new();
    let mut sources = Vec::new();
    let items = p
        .media
        .iter()
        .map(|m| {
            (
                &m.media_id,
                &m.path,
                &m.content_sha256,
                &m.frame_count,
                None,
            )
        })
        .chain(p.se_media.iter().map(|m| {
            (
                &m.media_id,
                &m.path,
                &m.content_sha256,
                &m.frame_count,
                Some(&m.channels),
            )
        }));
    for (id, path, expected, frames, channels) in items {
        let path = absolute(Path::new(path))?;
        let before = otohane_persistence::path_snapshot(&path)?;
        let digest = file_sha256(&path)?;
        let info = otohane_audio::media::audio_io::sound_info(&path).map_err(|e| e.detail)?;
        let after = otohane_persistence::path_snapshot(&path)?;
        if &digest != expected || file_identity(&before) != file_identity(&after) {
            return Err(format!("media SHA or stability mismatch: {id}").into());
        }
        if info.samplerate != 48000 || *frames != info.frames || !(1..=2).contains(&info.channels) {
            return Err(format!("media geometry mismatch: {id}").into());
        }
        if channels.is_some_and(|c| *c != info.channels as u32) {
            return Err(format!("media channel mismatch: {id}").into());
        }

        let format = file_format(&info)?;
        let number = media.len() as i64 + 1;
        let path = path.to_string_lossy().to_string();
        sources.push(Source {
            id: number,
            name: format!("source-{number}"),
            path: PathBuf::from(&path),
            channels: info.channels.into(),
            frames: info.frames,
            sample_rate: info.samplerate.into(),
            format: format.into(),
        });
        media.push(MediaRecord {
            media_id: id.clone(),
            path,
            content_sha256: digest,
            sample_rate: info.samplerate as i64,
            channels: info.channels as i64,
            frame_count: info.frames,
            source_id: id.clone(),
            id: number,
        });
    }
    Ok((media, sources))
}

struct PlannedTrack {
    document: Track,
    clips: Vec<PlannedClip>,
}

struct PlannedClip {
    placement: usize,
    source: i64,
    gain: f64,
    muted: Option<bool>,
    incoming: FadeShape,
    outgoing: FadeShape,
}

fn placement(
    region: &ProjectedRegion<'_>,
    component: &'static str,
    clip_id: i64,
    track_id: i64,
    [start, offset, length, fade_in]: [i64; 4],
) -> Placement {
    Placement {
        component: component.into(),
        region_id: region.id.into(),
        track_id: region.track.into(),
        media_id: region.media.into(),
        clip_id,
        soundcraft_track_id: track_id,
        original_start: region.start,
        original_offset: region.source,
        original_length: region.length,
        start,
        offset,
        length,
        fade_in,
        fade_out: region.fade_out,
        pan: 0.0,
        segments: Vec::new(),
    }
}

fn append_voice_documents(
    p: &SessionProjection,
    by_media: &HashMap<&str, &MediaRecord>,
    documents: &mut Vec<PlannedTrack>,
    placements: &mut Vec<Placement>,
    mut next: i64,
) -> Result<i64, String> {
    for t in &p.tracks {
        let chosen = by_media[t.media_id.as_str()];
        let document = Track::new(
            next,
            format!("voice-{next}"),
            TrackKind::Audio,
            chosen.channels,
            t.gain_db,
            t.muted,
        );
        let mut doc = PlannedTrack {
            document,
            clips: Vec::new(),
        };
        next += 1;
        let mut rs: Vec<_> = p.all_regions().filter(|r| r.track == t.track_id).collect();
        rs.sort_unstable_by_key(|r| (r.start, r.length > 0, r.id));
        for (index, r) in rs.iter().enumerate() {
            let (mut start, mut offset, mut length, mut fin) =
                (r.start, r.source, r.length, r.fade_in);
            let mut shape = FadeShape::Linear;
            if index > 0 {
                let prev = &rs[index - 1];
                if prev.fade_out_shape == FadeOutShape::EqualPower && prev.fade_out > 0 {
                    let overlap = prev.fade_out;
                    if prev.start + prev.length != start || prev.media != r.media || fin != 0 {
                        return Err(
                            "closed crossfade requires an adjacent unmuted compatible clip".into(),
                        );
                    }
                    if overlap > offset || overlap > start {
                        return Err("closed crossfade exceeds recoverable incoming handle".into());
                    }
                    start -= overlap;
                    offset -= overlap;
                    length += overlap;
                    fin = overlap;
                    shape = FadeShape::EqualPower;
                }
            }
            if r.fade_out_shape == FadeOutShape::EqualPower
                && r.fade_out > 0
                && index + 1 == rs.len()
            {
                return Err("closed crossfade has no incoming clip".into());
            }
            if fin + r.fade_out > length {
                return Err("crossfade/fade windows collide".into());
            }
            doc.clips.push(PlannedClip {
                placement: placements.len(),
                source: chosen.id,
                gain: r.gain,
                muted: Some(false),
                incoming: shape,
                outgoing: if r.fade_out_shape == FadeOutShape::EqualPower {
                    FadeShape::EqualPower
                } else {
                    FadeShape::Linear
                },
            });
            placements.push(placement(
                r,
                "voice",
                next,
                doc.document.id,
                [start, offset, length, fin],
            ));
            next += 1;
        }
        documents.push(doc);
    }
    Ok(next)
}

fn append_se_documents(
    p: &SessionProjection,
    by_media: &HashMap<&str, &MediaRecord>,
    documents: &mut Vec<PlannedTrack>,
    placements: &mut Vec<Placement>,
    mut next: i64,
) -> Result<i64, String> {
    let mut groups = HashMap::new();
    for r in p.all_regions().filter(|r| r.se) {
        let m = by_media[r.media];
        let idx = if let Some(&idx) = groups.get(&(r.track, m.channels)) {
            idx
        } else {
            let t = p
                .se_tracks
                .iter()
                .find(|t| t.track_id == r.track)
                .ok_or_else(|| quoted(r.track))?;
            let document = Track::new(
                next,
                format!("se-{next}"),
                TrackKind::Audio,
                m.channels,
                t.gain_db,
                false,
            );
            let idx = documents.len();
            documents.push(PlannedTrack {
                document,
                clips: Vec::new(),
            });
            next += 1;
            groups.insert((r.track, m.channels), idx);
            idx
        };
        let doc = &mut documents[idx];
        doc.clips.push(PlannedClip {
            placement: placements.len(),
            source: m.id,
            gain: r.gain,
            muted: None,
            incoming: FadeShape::Linear,
            outgoing: FadeShape::Linear,
        });
        placements.push(placement(
            &r,
            "se",
            next,
            doc.document.id,
            [r.start, r.source, r.length, r.fade_in],
        ));
        next += 1;
    }
    Ok(next)
}

fn append_output_track(
    p: &SessionProjection,
    documents: &mut Vec<PlannedTrack>,
    mut next: i64,
) -> i64 {
    if p.global_output_gain_db != 0.0 {
        let document = Track::new(
            next,
            "output".into(),
            TrackKind::Master,
            2,
            p.global_output_gain_db,
            false,
        );
        documents.push(PlannedTrack {
            document,
            clips: Vec::new(),
        });
        next += 1;
    }
    next
}

fn build_soundcraft_session(
    p: &SessionProjection,
    media: Vec<MediaRecord>,
    sources: Vec<Source>,
    session_path: PathBuf,
) -> Result<SoundcraftSession, String> {
    let by_media: HashMap<_, _> = media.iter().map(|m| (m.media_id.as_str(), m)).collect();
    let mut documents = Vec::new();
    let mut placements = Vec::new();
    let next = append_voice_documents(
        p,
        &by_media,
        &mut documents,
        &mut placements,
        media.len() as i64 + 1,
    )?;
    let next = append_se_documents(p, &by_media, &mut documents, &mut placements, next)?;
    let mut next = append_output_track(p, &mut documents, next);
    verify_clip_overlaps(&documents, &placements)?;
    let documents = documents
        .into_iter()
        .map(|track| split_envelope_clips(track, &mut placements, &mut next))
        .collect();
    Ok(SoundcraftSession {
        session_path,
        document: SessionDocument::new(sources, documents, next),
        placements,
        media,
    })
}

pub(super) fn write_projection_session(
    p: &SessionProjection,
    root: &Path,
) -> Result<SoundcraftSession, SoundcraftError> {
    validate_gains(p)?;
    let (media, sources) = preflight_media(p)?;
    let mut session = build_soundcraft_session(p, media, sources, root.join("program.scraft"))?;
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::create_dir(root).map_err(|e| SoundcraftError::io_path(e, root))?;
    let result = (|| {
        std::fs::create_dir(root.join("Audio Files"))?;
        package_se_media(p, root, &mut session)?;
        std::fs::write(&session.session_path, json_bytes(&session.document)?)?;
        verify_soundcraft_session(&session)?;
        Ok(session)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(root);
    }
    result
}

fn package_se_media(
    projection: &SessionProjection,
    root: &Path,
    built: &mut SoundcraftSession,
) -> Result<(), SoundcraftError> {
    use otohane_persistence::{create_immutable_file_from_path, FileDigest};
    let se_ids: HashSet<_> = projection
        .se_media
        .iter()
        .map(|medium| medium.media_id.as_str())
        .collect();
    let sources = &mut built.document.sources;
    for (medium, document) in built.media.iter_mut().zip(sources) {
        if !se_ids.contains(medium.media_id.as_str()) {
            continue;
        }
        let origin = Path::new(&medium.path);
        let suffix = origin
            .extension()
            .and_then(|suffix| suffix.to_str())
            .ok_or("SE media path has no extension")?;
        let relative = format!("Audio Files/se-{}.{suffix}", medium.id);
        let destination = root.join(&relative);
        let size = std::fs::metadata(origin)?.len();
        create_immutable_file_from_path(
            &destination,
            origin,
            &FileDigest {
                sha256: medium.content_sha256.clone(),
                size_bytes: size,
            },
            0o600,
        )
        .map_err(|error| error.to_string())?;
        medium.path = relative;
        document.path = PathBuf::from(&medium.path);
    }
    Ok(())
}

fn verify_clip_overlaps(
    documents: &[PlannedTrack],
    placements: &[Placement],
) -> Result<(), String> {
    for track in documents {
        let mut clips: Vec<_> = track.clips.iter().collect();
        clips.sort_by_key(|clip| placements[clip.placement].start);
        for (i, clip) in clips.iter().enumerate() {
            let a = &placements[clip.placement];
            let end = a.start + a.length;
            for next in &clips[i + 1..] {
                let b = &placements[next.placement];
                if b.start >= end {
                    break;
                }
                let overlap = end - b.start;
                if clip.outgoing != FadeShape::EqualPower
                    || next.incoming != FadeShape::EqualPower
                    || a.fade_out != overlap
                    || b.fade_in != overlap
                {
                    return Err("generated clips have unintended overlap".into());
                }
            }
        }
    }
    Ok(())
}

fn split_envelope_clips(
    mut track: PlannedTrack,
    placements: &mut [Placement],
    next_id: &mut i64,
) -> Track {
    let segments = &mut track.document.playlists[0].clips;
    for clip in track.clips {
        let placement = &mut placements[clip.placement];
        let in_end = placement.fade_in;
        let out_start = placement.length - placement.fade_out;
        let boundaries = [0, in_end, out_start, placement.length];
        for pair in boundaries.windows(2) {
            let [begin, end] = [pair[0], pair[1]];
            if begin == end {
                continue;
            }
            let id = if placement.segments.is_empty() {
                placement.clip_id
            } else {
                let id = *next_id;
                *next_id += 1;
                id
            };
            let start = placement.start + begin;
            let offset = placement.offset + begin;
            let length = end - begin;
            let fade_in = if begin < in_end { length } else { 0 };
            let fade_out = if begin >= out_start { length } else { 0 };
            segments.push(Clip {
                id,
                name: format!("clip-{id}"),
                start,
                length,
                content: ClipContent::Audio {
                    source: clip.source,
                    offset,
                },
                gain_db: clip.gain,
                fade_in: Fade::new(fade_in, clip.incoming),
                fade_out: Fade::new(fade_out, clip.outgoing),
                muted: clip.muted,
            });
            placement.segments.push(Segment {
                clip_id: id,
                start,
                offset,
                length,
                fade_in,
                fade_out,
                parent_region_id: placement.region_id.clone(),
            });
        }
    }
    segments.sort_by_key(|clip| (clip.start, clip.id));
    track.document
}
