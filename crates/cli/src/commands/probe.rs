use crate::commands::util::InvalidResultExt;
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use otohane_dsp::{
    excerpt::{window_frames, BandMeter, WindowPower},
    silence::quiet_cutoff_db,
};
use otohane_io::{analysis, audio::AudioReader, observation_cache::ObservationCache, work::Work};
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};
use tempfile::NamedTempFile;

use super::{arguments::Arguments, excerpt, invalid, map::audio::Envelope, wav};
use crate::pass::{read, ProbeBuild};

pub(crate) mod timeline;

enum BuildTimeline {
    Single(timeline::Timeline),
    Voices(otohane_io::timeline_v3::Timeline),
}

const WAV: &str = "probe.wav";

struct Target {
    audio: PathBuf,
    sha256: ContentHash,
    sample_rate: u32,
    frames: i64,
}

struct Measurement {
    channels: usize,
    windows: Vec<Window>,
    window_frames: usize,
    edges: Value,
    mint: Option<Value>,
    staged: Option<NamedTempFile>,
    measured_envelope: Option<std::sync::Arc<otohane_io::envelope_levels::EnvelopeLevels>>,
}

#[derive(Clone, Copy)]
enum BoundaryEdge {
    Start,
    End,
}

impl BoundaryEdge {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
        }
    }

    fn range(self, [start, end]: [i64; 2]) -> [i64; 2] {
        match self {
            Self::Start => [start, start + 1],
            Self::End => [end - 1, end],
        }
    }
}

struct SourceTarget {
    audio: Target,
    id: ContentHash,
    cues: Option<BTreeMap<String, Vec<i64>>>,
}

