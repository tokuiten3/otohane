use crate::voice_build::BuildStage;
use std::{collections::BTreeMap, fs, io, path::Path};

use crate::projection::session::{
    SeMediaReference, SeRegionProjection, SeTrackProjection, SessionProjection, MAX_SESSION_REGIONS,
};
use crate::soundcraft::render::{
    render_soundcraft_projection, ProjectionBinding, ProjectionRender,
};
use otohane_io::se_rate::timeline_rate_media;
use otohane_io::{se::Asset, work::PreparedTrack};
use otohane_plan::{
    gain_plan::split_net_gains,
    se::{resampled_length, resampled_offset, SePlacement},
    snapshot::ContentHash,
    time::SampleRate,
    timeline::TimelineIr,
};

use crate::{
    invalid,
    voice_lanes::{voice_projection, VoiceLane},
};

mod layout;
mod pan;
mod report;
mod se_qc;

pub use report::SeRenderReport;
pub use se_qc::{
    archive_se_levels, check_archived_se_levels, IsolatedPcm, LevelMetrics, LoudnessRatio,
    RatioBasis, SeLevelInputs, SePlacementMetric, SE_LEVEL_CHECK, SE_TRANSITION_IN_SILENCE,
};

#[derive(Debug)]
pub struct ProgramRender {
    pub soundcraft: ProjectionRender,
    pub se_report: Option<SeRenderReport>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "The destination, cache and stage reporter are independent of the planned render"
)]
pub fn render_session(
    track: &PreparedTrack,
    ir: &TimelineIr,
    lanes: &[VoiceLane<'_>],
    binary: &Path,
    soundcraft_path: &Path,
    ir_sha: ContentHash,
    voice_timeline_sha256: Option<&str>,
    mut set_stage: impl FnMut(BuildStage),
) -> io::Result<ProgramRender> {
    set_stage(BuildStage::ProgramProjection);
    let snapshot = &track.snapshot;

    let mut project = voice_projection(snapshot, ir, lanes)?;
    let effects = if ir.se().is_empty() {
        None
    } else {
        let converted =
            tempfile::TempDir::new_in(soundcraft_path.parent().unwrap_or(Path::new(".")))?;
        let mut report = SeRenderReport::new(snapshot.identity(), ir_sha);
        add_effects(track, ir, &mut project, &mut report, converted.path())?;
        Some((report, converted))
    };
    set_stage(BuildStage::SoundCraft);
    let soundcraft = render_soundcraft_projection(
        &project,
        snapshot.bundle().render_voice().id().as_str(),
        ProjectionBinding {
            snapshot_sha256: snapshot.identity(),
            ir_sha256: ir_sha,
        },
        binary,
        soundcraft_path,
        voice_timeline_sha256,
    )
    .map_err(invalid)?;
    let se_report = effects.map(|(report, _)| report);
    if let Some(se_report) = &se_report {
        let mut manifest = serde_json::to_value(&soundcraft).map_err(invalid)?;
        manifest["se_rate_conversions"] =
            serde_json::to_value(&se_report.se_rate_conversions).map_err(invalid)?;
        manifest["pan_mapping"] = se_report.pan_mapping.clone();
        manifest["placement_sources"] =
            serde_json::to_value(&se_report.placement_sources).map_err(invalid)?;
        fs::write(
            soundcraft_path.join("render-manifest.json"),
            serde_json::to_vec_pretty(&manifest).map_err(invalid)?,
        )?;
    }
    Ok(ProgramRender {
        soundcraft,
        se_report,
    })
}

pub fn project_speaker_effects(
    track: &PreparedTrack,
    ir: &TimelineIr,
    project: &mut SessionProjection,
    media_dir: &Path,
    snapshot: ContentHash,
    hash: ContentHash,
) -> io::Result<SeRenderReport> {
    let mut report = SeRenderReport::new(snapshot, hash);
    add_effects(track, ir, project, &mut report, media_dir)?;
    Ok(report)
}

fn add_effects(
    track: &PreparedTrack,
    ir: &TimelineIr,
    project: &mut SessionProjection,
    report: &mut SeRenderReport,
    media_dir: &Path,
) -> io::Result<()> {
    let rate = ir.clock().rate();
    let lanes = layout::assign(track, ir, project.tracks.len())?;
    let mut media = BTreeMap::new();
    for lane in lanes {
        let gains: Vec<_> = lane
            .placements
            .iter()
            .map(|item| item.effect.gain())
            .collect();
        let split = split_net_gains(&gains).map_err(invalid)?;
        let track_id = format!("se:{}:{}:{}", lane.category, lane.channels, lane.number);
        project.se_tracks.push(SeTrackProjection {
            track_id: track_id.clone(),
            gain_db: split.fader.db(),
        });
        for (item, gain) in lane.placements.into_iter().zip(split.regions) {
            let effect = item.effect;
            let bound = item.asset;
            let asset_id = bound.id.as_str();
            let media_id = match media.entry((asset_id, effect.pan().value().to_bits())) {
                std::collections::btree_map::Entry::Occupied(existing) => existing.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let (reference, conversion) =
                        source_media(bound, rate, effect.pan().value(), media_dir)?;
                    if let Some(conversion) = conversion {
                        report.conversion(
                            reference.media_id.strip_prefix("se:").unwrap_or(asset_id),
                            conversion,
                        );
                    }
                    let id = reference.media_id.clone();
                    project.se_media.push(reference);
                    entry.insert(id)
                }
            };
            let first_region = project.se_regions.len();
            append_regions(project, effect, &track_id, media_id, gain.db())?;
            report.placement(effect, &project.se_regions[first_region]);
        }
    }
    Ok(())
}

