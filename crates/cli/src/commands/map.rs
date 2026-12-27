use crate::commands::util::InvalidResultExt;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use otohane_io::{
    edit_v3::{decode_edit_v3, encode_edit_v3},
    filesystem::publish_directory,
    observation_cache::ObservationCache,
    script::Script,
    work::Work,
};
use otohane_plan::{decisions::Id, snapshot::ContentHash};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{arguments::MapArguments, excerpt, invalid};
use archive::Archive;
pub(crate) use archive::VoicePositions;
use planning::{Boundary, Plan, ShortReason};

mod archive;
pub(crate) mod audio;
mod clips;
mod dialogue;
mod evidence;
mod planning;
mod review;
pub use review::ReviewQuestion;
#[cfg(test)]
pub(super) mod tests;

pub(crate) use clips::bind_clip_ranges;
use clips::{render_chapters, render_short, render_takes};
use dialogue::dialogue_take_ranges;
pub(crate) use dialogue::{v3_dialogue_positions, v3_dialogue_ranges};
use evidence::splice_edge_hints;
pub(crate) use evidence::{analysis_id, edit_evidence, MapEditEvidence};

type Span = [i64; 2];
pub(crate) type ClipFrameRanges = BTreeMap<String, Vec<Span>>;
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
    lane: &otohane_io::work::Track,
    analysis_dir: &Path,
    map_path: Option<&Path>,
    cache_path: Option<&Path>,
) -> io::Result<LaneProposal> {
    let cast = (!work.cast.is_empty()).then_some(&work.cast);
    let mut script = Script::load_with_cast(&lane.script, cast)?;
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
    let sha256 = ContentHash::parse_hex(source.sha256()).or_invalid()?;
    let rate = source.clock().rate().hz();
    let frames = source.frame_count();
    let (dialogue, performance) = script.line_ids();
    let (valley_method, activity_boundaries) = if let Some(path) = map_path {
        let resolved = if path.is_dir() {
            path.join(MANIFEST)
        } else {
            path.to_path_buf()
        };
        let loaded: Map = crate::commands::state::read_json(&resolved)?;
        if loaded.schema != SCHEMA
            || loaded.source.sha256 != sha256.to_hex()
            || loaded.analysis_id != archive.analysis_id.to_hex()
        {
            return Err(invalid("--map does not match analysis or source"));
        }
        (loaded.valley_method, loaded.activity_boundaries)
    } else {
        (audio::ValleyMethod::LocalV2, dialogue.is_empty())
    };
    let recorded = cache_path
        .map(|path| crate::pass::facts::reusable_facts(path, &lane.audio.edit, &sha256.to_hex()))
        .transpose()?
        .unwrap_or_default();
    let cache = ObservationCache::discover();
    let proposal = excerpt::with_excerpt_audio(&lane.audio.edit, sha256, |reader| {
        let info = reader.info();
        if info.sample_rate != rate
            || info.frames != frames as u64
            || !matches!(info.channels, 1 | 2)
        {
            return Err(invalid("原音の形式が解析の音声時計と一致しません"));
        }
        let mut cached = BTreeMap::new();
        for (fact, class) in recorded {
            let [start, end] = fact.source_range;
            if end <= frames
                && crate::pass::hash_audio_range(reader, (start, end))? == fact.clip_wav_sha256
            {
                cached.insert(fact.source_range, class);
            }
        }
        reader.seek_frame(0)?;
        let (envelope, _) = audio::Envelope::load_or_measure(reader, sha256, frames, &cache)?;
        Plan::propose_from_archive(
            &archive,
            &script,
            &dialogue,
            &performance,
            &envelope,
            valley_method,
            activity_boundaries,
            &work.project,
            &planning::ProposalInputs {
                slots: slots.as_ref(),
                cached: &cached,
            },
        )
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

fn render_lane_into(
    work: &Work,
    track: &otohane_io::work::Track,
    archive: &Archive,
    script: &Script,
    stage: &Path,
    cache: &ObservationCache,
) -> io::Result<(
    Map,
    Option<std::sync::Arc<otohane_io::envelope_levels::EnvelopeLevels>>,
)> {
    let source = &archive.source;
    let sha256 = ContentHash::parse_hex(source.sha256()).or_invalid()?;
    let clock = source.clock();
    let rate = clock.rate().hz();
    let frames = source.frame_count();
    let (dialogue, performance) = script.line_ids();
    excerpt::with_excerpt_audio(&track.audio.edit, sha256, |reader| {
        let info = reader.info();
        if info.sample_rate != rate
            || info.frames != frames as u64
            || !matches!(info.channels, 1 | 2)
        {
            return Err(invalid("原音の形式が解析の音声時計と一致しません"));
        }
        let (envelope, measured_envelope) =
            audio::Envelope::load_or_measure(reader, sha256, frames, cache)?;
        let plan = Plan::from_archive(
            archive,
            script,
            &dialogue,
            &performance,
            &envelope,
            audio::ValleyMethod::LocalV2,
            dialogue.is_empty(),
            &work.project,
        )?;
        let decisions =
            review::review(archive, script, &plan.draft, &envelope.audible, &plan.short).points;
        let splice_hints = splice_edge_hints(
            &plan.boundaries,
            &envelope,
            sha256.to_hex(),
            archive.analysis_id.to_hex(),
            rate,
            frames,
        )?;
        fs::write(
            stage.join(SPLICE_HINTS),
            serde_json::to_vec_pretty(&splice_hints).or_invalid()?,
        )?;
        let draft = encode_edit_v3(&plan.draft)?;
        decode_edit_v3(&draft)?;
        let rate_i64 = i64::from(rate);
        let takes = render_takes(
            reader,
            stage,
            frames,
            rate_i64,
            plan.takes,
            &plan.boundaries,
        )?;
        let short_clips = render_short(reader, stage, plan.short, &plan.boundaries, source)?;
        let chapters = render_chapters(reader, stage, frames, rate_i64, &plan.boundaries)?;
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
                sha256: marker.sha256().into(),
                clock_id: clock.id(),
                sample_rate: rate,
                frame_count: frames,
            }),
            boundaries: plan.boundaries,
            audible_spans: envelope.audible,
            marker_points: plan.marker_points,
            dialogue_lines: lines(&dialogue),
            performance_lines: lines(&performance),
            takes,
            short_clips,
            chapters,
            draft_edit: DRAFT.into(),
            decision_points: decisions,
            activity_boundaries: dialogue.is_empty(),
        };
        fs::write(stage.join(DRAFT), draft)?;
        fs::write(
            stage.join(MANIFEST),
            serde_json::to_vec_pretty(&map).or_invalid()?,
        )?;
        Ok((map, measured_envelope))
    })
}