pub(super) fn run(args: Arguments) -> io::Result<Value> {
    let range = args.range.ok_or_else(|| invalid("--range が必要です"))?;
    let mint_range = args
        .mint
        .map(|range_override| range_override.unwrap_or(range));
    if mint_range.is_some_and(|[start, end]| start < range[0] || end > range[1]) {
        return Err(invalid("--mint START:END は --range の内側に指定します"));
    }
    let from_source = args.from.as_deref() == Some(Path::new("source"));
    let [track] = args.tracks.as_slice() else {
        return Err(invalid("--track を一つ指定します"));
    };
    let edge = match args.boundary_edge.as_deref() {
        Some("start") => Some(BoundaryEdge::Start),
        Some("end") => Some(BoundaryEdge::End),
        None => None,
        Some(_) => return Err(invalid("境界の端には start または end を指定します")),
    };
    let (work, project, edit) = Work::probe_voice(
        &args.work,
        track,
        from_source,
        args.speaker.as_deref(),
        edge.map(BoundaryEdge::name),
    )?;
    let build = args
        .build_report
        .as_deref()
        .map(|path| {
            let path = std::env::current_dir()?.join(path);
            let artifacts = path.parent().ok_or_else(|| {
                invalid("--build-report には親ディレクトリのあるファイルを指定します")
            })?;
            let report = super::voice_draft::read_report(&path, &format!("{work}_{track}"))?;
            let bytes = read(&artifacts.join("timeline.json"))?;
            #[derive(serde::Deserialize)]
            struct Header {
                schema: String,
            }
            let header: Header = serde_json::from_slice(&bytes).map_err(invalid)?;
            let timeline = if header.schema == otohane_io::timeline_v3::SCHEMA {
                if crate::pass::digest(&bytes)? != report.timeline_sha256 {
                    return Err(invalid("timeline digest differs from build report"));
                }
                let timeline = otohane_io::timeline_v3::Timeline::decode(&bytes)?;
                for (speaker, lane) in &timeline.lanes {
                    if lane.source != format!("{work}_{track}:voice:{speaker}:edit") {
                        return Err(invalid("build timeline references a foreign voice"));
                    }
                }
                BuildTimeline::Voices(timeline)
            } else {
                BuildTimeline::Single(timeline::Timeline::decode(&bytes, &report, &project)?)
            };
            Ok::<_, io::Error>((artifacts.join("mix.wav"), report, timeline))
        })
        .transpose()?;

    let (target, analysis_id, cues) = if let Some(audio) = edit {
        let analysis = args
            .analysis
            .as_deref()
            .ok_or_else(|| invalid("--analysis が必要です"))?;
        let SourceTarget {
            audio: target,
            id,
            cues,
        } = source_target(analysis, &work, track, &project, audio)?;
        if let Some((_, _, timeline)) = &build {
            match timeline {
                BuildTimeline::Single(t) => {
                    t.check_source(target.sha256, target.sample_rate, target.frames)?
                }
                BuildTimeline::Voices(t) => {
                    let lane = args
                        .speaker
                        .as_ref()
                        .and_then(|s| t.lanes.get(s))
                        .ok_or_else(|| invalid("unknown probe speaker"))?;
                    if (!lane.analysis_id.is_empty() && lane.analysis_id != id.to_hex())
                        || lane.sha256 != target.sha256.to_hex()
                        || lane.sample_rate != target.sample_rate
                        || lane.frames != target.frames
                    {
                        return Err(invalid("source analysis differs from build voice"));
                    }
                }
            }
        }
        (target, Some(id.to_hex()), cues)
    } else {
        let (mix, report, timeline) = build
            .as_ref()
            .ok_or_else(|| invalid("--build-report が必要です"))?;
        let (sample_rate, frames) = match timeline {
            BuildTimeline::Single(t) => t.program_geometry(),
            BuildTimeline::Voices(t) => (t.program_clock, t.program_frames),
        };
        (
            Target {
                audio: mix.clone(),
                sha256: report.mix_sha256,
                sample_rate,
                frames,
            },
            None,
            None,
        )
    };
    if range[1] > target.frames {
        return Err(invalid(format!(
            "--range の終端は {} フレーム以下で指定します",
            target.frames
        )));
    }
    let mapping = build
        .as_ref()
        .map(|(_, report, timeline)| match timeline {
            BuildTimeline::Single(t) => t.project(range, from_source, report),
            BuildTimeline::Voices(t) => {
                Ok(json!({"segments": t.project(range, args.speaker.as_deref())?}))
            }
        })
        .transpose()?;
    let ledger = match (&build, &cues) {
        (Some((mix, report, BuildTimeline::Single(_))), Some(_)) => {
            use crate::pass::edit::{identity, read_ledger, EDIT_FILE};
            let path = mix.with_file_name(EDIT_FILE);
            if path.is_file() {
                let ledger = read_ledger(&path)?;
                if identity(&ledger)? != report.decisions_sha256
                    || analysis_id.as_deref() != Some(&report.analysis_id.to_hex())
                {
                    return Err(invalid("cue analysis or ledger differs from build"));
                }
                Some(ledger)
            } else {
                None
            }
        }
        _ => None,
    };
    let build_timeline = build;
    let build = build_timeline.as_ref().map(|(_, report, _)| {
        json!({
            "id": report.id.to_hex(), "measured_status": report.measured_status,
            "timeline_sha256": report.timeline_sha256.to_hex(),
            "snapshot_sha256": report.snapshot_sha256.to_hex(), "analysis_id": report.analysis_id.to_hex(),
        })
    });
    let out = args.out.as_deref();
    let envelope_cache = mint_range.as_ref().map(|_| ObservationCache::discover());
    let Measurement {
        channels,
        windows: measurements,
        window_frames: window,
        edges,
        mint,
        staged,
        measured_envelope,
    } = excerpt::with_excerpt_audio(&target.audio, target.sha256, |reader| {
        let info = reader.info();
        if info.sample_rate != target.sample_rate
            || i64::try_from(info.frames).or_invalid()? != target.frames
            || !matches!(info.channels, 1 | 2)
            || (!from_source && info.channels != 2)
        {
            return Err(invalid("音声の形式が記録済みの音声時計と一致しません"));
        }
        let mut measured_envelope = None;
        let mint = mint_range
            .map(|search| {
                let cache = envelope_cache.as_ref().expect("mint cache");
                let (envelope, measured) =
                    Envelope::load_or_measure(reader, target.sha256, target.frames, cache)?;
                measured_envelope = measured;
                mint_boundary(search, &envelope, target.sha256)
            })
            .transpose()?;
        let count = wav::seek_range(reader, range)?;
        let channels = info.channels as usize;
        let mut wav = if let Some(out) = out {
            let header = pcm24_wave_header(count as u64, info.sample_rate, channels as u16)?;
            prepare_out(out, &target.audio)?;
            let mut file = NamedTempFile::new_in(out)?;
            file.write_all(&header)?;
            Some(file)
        } else {
            None
        };
        let window = window_frames(info.sample_rate);
        let mut meter = BandMeter::new(info.sample_rate);
        let (measurements, edges) = measure(reader, range, window, &mut meter, wav.as_mut())?;
        if let Some(wav) = &mut wav {
            wav.write_all(riff_padding(count as u64 * channels as u64 * 3))?;
            wav.as_file().sync_all()?;
        }
        Ok(Measurement {
            channels,
            windows: measurements,
            window_frames: window,
            edges,
            mint,
            staged: wav,
            measured_envelope,
        })
    })?;
    if let (Some(levels), Some(cache)) = (measured_envelope, envelope_cache) {
        cache.store_envelope_nonfatal(&levels);
    }
    let (windows, summary) = activity(&measurements, channels);
    let mut result = json!({
        "schema": "otohane.probe.v1", "status": "complete", "stage": "probe",
        "work_id": work, "track": track, "from": if from_source { "source" } else { "build" },
        "range": range, "analysis_id": analysis_id, "build": build,
        "audio": {
            "path": target.audio, "sha256": target.sha256.to_hex(), "sample_rate": target.sample_rate,
            "frames": target.frames, "channels": channels,
        },
        "window_frames": window, "windows": windows, "summary": summary,
        "edges": edges, "mapping": mapping, "mint": mint, "wav": out.map(|dir| dir.join(WAV)),
    });
    if let Some(speaker) = &args.speaker {
        result["speaker"] = json!(speaker);
    }
    if let Some(edge) = edge {
        let selected = edge.range(range);
        result["boundary_edge"] = json!(edge.name());
        result["boundary_range"] = json!(selected);
        result["boundary_window"] = measurements
            .iter()
            .position(|window| (window.range[0]..window.range[1]).contains(&selected[0]))
            .and_then(|index| windows.get(index))
            .cloned()
            .unwrap_or(Value::Null);
        if let Some((_, _, BuildTimeline::Voices(t))) = &build_timeline {
            result["boundary_segments"] = json!(t.project(selected, args.speaker.as_deref())?);
        }
    }
    if let Some(cues) = cues {
        let mut results = serde_json::Map::new();
        for (cue, frames) in cues {
            use otohane_plan::edit_v3::CueAnchor;
            let (utterance, _) = cue
                .split_once(":cue:")
                .ok_or_else(|| invalid("invalid inline cue key"))?;
            let result = if let Some(ledger) = &ledger {
                match ledger.cue_anchor(utterance, &frames).map_err(invalid)? {
                    CueAnchor::Resolved(point) => json!({
                        "status": "resolved", "source_frame": point.sample().value(),
                        "segment": point.range_id().as_str(),
                    }),
                    CueAnchor::Unresolved => json!({"status":"unresolved","source_frames":frames}),
                }
            } else {
                let status = if frames.is_empty() {
                    "unresolved"
                } else {
                    "requires_retained_use"
                };
                json!({"status":status, "source_frames":frames})
            };
            results.insert(cue, result);
        }
        result["cue_anchors"] = Value::Object(results);
    }
    if let (Some(dir), Some(file)) = (out, staged) {
        file.persist(dir.join(WAV)).map_err(|error| error.error)?;
    }
    Ok(result)
}

