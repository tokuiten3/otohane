use crate::commands::util::InvalidResultExt;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use otohane_dsp::{
    dialogue_gap::to_program,
    excerpt::{cut, Cut, CutMethod, Edge, LevelMeter, Levels},
    fade::{envelope, FadeLaw},
};
use otohane_foundation::config::FadeParams;
use otohane_io::{
    audio::{with_verified_audio, AudioReader},
    excerpt::{Endpoint, Selection},
    script::{LineKind, Script},
};
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::wav::{read_exact_frames, seek_range};
use super::{
    file_set::{existing_hash, FileSet, Inventory, Layout},
    invalid,
    util::read_json,
};
use crate::pass::{GapInputs, Reading};
use crate::workflow::{OutcomeReason, Status};
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};
use serde::Deserialize;

pub(super) const REPORT: &str = "excerpt-report.json";
const SF_FORMAT_SUBMASK: i32 = 0xffff;
const SF_FORMAT_PCM_16: i32 = 0x0002;
const SF_FORMAT_PCM_24: i32 = 0x0003;

pub(super) struct Target {
    pub from: &'static str,
    pub audio: PathBuf,
    pub sha256: ContentHash,
    pub build_id: Option<String>,
    pub analysis_id: String,
    pub voice: Option<Vec<(i64, i64, i64)>>,
}

pub(super) struct Inputs<'a> {
    pub script: &'a Script,
    pub snapshot_sha256: &'a str,
    pub evidence: &'a GapInputs,
    pub selection: &'a Selection,
    pub out: &'a Path,
    pub protected: &'a [&'a Path],
}

pub(super) struct Outcome {
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
    pub artifacts: Vec<PathBuf>,
}

fn voiced(spans: &[[i64; 2]], voice: Option<&[(i64, i64, i64)]>) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = spans
        .iter()
        .flat_map(|&[a, b]| match voice {
            None => vec![(a, b)],
            Some(voice) => to_program(voice, a, b),
        })
        .filter(|p| p.0 < p.1)
        .collect();
    out.sort();
    out
}

