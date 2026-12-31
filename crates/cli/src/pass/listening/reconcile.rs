use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

use otohane_io::audio::{with_verified_audio, AudioInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    pack::{load_sealed_mix, MixPack, SealedMix, MIX_PACK_SCHEMA},
    publish_json_exclusive, published_voice_spans, reject_input_output_collision,
    se_reconcile::{self, ReviewFindingId, SeFindingReconciliation},
    set_once, subtract, Frames,
};
use crate::pass::{build_report, read};
use crate::util::args::ArgCursor;
use crate::util::{invalid, sha256_hex};

pub(crate) const RECONCILE_SCHEMA: &str = "otohane.reconcile.v1";

pub(crate) const HELP: &str = "\
otohane reconcile (--build-report FILE | --mix-report FILE) --findings FILE [--findings FILE ...] [--pack DIR] [--part-offset N=SEC ...] [--post-mix-asr FILE] [--out FILE] [--json]

reconcile は聴取指摘 JSON（mix-attestation / findings JSON / テキスト形式）を build-report.json・
se-placements.json・timeline.json と自動突合し、機械検査重複・SE 実測照合・タイムライン位置・
複数ラン合意トリアージを返します。外部送信は行いません。
合意（subjective_consensus・runs・matching_runs・independent_models）に数えるのは、受領記録を再検証できた
log_verified / owner_confirmed の mix-attestation だけです。attested・一般の findings JSON・テキストは
reference_inputs として位置照合だけに使います。同じログ・同じセッション・空白だけが違う同一回答は 1 ランです。
テキスト形式の partN はセクション内の時刻です。part2 以降は --pack の N 番目のセクション、または
--part-offset N=秒 で開始位置を与えない限り unmapped_section になります。解釈できない行があれば失敗します。
--post-mix-asr FILE を指定すると、pack asr 回答（otohane.asr-response.v1）または {mix_sha256, coverage, segments}
形式の完成音 ASR が mix.wav の全フレームを網羅しているかを検査し、未網羅区間を post_mix_asr.uncovered_ranges へ記録します。
complete は、対象（--pack の全セクション、省略時は完成音全体）を独立証明済みの聴取が覆い、unknown のセクション・
unmapped_section・out_of_range の指摘が一つもなく、SE 証拠を読めたとき（se_reconciliation_error なし）、
かつ --post-mix-asr 指定時は完成音全フレーム網羅済み（post_mix_asr.uncovered_ranges が空）のときだけ true です。
complete が false なら終了コード 2 を返します。--out は新しいパスか、同じ内容のファイルがあるパスを指定します。";

const CONSENSUS_TOLERANCE_SEC: f64 = 1.0;

mod findings;
mod post_mix_asr;