fn prepare_out(out: &Path, audio: &Path) -> io::Result<()> {
    let source = otohane_foundation::platform::path_id(audio)?;
    fs::create_dir_all(out)?;
    for entry in fs::read_dir(out)? {
        let entry = entry?;
        let name = entry.file_name();
        if name != ".DS_Store" && name != WAV {
            return Err(invalid(format!(
                "--out にプローブの出力でないファイルがあります: {}",
                entry.path().display()
            )));
        }
        let existing = otohane_foundation::platform::path_id(&entry.path())?;
        if existing == source {
            return Err(invalid("--out に切り出し元の音源があります"));
        }
    }
    Ok(())
}

fn source_target(
    analysis: &Path,
    work: &str,
    track: &str,
    project: &str,
    audio: PathBuf,
) -> io::Result<SourceTarget> {
    let (revision, expected) = super::util::analysis_revision(analysis, project)?;
    let sealed = crate::pass::SealedRevision::read(&revision, expected)?;
    let (source_id, sha256, sample_rate, frames) =
        analysis::archived_source(&sealed.bytes, work, track)?;
    if source_id != format!("{project}:edit") {
        return Err(invalid("解析が指定トラックの原音を参照していません"));
    }
    let cues = sealed.cue_candidates()?;
    Ok(SourceTarget {
        audio: Target {
            audio,
            sha256,
            sample_rate,
            frames,
        },
        id: sealed.id,
        cues,
    })
}

struct Window {
    range: [i64; 2],
    power: WindowPower,
}

