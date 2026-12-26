use crate::voice_build::BuildStage;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Component, Path},
};

use otohane_io::se_rate::timeline_rate_media_native;
use otohane_io::{
    filesystem::{open_source, publish_directory},
    se::Asset,
    timeline,
    work::PreparedTrack,
};
use otohane_plan::{
    gain_plan::split_net_gains,
    se::{resampled_length, resampled_offset, SePlacement},
    snapshot::ContentHash,
    time::SampleRate,
    timeline::TimelineIr,
};
use otohane_render::build_cache::RenderCacheContext;
use otohane_render::projection::session::{
    SeMediaReference, SeRegionProjection, SeTrackProjection, SessionProjection, MAX_SESSION_REGIONS,
};
use otohane_render::soundcraft::native::render::{
    render_soundcraft_projection_with_context, ProjectionBinding, ProjectionRender,
};

use crate::voice_lanes::{voice_lanes, voice_lanes_for_work, voice_projection, VoiceLane};

use crate::soundcraft::native::session::MediaRecord;
use serde::Deserialize;
use serde_json::Value;

mod layout;
mod pan;
mod report;
mod se_qc;

pub use report::SeRenderReport;
pub(crate) use se_qc::archive_se_levels_with_voice;
pub use se_qc::{
    archive_se_levels, check_archived_se_levels, check_archived_se_levels_with_limit, IsolatedPcm,
    LevelMetrics, LoudnessRatio, RatioBasis, SePlacementMetric, SE_TRANSITION_IN_SILENCE,
};

#[derive(Debug)]
pub struct ProgramRender {
    pub soundcraft: ProjectionRender,
    pub se_report: SeRenderReport,
}

#[doc(hidden)]
pub struct ProgramProjection {
    pub projection: SessionProjection,
    _converted: tempfile::TempDir,
}

#[doc(hidden)]
pub fn project_program(
    track: &PreparedTrack,
    ir: &TimelineIr,
    work_root: &Path,
    output: &Path,
) -> io::Result<ProgramProjection> {
    let snapshot = &track.snapshot;
    let ir_sha = timeline::encode(snapshot, ir)?.sha256.to_hex();
    let snapshot_sha = snapshot.identity().to_hex();
    let lanes = voice_lanes(snapshot, work_root)?;
    let mut project = voice_projection(snapshot, ir, &lanes)?;
    let parent = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let converted = tempfile::Builder::new()
        .prefix(".otohane-se-rate-")
        .tempdir_in(parent)?;
    let mut se_report = SeRenderReport::new(snapshot_sha, ir_sha);
    add_effects(
        track,
        ir,
        &mut project,
        &mut se_report,
        |asset, rate, placement, pan| source_media(asset, rate, placement, pan, converted.path()),
    )?;
    Ok(ProgramProjection {
        projection: project,
        _converted: converted,
    })
}

pub fn render_program(
    track: &PreparedTrack,
    ir: &TimelineIr,
    work_root: &Path,
    binary: &Path,
    output: &Path,
) -> io::Result<ProgramRender> {
    let work = otohane_io::work::Work::load(work_root)?;
    let lanes = voice_lanes_for_work(&track.snapshot, &work)?;
    let ir_sha = timeline::encode(&track.snapshot, ir)?.sha256;
    publish_render(output, |stage| {
        let result = render_session(
            track,
            ir,
            &lanes,
            binary,
            &stage.join("soundcraft"),
            ir_sha,
            None,
            |_| {},
        )?;
        if !ir.se().is_empty() {
            report::write(&stage.join("build-report.json"), &result.se_report)?;
        }
        Ok(result)
    })
}

pub(crate) fn publish_render<T>(
    output: &Path,
    write: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let mut rendered = None;
    publish_directory(output, |stage| {
        rendered = Some(write(stage)?);
        Ok(())
    })?;
    rendered.ok_or_else(|| invalid("missing published render"))
}

