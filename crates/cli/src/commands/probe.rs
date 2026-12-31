use crate::util::args::ArgCursor;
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
use otohane_io::{
    analysis,
    audio::AudioReader,
    observation_cache::ObservationCache,
    script::split_cue_key,
    timeline::TimelineDocument,
    timeline_v3,
    work::{ProbeTrack, Work},
};
use otohane_plan::{
    edit_v3::{minted_boundary_id, EditLedgerV3},
    snapshot::ContentHash,
};
use serde_json::{json, Value};
use tempfile::NamedTempFile;

use super::{
    arguments::{frame_range, push_id, reject_switch_value, HELP},
    map::audio::Envelope,
};
use crate::{
    pass::{
        edit::{identity, read_ledger, EDIT_FILE},
        read, ProbeBuild,
    },
    util::{analysis_revision, dbfs, invalid, InvalidResultExt},
    wav,
};
mod timeline;

const WAV: &str = "probe.wav";

pub(super) struct Request {
    pub(super) work: PathBuf,
    track: String,
    range: [i64; 2],
    out: Option<PathBuf>,
    origin: Origin,
}

enum Origin {
    Build { report: PathBuf },
    Source(SourceRequest),
}

struct SourceRequest {
    analysis: PathBuf,
    speaker: Option<String>,
    edge: Option<BoundaryEdge>,
    mint: Option<[i64; 2]>,
    build_report: Option<PathBuf>,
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

impl Request {
    pub(super) fn parse(raw: &[String]) -> io::Result<Self> {
        let usage = || invalid(HELP);
        let mut args = ArgCursor::new(raw);
        let work = args.value().ok_or_else(usage)?.into();
        let mut tracks = Vec::new();
        let (mut range, mut mint, mut speaker, mut boundary_edge) = (None, None, None, None);
        let (mut analysis, mut out, mut build_report, mut from) = (None, None, None, None);
        while let Some(flag) = args.next() {
            let slot = match flag {
                "--track" => {
                    push_id(&mut tracks, &mut args, "トラック")?;
                    continue;
                }
                "--speaker" if speaker.is_none() => {
                    speaker = Some(args.value().ok_or_else(|| invalid(HELP))?.to_owned());
                    continue;
                }
                "--boundary-edge" if boundary_edge.is_none() => {
                    boundary_edge = Some(match args.value() {
                        Some("start") => BoundaryEdge::Start,
                        Some("end") => BoundaryEdge::End,
                        Some(_) => return Err(invalid("invalid boundary edge")),
                        None => return Err(invalid(HELP)),
                    });
                    continue;
                }
                "--range" if range.is_none() => {
                    range = Some(frame_range(flag, args.next())?);
                    continue;
                }
                "--mint" if mint.is_none() => {
                    if args.peek().is_some_and(|value| value.starts_with("--")) {
                        reject_switch_value(&args)?;
                    }
                    mint = Some(if args.peek().is_some_and(|s| !s.starts_with("--")) {
                        Some(frame_range(flag, args.next())?)
                    } else {
                        None
                    });
                    continue;
                }

                "--analysis" => &mut analysis,
                "--out" => &mut out,
                "--build-report" => &mut build_report,
                "--from" => &mut from,
                _ => return Err(invalid(format!("未対応の引数 {flag}\n{HELP}"))),
            };
            if slot.is_some() {
                return Err(invalid(format!("引数が重複しています {flag}")));
            }
            *slot = Some(args.value().ok_or_else(usage)?);
        }
        let [track] = <[String; 1]>::try_from(tracks).map_err(|_| usage())?;
        let range = range.ok_or_else(usage)?;
        let origin = match from {
            Some("source") => Origin::Source(SourceRequest {
                analysis: analysis.ok_or_else(usage)?.into(),
                speaker,
                edge: boundary_edge,
                mint: mint.map(|search| search.unwrap_or(range)),
                build_report: build_report.map(PathBuf::from),
            }),
            Some("build")
                if analysis.is_none()
                    && speaker.is_none()
                    && boundary_edge.is_none()
                    && mint.is_none() =>
            {
                Origin::Build {
                    report: build_report.ok_or_else(usage)?.into(),
                }
            }
            _ => return Err(usage()),
        };
        Ok(Self {
            work,
            track,
            range,
            out: out.map(PathBuf::from),
            origin,
        })
    }
}

#[test]
fn probe_argument_errors() {
    let parse = |command: &str| {
        let args = command
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        Request::parse(&args)
    };
    assert_eq!(
        parse("W --mint=--json").err().unwrap().to_string(),
        format!("未対応の引数 --json\n{HELP}")
    );
    let build = "W --track T --range 1:4 --from build --build-report R";
    for invalid in [
        "W --track T --from build --build-report R",
        "W --range 1:4 --from build --build-report R",
    ] {
        assert_eq!(parse(invalid).err().unwrap().to_string(), HELP);
    }
    for flag in [
        "--speaker A",
        "--boundary-edge end",
        "--analysis A",
        "--mint",
        "--track U",
    ] {
        assert_eq!(
            parse(&format!("{build} {flag}")).err().unwrap().to_string(),
            HELP
        );
    }
    for (flag, error) in [
        ("--track T", "トラックが重複しています T"),
        ("--build-report", "引数が重複しています --build-report"),
        ("--boundary-edge middle", "invalid boundary edge"),
    ] {
        assert_eq!(
            parse(&format!("{build} {flag}")).err().unwrap().to_string(),
            error
        );
    }
    let source = "W --track T --from source --analysis A --build-report R --range 1:4";
    for (flag, range) in [
        ("--mint", [1, 4]),
        ("--mint 2:4", [2, 4]),
        ("--mint=2:3", [2, 3]),
    ] {
        let request = parse(&format!("{source} {flag}")).unwrap();
        let Origin::Source(input) = request.origin else {
            panic!()
        };
        assert_eq!(input.mint, Some(range));
        assert_eq!(input.build_report, Some("R".into()));
    }
    for (first, flag) in [
        ("--speaker A", "--speaker"),
        ("", "--range"),
        ("--mint", "--mint"),
        ("--boundary-edge end", "--boundary-edge"),
    ] {
        assert_eq!(
            parse(&format!("{source} {first} {flag}"))
                .err()
                .unwrap()
                .to_string(),
            format!("未対応の引数 {flag}\n{HELP}")
        );
    }
}

struct Target {
    audio: PathBuf,
    sha256: ContentHash,
    sample_rate: u32,
    frames: i64,
}

struct Build {
    mix: PathBuf,
    report: ProbeBuild,
    timeline: BuildTimeline,
}

enum BuildTimeline {
    Single(TimelineDocument<'static>),
    Voices(timeline_v3::Timeline),
}

#[derive(Clone, Copy)]
enum Axis<'a> {
    Program,
    Source { speaker: Option<&'a str> },
}

impl Build {
    fn load(path: &Path, track: &ProbeTrack) -> io::Result<Self> {
        let path = std::env::current_dir()?.join(path);
        let artifacts = path.parent().ok_or_else(|| {
            invalid("--build-report には親ディレクトリのあるファイルを指定します")
        })?;
        let report = crate::pass::probe_build(&path)?;
        let bytes = read(&artifacts.join("timeline.json"))?;
        #[derive(serde::Deserialize)]
        struct Header {
            schema: String,
        }
        let header: Header = serde_json::from_slice(&bytes).map_err(invalid)?;
        let timeline = if header.schema == timeline_v3::SCHEMA {
            if ContentHash::of(&bytes) != report.timeline_sha256 {
                return Err(invalid("timeline digest differs from build report"));
            }
            let timeline = timeline_v3::Timeline::decode(&bytes)?;
            for (speaker, lane) in &timeline.lanes {
                if lane.source != format!("{}_{}:voice:{speaker}:edit", track.work_id, track.name) {
                    return Err(invalid("build timeline references a foreign voice"));
                }
            }
            BuildTimeline::Voices(timeline)
        } else {
            BuildTimeline::Single(timeline::decode(
                &bytes,
                &header.schema,
                &report,
                &track.project_id,
            )?)
        };
        Ok(Self {
            mix: artifacts.join("mix.wav"),
            report,
            timeline,
        })
    }