fn outside_voice(edge: Edge, (lo, hi): (i64, i64), voiced: &[(i64, i64)]) -> (i64, i64) {
    match edge {
        Edge::Start => {
            let hi = voiced
                .iter()
                .filter(|v| v.0 < hi && v.1 > hi)
                .map(|v| v.0)
                .fold(hi, i64::min)
                .max(lo);
            let lo = voiced
                .iter()
                .filter(|v| v.1 > lo && v.1 <= hi)
                .map(|v| v.1)
                .fold(lo, i64::max);
            (lo, hi)
        }
        Edge::End => {
            let lo = voiced
                .iter()
                .filter(|v| v.0 < lo && v.1 > lo)
                .map(|v| v.1)
                .fold(lo, i64::max)
                .min(hi);
            let hi = voiced
                .iter()
                .filter(|v| v.0 >= lo && v.0 < hi)
                .map(|v| v.0)
                .fold(hi, i64::min);
            (lo, hi)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Position {
    At(i64, i64),
    Missing(&'static str),
}

fn positions(
    readings: &[Reading],
    voice: Option<&[(i64, i64, i64)]>,
) -> BTreeMap<String, Position> {
    let mut mapped: BTreeMap<&str, Vec<(i64, i64)>> = BTreeMap::new();
    for reading in readings {
        let [a, b] = reading.range;
        let pieces = match voice {
            None => vec![(a, b)],
            Some(voice) => to_program(voice, a, b),
        };
        mapped
            .entry(&reading.dialogue_id)
            .or_default()
            .extend(pieces.into_iter().filter(|p| p.0 < p.1));
    }
    let index = super::util::IntervalIndex::new(
        mapped
            .iter()
            .flat_map(|(&line, pieces)| pieces.iter().map(move |&(lo, hi)| ([lo, hi], line))),
    );
    mapped
        .iter()
        .map(|(line, pieces)| {
            let position = match (
                pieces.iter().map(|p| p.0).min(),
                pieces.iter().map(|p| p.1).max(),
            ) {
                (Some(lo), Some(hi)) => {
                    let interleaved = index.overlapping([lo, hi]).any(|&([start, end], other)| {
                        other != *line
                            && !pieces.iter().any(|own| own.0 <= start && end <= own.1)
                            && pieces.iter().any(|own| own.1 <= start)
                            && pieces.iter().any(|own| own.0 >= end)
                    });
                    if interleaved {
                        Position::Missing("multiple_reads")
                    } else {
                        Position::At(lo, hi)
                    }
                }
                _ => Position::Missing("deleted_in_build"),
            };
            ((*line).to_owned(), position)
        })
        .collect()
}

fn ms_frames(ms: f64, rate: u32) -> usize {
    (f64::from(rate) * ms / 1000.0).round_ties_even() as usize
}

struct EdgeCut {
    frame: i64,
    fade: usize,
    law: FadeLaw,
    detail: Value,
    hard: bool,
}

struct Plan {
    id: String,
    start: EdgeCut,
    end: EdgeCut,
    lines: (Value, Value),
    review: Vec<Value>,
}

fn method_name(method: CutMethod) -> &'static str {
    match method {
        CutMethod::Margin => "margin",
        CutMethod::Proportional => "proportional",
        CutMethod::LineEdge => "line_edge",
    }
}

fn law_name(law: FadeLaw) -> &'static str {
    match law {
        FadeLaw::Linear => "linear",
        FadeLaw::EqualPower => "equal_power",
    }
}

fn edge_cut(
    edge: Edge,
    gap: (i64, i64),
    line: i64,
    levels: &Levels,
    rate: u32,
    fade: &FadeParams,
) -> EdgeCut {
    let found: Cut = cut(edge, gap, levels, f64::from(rate));
    let (ms, law) = match (found.quiet, edge) {
        (true, Edge::Start) => (fade.cut_in_ms, FadeLaw::Linear),
        (true, Edge::End) => (fade.cut_out_ms, FadeLaw::Linear),
        (false, _) => (fade.quiet_crossfade_ms, FadeLaw::EqualPower),
    };
    let room = match edge {
        Edge::Start => line - found.frame,
        Edge::End => found.frame - line,
    };
    let fade = match ms_frames(ms, rate).min(usize::try_from(room).unwrap_or(0)) {
        1 => 0,
        frames => frames,
    };
    EdgeCut {
        frame: found.frame,
        fade,
        law,
        detail: json!({
            "frame": found.frame, "gap": [gap.0, gap.1], "method": method_name(found.method),
            "level_db": found.level_db, "quiet": found.quiet,
            "fade": {"frames": fade, "law": law_name(law)},
        }),
        hard: fade == 0 && !found.quiet,
    }
}

fn file_edge(frame: i64) -> EdgeCut {
    EdgeCut {
        frame,
        fade: 0,
        law: FadeLaw::Linear,
        detail: json!({"frame": frame, "method": "file_edge", "fade": {"frames": 0}}),
        hard: false,
    }
}

struct Lines<'a> {
    dialogue: Vec<(usize, &'a str)>,
    kinds: BTreeMap<usize, bool>,
    positions: BTreeMap<String, Position>,
    voiced: Vec<(i64, i64)>,
}

fn inside_review(missing: Vec<Value>, unconfirmed: Vec<Value>) -> Option<Value> {
    (!missing.is_empty() || !unconfirmed.is_empty()).then(
        || json!({"edge": "inside", "missing_lines": missing, "unconfirmed_lines": unconfirmed}),
    )
}

impl Lines<'_> {
    fn inside(&self, from: Endpoint, to: Endpoint, span: (i64, i64)) -> Option<Value> {
        let after = match from {
            Endpoint::FileEdge => 0,
            Endpoint::Line(n) => n,
        };
        let before = match to {
            Endpoint::FileEdge => usize::MAX,
            Endpoint::Line(n) => n,
        };
        let (mut missing, mut unconfirmed) = (Vec::new(), Vec::new());
        for (n, id) in self
            .dialogue
            .iter()
            .filter(|(n, _)| after < *n && *n < before)
        {
            match self.position(id) {
                Position::At(a, b) if span.0 <= a && b <= span.1 => {}
                Position::At(..) => missing.push(json!({"line": n, "reason": "outside_clip"})),
                Position::Missing(reason @ "multiple_reads") => {
                    unconfirmed.push(json!({"line": n, "reason": reason}))
                }
                Position::Missing(reason) => missing.push(json!({"line": n, "reason": reason})),
            }
        }
        inside_review(missing, unconfirmed)
    }

    fn position(&self, id: &str) -> Position {
        self.positions
            .get(id)
            .copied()
            .unwrap_or(Position::Missing("no_read"))
    }

    fn endpoint(&self, number: usize) -> Result<(i64, i64), String> {
        match self.kinds.get(&number) {
            None if self.kinds.keys().any(|&n| n > number) => {
                return Err(format!("line_not_dialogue:{number}"))
            }
            None => return Err(format!("line_out_of_script:{number}")),
            Some(false) => return Err(format!("line_not_dialogue:{number}")),
            Some(true) => {}
        }
        let id = self
            .dialogue
            .iter()
            .find(|(n, _)| *n == number)
            .map(|(_, id)| *id)
            .expect("dialogue line");
        match self.position(id) {
            Position::At(a, b) => Ok((a, b)),
            Position::Missing(reason) => Err(format!("line_unpositioned:{number}:{reason}")),
        }
    }

    fn neighbor(&self, number: usize, before: bool) -> (Option<(i64, i64)>, Vec<Value>) {
        let mut skipped = Vec::new();
        let candidates: Box<dyn Iterator<Item = &(usize, &str)>> = if before {
            Box::new(self.dialogue.iter().rev().filter(|(n, _)| *n < number))
        } else {
            Box::new(self.dialogue.iter().filter(|(n, _)| *n > number))
        };
        for (n, id) in candidates {
            match self.position(id) {
                Position::At(a, b) => return (Some((a, b)), skipped),
                Position::Missing(reason) => skipped.push(json!({"line": n, "reason": reason})),
            }
        }
        (None, skipped)
    }
}

fn plan_clip(
    clip: &otohane_io::excerpt::Clip,
    lines: &Lines<'_>,
    frames: i64,
    levels: &Levels,
    rate: u32,
    fade: &FadeParams,
) -> Result<Plan, String> {
    let mut review = Vec::new();
    let start = match clip.from {
        Endpoint::FileEdge => (file_edge(0), json!("start")),
        Endpoint::Line(n) => {
            let (first, _) = lines.endpoint(n)?;
            let (previous, skipped) = lines.neighbor(n, true);
            if !skipped.is_empty() {
                review.push(json!({"edge": "start", "unpositioned_lines": skipped}));
            }
            let lo = previous.map_or(0, |p| p.1.min(first));
            let gap = outside_voice(Edge::Start, (lo, first), &lines.voiced);
            (
                edge_cut(Edge::Start, gap, first, levels, rate, fade),
                json!(n),
            )
        }
    };
    let end = match clip.to {
        Endpoint::FileEdge => (file_edge(frames), json!("end")),
        Endpoint::Line(n) => {
            let (_, last) = lines.endpoint(n)?;
            let (next, skipped) = lines.neighbor(n, false);
            if !skipped.is_empty() {
                review.push(json!({"edge": "end", "unpositioned_lines": skipped}));
            }
            let hi = next.map_or(frames, |p| p.0.max(last));
            let gap = outside_voice(Edge::End, (last, hi), &lines.voiced);
            (edge_cut(Edge::End, gap, last, levels, rate, fade), json!(n))
        }
    };
    let length = end.0.frame - start.0.frame;
    if length <= 0 {
        return Err("order_invalid".into());
    }
    if (length as u64) < (start.0.fade + end.0.fade).max(2) as u64 {
        return Err("shorter_than_fades".into());
    }
    for (edge, cut) in [("start", &start.0), ("end", &end.0)] {
        if cut.hard && 0 < cut.frame && cut.frame < frames {
            review.push(json!({"edge": edge, "no_fade_room": true}));
        }
    }
    review.extend(lines.inside(clip.from, clip.to, (start.0.frame, end.0.frame)));
    Ok(Plan {
        id: clip.id.clone(),
        lines: (start.1, end.1),
        start: start.0,
        end: end.0,
        review,
    })
}

fn review_reasons(plan: &Plan) -> Vec<OutcomeReason> {
    let mut reasons = Vec::new();
    if plan
        .review
        .iter()
        .any(|item| item.get("unpositioned_lines").is_some())
    {
        reasons.push(format!("excerpt.{}.unpositioned_neighbor", plan.id));
    }
    for item in plan
        .review
        .iter()
        .filter(|item| item["no_fade_room"] == true)
    {
        reasons.push(format!(
            "excerpt.{}.no_fade_room:{}",
            plan.id,
            item["edge"].as_str().unwrap_or("")
        ));
    }
    for item in plan.review.iter().filter(|item| item["edge"] == "inside") {
        for (key, kind) in [
            ("missing_lines", "inner_line_missing"),
            ("unconfirmed_lines", "inner_line_unconfirmed"),
        ] {
            let lines: Vec<String> = item[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(|line| line["line"].to_string())
                .collect();
            if !lines.is_empty() {
                reasons.push(format!("excerpt.{}.{kind}:{}", plan.id, lines.join(",")));
            }
        }
    }
    reasons.into_iter().map(OutcomeReason::Review).collect()
}

fn write_wav(
    reader: &mut AudioReader,
    range: [i64; 2],
    fades: Option<&Plan>,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let frames = usize::try_from(seek_range(reader, range)?).or_invalid()?;
    let info = reader.info();
    let channels = info.channels as usize;
    write(&pcm24_wave_header(
        frames as u64,
        info.sample_rate,
        channels as u16,
    )?)?;
    let (head, tail) = if let Some(plan) = fades {
        let head = envelope(
            frames,
            plan.start.fade,
            plan.end.fade,
            0,
            plan.start.fade,
            plan.start.law,
        )
        .or_invalid()?;
        let tail = envelope(
            frames,
            0,
            plan.end.fade,
            frames - plan.end.fade,
            plan.end.fade,
            plan.end.law,
        )
        .or_invalid()?;
        (head, tail)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut samples = vec![0.; channels * frames.min(4096)];
    let mut pcm = Vec::with_capacity(samples.len() * 3);
    for (count, gains) in [
        (head.len(), Some(head.as_slice())),
        (frames - head.len() - tail.len(), None),
        (tail.len(), Some(tail.as_slice())),
    ] {
        for offset in (0..count).step_by(4096) {
            let end = (offset + 4096).min(count);
            let chunk = &mut samples[..(end - offset) * channels];
            read_exact_frames(reader, chunk)?;
            if let Some(gains) = gains {
                for (frame, gain) in chunk.chunks_exact_mut(channels).zip(&gains[offset..end]) {
                    for sample in frame {
                        *sample *= gain;
                    }
                }
            }
            pcm.clear();
            append_pcm24(chunk, &mut pcm);
            write(&pcm)?;
        }
    }
    write(riff_padding(frames as u64 * channels as u64 * 3))
}

const LAYOUT: Layout = Layout {
    pending: ".otohane-excerpt-pending",
    inventory,
    order: |path| {
        if path == Path::new(REPORT) {
            Some(1)
        } else {
            (path.components().count() == 1 && path.extension().is_some_and(|ext| ext == "wav"))
                .then_some(0)
        }
    },
};

#[derive(Deserialize)]
struct ReportInventory {
    schema: String,
    clips: Vec<ClipInventory>,
}

#[derive(Deserialize)]
struct ClipInventory {
    file: Option<PathBuf>,
    sha256: Option<ContentHash>,
}

fn inventory(root: &Path) -> io::Result<Inventory> {
    let path = root.join(REPORT);
    let Some(hash) = existing_hash(&path)? else {
        return Ok(Inventory::new());
    };
    let report: ReportInventory = read_json(&path)?;
    if report.schema != "otohane.excerpt-report.v1" {
        return Err(invalid("抜粋レポートの形式が不正です"));
    }
    let mut files = Inventory::from([(REPORT.into(), Some(hash))]);
    for clip in report.clips {
        if let Some(file) = clip.file {
            if (LAYOUT.order)(&file) != Some(0) || files.insert(file, clip.sha256).is_some() {
                return Err(invalid("抜粋レポート内の出力パスが不正です"));
            }
        }
    }
    Ok(files)
}

fn write_report(out: &Path, report: &Value) -> io::Result<()> {
    fs::write(
        out.join(REPORT),
        serde_json::to_vec_pretty(report).or_invalid()?,
    )
}

pub(super) fn with_excerpt_audio<T>(
    audio: &Path,
    sha: ContentHash,
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    with_verified_audio(audio, sha, |reader| {
        if !matches!(
            reader.info().format & SF_FORMAT_SUBMASK,
            SF_FORMAT_PCM_16 | SF_FORMAT_PCM_24
        ) {
            return Err(invalid("切る音は PCM 16 bit か 24 bit の WAV であること"));
        }
        read(reader)
    })
}

pub(super) fn blocks(
    _track: &otohane_io::work::Track,
    report_path: &Path,
    range: &str,
    out: &Path,
) -> io::Result<Outcome> {
    let report = crate::pass::probe_build(report_path)?;
    let bytes = crate::pass::read(&report_path.with_file_name("timeline.json"))?;
    if crate::pass::digest(&bytes)? != report.timeline_sha256 {
        return Err(invalid("excerpt timeline digest differs from build report"));
    }
    let timeline = otohane_io::timeline_v3::Timeline::decode(&bytes)?;
    let resolve = |s: &str| -> io::Result<String> {
        if s.strip_prefix('b')
            .is_some_and(|id| id.len() >= 4 && id.bytes().all(|b| b.is_ascii_digit()))
        {
            return Ok(s.to_owned());
        }
        let number: usize = s.parse().map_err(invalid)?;
        timeline
            .projected_lines
            .get(&number)
            .cloned()
            .ok_or_else(|| invalid("unknown projected line"))
    };
    let (first, last) = range
        .split_once('-')
        .ok_or_else(|| invalid("expected --lines bXXXX-bYYYY"))?;
    let first = resolve(first)?;
    let last = resolve(last)?;
    let span = timeline.excerpt(&first, &last)?;
    let audio = report_path.with_file_name("mix.wav");
    let name = format!("L{first}-{last}.wav");
    let timeline_path = report_path.with_file_name("timeline.json");
    let delivery = FileSet::begin(
        out,
        LAYOUT,
        [audio.as_path(), report_path, &timeline_path],
        Some([REPORT.into(), name.clone().into()].into()),
    )?;
    let staged_path = delivery.directory().join(&name);
    let mut staged = fs::File::create(&staged_path)?;
    with_excerpt_audio(&audio, report.mix_sha256, |reader| {
        let info = reader.info();
        if info.frames != timeline.program_frames as u64
            || info.sample_rate != timeline.program_clock
            || info.channels != 2
        {
            return Err(invalid("excerpt mix differs from timeline geometry"));
        }
        write_wav(reader, span, None, |bytes| staged.write_all(bytes))
    })?;
    let sha = otohane_io::snapshot::hash_path(&staged_path)?;
    let path = out.join(&name);
    let doc = json!({"schema":"otohane.excerpt-report.v1","from":"build","status":"complete","build_id":report.id.to_hex(),"timeline_sha256":report.timeline_sha256.to_hex(),"audio":{"sha256":report.mix_sha256.to_hex()},"clips":[{"from":first,"to":last,"file":name,"sha256":sha,"program":span,"status":"published"}]});
    write_report(delivery.directory(), &doc)?;
    delivery.commit()?;
    Ok(Outcome {
        status: Status::Complete,
        reasons: vec![],
        artifacts: vec![path, out.join(REPORT)],
    })
}

struct WrittenClip {
    plan: Plan,
    note: Option<String>,
    name: String,
    sha256: String,
}

struct MeasuredClips {
    info: otohane_io::audio::AudioInfo,
    levels: Levels,
    written: Vec<WrittenClip>,
    rows: Vec<Value>,
    reasons: Vec<OutcomeReason>,
}

pub(super) fn run_with_fade(
    inputs: Inputs<'_>,
    target: Target,
    fade: &FadeParams,
) -> io::Result<Outcome> {
    let evidence = inputs.evidence;
    if evidence.snapshot_sha256 != inputs.snapshot_sha256 {
        return Err(invalid(
            "解析の台本照合が現在の作品入力と違います。analyze し直してください",
        ));
    }
    let dialogue: Vec<(usize, &str)> = inputs
        .script
        .lines
        .iter()
        .filter(|line| matches!(line.kind, LineKind::Dialogue(_)))
        .map(|line| (line.line_number, line.id.as_str()))
        .collect();
    let lines = Lines {
        kinds: inputs
            .script
            .lines
            .iter()
            .map(|line| (line.line_number, matches!(line.kind, LineKind::Dialogue(_))))
            .collect(),
        dialogue,
        positions: positions(&evidence.readings, target.voice.as_deref()),
        voiced: voiced(
            &[evidence.vocal.as_slice(), evidence.nonlexical.as_slice()].concat(),
            target.voice.as_deref(),
        ),
    };
    let delivery = FileSet::begin(
        inputs.out,
        LAYOUT,
        std::iter::once(target.audio.as_path()).chain(inputs.protected.iter().copied()),
        Some(
            inputs
                .selection
                .clips
                .iter()
                .map(|clip| format!("{}.wav", clip.id).into())
                .chain(std::iter::once(REPORT.into()))
                .collect(),
        ),
    )?;
    let stage = delivery.directory();
    let MeasuredClips {
        info,
        levels,
        written,
        rows: mut report_clips,
        mut reasons,
    } = with_excerpt_audio(&target.audio, target.sha256, |reader| {
        let info = reader.info();
        let channels = info.channels as usize;
        let frames = i64::try_from(info.frames).or_invalid()?;
        let levels = {
            let mut meter = LevelMeter::new(info.sample_rate, channels);
            let mut block = vec![0.0; channels * 48_000];
            loop {
                let n = reader.read_frames(&mut block)?;
                if n == 0 {
                    break;
                }
                meter.push(&block[..n * channels]);
            }
            meter.finish().ok_or_else(|| invalid("切る音が空です"))?
        };

        let mut plans = Vec::new();
        let mut report_clips = Vec::new();
        let mut reasons = Vec::new();
        for clip in &inputs.selection.clips {
            match plan_clip(clip, &lines, frames, &levels, info.sample_rate, fade) {
                Ok(plan) => plans.push((plan, clip.note.clone())),
                Err(reason) => {
                    reasons.push(OutcomeReason::RequiredMissing(format!(
                        "excerpt.{}.{reason}",
                        clip.id
                    )));
                    report_clips.push(json!({
                        "id": clip.id, "status": "not_made", "reason": reason, "note": clip.note,
                    }));
                }
            }
        }

        let mut written = Vec::new();
        for (plan, note) in plans {
            let name = format!("{}.wav", plan.id);
            let mut file = fs::File::create_new(stage.join(&name))?;
            let mut hash = Sha256::new();
            write_wav(
                reader,
                [plan.start.frame, plan.end.frame],
                Some(&plan),
                |bytes| {
                    file.write_all(bytes)?;
                    hash.update(bytes);
                    Ok(())
                },
            )?;
            let sha = format!("{:x}", hash.finalize());
            written.push(WrittenClip {
                plan,
                note,
                name,
                sha256: sha,
            });
        }
        Ok(MeasuredClips {
            info,
            levels,
            written,
            rows: report_clips,
            reasons,
        })
    })?;
    let mut artifacts = Vec::new();
    for WrittenClip {
        plan,
        note,
        name,
        sha256,
    } in written
    {
        let path = inputs.out.join(&name);
        let status = if plan.review.is_empty() {
            "published"
        } else {
            reasons.extend(review_reasons(&plan));
            "review"
        };
        artifacts.push(path);
        report_clips.push(json!({
            "id": plan.id, "status": status, "note": note, "file": name, "sha256": sha256,
            "from": plan.lines.0, "to": plan.lines.1,
            "start": plan.start.detail, "end": plan.end.detail,
            "frames": plan.end.frame - plan.start.frame, "review": plan.review,
        }));
    }
    let order: BTreeMap<&str, usize> = inputs
        .selection
        .clips
        .iter()
        .enumerate()
        .map(|(i, clip)| (clip.id.as_str(), i))
        .collect();
    report_clips.sort_by_key(|clip| order.get(clip["id"].as_str().unwrap_or("")).copied());
    let status = if reasons.is_empty() {
        Status::Complete
    } else {
        Status::Incomplete
    };
    let report = json!({
        "schema": "otohane.excerpt-report.v1",
        "status": status,
        "from": target.from,
        "audio": {"path": target.audio, "sha256": target.sha256.to_hex(), "sample_rate": info.sample_rate,
                  "channels": info.channels, "frames": info.frames},
        "build_id": target.build_id,
        "analysis_id": target.analysis_id,
        "snapshot_sha256": inputs.snapshot_sha256,
        "script_sha256": inputs.script.sha256,
        "selection_sha256": inputs.selection.sha256,
        "levels": {"window_frames": levels.window, "floor_db": levels.floor_db, "quiet_below_db": levels.quiet_below_db},
        "clips": report_clips,
    });
    write_report(stage, &report)?;
    delivery.commit()?;
    artifacts.push(inputs.out.join(REPORT));
    Ok(Outcome {
        status,
        reasons,
        artifacts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(id: &str, a: i64, b: i64) -> Reading {
        Reading {
            dialogue_id: id.into(),
            range: [a, b],
        }
    }

    #[test]
    fn positions_follow_readings_and_build_clips() {
        let readings = vec![
            read("a", 100, 150),
            read("a", 160, 200),
            read("b", 300, 400),
            read("c", 420, 450),
            read("b", 500, 600),
            read("d", 700, 800),
        ];
        let source = positions(&readings, None);
        assert_eq!(source["a"], Position::At(100, 200));
        assert_eq!(source["b"], Position::Missing("multiple_reads"));
        assert_eq!(source["c"], Position::At(420, 450));
        let voice = [(0, 250, 0), (250, 750, 500)];
        let build = positions(&readings, Some(&voice));
        assert_eq!(build["a"], Position::At(100, 200));
        assert_eq!(build["b"], Position::At(250, 350));
        assert_eq!(build["c"], Position::Missing("deleted_in_build"));
        assert_eq!(build["d"], Position::At(450, 550));
    }

    #[test]
    fn gaps_exclude_voice_observations() {
        let voiced = [(0, 100), (200, 250), (450, 600)];
        assert_eq!(outside_voice(Edge::Start, (100, 500), &voiced), (250, 450));
        let voiced = [(0, 140), (300, 320), (500, 600)];
        assert_eq!(outside_voice(Edge::End, (100, 500), &voiced), (140, 300));
    }

    #[test]
    fn edge_cut_uses_configured_fade_lengths() {
        let quiet_levels = Levels {
            window: 480,
            db: vec![-60.0; 200],
            quiet_below_db: -40.0,
            floor_db: -60.0,
        };
        let sounding_levels = Levels {
            window: 480,
            db: vec![-20.0; 200],
            quiet_below_db: -40.0,
            floor_db: -60.0,
        };
        let custom = FadeParams {
            cut_in_ms: 25.0,
            cut_out_ms: 40.0,
            quiet_crossfade_ms: 60.0,
            ..FadeParams::default()
        };
        let rate = 48_000;
        let q_start = edge_cut(
            Edge::Start,
            (0, 48_000),
            48_000,
            &quiet_levels,
            rate,
            &custom,
        );
        assert_eq!(q_start.fade, ms_frames(25.0, rate));
        assert_eq!(q_start.law, FadeLaw::Linear);

        let q_end = edge_cut(Edge::End, (0, 48_000), 0, &quiet_levels, rate, &custom);
        assert_eq!(q_end.fade, ms_frames(40.0, rate));
        assert_eq!(q_end.law, FadeLaw::Linear);

        let s_start = edge_cut(
            Edge::Start,
            (0, 48_000),
            48_000,
            &sounding_levels,
            rate,
            &custom,
        );
        assert_eq!(s_start.fade, ms_frames(60.0, rate));
        assert_eq!(s_start.law, FadeLaw::EqualPower);
    }
}