fn region_ids(placement: &SePlacement) -> impl Iterator<Item = String> + '_ {
    (0..placement.segment_count())
        .map(|iteration| format!("se-region:{}:{iteration}", placement.id().as_str()))
}

fn append_regions(
    project: &mut SessionProjection,
    effect: &SePlacement,
    track_id: &str,
    media_id: &str,
    region_gain_db: f64,
) -> io::Result<()> {
    let count = usize::try_from(effect.segment_count()).map_err(invalid)?;
    if count > MAX_SESSION_REGIONS.saturating_sub(project.regions.len() + project.se_regions.len())
    {
        return Err(invalid("SE expansion exceeds the session region limit"));
    }
    let placement_id = effect.id().as_str();
    let rate = effect.program().clock().rate();
    let from = resampled_offset(
        effect.source().start().value(),
        effect.asset().media().rate(),
        rate,
    )
    .map_err(invalid)?;
    for (index, (region_id, region)) in region_ids(effect)
        .zip(effect.playback_segments())
        .enumerate()
    {
        project.se_regions.push(SeRegionProjection {
            placement_id: placement_id.into(),
            track_id: track_id.into(),
            media_id: media_id.into(),
            program_start_frame: region.program_start,
            source_start_frame: from.checked_add(region.source_offset).ok_or_else(|| {
                invalid(format!(
                    "region {} exceeds full source",
                    otohane_foundation::quoted(&region_id)
                ))
            })?,
            region_id,
            frame_count: region.frames,
            gain_db: region_gain_db,
            fade_in_frames: if index == 0 {
                effect.fade_in_frames()
            } else {
                0
            },
            fade_out_frames: if index + 1 == count {
                effect.fade_out_frames()
            } else {
                0
            },
            instruction_gain_db: effect.gain().db(),
        });
    }
    Ok(())
}

struct Conversion {
    clipped_samples: u64,
    record: serde_json::Value,
}

fn source_media(
    asset: &Asset,
    target: SampleRate,
    pan: f64,
    converted: &Path,
) -> io::Result<(SeMediaReference, Option<Conversion>)> {
    let original_rate = SampleRate::new(asset.rate).map_err(invalid)?;
    let frames = resampled_length(
        i64::try_from(asset.frames).map_err(invalid)?,
        original_rate,
        target,
    )
    .map_err(invalid)?;
    let (path, hash, conversion) = if original_rate == target {
        (asset.path.clone(), asset.sha256, None)
    } else {
        let media =
            timeline_rate_media(&asset.path, asset.sha256, target, converted).map_err(invalid)?;
        (
            media.path,
            media.record.output.content_sha256,
            Some(Conversion {
                clipped_samples: media.record.clipped_samples as u64,
                record: serde_json::to_value(media.record).map_err(invalid)?,
            }),
        )
    };
    let (path, hash, conversion) = if pan != 0.0 {
        let (baked, digest) = pan::bake(asset, &path, hash, target, pan, converted)?;
        let clipped_samples = conversion.as_ref().map_or(0, |c| c.clipped_samples);
        let record = serde_json::json!({"method":pan::METHOD,"pan":pan,"origin_sha256":asset.sha256,"output_sha256":digest,"clipped_samples":clipped_samples,"rate_conversion":conversion.map(|c|c.record)});
        (
            baked,
            digest,
            Some(Conversion {
                clipped_samples,
                record,
            }),
        )
    } else {
        (path, hash, conversion)
    };
    let reference = SeMediaReference {
        media_id: format!("se:{}", pan::asset_key(&asset.id, pan)),
        path: path
            .to_str()
            .ok_or_else(|| invalid("SE asset path is not UTF-8"))?
            .into(),
        content_sha256: hash.to_hex(),
        frame_count: frames,
        sample_rate: target.hz(),
        channels: pan::output_channels(asset.channels, pan),
    };
    Ok((reference, conversion))
}
