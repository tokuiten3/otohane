use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

use otohane_io::audio::with_verified_audio;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    attest::{MixAttestation, MixSectionStatus, MIX_ATTESTATION_SCHEMA},
    enum_value,
    evidence::{MixIdentity, ReviewSubject},
    merge_ranges,
    pack::{load_sealed_mix, MixPack, SealedMix, MIX_PACK_SCHEMA},
    publish_json_exclusive, read_verified_timeline, receipt, reject_input_output_collision,
    se_reconcile::{self, ReviewFindingId, SeEvidence, SeFindingReconciliation},
    Frames,
};
use crate::{
    commands::util::{sha256_hex, ArgCursor},
    pass::{build_report, invalid, read},
};

pub(crate) const RECONCILE_SCHEMA: &str = "otohane.reconcile.v1";

pub(crate) const HELP: &str = "\
otohane reconcile --build-report FILE --findings FILE [--findings FILE ...] [--pack DIR] [--part-offset N=SEC ...] [--out FILE] [--json]

reconcile は聴取指摘 JSON（mix-attestation / findings JSON / テキスト形式）を build-report.json・
se-placements.json・timeline.json と自動突合し、機械検査重複・SE 実測照合・タイムライン位置・
複数ラン合意トリアージを返します。外部送信は行いません。
合意（subjective_consensus・runs・matching_runs・independent_models）に数えるのは、受領記録を再検証できた
log_verified / owner_confirmed の mix-attestation だけです。attested・一般の findings JSON・テキストは
reference_inputs として位置照合だけに使います。同じログ・同じセッション・空白だけが違う同一回答は 1 ランです。
テキスト形式の partN はセクション内の時刻です。part2 以降は --pack の N 番目のセクション、または
--part-offset N=秒 で開始位置を与えない限り unmapped_section になります。解釈できない行があれば失敗します。
complete は、対象（--pack の全セクション、省略時は完成音全体）を独立証明済みの聴取が覆い、unknown のセクション・
unmapped_section・out_of_range の指摘が一つもなく、SE 証拠を読めたとき（se_reconciliation_error なし）だけ true です。
complete が false なら終了コード 2 を返します。--out は新しいパスか、同じ内容のファイルがあるパスを指定します。";

const CONSENSUS_TOLERANCE_SEC: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Category {
    Cut,
    Gap,
    Click,
    Retake,
    Noise,
    Se,
    Level,
    Missing,
    Other,
}