    fn mix(&self) -> Target {
        let (sample_rate, frames) = match &self.timeline {
            BuildTimeline::Single(timeline) => {
                (timeline.program.sample_rate, timeline.program_frames)
            }
            BuildTimeline::Voices(timeline) => (timeline.program_clock, timeline.program_frames),
        };
        Target {
            audio: self.mix.clone(),
            sha256: self.report.mix_sha256,
            sample_rate,
            frames,
        }
    }

    fn check_source(&self, source: &Source, speaker: Option<&str>) -> io::Result<()> {
        let target = &source.audio;
        match &self.timeline {
            BuildTimeline::Single(document) => {
                timeline::check_source(document, target.sha256, target.sample_rate, target.frames)
            }
            BuildTimeline::Voices(timeline) => {
                let lane = speaker
                    .and_then(|speaker| timeline.lanes.get(speaker))
                    .ok_or_else(|| invalid("unknown probe speaker"))?;
                if (!lane.analysis_id.is_empty() && lane.analysis_id != source.analysis_id.to_hex())
                    || lane.sha256 != target.sha256.to_hex()
                    || lane.sample_rate != target.sample_rate
                    || lane.frames != target.frames
                {
                    return Err(invalid("source analysis differs from build voice"));
                }
                Ok(())
            }
        }
    }