fn measure(
    reader: &mut AudioReader,
    [start, end]: [i64; 2],
    window: usize,
    meter: &mut BandMeter,
    mut wav: Option<&mut NamedTempFile>,
) -> io::Result<(Vec<Window>, Value)> {
    let channels = reader.info().channels as usize;
    let mut samples = vec![0.0; channels * window];
    let mut pcm = Vec::new();
    let mut windows = Vec::new();
    let mut first = Vec::new();
    let mut last = vec![0.0; channels];
    let mut at = start;
    while at < end {
        let count = (end - at).min(window as i64);
        let samples = &mut samples[..count as usize * channels];
        wav::read_exact_frames(reader, samples)?;
        if at == start {
            first.extend_from_slice(&samples[..channels]);
        }
        last.copy_from_slice(&samples[samples.len() - channels..]);
        if let Some(file) = wav.as_deref_mut() {
            pcm.clear();
            append_pcm24(samples, &mut pcm);
            file.write_all(&pcm)?;
        }
        windows.push(Window {
            range: [at, at + count],
            power: meter.measure(samples, channels),
        });
        at += count;
    }
    let edges = json!({"first_sample": first, "last_sample": last});
    Ok((windows, edges))
}

use crate::commands::util::dbfs;

fn rms(mean_square: [f64; 2], channels: usize) -> (f64, Option<f64>, Option<f64>) {
    let left = dbfs(mean_square[0]);
    let right = (channels == 2).then(|| dbfs(mean_square[1]));
    (left, right, right.map(|right| left - right))
}

fn band_ratio(low: f64, all: f64) -> Option<f64> {
    (all > 0.0).then(|| (low / all).clamp(0.0, 1.0))
}

fn activity(measurements: &[Window], channels: usize) -> (Vec<Value>, Value) {
    let levels: Vec<_> = measurements
        .iter()
        .map(|window| dbfs(louder_channel(&window.power)) as f32)
        .collect();
    let (floor, quiet_below) = quiet_cutoff_db(&levels).expect("nonempty range");
    let peak = levels.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let cutoff = quiet_below.min(peak);
    let mut active_ranges: Vec<[i64; 2]> = Vec::new();
    let mut frames = 0;
    let mut active_frames = 0;
    let mut energy = 0.0;
    let mut low = 0.0;
    let mut channel_energy = [0.0; 2];
    let windows: Vec<_> = measurements.iter().zip(levels).map(|(window, level)| {
        let [start, end] = window.range;
        let count = end - start;
        frames += count;
        energy += window.power.energy;
        low += window.power.low_energy;
        for (total, power) in channel_energy.iter_mut().zip(window.power.mean_square) {
            *total += power * count as f64;
        }
        let active = window.power.energy > 0.0 && level >= cutoff;
        if active {
            active_frames += count;
            if let Some(last) = active_ranges.last_mut().filter(|last| last[1] == start) {
                last[1] = end;
            } else {
                active_ranges.push(window.range);
            }
        }
        let (left, right, lr) = rms(window.power.mean_square, channels);
        json!({
            "range": window.range, "rms_dbfs": {"left": left, "right": right},
            "active": active, "low_band_ratio": band_ratio(window.power.low_energy, window.power.energy), "l_minus_r_db": lr,
        })
    }).collect();
    let (left, right, lr) = rms(channel_energy.map(|total| total / frames as f64), channels);
    (
        windows,
        json!({
            "rms_dbfs": {"left": left, "right": right}, "l_minus_r_db": lr,
            "low_band_ratio": band_ratio(low, energy), "low_band_below_hz": 200,
            "floor_dbfs": floor, "active_at_or_above_dbfs": cutoff, "active_ranges": active_ranges,
            "active_frames": active_frames, "silent_frames": frames - active_frames,
        }),
    )
}

fn louder_channel(window: &WindowPower) -> f64 {
    window.mean_square[0].max(window.mean_square[1])
}

fn mint_boundary(range: [i64; 2], envelope: &Envelope, sha256: ContentHash) -> io::Result<Value> {
    let ([start, end], level) = envelope
        .mint_quiet_windows(range)
        .min_by(|(a, x), (b, y)| x.total_cmp(y).then_with(|| a.cmp(b)))
        .ok_or_else(|| invalid("--mint の検索範囲に静かな 20 ms 窓がありません"))?;
    let frame = start + (end - start) / 2;
    let sha256 = sha256.to_hex();
    Ok(json!({
        "id": format!("mint:{sha256}:{frame}"), "source_sha256": sha256,
        "frame": frame, "search_range": range, "window": [start, end],
        "louder_channel_rms_dbfs": level,
    }))
}