pub(super) fn run(args: MapArguments) -> io::Result<Value> {
    let work = Work::load(&args.work)?;
    let paths = crate::pass::destinations::WorkPaths::from_work(&work)?;
    let track = work
        .tracks
        .iter()
        .find(|track| track.name == args.track)
        .ok_or_else(|| invalid("指定したトラックが作品にありません"))?;
    let analysis_arg = (!args.analysis.as_os_str().is_empty()).then_some(args.analysis.as_path());
    let out_arg = (!args.out.as_os_str().is_empty()).then_some(args.out.as_path());
    let analysis = fs::canonicalize(paths.resolve_analysis_dir(&track.name, analysis_arg))?;
    let cache = ObservationCache::discover();
    let cast = (!work.cast.is_empty()).then_some(&work.cast);

    if args.speaker.is_none() && !track.voices.is_empty() {
        let lanes = track.lanes();
        let mut prepared = Vec::with_capacity(lanes.len());
        let mut input_paths = vec![analysis.clone()];
        for lane in lanes {
            let speaker = lane
                .speaker
                .clone()
                .ok_or_else(|| invalid("voices: の話者がありません"))?;
            let mut script = Script::load_with_cast(&lane.script, cast)?;
            script.retain_voice(&speaker)?;
            let archive = Archive::load(&analysis, &work.work_id, &lane, &script)?;
            input_paths.push(fs::canonicalize(&archive.revision)?);
            prepared.push((speaker, lane, script, archive));
        }
        let input_refs: Vec<&Path> = input_paths.iter().map(PathBuf::as_path).collect();
        let out_dir = paths.resolve_map_dir(&track.name, None, out_arg);
        let out = output_path(&out_dir, &input_refs)?;
        for (speaker, _, _, _) in &prepared {
            crate::pass::destinations::speaker_subdir(&out, speaker)?;
        }
        let mut voices = BTreeMap::new();
        let mut speakers = Vec::with_capacity(prepared.len());
        publish_directory(&out, |stage| {
            for (speaker, lane, script, archive) in &prepared {
                let lane_stage = crate::pass::destinations::speaker_subdir(stage, speaker)?;
                fs::create_dir(&lane_stage)?;
                let (map, measured_envelope) =
                    render_lane_into(&work, lane, archive, script, &lane_stage, &cache)?;
                if let Some(levels) = measured_envelope {
                    cache.store_envelope_nonfatal(&levels);
                }
                let lane_out = crate::pass::destinations::speaker_subdir(&out, speaker)?;
                speakers.push(speaker.clone());
                voices.insert(
                    speaker.clone(),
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
        Some(speaker) => track
            .lanes()
            .into_iter()
            .find(|t| t.speaker.as_ref() == Some(speaker))
            .ok_or_else(|| invalid("unknown map speaker"))?,
    };
    let track = &lane;
    let mut script = Script::load_with_cast(&track.script, cast)?;
    if let Some(speaker) = &track.speaker {
        script.retain_voice(speaker)?;
    }
    let archive = Archive::load(&analysis, &work.work_id, track, &script)?;
    let revision = fs::canonicalize(&archive.revision)?;
    let out_dir = paths.resolve_map_dir(&track.name, args.speaker.as_deref(), out_arg);
    let out = output_path(&out_dir, &[analysis.as_path(), revision.as_path()])?;
    let mut manifest = Value::Null;
    publish_directory(&out, |stage| {
        let (map, measured_envelope) =
            render_lane_into(&work, track, &archive, &script, stage, &cache)?;
        manifest = serde_json::to_value(map).or_invalid()?;
        if let Some(levels) = measured_envelope {
            cache.store_envelope_nonfatal(&levels);
        }
        Ok(())
    })?;
    Ok(manifest)
}

fn output_path(out: &Path, inputs: &[&Path]) -> io::Result<PathBuf> {
    let out = std::path::absolute(out)?;
    let name = out
        .file_name()
        .ok_or_else(|| invalid("--out は新規ディレクトリを指定します"))?;
    let (parent, existing) = super::util::canonicalize_existing_ancestor(
        out.parent()
            .ok_or_else(|| invalid("--out は新規ディレクトリを指定します"))?,
        |path| super::util::if_present(path.canonicalize()),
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

#[cfg(test)]
pub(crate) mod regression_tests {
    use super::*;

    fn synthetic_asr(
        snapshot: &otohane_plan::snapshot::InputSnapshot,
        segments: &[([i64; 2], &str)],
    ) -> io::Result<otohane_plan::observation::Observation> {
        use otohane_plan::{
            interval::{DisjointSpans, SourceRange},
            observation::{
                AsrPositionEvidence, AsrSegment, AsrTranscript, MethodIdentity,
                MethodIdentityInput, Observation, ObservationInput, ObservationOrigin,
                ObservationState, ObservationSubject, ObservationValue,
            },
            snapshot::{AudioRole, VersionedContent},
        };
        let clock = snapshot.bundle().clock();
        let extent = snapshot.bundle().extent();
        let hash = snapshot.identity();
        let version =
            VersionedContent::new("synthetic".into(), "v1".into(), hash).map_err(invalid)?;
        let method = MethodIdentity::new(MethodIdentityInput {
            implementation: version.clone(),
            runtime: version,
            parameters: BTreeMap::new(),
            parameters_hash: hash,
            models: BTreeMap::new(),
            provider: "synthetic-replay".into(),
        })
        .map_err(invalid)?;
        let mut parsed_segments = Vec::with_capacity(segments.len());
        for &([start, end], text) in segments {
            parsed_segments.push(AsrSegment {
                range: SourceRange::from_values(clock, start, end).map_err(invalid)?,
                text: text.to_owned(),
                position: AsrPositionEvidence::ProviderVerified,
            });
        }
        let transcript = AsrTranscript {
            segments: parsed_segments,
            coverage: DisjointSpans::new(clock, vec![extent]).map_err(invalid)?,
            unaligned: Vec::new(),
            unplaced_ranges: Some(DisjointSpans::empty(clock)),
        };
        let media_id = snapshot
            .audio(AudioRole::Edit)
            .ok_or_else(|| invalid("missing edit audio"))?
            .media()
            .id()
            .clone();
        Observation::new(
            ObservationInput {
                id: "asr-synthetic".into(),
                snapshot_id: hash,
                subject: ObservationSubject {
                    role: AudioRole::Edit,
                    media_id: Some(media_id),
                    range: extent,
                },
                method: Some(method),
                origin: Some(ObservationOrigin::Replay { cache_key: hash }),
                state: ObservationState::Observed(ObservationValue::Asr(transcript)),
                provenance: None,
            },
            snapshot,
        )
        .map_err(invalid)
    }

    pub(crate) fn u2m_multi_speaker_fixture() -> io::Result<(tempfile::TempDir, PathBuf)> {
        let fixture = tests::multi_speaker_fixture(
            &[([48_000, 96_000], "はじめのことばです")],
            &[([48_000, 96_000], "つぎのことばです")],
        )?;
        let dir = fixture.root.path();
        fs::write(
            dir.join("script.txt"),
            "トラック1：挨拶\n葵：はじめのことばです\n凛：つぎのことばです\n",
        )?;
        fs::write(
            dir.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {name: 葵}\n  b: {name: 凛}\nscript: script.txt\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: a.wav, reference_lufs: -24}\n      b: {edit: b.wav, reference_lufs: -24}\n",
        )?;
        let work = Work::load(dir)?;
        let paths = crate::pass::destinations::WorkPaths::from_work(&work)?;
        let analysis_dir = paths.analysis_dir("Tr1");
        let track = work
            .tracks
            .iter()
            .find(|t| t.name == "Tr1")
            .ok_or_else(|| invalid("missing Tr1"))?;
        let ctx = otohane_io::work::PreparationContext::new(None);
        let profile = otohane_io::snapshot::ProfileInput::from_work(&work)?;
        for (lane, text) in track
            .lanes()
            .into_iter()
            .zip(["はじめのことばです", "つぎのことばです"])
        {
            let prepared = work.prepare_lane(
                &lane,
                otohane_io::work::PrepareOptions {
                    clock_id: 7,
                    profile: profile.clone(),
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &ctx,
            )?;
            let asr = synthetic_asr(&prepared.snapshot, &[([48_000, 96_000], text)])?;
            let clock = prepared.snapshot.bundle().clock();
            let lane_dir = analysis_dir
                .join(crate::commands::util::project_component(&lane.project_id).as_ref());
            let id = crate::pass::analyze_measured_pcm(
                &prepared,
                dir,
                crate::pass::AnalysisInputs {
                    asr: &asr,
                    protected: &otohane_plan::interval::DisjointSpans::empty(clock),
                    confirmed_clean: None,
                    local: None,
                    additional: &[],
                },
                &lane_dir,
            )?;
            crate::commands::util::write_json(&lane_dir.join("latest.json"), &id.to_hex())?;
        }
        Ok((fixture.root, analysis_dir))
    }

    #[test]
    fn map_uses_work_paths_defaults_when_analysis_and_out_omitted() {
        let fixture = tests::multi_speaker_fixture(
            &[([48_000, 96_000], "はじめのことばです")],
            &[([48_000, 96_000], "つぎのことばです")],
        )
        .expect("multi_speaker_fixture");
        let report = run(MapArguments {
            speaker: None,
            work: fixture.root.path().to_path_buf(),
            track: "Tr1".into(),
            analysis: PathBuf::new(),
            out: PathBuf::new(),
        })
        .expect("map with WorkPaths defaults");
        assert_eq!(report["schema"], serde_json::json!("otohane.map.batch.v1"));
        let default_map = fixture
            .root
            .path()
            .join("build")
            .join("tracks")
            .join("Tr1")
            .join("map");
        assert!(default_map.join("a").join(MANIFEST).is_file());
        assert!(default_map.join("b").join(MANIFEST).is_file());
    }

    #[test]
    fn map_and_propose_lane_support_multi_speaker_u2m_txt_scripts() {
        let (root, analysis_dir) = u2m_multi_speaker_fixture().expect("u2m fixture");
        let dir = root.path();
        let work = Work::load(dir).expect("load u2m work");
        let track = work.tracks.iter().find(|t| t.name == "Tr1").expect("Tr1");

        let batch_out = dir.join("u2m-maps");
        let report = run(MapArguments {
            speaker: None,
            work: dir.to_path_buf(),
            track: "Tr1".into(),
            analysis: PathBuf::new(),
            out: batch_out.clone(),
        })
        .expect("batch map u2m txt");
        assert_eq!(report["speakers"], serde_json::json!(["a", "b"]));

        let single_out = dir.join("u2m-map-a");
        let single = run(MapArguments {
            speaker: Some("a".into()),
            work: dir.to_path_buf(),
            track: "Tr1".into(),
            analysis: PathBuf::new(),
            out: single_out.clone(),
        })
        .expect("single map u2m txt");
        assert_eq!(single["schema"], serde_json::json!(SCHEMA));

        let lane_a = track.lanes().into_iter().next().expect("lane a");
        let proposal = propose_lane(
            &work,
            &lane_a,
            &analysis_dir,
            Some(&single_out.join(MANIFEST)),
            None,
        )
        .expect("propose_lane u2m txt");
        assert_eq!(proposal.unadopted, 0);
    }
}
