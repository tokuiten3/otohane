use otohane_foundation::config::ProjectConfig;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use otohane_io::script::Script;
use otohane_io::work::Track;
use otohane_plan::edit_v3::{
    BoundaryOrigin, CheckEvidence, EditLedgerV3, LoudSpliceEvidence, SpliceValleyCandidate,
};
use otohane_plan::snapshot::{ContentHash, InputSnapshot};
use serde::Serialize;

use super::archive::Archive;
use super::clips::planned_clip_ranges;
use super::planning::{Boundary, Plan};
use super::{audio, bind_clip_ranges, review, Map, ReviewQuestion, VoicePositions, SCHEMA};
use crate::commands::invalid;
use crate::commands::util::InvalidResultExt;

const SPLICE_HINTS_SCHEMA: &str = "otohane.splice-edge-hints.v1";

#[derive(Serialize)]
pub(super) struct SpliceEdgeHints {
    schema: &'static str,
    source_sha256: String,
    analysis_id: String,
    sample_rate: u32,
    frame_count: i64,
    hints: Vec<SpliceEdgeHint>,
}

#[derive(Serialize)]
struct SpliceEdgeHint {
    boundary_id: String,
    origin: &'static str,
    source_frame: i64,
    before_rms_dbfs: f64,
    after_rms_dbfs: f64,
    crossing_rms_dbfs: Option<f64>,
    quiet_floor_dbfs: f64,
    threshold_dbfs: f64,
    nearest_quiet_valley: Option<SpliceValleyHint>,
}

#[derive(Serialize)]
struct SpliceValleyHint {
    source_frame: i64,
    offset_frames: i64,
    offset_ms: f64,
    rms_dbfs: f64,
    suggested_boundary_id: String,
}

fn load_map(path: &Path) -> io::Result<Map> {
    let map: Map = crate::commands::state::read_json(path)?;
    if map.schema != SCHEMA {
        return Err(invalid("--map requires an otohane.map.v1 catalog"));
    }
    Ok(map)
}

pub(crate) fn analysis_id(path: &Path) -> io::Result<ContentHash> {
    ContentHash::parse_hex(&load_map(path)?.analysis_id).or_invalid()
}

pub(crate) struct MapEditEvidence {
    pub check: CheckEvidence,
    pub quiet_floor_dbfs: f64,
    pub voice_positions: VoicePositions,
    pub questions: Vec<ReviewQuestion>,
    pub cue_candidates: BTreeMap<String, Vec<i64>>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "pass the immutable project alongside the existing analysis inputs"
)]
pub(crate) fn edit_evidence(
    revision: &Path,
    analysis_id: ContentHash,
    snapshot: &InputSnapshot,
    track: &Track,
    script: &Script,
    ledger: &EditLedgerV3,
    catalog: &Path,
    project_config: &ProjectConfig,
) -> io::Result<MapEditEvidence> {
    let source = snapshot.source_binding();
    if ledger.binding() != source {
        return Err(invalid(
            "edit ledger source binding differs from the snapshot",
        ));
    }
    let map = load_map(catalog)?;
    let clock = source.clock();
    let frames = source.frame_count();
    if map.work_id != source.work_id().as_str()
        || map.track_id != source.track_id().as_str()
        || map.snapshot_sha256 != snapshot.identity().to_hex()
        || map.analysis_id != analysis_id.to_hex()
        || map.source.source_id != source.source_id().as_str()
        || map.source.sha256 != source.sha256()
        || map.source.clock_id != clock.id()
        || map.source.sample_rate != clock.rate().hz()
        || map.source.frame_count != frames
    {
        return Err(invalid(
            "--map catalog binding differs from the track analysis or source",
        ));
    }
    let archive = Archive::load(revision, source.work_id().as_str(), track, script)?;
    if archive.snapshot != snapshot.identity()
        || archive.analysis_id != analysis_id
        || ledger.marker() != archive.marker.as_ref()
    {
        return Err(invalid(
            "edit ledger Marker or analysis binding differs from the snapshot",
        ));
    }
    let envelope = audio::Envelope::read_source(&track.audio.edit, source)?;
    let (dialogue_lines, performance_lines) = script.line_ids();
    let plan = Plan::from_archive(
        &archive,
        script,
        &dialogue_lines,
        &performance_lines,
        &envelope,
        map.valley_method,
        map.activity_boundaries,
        project_config,
    )?;
    if map.boundaries != plan.boundaries {
        return Err(invalid(
            "--map boundary catalog differs from the product-issued catalog",
        ));
    }
    // The issued ID prefixes preserve clip kind in the checked and archived catalog.
    let known_clips = planned_clip_ranges(&plan, source);
    let questions = review::review(&archive, script, ledger, &envelope.audible, &plan.short)
        .questions(track.speaker.as_deref());
    let dialogue_ranges = plan.dialogue_ranges;
    let supplied = map
        .takes
        .into_iter()
        .map(|clip| (clip.id, clip.source_ranges))
        .chain(
            map.short_clips
                .into_iter()
                .map(|clip| (clip.id, vec![clip.range])),
        )
        .chain(
            map.chapters
                .into_iter()
                .map(|clip| (clip.id, vec![clip.range])),
        );
    let mut supplied_ranges = BTreeMap::new();
    for (id, ranges) in supplied {
        if supplied_ranges.insert(id, ranges).is_some() {
            return Err(invalid("--map のクリップ ID が重複しています"));
        }
    }
    if supplied_ranges != known_clips {
        return Err(invalid(
            "--map のクリップ ID または原音範囲が一致しません。map を作り直してください",
        ));
    }
    let points: BTreeMap<_, _> = map
        .boundaries
        .iter()
        .map(|point| (point.id.as_str(), point))
        .collect();
    for boundary in ledger.boundaries().points() {
        let frame = boundary.frame.value();
        if boundary.origin == BoundaryOrigin::Minted {
            if frame != 0 && frame != frames && !envelope.mint_quiet_at(frame) {
                return Err(invalid(format!(
                    "mint 境界 {frame} の 20 ms 窓が静かではありません"
                )));
            }
        } else if !points
            .get(boundary.id.as_str())
            .is_some_and(|issued| issued.matches(boundary))
        {
            return Err(invalid(format!(
                "boundary {} does not match the authoritative --map catalog",
                boundary.id.as_str()
            )));
        }
    }
    let mut marker_points = archive
        .pulses
        .iter()
        .map(|pulse| clock.at(pulse.at))
        .collect::<otohane_plan::Result<Vec<_>>>()
        .or_invalid()?;
    marker_points.sort_unstable_by_key(|point| point.value());
    marker_points.dedup();
    let quiet_floor_dbfs = envelope.quiet_floor_dbfs();
    let loud_splice_edges = collect_loud_splice_evidence(ledger, &envelope)?;
    Ok(MapEditEvidence {
        check: CheckEvidence {
            dialogue_lines,
            dialogue_ranges,
            performance_lines,
            script_lines: crate::pass::edit::script_lines_for_check(script, project_config),
            audible_spans: envelope.into_audible_spans(source)?,
            non_quiet_drop_segments: Default::default(),
            loud_splice_edges,
            marker_points,
            known_clips: Some(bind_clip_ranges(known_clips, source)?),
            drop_proofs: BTreeMap::new(),
        },
        quiet_floor_dbfs,
        voice_positions: if track.speaker.is_some() {
            archive.voice_positions()
        } else {
            VoicePositions::default()
        },
        questions,
        cue_candidates: archive.cue_candidates,
    })
}

