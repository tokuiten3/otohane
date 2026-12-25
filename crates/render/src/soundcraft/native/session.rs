use otohane_foundation::quoted;
use otohane_foundation::tempspace::expand_current_user;
use otohane_persistence::filesystem::file_identity;
use otohane_render::projection::session::SeTrackProjection;
use otohane_render::projection::session::SessionProjection;
use otohane_render::projection::session::VoiceMediaReference;
use otohane_render::projection::validation::validate_projection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn file_sha256(path: &Path) -> Result<String, String> {
    file_sha256_typed(path).map_err(|e| e.to_string())
}

pub(super) fn file_sha256_typed(path: &Path) -> Result<String, super::render::SoundcraftError> {
    otohane_persistence::sha256_stable_file(path).map_err(|error| match error {
        otohane_persistence::Error::Io(io) => super::render::SoundcraftError::io_path(io, path),
        other => other.to_string().into(),
    })
}

pub fn json_bytes(value: &Value) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn frame(value: i128, name: &str, positive: bool) -> Result<i64, String> {
    i64::try_from(value)
        .ok()
        .filter(|value| (((positive) as i64)..=(1i64 << 53) - 1).contains(value))
        .ok_or_else(|| format!("{name} must be a bounded integer sample"))
}
pub fn gain(value: f64, name: &str, fader: bool) -> Result<f64, String> {
    if !value.is_finite() || value < -144.0 || value > if fader { 12.0 } else { 48.0 } {
        return Err(format!("{name} is outside SoundCraft's supported range"));
    }
    Ok(value)
}
pub fn mixer(volume: f64, pan: Vec<f64>, muted: bool) -> Result<Value, String> {
    Ok(
        json!({"volume_db": gain(volume,"track volume",true)?, "pan":pan,"mute":muted,"solo":false,"input":"None","output":"Main","inserts":vec![Value::Null;10],"sends":vec![Value::Null;10],"automation_mode":"Read"}),
    )
}
pub fn track(
    identifier: i64,
    name: &str,
    channels: i64,
    volume: f64,
    pan: f64,
    muted: bool,
    kind: &str,
) -> Result<Value, String> {
    let panners = if channels == 1 {
        vec![pan]
    } else if pan >= 0.0 {
        vec![2.0 * pan - 1.0, 1.0]
    } else {
        vec![-1.0, 2.0 * pan + 1.0]
    };
    let name: String = name.chars().take(256).collect();
    let comments = json!({"otohane_pan": pan, "mapping": "soundcraft-dual-panner-v1"}).to_string();
    Ok(
        json!({"id":identifier,"name":name,"kind":kind,"format":if channels==1 {"Mono"} else {"Stereo"},"color":[86,132,214],"height":"Medium","playlists":[{"name":name,"clips":[]}],"active_playlist":0,"mixer":mixer(volume,panners,muted)?,"automation":[],"view":"waveform","comments":comments}),
    )
}
pub(super) fn validate_session_inputs(projection: &SessionProjection) -> Result<i64, String> {
    validate_projection(projection).map_err(|e| e.to_string())?;
    if projection.sample_rate != 48000 {
        return Err("SoundCraft program requires 48000 Hz without resampling".into());
    }
    let extent = frame(projection.program_frame_count, "program extent", true)?;
    if extent > 48000 * 4 * 3600 {
        return Err("SoundCraft bounce is limited to four hours".into());
    }
    Ok(extent)
}
pub fn validate_gains(projection: &SessionProjection) -> Result<(), String> {
    for t in &projection.tracks {
        gain(t.gain_db, "track volume", true)?;
    }
    for t in &projection.se_tracks {
        gain(t.gain_db, "track volume", true)?;
    }
    for db in projection
        .regions
        .iter()
        .map(|r| r.gain_db)
        .chain(projection.se_regions.iter().map(|r| r.gain_db))
    {
        gain(db, "clip gain", false)?;
    }
    gain(projection.global_output_gain_db, "output volume", true)?;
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub clip_id: i64,
    pub start: i64,
    pub offset: i64,
    pub length: i64,
    pub fade_in: i64,
    pub fade_out: i64,
    pub parent_region_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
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
pub struct SoundcraftSession {
    pub session_path: PathBuf,
    pub document: Value,
    pub placements: Vec<Placement>,
    pub media: Vec<MediaRecord>,
}

pub(super) fn verify_soundcraft_session_typed(
    session: &SoundcraftSession,
) -> Result<(), super::render::SoundcraftError> {
    let bytes = std::fs::read(&session.session_path)
        .map_err(|e| super::render::SoundcraftError::io_path(e, &session.session_path))?;
    let document: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if document != session.document {
        return Err("SoundCraft session readback mismatch".into());
    }
    let tracks = document["tracks"].as_array().ok_or("invalid tracks")?;
    let mut by_id = HashMap::new();
    for clip in tracks
        .iter()
        .flat_map(|track| track["playlists"].as_array().into_iter().flatten())
        .flat_map(|playlist| playlist["clips"].as_array().into_iter().flatten())
    {
        let id = clip["id"].as_i64().ok_or("invalid clip id")?;
        if by_id.insert(id, clip).is_some() {
            return Err("duplicate clip id".into());
        }
    }
    for placement in &session.placements {
        for segment in &placement.segments {
            let clip = by_id.get(&segment.clip_id).ok_or("missing clip")?;
            for (a, b) in [
                (&clip["start"], segment.start),
                (&clip["length"], segment.length),
                (&clip["content"]["Audio"]["offset"], segment.offset),
                (&clip["fade_in"]["len"], segment.fade_in),
                (&clip["fade_out"]["len"], segment.fade_out),
            ] {
                if a.as_i64() != Some(b) {
                    return Err("SoundCraft placement readback mismatch".into());
                }
            }
        }
    }
    Ok(())
}

pub fn absolute(path: &str) -> Result<PathBuf, String> {
    absolute_typed(path).map_err(|e| e.to_string())
}
pub(super) fn absolute_typed(path: &str) -> Result<PathBuf, super::render::SoundcraftError> {
    let input = Path::new(path);
    let expanded = expand_current_user(input)
        .map_err(|e| super::render::SoundcraftError::io_path(e, input))?;
    std::fs::canonicalize(expanded).map_err(|e| super::render::SoundcraftError::io_path(e, input))
}
fn file_format(path: &Path) -> Result<&'static str, String> {
    let info = otohane_audio::media::audio_io::sound_info(path).map_err(|e| e.to_string())?;
    match info.format_major().unwrap_or("n/a") {
        "WAV" | "WAVEX" => Ok("Wav"),
        "AIFF" => Ok("Aiff"),
        "FLAC" => Ok("Flac"),
        format => Err(format!("unsupported referenced audio format: {format}")),
    }
}
fn preflight_media_typed(
    p: &SessionProjection,
) -> Result<(Vec<MediaRecord>, Vec<Value>), super::render::SoundcraftError> {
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
                None,
                Some(&m.source_id),
            )
        })
        .chain(p.se_media.iter().map(|m| {
            (
                &m.media_id,
                &m.path,
                &m.content_sha256,
                &m.frame_count,
                Some(&m.channels),
                Some(&m.sample_rate),
                None,
            )
        }));
    for (id, path, expected, frames, channels, rate, source_id) in items {
        let path = absolute_typed(path)?;
        let before = otohane_persistence::path_snapshot(&path)
            .map_err(super::render::SoundcraftError::io)?;
        let digest = file_sha256_typed(&path)?;
        let info = otohane_audio::media::audio_io::sound_info(&path).map_err(|e| e.detail)?;
        let format = file_format(&path);
        let after = otohane_persistence::path_snapshot(&path)
            .map_err(super::render::SoundcraftError::io)?;
        if &digest != expected || file_identity(&before) != file_identity(&after) {
            return Err(format!("media SHA or stability mismatch: {id}").into());
        }
        if info.samplerate != 48000
            || *frames != i128::from(info.frames)
            || !(1..=2).contains(&info.channels)
        {
            return Err(format!("media geometry mismatch: {id}").into());
        }
        if channels.is_some_and(|c| *c != i128::from(info.channels)) {
            return Err(format!("media channel mismatch: {id}").into());
        }
        if rate.is_some_and(|r| *r != i128::from(info.samplerate)) {
            return Err(format!("media sample rate mismatch: {id}").into());
        }
        let format = format?;
        let number = media.len() as i64 + 1;
        let path = path.to_string_lossy().to_string();
        sources.push(json!({"id":number,"name":format!("source-{number}"),"path":path,"channels":info.channels,"frames":info.frames,"sample_rate":info.samplerate,"format":format}));
        media.push(MediaRecord {
            media_id: id.clone(),
            path,
            content_sha256: digest,
            sample_rate: info.samplerate as i64,
            channels: info.channels as i64,
            frame_count: info.frames,
            source_id: source_id.unwrap_or(id).clone(),
            id: number,
        });
    }
    Ok((media, sources))
}