    fn project(&self, range: [i64; 2], axis: Axis<'_>) -> io::Result<Value> {
        match &self.timeline {
            BuildTimeline::Single(document) => {
                timeline::project(document, range, axis, &self.report)
            }
            BuildTimeline::Voices(timeline) => {
                let speaker = match axis {
                    Axis::Program => None,
                    Axis::Source { speaker } => speaker,
                };
                Ok(json!({"segments": timeline.project(range, speaker)?}))
            }
        }
    }

    fn cue_ledger(&self, analysis_id: ContentHash) -> io::Result<Option<EditLedgerV3>> {
        let path = self.mix.with_file_name(EDIT_FILE);
        if !matches!(self.timeline, BuildTimeline::Single(_)) || !path.is_file() {
            return Ok(None);
        }
        let ledger = read_ledger(&path)?;
        if identity(&ledger)? != self.report.decisions_sha256
            || analysis_id != self.report.analysis_id
        {
            return Err(invalid("cue analysis or ledger differs from build"));
        }
        Ok(Some(ledger))
    }
}

struct Source {
    audio: Target,
    analysis_id: ContentHash,
    cues: Option<BTreeMap<String, Vec<i64>>>,
}

struct Measurement {
    channels: usize,
    windows: Vec<Window>,
    edges: Value,
    mint: Option<Value>,
    staged: Option<NamedTempFile>,
}

struct Subject<'a> {
    from: &'static str,
    track: &'a ProbeTrack,
    audio: &'a Target,
    analysis_id: Option<ContentHash>,
    build: Option<&'a Build>,
    mapping: Option<Value>,
}

impl Request {
    pub(super) fn run(&self) -> io::Result<Value> {
        match &self.origin {
            Origin::Build { report } => self.probe_mix(report),
            Origin::Source(source) => self.probe_source(source),
        }
    }

    fn probe_mix(&self, report: &Path) -> io::Result<Value> {
        let track = Work::probe_track(&self.work, &self.track)?;
        let build = Build::load(report, &track)?;
        let mix = build.mix();
        self.check_end(&mix)?;
        let mapping = build.project(self.range, Axis::Program)?;
        let measured = self.measure(&mix, &[2], None)?;
        let result = self.report(
            &measured,
            Subject {
                from: "build",
                track: &track,
                audio: &mix,
                analysis_id: None,
                build: Some(&build),
                mapping: Some(mapping),
            },
        );
        self.publish(measured.staged)?;
        Ok(result)
    }