pub(crate) fn collect_loud_splice_evidence(
    ledger: &EditLedgerV3,
    envelope: &audio::Envelope,
) -> io::Result<BTreeMap<i64, LoudSpliceEvidence>> {
    let clock = ledger.binding().clock();
    let radius_frames = i64::from(clock.rate().hz()) * audio::SPLICE_VALLEY_SEARCH_MS / 1_000;
    let mut out = BTreeMap::new();
    for edge in ledger.splice_edges() {
        let frame = edge.boundary.frame.value();
        let bounds = [
            edge.left_range.start().value(),
            edge.right_range.end().value(),
        ];
        let Some(levels) = envelope.loud_splice_at(frame, bounds) else {
            continue;
        };
        let nearest_quiet_valley = envelope
            .nearest_mintable_quiet_valley(
                frame,
                bounds,
                radius_frames,
                levels.threshold_dbfs_centi,
            )
            .map(|(candidate, rms_dbfs_centi)| {
                Ok::<SpliceValleyCandidate, io::Error>(SpliceValleyCandidate {
                    point: clock.at(candidate).or_invalid()?,
                    rms_dbfs_centi,
                })
            })
            .transpose()?;
        out.insert(
            frame,
            LoudSpliceEvidence {
                point: edge.boundary.frame,
                levels,
                nearest_quiet_valley,
            },
        );
    }
    Ok(out)
}

pub(super) fn splice_edge_hints(
    boundaries: &[Boundary],
    envelope: &audio::Envelope,
    source_sha256: String,
    analysis_id: String,
    rate: u32,
    frames: i64,
) -> io::Result<SpliceEdgeHints> {
    let db = |centi: i32| f64::from(centi) / 100.0;
    let radius = i64::from(rate) * audio::SPLICE_VALLEY_SEARCH_MS / 1_000;
    let mut by_frame = BTreeMap::new();
    for boundary in boundaries
        .iter()
        .filter(|boundary| matches!(boundary.origin_name(), "reading_edge" | "candidate_edge"))
    {
        by_frame
            .entry(boundary.frame)
            .and_modify(|selected| {
                if boundary.origin_name() == "reading_edge" {
                    *selected = boundary;
                }
            })
            .or_insert(boundary);
    }
    let mut hints = Vec::new();
    for boundary in by_frame.into_values() {
        let frame = boundary.frame;
        let bounds = [
            frame.saturating_sub(radius).max(0),
            frame.saturating_add(radius).min(frames),
        ];
        let Some(levels) = envelope.loud_splice_at(frame, bounds) else {
            continue;
        };
        let nearest_quiet_valley = envelope
            .nearest_mintable_quiet_valley(frame, bounds, radius, levels.threshold_dbfs_centi)
            .map(|(candidate, rms_dbfs_centi)| {
                let offset = candidate - frame;
                Ok::<SpliceValleyHint, io::Error>(SpliceValleyHint {
                    source_frame: candidate,
                    offset_frames: offset,
                    offset_ms: offset as f64 * 1_000.0 / f64::from(rate),
                    rms_dbfs: db(rms_dbfs_centi),
                    suggested_boundary_id: format!("mint:{}:{candidate}", source_sha256),
                })
            })
            .transpose()?;
        hints.push(SpliceEdgeHint {
            boundary_id: boundary.id.clone(),
            origin: boundary.origin_name(),
            source_frame: frame,
            before_rms_dbfs: db(levels.before_dbfs_centi),
            after_rms_dbfs: db(levels.after_dbfs_centi),
            crossing_rms_dbfs: levels.crossing_dbfs_centi.map(db),
            quiet_floor_dbfs: db(levels.floor_dbfs_centi),
            threshold_dbfs: db(levels.threshold_dbfs_centi),
            nearest_quiet_valley,
        });
    }
    Ok(SpliceEdgeHints {
        schema: SPLICE_HINTS_SCHEMA,
        source_sha256,
        analysis_id,
        sample_rate: rate,
        frame_count: frames,
        hints,
    })
}