#[derive(Clone)]
pub struct Region<'a> {
    id: &'a str,
    track: &'a str,
    medium: &'a str,
    start: i64,
    offset: i64,
    length: i64,
    fade_in: i64,
    fade_out: i64,
    gain: f64,
    muted: bool,
    pan: f64,
    fade_type: i64,
}
fn native_region(r: crate::projection::session::ProjectedRegion<'_>) -> Result<Region<'_>, String> {
    Ok(Region {
        id: r.id,
        track: r.track,
        medium: r.media,
        start: frame(r.start, "clip start", false)?,
        offset: frame(r.source, "source offset", false)?,
        length: frame(r.length, "clip length", r.placement.is_some())?,
        fade_in: frame(r.fade_in, "fade in", false)?,
        fade_out: frame(r.fade_out, "fade out", false)?,
        gain: r.gain,
        muted: r.muted,
        pan: r.pan,
        fade_type: r.fade_type.into(),
    })
}

pub struct BuiltSession {
    pub document: Value,
    pub placements: Vec<Placement>,
    pub media: Vec<MediaRecord>,
}
fn select_voice_media<'a>(
    selected: &VoiceMediaReference,
    media: &'a [MediaRecord],
) -> Result<&'a MediaRecord, String> {
    let chosen = media
        .iter()
        .find(|medium| medium.media_id == selected.media_id)
        .ok_or("selected media missing")?;
    if !(1..=2).contains(&chosen.channels) || selected.frame_count != i128::from(chosen.frame_count)
    {
        return Err("selected voice geometry does not match source".into());
    }
    Ok(chosen)
}