impl Category {
    fn preference(self) -> bool {
        matches!(self, Self::Gap | Self::Level)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Severity {
    High,
    Mid,
    Low,
}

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
    program_range: [i64; 2],
    source_range: [i64; 2],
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
    se_reconciliation_error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
struct IncompleteSection {
    run: usize,
    section_id: String,
}

struct Independence {
    evidence: BTreeSet<String>,
    models: BTreeSet<String>,
    covered: Vec<Frames>,
    sections: BTreeMap<String, [u64; 2]>,
}

#[derive(Default)]
struct ParsedFile {
    pack_sha256: Option<String>,
    independent: Option<Independence>,
    unknown_sections: Vec<String>,
    findings: Vec<ParsedFinding>,
}

impl ParsedFile {
    fn claims(&self) -> io::Result<String> {
        let mut findings: Vec<_> = self
            .findings
            .iter()
            .map(|finding| {
                let tenths = |time: Option<f64>| time.map(|time| (time * 10.0).round() as i64);
                let detail: Vec<_> = finding.detail.split_whitespace().collect();
                (
                    &finding.section_id,
                    tenths(finding.program_seconds),
                    tenths(finding.section_seconds),
                    finding.category,
                    finding.severity,
                    detail.concat(),
                )
            })
            .collect();
        findings.sort();
        let bytes = serde_json::to_vec(&(findings, &self.unknown_sections)).map_err(invalid)?;
        Ok(sha256_hex(bytes))
    }

    fn keys(&self, claims: &str) -> BTreeSet<String> {
        let kind = if self.independent.is_some() {
            "answer"
        } else {
            "reference"
        };
        let mut keys: BTreeSet<_> = (!self.findings.is_empty())
            .then(|| format!("{kind}:{claims}"))
            .into_iter()
            .collect();
        keys.extend(self.independent.iter().flat_map(|i| &i.evidence).cloned());
        keys
    }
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

struct ParsedFinding {
    source_id: String,
    model: Option<String>,
    section_id: Option<String>,
    program_seconds: Option<f64>,
    section_seconds: Option<f64>,
    category: Category,
    severity: Severity,
    detail: String,
}

fn parse_time_deciseconds(text: &str) -> Option<u64> {
    let (minutes, second_fraction) = text.split_once(':')?;
    let (seconds, fraction) = second_fraction.split_once('.')?;
    if seconds.len() != 2
        || fraction.len() != 1
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
    {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    let minutes: u64 = minutes.parse().ok()?;
    minutes
        .checked_mul(600)?
        .checked_add(seconds * 10 + fraction.parse::<u64>().ok()?)
}

fn required<'a>(item: &'a Value, key: &str) -> io::Result<&'a str> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(format!("finding missing {key}")))
}

fn labels(category: &str, severity: &str) -> io::Result<(Category, Severity)> {
    Ok((
        enum_value(category)
            .ok_or_else(|| invalid(format!("unknown finding category {category}")))?,
        enum_value(severity)
            .ok_or_else(|| invalid(format!("unknown finding severity {severity}")))?,
    ))
}

fn parse_attestation(
    doc: Value,
    source_id: &str,
    path: &Path,
    build: &Build<'_>,
) -> io::Result<ParsedFile> {
    let att: MixAttestation = serde_json::from_value(doc).map_err(invalid)?;
    if att.build_id != build.mix.build_id
        || att.mix_sha256 != build.mix.mix_sha.to_hex()
        || build
            .pack_sha256
            .as_ref()
            .is_some_and(|sha| *sha != att.pack_sha256)
    {
        return Err(invalid(format!(
            "mix attestation {} belongs to another build or pack",
            path.display()
        )));
    }
    let mut file = ParsedFile {
        pack_sha256: Some(att.pack_sha256.clone()),
        ..ParsedFile::default()
    };
    if att.authority.is_independent() {
        let proof = receipt::verify_mix(&receipt::root_for(path), &att, &build.mix.path)?;
        let heard = att
            .sections
            .iter()
            .filter(|section| section.status != MixSectionStatus::Unknown);
        let sections = proof
            .sections
            .iter()
            .filter_map(|(id, &(start, end))| {
                (start >= 0 && start < end).then_some((id.clone(), [start as u64, end as u64]))
            })
            .collect();
        file.independent = Some(Independence {
            covered: heard
                .filter_map(|section| proof.sections.get(&section.section_id).copied())
                .collect(),
            evidence: proof.listeners,
            models: proof.models,
            sections,
        });
    }
    for section in &att.sections {
        match section.status {
            MixSectionStatus::Unknown => file.unknown_sections.push(section.section_id.clone()),
            MixSectionStatus::Pass if !section.findings.is_empty() => {
                return Err(invalid(format!(
                    "section {} is pass but has findings",
                    section.section_id
                )));
            }
            _ => {}
        }
    }
    let model = (!att.models.is_empty()).then(|| att.models.join("+"));
    for f in att.findings {
        let (category, severity) = labels(&f.category, &f.severity)?;
        file.findings.push(ParsedFinding {
            source_id: source_id.into(),
            model: model.clone(),
            section_id: Some(f.section_id),
            program_seconds: Some(f.program_time_seconds),
            section_seconds: Some(f.section_time_seconds),
            category,
            severity,
            detail: f.detail,
        });
    }
    Ok(file)
}

fn parse_findings_file(path: &Path, build: &Build<'_>) -> io::Result<ParsedFile> {
    let bytes = read(path)?;
    let source_id = sha256_hex(&bytes);
    let mut file = ParsedFile::default();
    if let Ok(doc) = serde_json::from_slice::<Value>(&bytes) {
        if doc.get("schema").and_then(Value::as_str) == Some(MIX_ATTESTATION_SCHEMA) {
            return parse_attestation(doc, &source_id, path, build);
        }
        let Some(items) = doc.get("findings").and_then(Value::as_array) else {
            return Err(invalid(
                "findings JSON must be otohane.mix-attestation.v1 or contain a findings array",
            ));
        };
        for (key, expected) in [
            ("build_id", Some(build.mix.build_id.clone())),
            ("mix_sha256", Some(build.mix.mix_sha.to_hex())),
            ("pack_sha256", build.pack_sha256.clone()),
        ] {
            let claimed = doc.get(key).and_then(Value::as_str);
            if claimed.is_some() && expected.is_some() && claimed != expected.as_deref() {
                return Err(invalid(format!(
                    "findings {} have another {key}",
                    path.display()
                )));
            }
        }
        let seconds = |item: &Value, key: &str| item.get(key).and_then(Value::as_f64);
        let default_model = doc.get("model").and_then(Value::as_str);
        for item in items {
            let (category, severity) =
                labels(required(item, "category")?, required(item, "severity")?)?;
            let section_id = item
                .get("section_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let local = seconds(item, "section_time_seconds")
                .or_else(|| seconds(item, "time_seconds"))
                .or_else(|| seconds(item, "time_deciseconds").map(|time| time / 10.0));
            let model = item
                .get("model")
                .and_then(Value::as_str)
                .or(default_model)
                .map(str::to_owned);
            file.findings.push(ParsedFinding {
                source_id: source_id.clone(),
                model,
                program_seconds: seconds(item, "program_time_seconds")
                    .or(local.filter(|_| section_id.is_none())),
                section_seconds: local.filter(|_| section_id.is_some()),
                section_id,
                category,
                severity,
                detail: required(item, "detail")?.to_owned(),
            });
        }
        return Ok(file);
    }

    let text = std::str::from_utf8(&bytes).map_err(|_| invalid("findings must be UTF-8"))?;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (part, deciseconds, category, severity, detail) =
            parse_text_line(line).ok_or_else(|| {
                invalid(format!(
                    "findings {} line {} is not `partN | M:SS.d | category | severity | detail`",
                    path.display(),
                    index + 1
                ))
            })?;
        file.findings.push(ParsedFinding {
            source_id: source_id.clone(),
            model: None,
            section_id: Some(format!("part{part}")),
            program_seconds: None,
            section_seconds: Some(deciseconds as f64 / 10.0),
            category,
            severity,
            detail: detail.to_owned(),
        });
    }
    if file.findings.is_empty() {
        return Err(invalid(format!(
            "findings {} has no finding",
            path.display()
        )));
    }
    Ok(file)
}

fn parse_text_line(line: &str) -> Option<(usize, u64, Category, Severity, &str)> {
    let mut fields = line.splitn(5, '|').map(str::trim);
    Some((
        fields.next()?.strip_prefix("part")?.parse().ok()?,
        parse_time_deciseconds(fields.next()?)?,
        enum_value(fields.next()?)?,
        enum_value(fields.next()?)?,
        fields.next().filter(|detail| !detail.is_empty())?,
    ))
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
) -> io::Result<BTreeMap<String, [u64; 2]>> {
    let mut ranges = BTreeMap::new();
    if let Some(pack) = pack {
        for (index, section) in pack.sections.iter().enumerate() {
            let [start, end] = section.program_range;
            if start < 0 || start >= end || end as u64 > frames {
                return Err(invalid("pack section is outside the build mix"));
            }
            let range = [start as u64, end as u64];
            ranges.insert(section.section_id.clone(), range);
            ranges.insert(format!("part{}", index + 1), range);
        }
    } else {
        ranges.insert("part1".into(), [0, frames]);
    }
    for (part, seconds) in offsets {
        let start = (seconds * rate).round() as u64;
        if start >= frames {
            return Err(invalid("--part-offset is outside the build mix"));
        }
        ranges.insert(format!("part{part}"), [start, frames]);
    }
    Ok(ranges)
}

fn locate(
    item: &ParsedFinding,
    ranges: &BTreeMap<String, [u64; 2]>,
    rate: f64,
    frames: u64,
) -> (f64, Option<u64>, MappingStatus) {
    let section = match item.section_id.as_deref() {
        Some(id) => match ranges.get(id) {
            Some(range) => Some(*range),
            None => {
                let time = item
                    .program_seconds
                    .or(item.section_seconds)
                    .unwrap_or_default();
                return (time, None, MappingStatus::UnmappedSection);
            }
        },
        None => None,
    };
    let [start, end] = section.unwrap_or([0, frames]);
    let local_frame = match (item.section_seconds, section) {
        (Some(seconds), Some([sec_start, sec_end])) => {
            if !seconds.is_finite() || seconds < 0.0 {
                return (
                    item.program_seconds
                        .unwrap_or(sec_start as f64 / rate + seconds),
                    None,
                    MappingStatus::OutOfRange,
                );
            }
            let abs_sec = sec_start as f64 / rate + seconds;
            let lf = (abs_sec * rate).round();
            if lf < sec_start as f64 || lf >= sec_end as f64 {
                return (
                    item.program_seconds.unwrap_or(abs_sec),
                    None,
                    MappingStatus::OutOfRange,
                );
            }
            Some((abs_sec, lf))
        }
        (Some(seconds), None) => {
            return (
                item.program_seconds.unwrap_or(seconds),
                None,
                MappingStatus::UnmappedSection,
            );
        }
        (None, _) => None,
    };
    let time = match (item.program_seconds, local_frame) {
        (Some(seconds), Some((_, lf))) => {
            if !seconds.is_finite() {
                return (seconds, None, MappingStatus::OutOfRange);
            }
            let pf = (seconds * rate).round();
            if (pf - lf).abs() > (rate * 0.05).max(1.0) {
                return (seconds, None, MappingStatus::OutOfRange);
            }
            seconds
        }
        (Some(seconds), None) => seconds,
        (None, Some((abs_sec, _))) => abs_sec,
        (None, None) => return (0.0, None, MappingStatus::UnmappedSection),
    };
    let frame = (time * rate).round();
    if time.is_finite() && frame >= start as f64 && frame < end as f64 {
        (time, Some(frame as u64), MappingStatus::Mapped)
    } else {
        (time, None, MappingStatus::OutOfRange)
    }
}

fn tally_votes(resolved: &[Located]) -> Vec<(usize, usize)> {
    resolved
        .iter()
        .map(|found| {
            if found.vote.is_none() {
                return (0, 0);
            }
            let agreeing: Vec<_> = resolved
                .iter()
                .filter(|other| std::ptr::eq(*other, found) || found.agrees_with(other))
                .filter_map(|other| other.vote.as_ref())
                .collect();
            let runs: BTreeSet<_> = agreeing.iter().map(|vote| vote.run).collect();
            let models: BTreeSet<_> = agreeing.iter().flat_map(|vote| &vote.models).collect();
            (runs.len(), models.len())
        })
        .collect()
}

#[derive(Clone)]
struct Vote {
    run: usize,
    models: BTreeSet<String>,
}

struct Located {
    run: usize,
    vote: Option<Vote>,
    item: ParsedFinding,
    seconds: f64,
    frame: Option<u64>,
    status: MappingStatus,
}

impl Located {
    fn agrees_with(&self, other: &Self) -> bool {
        self.frame.is_some()
            && other.frame.is_some()
            && self.item.category == other.item.category
            && (self.seconds - other.seconds).abs() <= CONSENSUS_TOLERANCE_SEC
    }
}

fn subtract(target: Vec<Frames>, covered: Vec<Frames>) -> Vec<Frames> {
    let covered = merge_ranges(covered);
    let mut missing = Vec::new();
    for (mut start, end) in merge_ranges(target) {
        for &(from, to) in &covered {
            if to <= start || from >= end {
                continue;
            }
            if from > start {
                missing.push((start, from));
            }
            start = to;
        }
        if start < end {
            missing.push((start, end));
        }
    }
    missing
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
            && check.state == "measured"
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

struct TimelineVoiceSpan {
    speaker: Option<String>,
    segment_id: Option<String>,
    utterance_id: Option<String>,
    program: [i64; 2],
    source: [i64; 2],
}

fn load_timeline_voice_spans(
    dir: &Path,
    expected_sha256: &str,
) -> io::Result<Vec<TimelineVoiceSpan>> {
    let Some(doc) = read_verified_timeline(dir, expected_sha256)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    if let Some(items) = doc["items"].as_array() {
        for item in items {
            if item["kind"] == "voice" {
                if let (Some(p0), Some(p1), Some(s0), Some(s1)) = (
                    item["program"][0].as_i64(),
                    item["program"][1].as_i64(),
                    item["source"][0].as_i64(),
                    item["source"][1].as_i64(),
                ) {
                    out.push(TimelineVoiceSpan {
                        speaker: None,
                        segment_id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                        utterance_id: None,
                        program: [p0, p1],
                        source: [s0, s1],
                    });
                }
            }
        }
    } else if let Some(lanes) = doc["lanes"].as_object() {
        for (speaker, lane) in lanes {
            if let Some(clips) = lane["clips"].as_array() {
                for clip in clips {
                    if let (Some(p0), Some(p1), Some(s0), Some(s1)) = (
                        clip["program"][0].as_i64(),
                        clip["program"][1].as_i64(),
                        clip["source"][0].as_i64(),
                        clip["source"][1].as_i64(),
                    ) {
                        out.push(TimelineVoiceSpan {
                            speaker: Some(speaker.clone()),
                            segment_id: clip
                                .get("segment")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            utterance_id: clip
                                .get("utterance_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            program: [p0, p1],
                            source: [s0, s1],
                        });
                    }
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let mut build_report_path: Option<PathBuf> = None;
    let mut findings_paths: Vec<PathBuf> = Vec::new();
    let mut pack_dir: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut part_offsets: BTreeMap<usize, f64> = BTreeMap::new();

    while let Some(flag) = cursor.next() {
        match flag {
            "--json" => continue,
            "--build-report" | "--mix-report" => {
                if build_report_path.is_some() {
                    return Err(invalid("duplicate --build-report"));
                }
                build_report_path =
                    Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--findings" => {
                findings_paths.push(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--pack" => {
                if pack_dir.is_some() {
                    return Err(invalid("duplicate --pack"));
                }
                pack_dir = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--out" => {
                if out_path.is_some() {
                    return Err(invalid("duplicate --out"));
                }
                out_path = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--part-offset" => {
                let (part, seconds) = cursor
                    .value()
                    .and_then(|raw| raw.split_once('='))
                    .and_then(|(part, raw)| {
                        Some((part.parse::<usize>().ok()?, raw.parse::<f64>().ok()?))
                    })
                    .filter(|(part, seconds)| *part > 0 && seconds.is_finite() && *seconds >= 0.0)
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

    let mix = load_sealed_mix(&build_report_path)?;
    if let Some(out) = out_path.as_deref() {
        let mut inputs: Vec<(&str, &Path)> = vec![
            ("--build-report", build_report_path.as_path()),
            ("mix audio", mix.path.as_path()),
        ];
        for path in &findings_paths {
            inputs.push(("--findings", path.as_path()));
        }
        if let Some(dir) = pack_dir.as_deref() {
            inputs.push(("--pack", dir));
        }
        reject_input_output_collision(out, &inputs)?;
    }
    let mix_identity = with_verified_audio(&mix.path, mix.mix_sha, |reader| {
        let info = reader.info();
        Ok(MixIdentity::new(
            mix.mix_sha,
            info.sample_rate,
            info.channels,
            info.frames,
        ))
    })?;
    let subject = ReviewSubject::whole_mix(mix_identity.clone());
    let report_seal = sha256_hex(read(&build_report_path)?);
    let (se_evidence, se_reconciliation_error) =
        match SeEvidence::load(&mix.dir, &mix.receipt, &report_seal, &subject) {
            Ok(se) => (Some(se), None),
            Err(error) => (None, Some(error.to_string())),
        };
    let voice_spans = load_timeline_voice_spans(&mix.dir, &mix.timeline_sha256)?;
    let mech_ranges = mechanical_ranges(&mix.receipt);

    let pack = pack_dir
        .as_deref()
        .map(|dir| {
            let raw = read(&dir.join("pack.json"))?;
            let pack: MixPack = serde_json::from_slice(&raw).map_err(invalid)?;
            if pack.schema != MIX_PACK_SCHEMA
                || pack.mix_sha256 != mix_identity.mix_sha256
                || pack.build_id != mix.build_id
                || (pack.sample_rate, pack.channels, pack.program_frames)
                    != (
                        mix_identity.sample_rate,
                        mix_identity.channels,
                        mix_identity.frames as i64,
                    )
            {
                return Err(invalid("pack does not match the sealed build mix"));
            }
            Ok((sha256_hex(&raw), pack))
        })
        .transpose()?;
    let rate = mix_identity.sample_rate;
    let rate_f = f64::from(rate);
    let ranges = section_ranges(
        pack.as_ref().map(|(_, pack)| pack),
        &part_offsets,
        rate_f,
        mix_identity.frames,
    )?;
    let build = Build {
        mix: &mix,
        pack_sha256: pack.as_ref().map(|(sha, _)| sha.clone()),
    };

    let files = findings_paths
        .iter()
        .map(|path| parse_findings_file(path, &build))
        .collect::<io::Result<Vec<_>>>()?;
    let mut verified_pack_sections: BTreeMap<String, BTreeMap<String, [u64; 2]>> = BTreeMap::new();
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
        let vote = file.independent.as_ref().map(|proof| Vote {
            run,
            models: proof.models.clone(),
        });
        let file_ranges = file
            .pack_sha256
            .as_ref()
            .and_then(|sha| verified_pack_sections.get(sha));
        let effective_ranges;
        let active_ranges = match file_ranges {
            Some(extra) => {
                let mut merged = ranges.clone();
                for (k, &v) in extra {
                    merged.entry(k.clone()).or_insert(v);
                }
                effective_ranges = merged;
                &effective_ranges
            }
            None => &ranges,
        };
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
                let (seconds, frame, status) =
                    locate(&item, active_ranges, rate_f, mix_identity.frames);
                Located {
                    run,
                    vote: vote.clone(),
                    item,
                    seconds,
                    frame,
                    status,
                }
            })
            .collect();
        unmapped_findings += located
            .iter()
            .filter(|f| f.status == MappingStatus::UnmappedSection)
            .count();
        out_of_range_findings += located
            .iter()
            .filter(|f| f.status == MappingStatus::OutOfRange)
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
    let target = match &pack {
        Some((_, pack)) => pack
            .sections
            .iter()
            .map(|section| (section.program_range[0], section.program_range[1]))
            .collect(),
        None => vec![(0, mix_identity.frames as i64)],
    };
    let uncovered_ranges = subtract(target, covered);
    let complete = !independent_runs.is_empty()
        && uncovered_ranges.is_empty()
        && incomplete_sections.is_empty()
        && unmapped_findings == 0
        && out_of_range_findings == 0
        && se_reconciliation_error.is_none();

    let mut findings = Vec::with_capacity(resolved.len());
    for (ordinal, (found, (matching_runs, matching_models))) in
        resolved.into_iter().zip(votes).enumerate()
    {
        let Located {
            run,
            vote,
            item,
            seconds: prog_sec,
            frame,
            status: mapping_status,
        } = found;
        let ds = (prog_sec * 10.0).round() as u64;
        let mechanical_overlap = frame.is_some()
            && mech_ranges
                .iter()
                .any(|&(start, end)| (start..=end).contains(&ds));
        let bucket =
            if !item.category.preference() || item.severity == Severity::High || mechanical_overlap
            {
                TriageBucket::MechanicalCheckRequired
            } else if vote.is_some() && matching_runs >= 2 {
                TriageBucket::SubjectiveConsensus
            } else {
                TriageBucket::AwaitingConsensus
            };

        let finding_id = ReviewFindingId::new(&item.source_id, ordinal as u32);
        let timeline_hits: Vec<TimelineHit> = frame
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
            .unwrap_or_default();

        let se_reconciliation = if matches!(item.category, Category::Se | Category::Missing) {
            se_evidence
                .as_ref()
                .map(|se| se_reconcile::reconcile(finding_id.clone(), frame, rate, se))
        } else {
            None
        };

        findings.push(ReconciledFinding {
            finding_id,
            run,
            independent: vote.is_some(),
            model: item.model,
            section_id: item.section_id,
            program_time_seconds: prog_sec,
            program_frame: frame,
            mapping_status,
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
        mix_sha256: mix_identity.mix_sha256,
        timeline_sha256: mix.timeline_sha256,
        runs: independent_runs.len(),
        reference_inputs: reference_runs.len(),
        independent_models: distinct_models.len(),
        complete,
        incomplete_sections,
        uncovered_ranges,
        unmapped_findings,
        out_of_range_findings,
        findings,
        se_reconciliation_error,
    };
    if let Some(path) = &out_path {
        publish_json_exclusive(path, &report)?;
    }
    serde_json::to_value(&report).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(section: &str, seconds: f64) -> ParsedFinding {
        ParsedFinding {
            source_id: String::new(),
            model: None,
            section_id: Some(section.into()),
            program_seconds: None,
            section_seconds: Some(seconds),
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
    fn uncovered_ranges_are_what_no_review_heard() {
        let target = vec![(0, 10), (20, 30)];
        assert_eq!(subtract(target.clone(), vec![]), target);
        assert_eq!(subtract(target.clone(), vec![(0, 12), (15, 30)]), []);
        assert_eq!(
            subtract(target, vec![(2, 4), (3, 6), (25, 40)]),
            [(0, 2), (6, 10), (20, 25)]
        );
    }

    #[test]
    fn later_parts_need_an_offset_and_sections_are_half_open() {
        let bare = section_ranges(None, &BTreeMap::new(), 10.0, 1000).unwrap();
        assert_eq!(
            locate(&finding("part1", 1.5), &bare, 10.0, 1000),
            (1.5, Some(15), MappingStatus::Mapped)
        );
        assert_eq!(
            locate(&finding("part2", 1.5), &bare, 10.0, 1000).2,
            MappingStatus::UnmappedSection
        );
        let offset = section_ranges(None, &BTreeMap::from([(2, 60.0)]), 10.0, 1000).unwrap();
        assert_eq!(
            locate(&finding("part2", 1.5), &offset, 10.0, 1000),
            (61.5, Some(615), MappingStatus::Mapped)
        );
        let sections = BTreeMap::from([("s".to_owned(), [100, 200])]);
        for (seconds, status) in [
            (0.0, MappingStatus::Mapped),
            (9.9, MappingStatus::Mapped),
            (10.0, MappingStatus::OutOfRange),
            (-0.1, MappingStatus::OutOfRange),
        ] {
            assert_eq!(
                locate(&finding("s", seconds), &sections, 10.0, 1000).2,
                status
            );
        }
        let mut unknown_section = finding("missing", 1.0);
        unknown_section.program_seconds = Some(5.0);
        assert_eq!(
            locate(&unknown_section, &sections, 10.0, 1000).2,
            MappingStatus::UnmappedSection
        );
        let mut mismatched_local = finding("s", 12.0);
        mismatched_local.program_seconds = Some(15.0);
        assert_eq!(
            locate(&mismatched_local, &sections, 10.0, 1000).2,
            MappingStatus::OutOfRange
        );
        let mut inconsistent_pair = finding("s", 2.0);
        inconsistent_pair.program_seconds = Some(18.0);
        assert_eq!(
            locate(&inconsistent_pair, &sections, 10.0, 1000).2,
            MappingStatus::OutOfRange
        );
        let mut consistent_pair = finding("s", 2.0);
        consistent_pair.program_seconds = Some(12.0);
        assert_eq!(
            locate(&consistent_pair, &sections, 10.0, 1000),
            (12.0, Some(120), MappingStatus::Mapped)
        );
    }

    #[test]
    fn reference_finding_cannot_bridge_disjoint_independent_findings_into_consensus() {
        let mk = |run: usize, seconds: f64, independent: bool| Located {
            run,
            vote: independent.then(|| Vote {
                run,
                models: BTreeSet::from([format!("m{run}")]),
            }),
            item: ParsedFinding {
                source_id: String::new(),
                model: None,
                section_id: Some("s".into()),
                program_seconds: Some(seconds),
                section_seconds: Some(seconds),
                category: Category::Gap,
                severity: Severity::Low,
                detail: "間が長い".into(),
            },
            seconds,
            frame: Some((seconds * 10.0) as u64),
            status: MappingStatus::Mapped,
        };
        let resolved = vec![mk(1, 10.0, true), mk(2, 11.8, true), mk(3, 10.9, false)];
        assert_eq!(tally_votes(&resolved), vec![(1, 1), (1, 1), (0, 0)]);
    }
}