#[expect(
    clippy::too_many_arguments,
    reason = "The destination, cache and stage reporter are independent of the planned render"
)]
pub(crate) fn render_session(
    track: &PreparedTrack,
    ir: &TimelineIr,
    lanes: &[VoiceLane<'_>],
    binary: &Path,
    soundcraft_path: &Path,
    ir_sha: otohane_plan::snapshot::ContentHash,
    cache_context: Option<&RenderCacheContext>,
    mut set_stage: impl FnMut(BuildStage),
) -> io::Result<ProgramRender> {
    set_stage(BuildStage::ProgramProjection);
    let snapshot = &track.snapshot;

    let snapshot_sha = snapshot.identity().to_hex();
    let mut project = voice_projection(snapshot, ir, lanes)?;
    let mut se_report = SeRenderReport::new(snapshot_sha, ir_sha.to_hex());
    let converted = if ir.se().is_empty() {
        None
    } else {
        Some(tempfile::TempDir::new_in(
            soundcraft_path.parent().unwrap_or(Path::new(".")),
        )?)
    };
    if let Some(converted) = &converted {
        add_effects(
            track,
            ir,
            &mut project,
            &mut se_report,
            |asset, rate, placement, pan| {
                source_media(asset, rate, placement, pan, converted.path())
            },
        )?;
    }
    set_stage(BuildStage::SoundCraft);
    let soundcraft = render_soundcraft_projection_with_context(
        &project,
        snapshot.bundle().render_voice().id().as_str(),
        ProjectionBinding {
            snapshot_sha256: &se_report.snapshot_sha256,
            ir_sha256: &se_report.ir_sha256,
        },
        binary,
        soundcraft_path,
        cache_context,
    )
    .map_err(invalid)?;
    if !ir.se().is_empty() {
        let mut manifest = serde_json::to_value(&soundcraft).map_err(invalid)?;
        manifest["se_rate_conversions"] =
            serde_json::to_value(&se_report.se_rate_conversions).map_err(invalid)?;
        manifest["pan_mapping"] = se_report.pan_mapping.clone();
        manifest["placement_sources"] =
            serde_json::to_value(&se_report.placement_sources).map_err(invalid)?;
        report::write(&soundcraft_path.join("render-manifest.json"), &manifest)?;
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
    snapshot: String,
    hash: String,
) -> io::Result<SeRenderReport> {
    let mut report = SeRenderReport::new(snapshot, hash);
    add_effects(
        track,
        ir,
        project,
        &mut report,
        |asset, rate, placement, pan| source_media(asset, rate, placement, pan, media_dir),
    )?;
    Ok(report)
}

fn add_effects(
    track: &PreparedTrack,
    ir: &TimelineIr,
    project: &mut SessionProjection,
    report: &mut SeRenderReport,
    mut media_for: impl FnMut(
        &Asset,
        SampleRate,
        &str,
        f64,
    ) -> io::Result<(SeMediaReference, Option<serde_json::Value>)>,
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
        let category = otohane_io::se::se_category_display(
            lane.category,
            &track.project.settings.se_category_labels,
        );
        project.se_tracks.push(SeTrackProjection {
            track_id: track_id.clone(),
            display_name: format!(
                "{:02} SE｜{} [{:}ch.{}]",
                project.tracks.len() + project.se_tracks.len() + 1,
                category,
                lane.channels,
                lane.number
            ),
            muted: false,
            gain_db: split.fader.db(),
            pan: 0.0,
        });
        for (item, gain) in lane.placements.into_iter().zip(split.placements.iter()) {
            let effect = item.effect;
            let bound = item.asset;
            let asset_id = bound.id.as_str();
            let media_id = match media.entry((asset_id, effect.pan().value().to_bits())) {
                std::collections::btree_map::Entry::Occupied(existing) => existing.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let (reference, conversion) =
                        media_for(bound, rate, effect.id().as_str(), effect.pan().value())?;
                    if let Some(conversion) = conversion {
                        report.conversion(
                            reference.media_id.strip_prefix("se:").unwrap_or(asset_id),
                            conversion,
                        )?;
                    }
                    let id = reference.media_id.clone();
                    project.se_media.push(reference);
                    entry.insert(id)
                }
            };
            let regions = expand_regions(effect)?;
            let first_region = project.se_regions.len();
            if regions.len() + first_region + project.regions.len() > MAX_SESSION_REGIONS {
                return Err(invalid("SE expansion exceeds the session region limit"));
            }

            append_regions(
                project,
                effect,
                &regions,
                &track_id,
                media_id,
                gain.region.db(),
                rate,
            )?;
            report.placement(effect, &project.se_regions[first_region]);
        }
    }
    Ok(())
}