type RegionsByTrack<'a> = HashMap<&'a str, Vec<Region<'a>>>;

fn validate_regions<'a>(
    p: &'a SessionProjection,
) -> Result<(Vec<Region<'a>>, RegionsByTrack<'a>), String> {
    let mut regions: Vec<Region> = Vec::new();
    let mut by_track: HashMap<&str, Vec<Region>> = HashMap::new();
    for result in p.all_regions().map(native_region) {
        let r = result?;
        by_track.entry(r.track).or_default().push(r.clone());
        regions.push(r);
    }
    for rs in by_track.values_mut() {
        rs.sort_by_key(|r| (r.start, r.length > 0, r.id));
    }
    Ok((regions, by_track))
}

struct SessionTrack {
    id: i64,
    document: Value,
    clips: Vec<SessionClip>,
}

struct SessionClip {
    placement: usize,
    source: i64,
    gain: f64,
    muted: Option<bool>,
    incoming: &'static str,
    outgoing: &'static str,
}

fn placement(
    region: &Region<'_>,
    component: &'static str,
    clip_id: i64,
    track_id: i64,
    [start, offset, length, fade_in]: [i64; 4],
) -> Placement {
    Placement {
        component: component.into(),
        region_id: region.id.into(),
        track_id: region.track.into(),
        media_id: region.medium.into(),
        clip_id,
        soundcraft_track_id: track_id,
        original_start: region.start,
        original_offset: region.offset,
        original_length: region.length,
        start,
        offset,
        length,
        fade_in,
        fade_out: region.fade_out,
        pan: region.pan,
        segments: Vec::new(),
    }
}

