use crate::util::{invalid, InvalidResultExt};
use crate::wav::with_pcm_wav;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use otohane_io::{
    audio::AudioReader,
    edit_v3::{decode_edit_v3, encode_edit_v3},
    filesystem::publish_directory,
    observation_cache::ObservationCache,
    script::Script,
    timeline::Span,
    work::{Track, Work},
};
use otohane_plan::decisions::{Id, SourceBinding};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::arguments::MapArguments;
use crate::pass::destinations::{speaker_subdir, WorkPaths};
use archive::Archive;
pub(crate) use archive::VoicePositions;
use planning::{Boundary, Plan, ShortReason};

mod archive;
pub(crate) mod audio;
mod clips;
mod evidence;
mod planning;
mod proposal;
mod review;
pub use review::ReviewQuestion;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use clips::bind_clip_ranges;
use clips::{render_chapters, render_short, render_takes};
use evidence::splice_edge_hints;
pub(crate) use evidence::{analysis_id, edit_evidence, MapEditEvidence};

const DRAFT: &str = "edit.draft.json";
const MANIFEST: &str = "map.json";
const SCHEMA: &str = "otohane.map.v1";
const SPLICE_HINTS: &str = "splice-edge-hints.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Map {
    schema: String,
    work_id: String,
    track_id: String,
    analysis_id: String,
    snapshot_sha256: String,
    #[serde(default)]
    valley_method: audio::ValleyMethod,
    source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    marker: Option<Marker>,
    boundaries: Vec<Boundary>,
    audible_spans: Vec<Span>,
    marker_points: Vec<i64>,
    dialogue_lines: Vec<String>,
    performance_lines: Vec<String>,
    takes: Vec<Take>,
    short_clips: Vec<ShortClip>,
    chapters: Vec<Chapter>,
    draft_edit: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decision_points: Vec<review::DecisionPoint>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    activity_boundaries: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    source_id: String,
    sha256: String,
    clock_id: u64,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    media_id: String,
    sha256: String,
    clock_id: u64,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Take {
    id: String,
    wav: String,
    dialogue_id: String,
    take_boundaries: Vec<TakeBoundaries>,
    source_ranges: Vec<Span>,
    clip_ranges: Vec<Span>,
    frames: i64,
    gain_db: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TakeBoundaries {
    start_boundary_id: String,
    end_boundary_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortClip {
    id: String,
    wav: String,
    range: Span,
    boundary_ids: Vec<String>,
    reasons: Vec<ShortReason>,
    gain_db: f64,
    low_band_ratio: Option<f64>,
    l_minus_r_db: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transients: Vec<audio::Transient>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chapter {
    id: String,
    wav: String,
    range: Span,
    boundary_ids: Vec<String>,
    gain_db: f64,
}

pub(crate) struct LaneProposal {
    pub ledger: otohane_plan::edit_v3::EditLedgerV3,
    pub allocations: Vec<otohane_plan::edit_v4::SegmentAllocation>,
    pub summary: Value,
    pub unadopted: usize,
}

pub(crate) fn propose_lane(
    work: &Work,
    lane: &Track,
    analysis_dir: &Path,
    map_path: Option<&Path>,
    cache_path: Option<&Path>,
) -> io::Result<LaneProposal> {
    let mut script = Script::load_with_cast(&lane.script, work.cast())?;
    let slots = match &lane.speaker {
        Some(speaker) => {
            let slots = script.voice_slots()?.remove(speaker);
            script.retain_voice(speaker)?;
            Some(slots.ok_or_else(|| invalid("台本に指定した話者の台詞がありません"))?)
        }
        None => None,
    };
    let analysis = fs::canonicalize(analysis_dir)?;
    let archive = Archive::load(&analysis, &work.work_id, lane, &script)?;
    let source = &archive.source;
    let sha256 = source.sha256();
    let frames = source.frame_count();
    let activity_boundaries = if let Some(path) = map_path {
        let resolved = if path.is_dir() {
            path.join(MANIFEST)
        } else {
            path.to_path_buf()
        };
        let loaded: Map = crate::util::read_json(&resolved)?;
        if loaded.schema != SCHEMA
            || loaded.source.sha256 != sha256.to_hex()
            || loaded.analysis_id != archive.analysis_id.to_hex()
        {
            return Err(invalid("--map does not match analysis or source"));
        }
        loaded.activity_boundaries
    } else {
        true
    };
    let recorded = cache_path
        .map(|path| crate::pass::facts::reusable_facts(path, &lane.audio.edit, sha256))
        .transpose()?
        .unwrap_or_default();
    let cache = ObservationCache::discover();
    let proposal = with_source_audio(&lane.audio.edit, source, |reader| {
        let mut cached = BTreeMap::new();
        for (fact, class) in recorded {
            if fact.source_range[1] <= frames
                && crate::pass::hash_audio_range(reader, fact.source_range)? == fact.clip_wav_sha256
            {
                cached.insert(fact.source_range, class);
            }
        }
        reader.seek_frame(0)?;
        let (envelope, _) = audio::Envelope::load_or_measure(reader, sha256, frames, &cache)?;
        let plan = Plan::from_archive(
            &archive,
            &script,
            &envelope,
            activity_boundaries,
            &work.project,
        )?;
        proposal::propose(&plan, &archive, &script, &envelope, slots.as_ref(), &cached)
    })?;
    Ok(LaneProposal {
        summary: serde_json::json!({
            "segments_before_merge": proposal.segments_before_merge,
            "segments_after_merge": proposal.segments_after_merge,
            "adopted_lines": proposal.adopted_lines,
            "unadopted_lines": proposal.unadopted_lines,
            "retake_drops": proposal.retake_drops,
            "unreviewed_segments": proposal.unreviewed_segments,
            "annotations_count": proposal.ledger.annotations().len(),
        }),
        unadopted: proposal.unadopted_lines.len(),
        ledger: proposal.ledger,
        allocations: proposal.allocations,
    })
}

fn with_source_audio<T>(
    edit: &Path,
    source: &SourceBinding,
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    with_pcm_wav(edit, source.sha256(), |reader| {
        let info = reader.info();
        if info.sample_rate != source.clock().rate().hz()
            || info.frames != source.frame_count() as u64
            || !matches!(info.channels, 1 | 2)
        {
            return Err(invalid("原音の形式が解析の音声時計と一致しません"));
        }
        read(reader)
    })
}

struct PreparedLane {
    track: Track,
    script: Script,
    archive: Archive,
}

impl PreparedLane {
    fn load(work: &Work, analysis: &Path, track: Track) -> io::Result<Self> {
        let mut script = Script::load_with_cast(&track.script, work.cast())?;
        if let Some(speaker) = &track.speaker {
            script.retain_voice(speaker)?;
        }
        let archive = Archive::load(analysis, &work.work_id, &track, &script)?;
        Ok(Self {
            track,
            script,
            archive,
        })
    }
}

fn render_lane_into(
    work: &Work,
    lane: &PreparedLane,
    stage: &Path,
    cache: &ObservationCache,
) -> io::Result<Map> {
    let PreparedLane {
        track,
        script,
        archive,
    } = lane;
    let source = &archive.source;
    let sha256 = source.sha256();
    let clock = source.clock();
    let rate = clock.rate().hz();
    let frames = source.frame_count();
    let (map, measured) = with_source_audio(&track.audio.edit, source, |reader| {
        let (envelope, measured) = audio::Envelope::load_or_measure(reader, sha256, frames, cache)?;
        let plan = Plan::from_archive(archive, script, &envelope, true, &work.project)?;
        let decisions =
            review::review(archive, script, &plan.draft, &envelope.audible, &plan.short).points;
        let splice_hints = splice_edge_hints(archive, &plan.boundaries, &envelope);
        fs::write(
            stage.join(SPLICE_HINTS),
            serde_json::to_vec_pretty(&splice_hints).or_invalid()?,
        )?;
        let draft = encode_edit_v3(&plan.draft)?;
        decode_edit_v3(&draft)?;
        let takes = render_takes(reader, stage, plan.takes, &plan.boundaries, source)?;
        let short_clips = render_short(reader, stage, plan.short, &plan.boundaries, source)?;
        let chapters = render_chapters(reader, stage, &plan.boundaries, source)?;
        let lines = |ids: &[Id]| ids.iter().map(|id| id.as_str().to_owned()).collect();
        let map = Map {
            schema: SCHEMA.into(),
            work_id: work.work_id.clone(),
            track_id: track.name.clone(),
            analysis_id: archive.analysis_id.to_hex(),
            snapshot_sha256: archive.snapshot.to_hex(),
            valley_method: audio::ValleyMethod::LocalV2,
            source: Source {
                source_id: source.source_id().as_str().into(),
                sha256: sha256.to_hex(),
                clock_id: clock.id(),
                sample_rate: rate,
                frame_count: frames,
            },
            marker: archive.marker.as_ref().map(|marker| Marker {
                media_id: marker.media_id().as_str().into(),
                sha256: marker.sha256().to_hex(),
                clock_id: clock.id(),
                sample_rate: rate,
                frame_count: frames,
            }),
            boundaries: plan.boundaries,
            audible_spans: envelope.audible,
            marker_points: plan.marker_points,
            dialogue_lines: lines(&plan.evidence.dialogue_lines),
            performance_lines: lines(&plan.evidence.performance_lines),
            takes,
            short_clips,
            chapters,
            draft_edit: DRAFT.into(),
            decision_points: decisions,
            activity_boundaries: plan.evidence.dialogue_lines.is_empty(),
        };
        fs::write(stage.join(DRAFT), draft)?;
        fs::write(
            stage.join(MANIFEST),
            serde_json::to_vec_pretty(&map).or_invalid()?,
        )?;
        Ok((map, measured))
    })?;
    if let Some(levels) = measured {
        let _ = cache.store_envelope(&levels);
    }
    Ok(map)
}

pub(super) fn run(args: MapArguments) -> io::Result<Value> {
    let work = Work::load(&args.work)?;
    let paths = WorkPaths::from_work(&work);
    let track = work
        .tracks
        .iter()
        .find(|track| track.name == args.track)
        .ok_or_else(|| invalid("指定したトラックが作品にありません"))?;
    let analysis = fs::canonicalize(paths.analysis_dir(&track.name, args.analysis.as_deref()))?;
    let cache = ObservationCache::discover();
    let load = |lane| PreparedLane::load(&work, &analysis, lane);
    let reserve = |lanes: &[PreparedLane]| {
        let mut inputs = vec![analysis.clone()];
        for lane in lanes {
            inputs.push(fs::canonicalize(&lane.archive.revision)?);
        }
        let out = paths.map_dir(&track.name, args.speaker.as_deref(), args.out.as_deref());
        output_path(&out, &inputs)
    };

    if args.speaker.is_none() && !track.voices.is_empty() {
        let (speakers, lanes): (Vec<&str>, Vec<PreparedLane>) = track
            .voice_lanes()
            .map(|(speaker, lane)| Ok((speaker, load(lane)?)))
            .collect::<io::Result<_>>()?;
        let out = reserve(&lanes)?;
        for speaker in &speakers {
            speaker_subdir(&out, speaker)?;
        }
        let mut voices = BTreeMap::new();
        publish_directory(&out, |stage| {
            for (speaker, lane) in speakers.iter().zip(&lanes) {
                let lane_stage = speaker_subdir(stage, speaker)?;
                fs::create_dir(&lane_stage)?;
                let map = render_lane_into(&work, lane, &lane_stage, &cache)?;
                let lane_out = speaker_subdir(&out, speaker)?;
                voices.insert(
                    *speaker,
                    serde_json::json!({
                        "speaker": speaker,
                        "out": lane_out,
                        "manifest": lane_out.join(MANIFEST),
                        "analysis_id": map.analysis_id,
                        "snapshot_sha256": map.snapshot_sha256,
                        "draft_edit": map.draft_edit,
                        "dialogue_lines": map.dialogue_lines,
                        "performance_lines": map.performance_lines,
                        "boundaries": map.boundaries.len(),
                        "takes": map.takes.len(),
                        "short_clips": map.short_clips.len(),
                        "chapters": map.chapters.len(),
                        "decision_points": map.decision_points.len(),
                    }),
                );
            }
            Ok(())
        })?;
        return Ok(serde_json::json!({
            "schema": "otohane.map.batch.v1",
            "work_id": work.work_id,
            "track_id": track.name,
            "out": out,
            "speakers": speakers,
            "voices": voices,
        }));
    }

    let lane = match &args.speaker {
        None => track.clone(),
        Some(wanted) => track
            .voice_lanes()
            .find(|(speaker, _)| speaker == wanted)
            .map(|(_, lane)| lane)
            .ok_or_else(|| invalid("unknown map speaker"))?,
    };
    let lane = load(lane)?;
    let out = reserve(std::slice::from_ref(&lane))?;
    let mut manifest = Value::Null;
    publish_directory(&out, |stage| {
        manifest =
            serde_json::to_value(render_lane_into(&work, &lane, stage, &cache)?).or_invalid()?;
        Ok(())
    })?;
    Ok(manifest)
}

fn output_path(out: &Path, inputs: &[PathBuf]) -> io::Result<PathBuf> {
    let out = std::path::absolute(out)?;
    let name = out
        .file_name()
        .ok_or_else(|| invalid("--out は新規ディレクトリを指定します"))?;
    let (parent, existing) = crate::util::canonicalize_existing_ancestor(
        out.parent()
            .ok_or_else(|| invalid("--out は新規ディレクトリを指定します"))?,
        |path| crate::util::if_present(path.canonicalize()),
    )?
    .ok_or_else(|| invalid(format!("--out の親ディレクトリを解決できません: {name:?}")))?;
    let suffix = out.strip_prefix(parent).or_invalid()?;
    if !suffix
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(invalid("--out のパスを解決できません"));
    }
    let out = existing.join(suffix);
    if inputs.iter().any(|input| out.starts_with(input)) {
        return Err(invalid(
            "--out は読み取り専用の解析ディレクトリの外に指定します",
        ));
    }
    match fs::symlink_metadata(&out) {
        Ok(_) => {
            return Err(invalid(format!(
                "--out が既に存在します: {}",
                out.display()
            )))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    fs::create_dir_all(
        out.parent()
            .ok_or_else(|| invalid("--out のパスを解決できません"))?,
    )?;
    Ok(out)
}