struct ExpandedSeRegion {
    id: String,
    start: i64,
    frames: i64,
    source_offset: i64,
}

fn expand_regions(placement: &SePlacement) -> io::Result<Vec<ExpandedSeRegion>> {
    let count = placement.segment_count();
    if usize::try_from(count).map_err(invalid)? > MAX_SESSION_REGIONS {
        return Err(invalid("SE expansion exceeds the session region limit"));
    }
    Ok(placement
        .playback_segments()
        .map(|segment| ExpandedSeRegion {
            id: region_id(placement.id().as_str(), segment.iteration),
            start: segment.program_start,
            frames: segment.frames,
            source_offset: segment.source_offset,
        })
        .collect())
}

fn append_regions(
    project: &mut SessionProjection,
    effect: &SePlacement,
    regions: &[ExpandedSeRegion],
    track_id: &str,
    media_id: &str,
    region_gain_db: f64,
    rate: SampleRate,
) -> io::Result<()> {
    let placement_id = effect.id().as_str();
    let from = resampled_offset(
        effect.source().start().value(),
        effect.asset().media().rate(),
        rate,
    )
    .map_err(invalid)?;
    for (index, region) in regions.iter().enumerate() {
        project.se_regions.push(SeRegionProjection {
            region_id: region.id.clone(),
            placement_id: placement_id.into(),
            track_id: track_id.into(),
            media_id: media_id.into(),
            program_start_frame: region.start.into(),
            source_start_frame: i128::from(from) + i128::from(region.source_offset),
            frame_count: region.frames.into(),
            gain_db: region_gain_db,
            pan: 0.0,
            fade_in_frames: if index == 0 {
                effect.fade_in_frames().into()
            } else {
                0
            },
            fade_out_frames: if index + 1 == regions.len() {
                effect.fade_out_frames().into()
            } else {
                0
            },
            instruction_gain_db: effect.gain().db(),
            muted: false,
        });
    }
    Ok(())
}

fn region_id(placement_id: &str, iteration: i64) -> String {
    format!("se-region:{placement_id}:{iteration}")
}

fn source_media(
    asset: &Asset,
    target: SampleRate,
    placement_id: &str,
    pan: f64,
    converted: &Path,
) -> io::Result<(SeMediaReference, Option<serde_json::Value>)> {
    let original_rate = SampleRate::new(asset.rate).map_err(invalid)?;
    let frames = resampled_length(
        i64::try_from(asset.frames).map_err(invalid)?,
        original_rate,
        target,
    )
    .map_err(invalid)?;
    let (path, hash, conversion) = if original_rate == target {
        (asset.path.clone(), asset.sha256.clone(), None)
    } else {
        let result = timeline_rate_media_native(&asset.path, &asset.sha256, target.hz(), converted)
            .map_err(invalid)?;
        if result.frame_count != frames
            || result.sample_rate != i64::from(target.hz())
            || result.channels != i64::from(asset.channels)
        {
            return Err(invalid("rate-converted SE does not match the IR geometry"));
        }
        let receipt = serde_json::from_slice(&fs::read(result.record_path)?).map_err(invalid)?;
        (result.path, result.content_sha256, Some(receipt))
    };
    if pan != 0.0 {
        let (baked, digest) = pan::bake(asset, &path, &hash, target, pan, converted)?;
        let mut reference =
            media_reference(asset, target, placement_id, baked, digest.clone(), frames)?;
        reference.media_id = format!("se:{}", pan::asset_key(&asset.id, pan));
        reference.channels = 2;
        let receipt = serde_json::json!({"method":pan::METHOD,"pan":pan,"origin_sha256":asset.sha256,"output_sha256":digest,"clipped_samples":conversion.as_ref().and_then(|v:&serde_json::Value|v["clipped_samples"].as_u64()).unwrap_or(0), "rate_conversion":conversion});
        return Ok((reference, Some(receipt)));
    }
    let reference = media_reference(asset, target, placement_id, path, hash, frames)?;
    Ok((reference, conversion))
}