    fn probe_source(&self, request: &SourceRequest) -> io::Result<Value> {
        if let Some([start, end]) = request.mint {
            if start < self.range[0] || end > self.range[1] {
                return Err(invalid("--mint START:END は --range の内側に指定します"));
            }
        }
        let speaker = request.speaker.as_deref();
        let (track, edit) =
            Work::probe_voice(&self.work, &self.track, speaker, request.edge.is_some())?;
        let build = request
            .build_report
            .as_deref()
            .map(|report| Build::load(report, &track))
            .transpose()?;
        let source = Source::read(&request.analysis, &track, edit)?;
        if let Some(build) = &build {
            build.check_source(&source, speaker)?;
        }
        self.check_end(&source.audio)?;
        let mapping = build
            .as_ref()
            .map(|build| build.project(self.range, Axis::Source { speaker }))
            .transpose()?;
        let ledger = match (&build, &source.cues) {
            (Some(build), Some(_)) => build.cue_ledger(source.analysis_id)?,
            _ => None,
        };
        let measured = self.measure(&source.audio, &[1, 2], request.mint)?;
        let mut result = self.report(
            &measured,
            Subject {
                from: "source",
                track: &track,
                audio: &source.audio,
                analysis_id: Some(source.analysis_id),
                build: build.as_ref(),
                mapping,
            },
        );
        if let Some(speaker) = speaker {
            result["speaker"] = json!(speaker);
        }
        if let Some(edge) = request.edge {
            let selected = edge.range(self.range);
            result["boundary_edge"] = json!(edge.name());
            result["boundary_range"] = json!(selected);
            result["boundary_window"] = measured
                .windows
                .iter()
                .position(|window| (window.range[0]..window.range[1]).contains(&selected[0]))
                .map_or(Value::Null, |index| result["windows"][index].clone());
            if let Some(BuildTimeline::Voices(timeline)) = build.as_ref().map(|b| &b.timeline) {
                result["boundary_segments"] = json!(timeline.project(selected, speaker)?);
            }
        }
        if let Some(cues) = source.cues {
            result["cue_anchors"] = cue_anchors(cues, ledger.as_ref())?;
        }
        self.publish(measured.staged)?;
        Ok(result)
    }

    fn check_end(&self, audio: &Target) -> io::Result<()> {
        if self.range[1] > audio.frames {
            return Err(invalid(format!(
                "--range の終端は {} フレーム以下で指定します",
                audio.frames
            )));
        }
        Ok(())
    }

    fn measure(
        &self,
        target: &Target,
        layouts: &[u32],
        mint: Option<[i64; 2]>,
    ) -> io::Result<Measurement> {
        let mint = mint.map(|search| (search, ObservationCache::discover()));
        let mut unsaved_envelope = None;
        let measured = wav::with_pcm_wav(&target.audio, target.sha256, |reader| {
            let info = reader.info();
            if info.sample_rate != target.sample_rate
                || i64::try_from(info.frames).or_invalid()? != target.frames
                || !layouts.contains(&info.channels)
            {
                return Err(invalid("音声の形式が記録済みの音声時計と一致しません"));
            }
            let mint = mint
                .as_ref()
                .map(|(search, cache)| {
                    let (envelope, measured) =
                        Envelope::load_or_measure(reader, target.sha256, target.frames, cache)?;
                    unsaved_envelope = measured;
                    mint_boundary(*search, &envelope, target.sha256)
                })
                .transpose()?;
            let count = wav::seek_range(reader, self.range)?;
            let channels = info.channels as usize;
            let mut staged = if let Some(out) = &self.out {
                let header = pcm24_wave_header(count as u64, info.sample_rate, channels as u16)?;
                prepare_out(out, &target.audio)?;
                let mut file = NamedTempFile::new_in(out)?;
                file.write_all(&header)?;
                Some(file)
            } else {
                None
            };
            let (windows, edges) = measure_windows(reader, self.range, staged.as_mut())?;
            if let Some(file) = &mut staged {
                file.write_all(riff_padding(count as u64 * channels as u64 * 3))?;
                file.as_file().sync_all()?;
            }
            Ok(Measurement {
                channels,
                windows,
                edges,
                mint,
                staged,
            })
        })?;
        if let (Some(levels), Some((_, cache))) = (unsaved_envelope, mint) {
            let _ = cache.store_envelope(&levels);
        }
        Ok(measured)
    }