use findings::{Category, ParsedFile, ParsedFinding, Severity};
use post_mix_asr::PostMixAsrReport;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TriageBucket {
    MechanicalCheckRequired,
    SubjectiveConsensus,
    AwaitingConsensus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum MappingStatus {
    Mapped,
    OutOfRange,
    UnmappedSection,
}

#[derive(Clone, Debug, Serialize)]
struct TimelineHit {
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    utterance_id: Option<String>,
    program_range: Frames,
    source_range: Frames,
    source_frame: i64,
}

#[derive(Clone, Debug, Serialize)]
struct ReconciledFinding {
    finding_id: ReviewFindingId,
    run: usize,
    independent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    section_id: Option<String>,
    program_time_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    program_frame: Option<u64>,
    mapping_status: MappingStatus,
    category: Category,
    severity: Severity,
    detail: String,
    matching_runs: usize,
    matching_models: usize,
    mechanical_overlap: bool,
    bucket: TriageBucket,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    timeline_hits: Vec<TimelineHit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    se_reconciliation: Option<SeFindingReconciliation>,
}

#[derive(Serialize)]
struct ReconcileReport {
    schema: &'static str,
    build_id: String,
    mix_sha256: String,
    timeline_sha256: String,
    runs: usize,
    reference_inputs: usize,
    independent_models: usize,
    complete: bool,
    incomplete_sections: Vec<IncompleteSection>,
    uncovered_ranges: Vec<Frames>,
    unmapped_findings: usize,
    out_of_range_findings: usize,
    findings: Vec<ReconciledFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_mix_asr: Option<PostMixAsrReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    se_reconciliation_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct IncompleteSection {
    run: usize,
    section_id: String,
}

fn group_listeners(keys: &[BTreeSet<String>]) -> Vec<usize> {
    let mut groups: Vec<usize> = (0..keys.len()).collect();
    for later in 0..keys.len() {
        for earlier in 0..later {
            if !keys[earlier].is_disjoint(&keys[later]) {
                let (from, to) = (groups[later], groups[earlier]);
                let (from, to) = (from.max(to), from.min(to));
                for group in &mut groups {
                    if *group == from {
                        *group = to;
                    }
                }
            }
        }
    }
    groups
}

struct Build<'a> {
    mix: &'a SealedMix,
    pack_sha256: Option<String>,
}

fn section_ranges(
    pack: Option<&MixPack>,
    offsets: &BTreeMap<usize, f64>,
    rate: f64,
    frames: u64,
) -> io::Result<BTreeMap<String, Frames>> {
    let mut ranges = BTreeMap::new();
    if let Some(pack) = pack {
        for (index, section) in pack.sections.iter().enumerate() {
            let [start, end] = section.program_range;
            if start < 0 || start >= end || end as u64 > frames {
                return Err(invalid("pack section is outside the build mix"));
            }
            ranges.insert(section.section_id.clone(), section.program_range);
            ranges.insert(format!("part{}", index + 1), section.program_range);
        }
    } else {
        ranges.insert("part1".into(), [0, frames as i64]);
    }
    for (part, seconds) in offsets {
        let start = (seconds * rate).round() as u64;
        if start >= frames {
            return Err(invalid("--part-offset is outside the build mix"));
        }
        ranges.insert(format!("part{part}"), [start as i64, frames as i64]);
    }
    Ok(ranges)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mapping {
    Mapped(u64),
    OutOfRange,
    UnmappedSection,
}

impl Mapping {
    fn frame(self) -> Option<u64> {
        match self {
            Self::Mapped(frame) => Some(frame),
            Self::OutOfRange | Self::UnmappedSection => None,
        }
    }

    fn status(self) -> MappingStatus {
        match self {
            Self::Mapped(_) => MappingStatus::Mapped,
            Self::OutOfRange => MappingStatus::OutOfRange,
            Self::UnmappedSection => MappingStatus::UnmappedSection,
        }
    }
}

fn locate(
    item: &ParsedFinding,
    section_range: impl Fn(&str) -> Option<Frames>,
    rate: f64,
    frames: u64,
) -> (f64, Mapping) {
    let (bounds, section_seconds) = match &item.section {
        None => (0.0..frames as f64, None),
        Some(section) => match section_range(&section.id) {
            Some([start, end]) => (start as f64..end as f64, section.seconds),
            None => {
                let time = item.program_seconds.or(section.seconds);
                return (time.unwrap_or_default(), Mapping::UnmappedSection);
            }
        },
    };
    let local = match section_seconds {
        None => None,
        Some(seconds) => {
            let time = bounds.start / rate + seconds;
            let frame = (time * rate).round();
            if !seconds.is_finite() || seconds < 0.0 || !bounds.contains(&frame) {
                return (item.program_seconds.unwrap_or(time), Mapping::OutOfRange);
            }
            Some((time, frame))
        }
    };
    let time = match (item.program_seconds, local) {
        (Some(time), Some((_, local_frame)))
            if ((time * rate).round() - local_frame).abs() > (rate * 0.05).max(1.0) =>
        {
            return (time, Mapping::OutOfRange);
        }
        (Some(time), _) | (None, Some((time, _))) => time,
        (None, None) => return (0.0, Mapping::UnmappedSection),
    };
    let frame = (time * rate).round();
    if time.is_finite() && bounds.contains(&frame) {
        (time, Mapping::Mapped(frame as u64))
    } else {
        (time, Mapping::OutOfRange)
    }
}

fn tally_votes(resolved: &[Located]) -> Vec<(usize, usize)> {
    resolved
        .iter()
        .map(|found| {
            if found.models.is_none() {
                return (0, 0);
            }
            let agreeing: Vec<_> = resolved
                .iter()
                .filter(|other| std::ptr::eq(*other, found) || found.agrees_with(other))
                .filter_map(|other| Some((other.run, other.models.as_ref()?)))
                .collect();
            let runs: BTreeSet<_> = agreeing.iter().map(|(run, _)| run).collect();
            let models: BTreeSet<_> = agreeing.iter().flat_map(|(_, models)| *models).collect();
            (runs.len(), models.len())
        })
        .collect()
}

struct Located {
    run: usize,
    models: Option<BTreeSet<String>>,
    item: ParsedFinding,
    seconds: f64,
    mapping: Mapping,
}

impl Located {
    fn agrees_with(&self, other: &Self) -> bool {
        self.mapping.frame().is_some()
            && other.mapping.frame().is_some()
            && self.item.category == other.item.category
            && (self.seconds - other.seconds).abs() <= CONSENSUS_TOLERANCE_SEC
    }
}

fn mechanical_ranges(receipt: &build_report::BuildReceipt) -> Vec<(u64, u64)> {
    let Some(rate) = receipt
        .acceptance_inspection
        .as_ref()
        .and_then(|inspection| inspection.binding.program_sample_rate)
        .filter(|rate| *rate > 0)
        .map(u128::from)
    else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    let point = |frame: u64| {
        let time = u64::try_from((u128::from(frame) * 10 + rate / 2) / rate).ok()?;
        Some((time, time))
    };
    let span = |start: &Value, end: &Value| {
        let start = (u128::from(start.as_u64()?) * 10).div_ceil(rate);
        let end = (u128::from(end.as_u64()?) * 10).div_ceil(rate);
        if start >= end {
            return None;
        }
        Some((u64::try_from(start).ok()?, u64::try_from(end - 1).ok()?))
    };
    for check in receipt.checks.values().filter(|check| {
        !check.findings.is_empty()
            && check.state == crate::pass::checks::CheckState::Measured
            && check.snapshot_sha256 == receipt.snapshot_sha256
            && check.timeline_sha256 == receipt.timeline_sha256
    }) {
        let Some(value) = &check.value else { continue };
        ranges.extend(value["program_frame"].as_u64().and_then(point));
        for key in ["longest_without_vocal", "program_frames"] {
            if let Some(interval) = value.get(key) {
                ranges.extend(span(&interval[0], &interval[1]));
            }
        }
        if let Some(events) = value["events"].as_array() {
            for event in events {
                ranges.extend(span(&event["start_frame"], &event["end_frame"]));
                ranges.extend(event["peak_frame"].as_u64().and_then(point));
            }
        }
    }
    ranges
}

struct Args {
    build_report_path: PathBuf,
    findings_paths: Vec<PathBuf>,
    pack_dir: Option<PathBuf>,
    post_mix_asr_path: Option<PathBuf>,
    out_path: Option<PathBuf>,
    part_offsets: BTreeMap<usize, f64>,
}

impl Args {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let mut build_report_path: Option<PathBuf> = None;
        let mut findings_paths: Vec<PathBuf> = Vec::new();
        let mut pack_dir: Option<PathBuf> = None;
        let mut post_mix_asr_path: Option<PathBuf> = None;
        let mut out_path: Option<PathBuf> = None;
        let mut part_offsets: BTreeMap<usize, f64> = BTreeMap::new();

        while let Some(flag) = cursor.next() {
            match flag {
                "--build-report" | "--mix-report" => set_once(
                    &mut build_report_path,
                    "--build-report",
                    HELP,
                    &mut cursor,
                    |raw| Ok(PathBuf::from(raw)),
                )?,
                "--findings" => {
                    findings_paths
                        .push(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
                }
                "--pack" => set_once(&mut pack_dir, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--post-mix-asr" => {
                    set_once(&mut post_mix_asr_path, flag, HELP, &mut cursor, |raw| {
                        Ok(PathBuf::from(raw))
                    })?
                }
                "--out" => set_once(&mut out_path, flag, HELP, &mut cursor, |raw| {
                    Ok(PathBuf::from(raw))
                })?,
                "--part-offset" => {
                    let (part, seconds) = cursor
                        .value()
                        .and_then(|raw| raw.split_once('='))
                        .and_then(|(part, raw)| {
                            Some((part.parse::<usize>().ok()?, raw.parse::<f64>().ok()?))
                        })
                        .filter(|(part, seconds)| {
                            *part > 0 && seconds.is_finite() && *seconds >= 0.0
                        })
                        .ok_or_else(|| invalid("--part-offset must be N=SECONDS"))?;
                    if part_offsets.insert(part, seconds).is_some() {
                        return Err(invalid("duplicate --part-offset"));
                    }
                }
                other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
            }
        }

        let build_report_path = build_report_path.ok_or_else(|| invalid(HELP))?;
        if findings_paths.is_empty() {
            return Err(invalid(HELP));
        }

        Ok(Self {
            build_report_path,
            findings_paths,
            pack_dir,
            post_mix_asr_path,
            out_path,
            part_offsets,
        })
    }

    fn reject_collisions(&self, mix: &SealedMix) -> io::Result<()> {
        let Self {
            build_report_path,
            findings_paths,
            pack_dir,
            post_mix_asr_path,
            out_path,
            ..
        } = self;
        if let Some(out) = out_path.as_deref() {
            let mut inputs: Vec<(&str, &Path)> = vec![
                ("--build-report", build_report_path.as_path()),
                ("sealed build directory", mix.dir.as_path()),
                ("mix audio", mix.path.as_path()),
            ];
            if let Some(report_dir) = mix.path.parent() {
                inputs.push(("sealed report directory", report_dir));
            }
            if let Some(parent) = build_report_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
            {
                inputs.push(("--build-report directory", parent));
            }
            for path in findings_paths {
                inputs.push(("--findings", path.as_path()));
            }
            if let Some(dir) = pack_dir.as_deref() {
                inputs.push(("--pack", dir));
            }
            if let Some(asr) = post_mix_asr_path.as_deref() {
                inputs.push(("--post-mix-asr", asr));
            }
            reject_input_output_collision(out, &inputs)?;
        }

        Ok(())
    }
}

fn load_pack(dir: &Path, mix: &SealedMix, info: AudioInfo) -> io::Result<(String, MixPack)> {
    let raw = read(&dir.join("pack.json"))?;
    let pack: MixPack = serde_json::from_slice(&raw).map_err(invalid)?;
    if pack.schema != MIX_PACK_SCHEMA
        || pack.mix_sha256 != mix.mix_sha.to_hex()
        || pack.build_id != mix.build_id
        || (pack.sample_rate, pack.channels, pack.program_frames)
            != (info.sample_rate, info.channels, info.frames as i64)
    {
        return Err(invalid("pack does not match the sealed build mix"));
    }
    Ok((sha256_hex(&raw), pack))
}

fn bucket(item: &ParsedFinding, matching_runs: usize, mechanical_overlap: bool) -> TriageBucket {
    if !item.category.preference() || item.severity == Severity::High || mechanical_overlap {
        TriageBucket::MechanicalCheckRequired
    } else if matching_runs >= 2 {
        TriageBucket::SubjectiveConsensus
    } else {
        TriageBucket::AwaitingConsensus
    }
}

fn timeline_hits(
    frame: Option<u64>,
    rate: u32,
    voice_spans: &[super::VoiceSpan],
) -> Vec<TimelineHit> {
    frame
        .map(|f| {
            let fi = f as i64;
            let radius = i64::from(rate) / 2;
            voice_spans
                .iter()
                .filter(|s| fi + radius >= s.program[0] && fi - radius < s.program[1])
                .map(|s| {
                    let clamped = fi.clamp(s.program[0], s.program[1].saturating_sub(1));
                    TimelineHit {
                        speaker: s.speaker.clone(),
                        segment_id: s.segment_id.clone(),
                        utterance_id: s.utterance_id.clone(),
                        program_range: s.program,
                        source_range: s.source,
                        source_frame: s.source[0] + (clamped - s.program[0]),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let args = Args::parse(args)?;
    let mix = load_sealed_mix(&args.build_report_path)?;
    args.reject_collisions(&mix)?;
    let Args {
        findings_paths,
        pack_dir,
        post_mix_asr_path,
        out_path,
        part_offsets,
        ..
    } = args;
    let info = with_verified_audio(&mix.path, mix.mix_sha, |reader| Ok(reader.info()))?;
    let (se_placements, se_reconciliation_error) =
        match se_reconcile::load_placements(&mix.dir, &mix.receipt, info.frames) {
            Ok(placements) => (Some(placements), None),
            Err(error) => (None, Some(error.to_string())),
        };
    let voice_spans = published_voice_spans(&mix)?;
    let mech_ranges = mechanical_ranges(&mix.receipt);

    let pack = pack_dir
        .as_deref()
        .map(|dir| load_pack(dir, &mix, info))
        .transpose()?;
    let rate = info.sample_rate;
    let rate_f = f64::from(rate);
    let ranges = section_ranges(
        pack.as_ref().map(|(_, pack)| pack),
        &part_offsets,
        rate_f,
        info.frames,
    )?;
    let build = Build {
        mix: &mix,
        pack_sha256: pack.as_ref().map(|(sha, _)| sha.clone()),
    };

    let files = findings_paths
        .iter()
        .map(|path| findings::parse(path, &build))
        .collect::<io::Result<Vec<_>>>()?;
    let mut verified_pack_sections: BTreeMap<String, BTreeMap<String, Frames>> = BTreeMap::new();
    for file in &files {
        if let (Some(pack_sha), Some(proof)) = (&file.pack_sha256, &file.independent) {
            verified_pack_sections
                .entry(pack_sha.clone())
                .or_default()
                .extend(proof.sections.iter().map(|(k, &v)| (k.clone(), v)));
        }
    }
    let claims = files
        .iter()
        .map(ParsedFile::claims)
        .collect::<io::Result<Vec<_>>>()?;
    let keys: Vec<_> = files.iter().zip(&claims).map(|(f, c)| f.keys(c)).collect();
    let mut numbers = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut independent_runs = BTreeSet::new();
    let mut reference_runs = BTreeSet::new();
    let mut distinct_models = BTreeSet::new();
    let mut covered = Vec::new();
    let mut incomplete_sections = Vec::new();
    let mut unmapped_findings = 0usize;
    let mut out_of_range_findings = 0usize;
    let mut resolved = Vec::new();
    for ((file, claims), group) in files.into_iter().zip(claims).zip(group_listeners(&keys)) {
        let next = numbers.len() + 1;
        let run = *numbers.entry(group).or_insert(next);
        let models = file.independent.as_ref().map(|proof| proof.models.clone());
        let proven_ranges = file
            .pack_sha256
            .as_ref()
            .and_then(|sha| verified_pack_sections.get(sha));
        let section_range = |id: &str| ranges.get(id).or_else(|| proven_ranges?.get(id)).copied();
        match file.independent {
            Some(proof) => {
                independent_runs.insert(run);
                distinct_models.extend(proof.models);
                covered.extend(proof.covered);
            }
            None => {
                reference_runs.insert(run);
            }
        }
        let located: Vec<_> = file
            .findings
            .into_iter()
            .map(|item| {
                let (seconds, mapping) = locate(&item, section_range, rate_f, info.frames);
                Located {
                    run,
                    models: models.clone(),
                    item,
                    seconds,
                    mapping,
                }
            })
            .collect();
        unmapped_findings += located
            .iter()
            .filter(|f| f.mapping == Mapping::UnmappedSection)
            .count();
        out_of_range_findings += located
            .iter()
            .filter(|f| f.mapping == Mapping::OutOfRange)
            .count();
        if !seen.insert((run, claims)) {
            continue;
        }
        incomplete_sections.extend(
            file.unknown_sections
                .into_iter()
                .map(|section_id| IncompleteSection { run, section_id }),
        );
        resolved.extend(located);
    }
    let votes = tally_votes(&resolved);
    let post_mix_asr = post_mix_asr_path
        .as_deref()
        .map(|path| post_mix_asr::evaluate(&read(path)?, &mix, info))
        .transpose()?;
    let target = match &pack {
        Some((_, pack)) => pack
            .sections
            .iter()
            .map(|section| section.program_range)
            .collect(),
        None => vec![[0, info.frames as i64]],
    };
    let uncovered_ranges = subtract(target, covered);
    let complete = !independent_runs.is_empty()
        && uncovered_ranges.is_empty()
        && incomplete_sections.is_empty()
        && unmapped_findings == 0
        && out_of_range_findings == 0
        && se_reconciliation_error.is_none()
        && post_mix_asr.as_ref().is_none_or(|asr| asr.complete);

    let mut findings = Vec::with_capacity(resolved.len());
    for (ordinal, (found, (matching_runs, matching_models))) in
        resolved.into_iter().zip(votes).enumerate()
    {
        let Located {
            run,
            models,
            item,
            seconds: prog_sec,
            mapping,
        } = found;
        let frame = mapping.frame();
        let ds = (prog_sec * 10.0).round() as u64;
        let mechanical_overlap = frame.is_some()
            && mech_ranges
                .iter()
                .any(|&(start, end)| (start..=end).contains(&ds));
        let bucket = bucket(&item, matching_runs, mechanical_overlap);
        let finding_id = ReviewFindingId::new(&item.source_id, ordinal as u32);
        let timeline_hits = timeline_hits(frame, rate, &voice_spans);
        let se_reconciliation = if matches!(item.category, Category::Se | Category::Missing) {
            se_placements
                .as_ref()
                .map(|se| se_reconcile::reconcile(finding_id.clone(), frame, rate, se))
        } else {
            None
        };

        findings.push(ReconciledFinding {
            finding_id,
            run,
            independent: models.is_some(),
            model: item.model,
            section_id: item.section.map(|section| section.id),
            program_time_seconds: prog_sec,
            program_frame: frame,
            mapping_status: mapping.status(),
            category: item.category,
            severity: item.severity,
            detail: item.detail,
            matching_runs,
            matching_models,
            mechanical_overlap,
            bucket,
            timeline_hits,
            se_reconciliation,
        });
    }

    let report = ReconcileReport {
        schema: RECONCILE_SCHEMA,
        build_id: mix.build_id,
        mix_sha256: mix.mix_sha.to_hex(),
        timeline_sha256: mix.receipt.timeline_sha256,
        runs: independent_runs.len(),
        reference_inputs: reference_runs.len(),
        independent_models: distinct_models.len(),
        complete,
        incomplete_sections,
        uncovered_ranges,
        unmapped_findings,
        out_of_range_findings,
        findings,
        post_mix_asr,
        se_reconciliation_error,
    };
    if let Some(path) = &out_path {
        publish_json_exclusive(path, &report)?;
    }
    serde_json::to_value(&report).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::findings::SectionRef;
    use super::*;

    fn finding(section: &str, seconds: f64) -> ParsedFinding {
        ParsedFinding {
            source_id: String::new(),
            model: None,
            section: Some(SectionRef {
                id: section.into(),
                seconds: Some(seconds),
            }),
            program_seconds: None,
            category: Category::Cut,
            severity: Severity::High,
            detail: "語頭欠け".into(),
        }
    }

    #[test]
    fn listeners_sharing_evidence_through_another_input_are_one() {
        let keys = [&["a"][..], &["b"], &["a", "b"], &["c"], &[], &[]]
            .map(|keys| keys.iter().map(|key| (*key).to_owned()).collect());
        assert_eq!(group_listeners(&keys), [0, 0, 0, 3, 4, 5]);
    }

    #[test]
    fn later_parts_need_an_offset_and_sections_are_half_open() {
        let place = |item: &ParsedFinding, ranges: &BTreeMap<String, Frames>| {
            locate(item, |id| ranges.get(id).copied(), 10.0, 1000)
        };
        let bare = section_ranges(None, &BTreeMap::new(), 10.0, 1000).unwrap();
        assert_eq!(
            place(&finding("part1", 1.5), &bare),
            (1.5, Mapping::Mapped(15))
        );
        assert_eq!(
            place(&finding("part2", 1.5), &bare),
            (1.5, Mapping::UnmappedSection)
        );
        let offset = section_ranges(None, &BTreeMap::from([(2, 60.0)]), 10.0, 1000).unwrap();
        assert_eq!(
            place(&finding("part2", 1.5), &offset),
            (61.5, Mapping::Mapped(615))
        );
        let sections = BTreeMap::from([("s".to_owned(), [100, 200])]);
        for (seconds, placed) in [
            (0.0, (10.0, Mapping::Mapped(100))),
            (9.9, (19.9, Mapping::Mapped(199))),
            (10.0, (20.0, Mapping::OutOfRange)),
            (-0.5, (9.5, Mapping::OutOfRange)),
        ] {
            assert_eq!(place(&finding("s", seconds), &sections), placed);
        }
        for (section, section_seconds, program_seconds, placed) in [
            (
                "missing",
                Some(1.0),
                Some(5.0),
                (5.0, Mapping::UnmappedSection),
            ),
            ("missing", None, Some(5.0), (5.0, Mapping::UnmappedSection)),
            ("missing", None, None, (0.0, Mapping::UnmappedSection)),
            ("s", None, None, (0.0, Mapping::UnmappedSection)),
            ("s", None, Some(12.0), (12.0, Mapping::Mapped(120))),
            ("s", Some(12.0), Some(15.0), (15.0, Mapping::OutOfRange)),
            ("s", Some(2.0), Some(18.0), (18.0, Mapping::OutOfRange)),
            ("s", Some(2.0), Some(12.1), (12.1, Mapping::Mapped(121))),
            ("s", Some(2.0), Some(12.2), (12.2, Mapping::OutOfRange)),
        ] {
            let mut item = finding(section, 0.0);
            item.section.as_mut().unwrap().seconds = section_seconds;
            item.program_seconds = program_seconds;
            assert_eq!(place(&item, &sections), placed);
        }
        let mut whole_mix = finding("s", 0.0);
        whole_mix.section = None;
        whole_mix.program_seconds = Some(99.9);
        assert_eq!(place(&whole_mix, &sections), (99.9, Mapping::Mapped(999)));
        whole_mix.program_seconds = Some(100.0);
        assert_eq!(place(&whole_mix, &sections), (100.0, Mapping::OutOfRange));
    }

    #[test]
    fn reference_finding_cannot_bridge_disjoint_independent_findings_into_consensus() {
        let mk = |run: usize, seconds: f64, independent: bool| Located {
            run,
            models: independent.then(|| BTreeSet::from([format!("m{run}")])),
            item: ParsedFinding {
                source_id: String::new(),
                model: None,
                section: Some(SectionRef {
                    id: "s".into(),
                    seconds: Some(seconds),
                }),
                program_seconds: Some(seconds),
                category: Category::Gap,
                severity: Severity::Low,
                detail: "間が長い".into(),
            },
            seconds,
            mapping: Mapping::Mapped((seconds * 10.0) as u64),
        };
        let resolved = vec![mk(1, 10.0, true), mk(2, 11.8, true), mk(3, 10.9, false)];
        assert_eq!(tally_votes(&resolved), vec![(1, 1), (1, 1), (0, 0)]);
    }

    #[test]

    fn reconcile_run_gates_complete_on_post_mix_asr_coverage() {
        let root = tempfile::tempdir().expect("tempdir");
        let build_id = "aa".repeat(32);
        let build_dir = root.path().join(&build_id);
        let report_path = super::super::test_support::sealed_build(
            &build_dir,
            &build_id,
            &serde_json::json!({"schema":"otohane.timeline.v2","program_frames":48000,"items":[],"seams":[],"se":[]}),
        );
        let mix_sha = otohane_io::snapshot::hash_path(&build_dir.join("mix.wav"))
            .unwrap()
            .to_hex();
        let pack_dir = root.path().join("mix-pack");
        super::super::pack::run(&[
            "mix".into(),
            "--build-report".into(),
            report_path.display().to_string(),
            "--no-script".into(),
            "--out".into(),
            pack_dir.display().to_string(),
        ])
        .expect("pack mix");
        let pack_sha =
            std::fs::read_to_string(pack_dir.join("pack.sha256")).expect("read pack.sha256");
        let verdicts_path = root.path().join("verdicts.json");
        std::fs::write(
            &verdicts_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "pack_sha256": pack_sha.trim(),
                "sections": [{"section_id": "section-001", "status": "pass", "findings": []}]
            }))
            .expect("serialize verdicts"),
        )
        .expect("write verdicts");
        let attestation_path = root.path().join("attestation.json");
        super::super::attest::run(&[
            "--pack".into(),
            pack_dir.display().to_string(),
            "--verdicts".into(),
            verdicts_path.display().to_string(),
            "--owner-confirm".into(),
            "--out".into(),
            attestation_path.display().to_string(),
        ])
        .expect("attest mix");

        let partial_asr = root.path().join("asr-partial.json");
        std::fs::write(
            &partial_asr,
            serde_json::to_vec_pretty(&serde_json::json!({
                "mix_sha256": mix_sha,
                "coverage": [[0, 24_000]],
                "segments": [{"text": "あ", "range": [0, 24_000]}]
            }))
            .expect("serialize partial_asr"),
        )
        .expect("write partial_asr");
        let incomplete = run(&[
            "--build-report".into(),
            report_path.display().to_string(),
            "--pack".into(),
            pack_dir.display().to_string(),
            "--findings".into(),
            attestation_path.display().to_string(),
            "--post-mix-asr".into(),
            partial_asr.display().to_string(),
        ])
        .expect("reconcile partial");
        assert_eq!(incomplete["complete"], serde_json::json!(false));
        assert_eq!(
            incomplete["post_mix_asr"]["state"],
            serde_json::json!("partial_coverage")
        );
        assert_eq!(
            incomplete["post_mix_asr"]["uncovered_ranges"],
            serde_json::json!([[24_000, 48_000]])
        );

        let full_asr = root.path().join("asr-full.json");
        std::fs::write(
            &full_asr,
            serde_json::to_vec_pretty(&serde_json::json!({
                "mix_sha256": mix_sha,
                "coverage": [[0, 48_000]],
                "segments": [{"text": "あ", "range": [0, 48_000]}]
            }))
            .expect("serialize full_asr"),
        )
        .expect("write full_asr");
        let complete = run(&[
            "--build-report".into(),
            report_path.display().to_string(),
            "--pack".into(),
            pack_dir.display().to_string(),
            "--findings".into(),
            attestation_path.display().to_string(),
            "--post-mix-asr".into(),
            full_asr.display().to_string(),
        ])
        .expect("reconcile full");
        assert_eq!(complete["complete"], serde_json::json!(true));
        assert_eq!(
            complete["post_mix_asr"]["state"],
            serde_json::json!("measured")
        );
        assert_eq!(
            complete["post_mix_asr"]["uncovered_ranges"],
            serde_json::json!([])
        );

        let inside_build = build_dir.join("reconcile.json");
        let err = run(&[
            "--build-report".into(),
            report_path.display().to_string(),
            "--pack".into(),
            pack_dir.display().to_string(),
            "--findings".into(),
            attestation_path.display().to_string(),
            "--out".into(),
            inside_build.display().to_string(),
        ])
        .expect_err("expected sealed build collision rejection");
        assert!(err.to_string().contains("must not be inside"), "{err}");
        assert!(!inside_build.exists());
        assert!(HELP.contains("--mix-report FILE"));
    }
}