fn append_voice_documents(
    p: &SessionProjection,
    media: &[MediaRecord],
    by_track: &HashMap<&str, Vec<Region<'_>>>,
    documents: &mut Vec<SessionTrack>,
    placements: &mut Vec<Placement>,
    mut next: i64,
) -> Result<i64, String> {
    for t in &p.tracks {
        let selected = p
            .media
            .iter()
            .find(|m| m.source_id == t.source_id)
            .ok_or("missing voice track source")?;
        let chosen = select_voice_media(selected, media)?;
        let document = track(
            next,
            &format!("voice-{next}"),
            chosen.channels,
            t.gain_db,
            0.0,
            t.muted,
            "Audio",
        )?;
        let mut doc = SessionTrack {
            id: next,
            document,
            clips: Vec::new(),
        };
        next += 1;
        let rs = by_track
            .get(t.track_id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (index, r) in rs.iter().enumerate() {
            if r.medium != chosen.media_id {
                return Err("voice region source differs from its track".into());
            }
            let (mut start, mut offset, mut length, mut fin) =
                (r.start, r.offset, r.length, r.fade_in);
            let mut shape = "Linear";
            if index > 0 {
                let prev = &rs[index - 1];
                if prev.fade_type == 5 && prev.fade_out > 0 {
                    let overlap = prev.fade_out;
                    if prev.start + prev.length != start
                        || prev.medium != r.medium
                        || r.muted
                        || prev.muted
                        || fin != 0
                    {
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
                    shape = "EqualPower";
                }
            }
            if r.fade_type == 5 && r.fade_out > 0 && index + 1 == rs.len() {
                return Err("closed crossfade has no incoming clip".into());
            }
            if fin + r.fade_out > length {
                return Err("crossfade/fade windows collide".into());
            }
            doc.clips.push(SessionClip {
                placement: placements.len(),
                source: chosen.id,
                gain: r.gain,
                muted: Some(r.muted),
                incoming: shape,
                outgoing: if r.fade_type == 5 {
                    "EqualPower"
                } else {
                    "Linear"
                },
            });
            placements.push(placement(
                r,
                "voice",
                next,
                doc.id,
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
    regions: &[Region<'_>],
    by_media: &HashMap<&str, &MediaRecord>,
    stracks: &HashMap<&str, &SeTrackProjection>,
    documents: &mut Vec<SessionTrack>,
    placements: &mut Vec<Placement>,
    mut next: i64,
) -> Result<i64, String> {
    let mut groups: Vec<(String, i64, f64, bool, usize)> = Vec::new();
    for r in regions.iter().skip(p.regions.len()) {
        let m = by_media[r.medium];
        let idx = if let Some(g) = groups
            .iter()
            .find(|g| g.0 == r.track && g.1 == m.channels && g.2 == r.pan && g.3 == r.muted)
        {
            g.4
        } else {
            let t = stracks.get(r.track).ok_or_else(|| quoted(r.track))?;
            let document = track(
                next,
                &format!("se-{next}"),
                m.channels,
                t.gain_db,
                r.pan,
                t.muted || r.muted,
                "Audio",
            )?;
            let idx = documents.len();
            documents.push(SessionTrack {
                id: next,
                document,
                clips: Vec::new(),
            });
            next += 1;
            groups.push((r.track.to_string(), m.channels, r.pan, r.muted, idx));
            idx
        };
        let doc = &mut documents[idx];
        doc.clips.push(SessionClip {
            placement: placements.len(),
            source: m.id,
            gain: r.gain,
            muted: None,
            incoming: "Linear",
            outgoing: "Linear",
        });
        placements.push(placement(
            r,
            "se",
            next,
            doc.id,
            [r.start, r.offset, r.length, r.fade_in],
        ));
        next += 1;
    }
    Ok(next)
}

fn append_output_track(
    p: &SessionProjection,
    documents: &mut Vec<SessionTrack>,
    mut next: i64,
) -> Result<i64, String> {
    if p.global_output_gain_db != 0.0 {
        let document = track(
            next,
            "output",
            2,
            p.global_output_gain_db,
            0.0,
            false,
            "Master",
        )?;
        documents.push(SessionTrack {
            id: next,
            document,
            clips: Vec::new(),
        });
        next += 1;
    }
    Ok(next)
}

fn build_soundcraft_session(
    p: &SessionProjection,
    media: Vec<MediaRecord>,
    sources: Vec<Value>,
) -> Result<BuiltSession, String> {
    let by_media: HashMap<_, _> = media.iter().map(|m| (m.media_id.as_str(), m)).collect();
    let stracks: HashMap<_, _> = p
        .se_tracks
        .iter()
        .map(|t| (t.track_id.as_str(), t))
        .collect();
    let (regions, by_track) = validate_regions(p)?;
    let mut documents = Vec::new();
    let mut placements = Vec::new();
    let next = append_voice_documents(
        p,
        &media,
        &by_track,
        &mut documents,
        &mut placements,
        media.len() as i64 + 1,
    )?;
    let next = append_se_documents(
        p,
        &regions,
        &by_media,
        &stracks,
        &mut documents,
        &mut placements,
        next,
    )?;
    let mut next = append_output_track(p, &mut documents, next)?;
    verify_clip_overlaps(&documents, &placements)?;
    let documents = documents
        .into_iter()
        .map(|track| split_envelope_clips(track, &mut placements, &mut next))
        .collect();
    Ok(BuiltSession {
        document: assemble_document(sources, documents, next),
        placements,
        media,
    })
}

pub(super) fn write_projection_session(
    p: &SessionProjection,
    root: &Path,
) -> Result<SoundcraftSession, super::render::SoundcraftError> {
    validate_gains(p)?;
    let (media, sources) = preflight_media_typed(p)?;
    let mut built = build_soundcraft_session(p, media, sources)?;
    if let Some(parent) = root.parent() {
        std::fs::create_dir_all(parent).map_err(super::render::SoundcraftError::io)?;
    }
    std::fs::create_dir(root).map_err(|e| super::render::SoundcraftError::io_path(e, root))?;
    let result = (|| {
        std::fs::create_dir(root.join("Audio Files"))
            .map_err(super::render::SoundcraftError::io)?;
        package_se_media(p, root, &mut built)?;
        let path = root.join("program.scraft");
        std::fs::write(&path, json_bytes(&built.document)?)
            .map_err(super::render::SoundcraftError::io)?;
        let s = SoundcraftSession {
            session_path: path,
            document: built.document,
            placements: built.placements,
            media: built.media,
        };
        verify_soundcraft_session_typed(&s)?;
        Ok(s)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(root);
    }
    result
}

fn package_se_media(
    projection: &SessionProjection,
    root: &Path,
    built: &mut BuiltSession,
) -> Result<(), super::render::SoundcraftError> {
    use super::render::SoundcraftError;
    use otohane_persistence::{create_immutable_file_from_path, CopyStrategy, COPY_CHUNK_BYTES};
    let se_ids: HashSet<_> = projection
        .se_media
        .iter()
        .map(|medium| medium.media_id.as_str())
        .collect();
    let sources = built.document["sources"]
        .as_array_mut()
        .ok_or("invalid sources")?;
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
        let size = std::fs::metadata(origin)
            .map_err(SoundcraftError::io)?
            .len();
        create_immutable_file_from_path(
            &destination,
            origin,
            otohane_persistence::ExpectedFile {
                sha256: &medium.content_sha256,
                size_bytes: size,
            },
            0o600,
            COPY_CHUNK_BYTES,
            None,
            CopyStrategy::Auto,
        )
        .map_err(|error| error.to_string())?;
        medium.path = relative;
        document["path"] = json!(medium.path);
    }
    Ok(())
}

pub fn edit() -> Value {
    json!({"tool":"Smart","edit_mode":"Slip","selection":{"start":0,"end":0},"selected_tracks":[],"playhead":0,
        "grid":{"Note":{"value":"Sixteenth","dotted":false,"triplet":false}},"nudge":{"Seconds":1.0},"main_counter":"MinSecs","sub_counter":"Samples",
        "zoom":{"samples_per_px":1024.0,"scroll":0,"waveform_zoom":1.0,"presets":[64.0,256.0,1024.0,4096.0,16384.0]},
        "zoom_toggle":null,"rulers":["min_secs","markers"],"link_timeline_edit":true,"link_track_edit":false,"insertion_follows_playback":false,
        "loop_playback":false,"pre_post_roll":false,"pre_roll":0,"post_roll":0,"tab_to_transient":false,"automation_follows_edit":true,
        "markers_follow_edit":false,"layered_editing":false,"mirrored_midi":false,"click":false,"countoff":false,"countoff_bars":2,
        "midi_merge":false,"record_mode":"normal","loop_record":false,"quickpunch":false,"scrolling":"page","solo_mode":"sip",
        "pre_fader_metering":false,"delay_compensation":true,"keyboard_focus":"commands","timeline_selection":{"start":0,"end":0}})
}
pub fn assemble_document(sources: Vec<Value>, tracks: Vec<Value>, next_id: i64) -> Value {
    json!({"format_version":1,"name":"otohane","sample_rate":48000,"bit_depth":"Int24","frame_rate":"Fps30","timecode_start":0,
        "tempo":{"tempos":[{"tick":0,"bpm":120.0}],"meters":[{"tick":0,"numerator":4,"denominator":4}]},"tracks":tracks,"sources":sources,
        "busses":[],"outputs":[{"name":"Out 1-2","first_channel":0,"format":"Stereo"}],"markers":[],"groups":[],"edit":edit(),"next_id":next_id})
}
fn verify_clip_overlaps(
    documents: &[SessionTrack],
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
                if clip.outgoing != "EqualPower"
                    || next.incoming != "EqualPower"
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
    mut track: SessionTrack,
    placements: &mut [Placement],
    next_id: &mut i64,
) -> Value {
    let mut segments = Vec::new();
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
            let mut document = json!({
                "id":id, "name":format!("clip-{id}"), "start":start, "length":length,
                "content":{"Audio":{"source":clip.source,"offset":offset}}, "gain_db":clip.gain,
                "fade_in":{"len":fade_in,"shape":clip.incoming,"curvature":0.0},
                "fade_out":{"len":fade_out,"shape":clip.outgoing,"curvature":0.0},
            });
            if let Some(muted) = clip.muted {
                document["muted"] = json!(muted);
            }
            placement.segments.push(Segment {
                clip_id: id,
                start,
                offset,
                length,
                fade_in,
                fade_out,
                parent_region_id: placement.region_id.clone(),
            });
            segments.push((start, id, document));
        }
    }
    segments.sort_by_key(|(start, id, _)| (*start, *id));
    track.document["playlists"][0]["clips"] =
        Value::Array(segments.into_iter().map(|(_, _, clip)| clip).collect());
    track.document
}