    fn report(&self, measured: &Measurement, subject: Subject<'_>) -> Value {
        let (windows, summary) = activity(&measured.windows, measured.channels);
        let audio = subject.audio;
        let build = subject.build.map(|build| {
            let report = &build.report;
            json!({
                "id": report.id.to_hex(), "measured_status": report.measured_status,
                "timeline_sha256": report.timeline_sha256.to_hex(),
                "snapshot_sha256": report.snapshot_sha256.to_hex(), "analysis_id": report.analysis_id.to_hex(),
            })
        });
        json!({
            "schema": "otohane.probe.v1", "status": "complete", "stage": "probe",
            "work_id": subject.track.work_id, "track": self.track, "from": subject.from,
            "range": self.range, "analysis_id": subject.analysis_id.map(ContentHash::to_hex), "build": build,
            "audio": {
                "path": audio.audio, "sha256": audio.sha256.to_hex(), "sample_rate": audio.sample_rate,
                "frames": audio.frames, "channels": measured.channels,
            },
            "window_frames": window_frames(audio.sample_rate), "windows": windows, "summary": summary,
            "edges": measured.edges, "mapping": subject.mapping, "mint": measured.mint,
            "wav": self.out.as_ref().map(|dir| dir.join(WAV)),
        })
    }

    fn publish(&self, staged: Option<NamedTempFile>) -> io::Result<()> {
        if let (Some(dir), Some(file)) = (&self.out, staged) {
            file.persist(dir.join(WAV)).map_err(|error| error.error)?;
        }
        Ok(())
    }
}

fn cue_anchors(
    cues: BTreeMap<String, Vec<i64>>,
    ledger: Option<&EditLedgerV3>,
) -> io::Result<Value> {
    let mut results = serde_json::Map::new();
    for (cue, frames) in cues {
        let (utterance, _) =
            split_cue_key(&cue).ok_or_else(|| invalid("invalid inline cue key"))?;
        let result = if let Some(ledger) = ledger {
            match ledger.cue_anchor(utterance, &frames).map_err(invalid)? {
                Some(point) => json!({
                    "status": "resolved", "source_frame": point.sample().value(),
                    "segment": point.range_id().as_str(),
                }),
                None => json!({"status":"unresolved","source_frames":frames}),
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
    Ok(Value::Object(results))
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

impl Source {
    fn read(analysis: &Path, track: &ProbeTrack, audio: PathBuf) -> io::Result<Self> {
        let project = &track.project_id;
        let (revision, expected) = analysis_revision(analysis, project)?;
        let sealed = crate::pass::SealedRevision::read(&revision, expected)?;
        let source = analysis::ArchivedAnalysis::decode(&sealed.bytes)?
            .source(&track.work_id, &track.name)?;
        source.require_edit_of(project)?;
        let cues = sealed.cue_candidates()?;
        Ok(Self {
            audio: Target {
                audio,
                sha256: source.sha256,
                sample_rate: source.sample_rate,
                frames: source.frames,
            },
            analysis_id: sealed.id,
            cues,
        })
    }
}

struct Window {
    range: [i64; 2],
    power: WindowPower,
}

fn measure_windows(
    reader: &mut AudioReader,
    [start, end]: [i64; 2],
    mut wav: Option<&mut NamedTempFile>,
) -> io::Result<(Vec<Window>, Value)> {
    let info = reader.info();
    let channels = info.channels as usize;
    let window = window_frames(info.sample_rate);
    let mut meter = BandMeter::new(info.sample_rate);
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
    Ok(json!({
        "id": minted_boundary_id(sha256, frame), "source_sha256": sha256,
        "frame": frame, "search_range": range, "window": [start, end],
        "louder_channel_rms_dbfs": level,
    }))
}