fn media_reference(
    asset: &Asset,
    target: SampleRate,
    placement_id: &str,
    path: impl AsRef<Path>,
    hash: String,
    frames: i64,
) -> io::Result<SeMediaReference> {
    Ok(SeMediaReference {
        media_id: format!("se:{}", asset.id),
        placement_id: placement_id.into(),
        path: path
            .as_ref()
            .to_str()
            .ok_or_else(|| invalid("SE asset path is not UTF-8"))?
            .into(),
        content_sha256: hash,
        frame_count: frames.into(),
        sample_rate: target.hz().into(),
        channels: asset.channels.into(),
    })
}

use crate::voice_lanes::invalid;

#[derive(Deserialize)]
struct Manifest {
    snapshot_sha256: String,
    ir_sha256: String,
    media: Vec<MediaRecord>,
    pan_mapping: Value,
    se_rate_conversions: BTreeMap<String, Value>,
    placement_sources: BTreeMap<String, report::PlacementSource>,
}

pub fn verify_program(
    track: &PreparedTrack,
    ir: &TimelineIr,
    work_root: &Path,
    output: &Path,
) -> io::Result<()> {
    let snapshot = &track.snapshot;
    let lanes = voice_lanes(snapshot, work_root).map_err(invalid)?;
    let mut projection = voice_projection(snapshot, ir, &lanes).map_err(invalid)?;
    let mut proof = SeRenderReport::new(
        snapshot.identity().to_hex(),
        timeline::encode(snapshot, ir)?.sha256.to_hex(),
    );
    let soundcraft = output.join("soundcraft");
    let manifest: Manifest = read(&soundcraft.join("render-manifest.json"))?;
    if manifest.snapshot_sha256 != proof.snapshot_sha256 || manifest.ir_sha256 != proof.ir_sha256 {
        return Err(invalid(
            "SE render manifest differs from the current snapshot or IR",
        ));
    }
    let scratch = tempfile::tempdir()?;
    add_effects(
        track,
        ir,
        &mut projection,
        &mut proof,
        |asset, rate, placement, pan| {
            let (reference, receipt) = source_media(asset, rate, placement, pan, scratch.path())?;
            verify_bundled_effect(&soundcraft.join("session"), &manifest, &reference)?;
            Ok((reference, receipt))
        },
    )?;
    let built: SeRenderReport = read(&output.join("build-report.json"))?;
    if manifest.pan_mapping != proof.pan_mapping
        || manifest.se_rate_conversions != proof.se_rate_conversions
        || manifest.placement_sources != proof.placement_sources
        || built != proof
    {
        return Err(invalid(
            "published SE proofs disagree with the IR or each other",
        ));
    }
    Ok(())
}

fn verify_bundled_effect(
    session: &Path,
    manifest: &Manifest,
    reference: &SeMediaReference,
) -> io::Result<()> {
    let mut records = manifest
        .media
        .iter()
        .filter(|record| record.media_id == reference.media_id);
    let record = records
        .next()
        .ok_or_else(|| invalid("missing packaged SE"))?;
    if records.next().is_some() {
        return Err(invalid("multiple packaged SE bindings"));
    }
    let relative = Path::new(&record.path);
    let mut components = relative.components();
    if !matches!(
        (components.next(), components.next(), components.next()),
        (Some(Component::Normal(folder)), Some(Component::Normal(_)), None) if folder == "Audio Files"
    ) || !fs::symlink_metadata(session.join("Audio Files"))?.is_dir()
    {
        return Err(invalid("invalid bundled SE path"));
    }
    let path = session.join(relative);
    let expected = ContentHash::parse_hex(&reference.content_sha256).map_err(invalid)?;
    if record.content_sha256 != reference.content_sha256
        || i128::from(record.sample_rate) != reference.sample_rate
        || i128::from(record.frame_count) != reference.frame_count
        || i128::from(record.channels) != reference.channels
    {
        return Err(invalid("packaged SE differs from expected PCM"));
    }
    otohane_io::audio::with_verified_audio(&path, expected, |reader| {
        let info = reader.info();
        if i128::from(info.sample_rate) != reference.sample_rate
            || i128::from(info.frames) != reference.frame_count
            || i128::from(info.channels) != reference.channels
        {
            return Err(invalid(
                "packaged SE audio geometry differs from expected PCM",
            ));
        }
        Ok(())
    })
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut bytes = Vec::new();
    open_source(path)?.read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(invalid)
}
