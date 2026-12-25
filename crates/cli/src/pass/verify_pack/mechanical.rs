use crate::commands::util::{ensure, InvalidResultExt};
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

use otohane_io::{
    analysis::SourceAsrSegment,
    audio::AudioReader,
    observations::pause_quiet_source,
    script::{LineKind, Script},
    work::Work,
};
use otohane_perception::dialogue::kana::{kana_axes, KanaAxes};
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId},
    decisions::{Id, MarkerBinding, SourceBinding, SpanAction},
    edit_v3::{
        check_ledger, CheckEvidence, DropProof, EditLedgerV3, NonLexicalDrop, SegmentKindV3,
    },
    interval::{DisjointSpans, SourceRange},
    snapshot::{AudioIdentity, AudioRole, ContentHash},
    time::Source,
};
use otohane_render::cutcheck::{
    script_review,
    script_review::short_duplicate::{self, Confidence, ShortDuplicate},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    commands::map::{
        audio::Envelope, bind_clip_ranges, chapter_clip_ranges, collect_loud_splice_evidence,
        ClipFrameRanges,
    },
    pass::{
        dialogue_gaps::merge_source_spans,
        edit::{ledger_spans, script_lines_for_check, AdjacentNonLexicalLine},
        finding::FindingFormat,
        publication::resolved_edits,
    },
    workflow::Status,
};

use super::{digest, invalid, read, BuildReceipt, Inputs, ProbeBuild, Timeline};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MechanicalChecks {
    pub blocking: bool,
    #[serde(default)]
    build_status: Option<Status>,
    #[serde(deserialize_with = "asr_check_or_missing")]
    post_mix_asr: AsrCheck,
    script_duplicate: DuplicateCheck,
    edit_findings: Vec<Value>,
    performance_attributions: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    omitted_lines: Vec<otohane_plan::edit_v3::OmittedLineV3>,
    warnings: Vec<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DuplicateCheck {
    state: String,
    findings: Vec<Value>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AsrCheck {
    #[serde(default)]
    state: AsrState,
    sha256: Option<String>,
    segment_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    uncovered_ranges: Vec<[i64; 2]>,
    findings: Vec<CueWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    short_repeats: Option<Vec<ShortDuplicate>>,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum AsrState {
    Missing,
    PartialCoverage,
    #[default]
    Measured,
}

impl AsrCheck {
    fn missing() -> Self {
        Self {
            state: AsrState::Missing,
            sha256: None,
            segment_count: 0,
            uncovered_ranges: Vec::new(),
            findings: Vec::new(),
            short_repeats: None,
        }
    }
}

fn asr_check_or_missing<'de, D: serde::Deserializer<'de>>(input: D) -> Result<AsrCheck, D::Error> {
    Option::deserialize(input).map(|check| check.unwrap_or_else(AsrCheck::missing))
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct CueWord {
    kind: String,
    phrase: String,
    text: String,
    program_start_frames: i64,
    program_end_frames: i64,
    source_context: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transcript {
    schema: String,
    #[serde(alias = "edit_sha256")]
    mix_sha256: String,
    build_id: Option<String>,
    timeline_sha256: Option<String>,
    sample_rate: Option<u32>,
    coverage: Option<Vec<[i64; 2]>>,
    unplaced_ranges: Option<Vec<[i64; 2]>>,
    segments: Vec<Segment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    text: String,
    range: Option<[i64; 2]>,
    #[serde(alias = "start")]
    program_start_frames: Option<i64>,
    #[serde(alias = "end")]
    program_end_frames: Option<i64>,
    #[serde(alias = "start_ms")]
    program_start_ms: Option<f64>,
    #[serde(alias = "end_ms")]
    program_end_ms: Option<f64>,
    // Retain recorded-ASR input compatibility across both position states.
    #[serde(rename = "position_verified")]
    _position_verified: Option<bool>,
}

impl Segment {
    fn frames(&self, rate: u32, length: i64) -> io::Result<[i64; 2]> {
        let range = match (
            self.range,
            (self.program_start_frames, self.program_end_frames),
            (self.program_start_ms, self.program_end_ms),
        ) {
            (Some(range), (None, None), (None, None)) => range,
            (None, (Some(start), Some(end)), (None, None)) => [start, end],
            (None, (None, None), (Some(start), Some(end))) => {
                let scale = f64::from(rate) / 1000.0;
                if !(0.0 <= start && start < end && end.is_finite() && end * scale <= length as f64)
                {
                    return Err(invalid("完成音 ASR のミリ秒範囲が mix.wav の範囲外です"));
                }
                [(start * scale).floor() as i64, (end * scale).ceil() as i64]
            }
            _ => return Err(invalid("完成音 ASR の発話ごとに 1 種類の範囲が必要です")),
        };
        check_range(range, length)?;
        Ok(range)
    }
}

fn check_range([start, end]: [i64; 2], length: i64) -> io::Result<()> {
    if 0 <= start && start < end && end <= length {
        Ok(())
    } else {
        Err(invalid("完成音 ASR のフレーム範囲が mix.wav の範囲外です"))
    }
}

fn uncovered_ranges(mut coverage: Vec<[i64; 2]>, length: i64) -> Vec<[i64; 2]> {
    coverage.sort_unstable();
    let mut gaps = Vec::new();
    let mut covered_until = 0;
    for [start, end] in coverage {
        if start > covered_until {
            gaps.push([covered_until, start]);
        }
        covered_until = covered_until.max(end);
    }
    if covered_until < length {
        gaps.push([covered_until, length]);
    }
    gaps
}

fn cue_clauses(text: &str) -> impl Iterator<Item = &str> {
    text.split(['、', '。', '.', ',', '!', '?', '！', '？', '…', '\n'])
}

fn cue_axes(text: &str) -> KanaAxes {
    // Keep the full vowels of spoken take numbers on the pronunciation axis.
    let text = text
        .replace("ツー", "つう")
        .replace("つー", "つう")
        .replace("ﾂｰ", "つう")
        .replace("スリー", "すりい")
        .replace("すりー", "すりい")
        .replace("ｽﾘｰ", "すりい");
    kana_axes(&text)
}

fn cue_key(text: &str) -> String {
    let axes = cue_axes(text);
    normalize_cue_reading(&axes.pronunciation)
}

fn normalize_cue_reading(reading: &str) -> String {
    reading
        .replace("もう一回", "もういつかい")
        .replace("もう1回", "もういつかい")
        .replace("もう一度", "もういちと")
        .replace("もう1度", "もういちと")
        .replace("ていく二", "ていく2")
        .replace("ていくつう", "ていく2")
        .replace("ていく三", "ていく3")
        .replace("ていくすりい", "ていく3")
}

const TAKE_PHRASES: [&str; 10] = [
    "テイク0",
    "テイク1",
    "テイク2",
    "テイク3",
    "テイク4",
    "テイク5",
    "テイク6",
    "テイク7",
    "テイク8",
    "テイク9",
];

fn take_phrase(number: &str) -> Option<&'static str> {
    let digit = number.chars().next()?;
    if !digit.is_ascii_digit()
        || number.strip_prefix(digit)?.starts_with(|next: char| {
            next.is_ascii_digit() || "〇零一二三四五六七八九十百千万億兆".contains(next)
        })
    {
        return None;
    }
    Some(TAKE_PHRASES[digit.to_digit(10)? as usize])
}

fn exact_strong_cue(reading: &str) -> Option<&'static str> {
    if matches!(reading, "りていく" | "りてく" | "ありてく" | "ありていく") {
        return Some("リテイク");
    }
    let number = reading
        .strip_prefix("ていく")
        .filter(|number| number.len() == 1)?;
    take_phrase(number)
}

fn embedded_strong_cues(surface: &str, matched: &mut BTreeSet<&str>) {
    // Use the written loanword to distinguish embedded cues from verbs such as 降りていく.
    if surface.contains("リテイク") {
        matched.insert("リテイク");
    }
    for (start, _) in surface.match_indices("テイク") {
        let Some(suffix) = surface.get(start..) else {
            continue;
        };
        let reading = normalize_cue_reading(&kana_axes(suffix).pronunciation);
        matched.extend(reading.strip_prefix("ていく").and_then(take_phrase));
    }
}

fn scan_cues(
    path: &Path,
    build: &ProbeBuild,
    timeline: &Timeline,
    script: &Script,
    project_config: &ProjectConfig,
) -> io::Result<AsrCheck> {
    scan_program_cues(
        path,
        build,
        timeline.program_geometry(),
        Some(timeline),
        None,
        script,
        project_config,
    )
}

fn scan_program_cues(
    path: &Path,
    build: &ProbeBuild,
    geometry: (u32, i64),
    single: Option<&Timeline>,
    voices: Option<&otohane_io::timeline_v3::Timeline>,
    script: &Script,
    project_config: &ProjectConfig,
) -> io::Result<AsrCheck> {
    let bytes = read(path)?;
    let transcript: Transcript = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    let (rate, length) = geometry;
    if !matches!(
        transcript.schema.as_str(),
        "otohane.verify.post-mix-asr.v1" | "otohane.v2-recorded-asr.v1"
    ) || ContentHash::parse_hex(&transcript.mix_sha256).map_err(invalid)? != build.mix_sha256
        || transcript
            .build_id
            .is_some_and(|id| id != build.id.to_hex())
        || transcript
            .timeline_sha256
            .is_some_and(|sha| sha != build.timeline_sha256.to_hex())
        || transcript
            .sample_rate
            .is_some_and(|sample_rate| rate != sample_rate)
    {
        return Err(invalid(
            "完成音 ASR が指定の build / mix.wav に束縛されていません",
        ));
    }
    for &range in transcript
        .coverage
        .iter()
        .chain(&transcript.unplaced_ranges)
        .flatten()
    {
        check_range(range, length)?;
    }
    let uncovered_ranges = uncovered_ranges(transcript.coverage.unwrap_or_default(), length);
    let mut segments = Vec::with_capacity(transcript.segments.len());
    for segment in &transcript.segments {
        let [start, end] = segment.frames(rate, length)?;
        segments.push((start, end, segment.text.as_str()));
    }
    let blind: Vec<[i64; 2]> = uncovered_ranges
        .iter()
        .chain(transcript.unplaced_ranges.iter().flatten())
        .copied()
        .collect();
    let short_repeats = single
        .map(|timeline| short_repeats(timeline.retained_ranges(), script, rate, &segments, &blind));
    let vocabulary = otohane_foundation::config::vocabulary_for(project_config).map_err(invalid)?;
    let japanese_defaults = vocabulary.retake_markers
        == otohane_foundation::config::base_vocabulary_for(project_config)
            .map_err(invalid)?
            .retake_markers;
    let extra = ["もう一度", "カット", "頭から", "次いきます", "次行きます"];
    let mut phrases = BTreeMap::new();
    for phrase in vocabulary
        .retake_markers
        .iter()
        .map(String::as_str)
        .chain(extra.into_iter().filter(|_| japanese_defaults))
    {
        let key = cue_key(phrase);
        phrases.entry(key).or_insert(phrase);
    }
    let lookup = |key: &str| {
        phrases
            .get(key)
            .copied()
            .or_else(|| japanese_defaults.then(|| exact_strong_cue(key)).flatten())
    };
    let script_text: BTreeSet<_> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some(text.as_str()),
            _ => None,
        })
        .flat_map(|text| std::iter::once(text).chain(cue_clauses(text)))
        .map(cue_key)
        .collect();
    let suffixes = [
        "でお願いします",
        "からお願いします",
        "お願いします",
        "いきます",
        "行きます",
        "します",
        "です",
    ]
    .map(cue_key);
    let mut findings = Vec::new();
    let source_context = single.map(Timeline::source_context).transpose()?;
    let segment_count = segments.len();
    let has_speech = segments.iter().any(|(_, _, text)| !text.trim().is_empty());
    for &(start, end, text) in &segments {
        if script_text.contains(&cue_key(text)) {
            continue;
        }
        let mut matched = BTreeSet::new();
        for raw in cue_clauses(text) {
            let axes = cue_axes(raw);
            let normalized = normalize_cue_reading(&axes.pronunciation);
            if script_text.contains(&normalized) {
                continue;
            }
            if japanese_defaults {
                embedded_strong_cues(&axes.surface, &mut matched);
            }
            let words = raw.split_whitespace().map(cue_key);
            for clause in std::iter::once(normalized.clone()).chain(words) {
                if script_text.contains(&clause) {
                    continue;
                }
                let phrase = lookup(&clause).or_else(|| {
                    suffixes
                        .iter()
                        .find_map(|suffix| lookup(clause.strip_suffix(suffix.as_str())?))
                });
                // Ordinary uses such as カット した髪 can also contain spaces.
                matched.extend(phrase.filter(|phrase| {
                    clause == normalized || !matches!(*phrase, "カット" | "頭から")
                }));
            }
        }
        let context = match (&source_context, voices) {
            (Some(source), _) => source.project([start, end]),
            (_, Some(t)) => t.project([start, end], None)?,
            _ => return Err(invalid("missing program timeline")),
        };
        findings.extend(matched.into_iter().map(|phrase| CueWord {
            kind: "CueWord".into(),
            phrase: phrase.into(),
            text: text.to_owned(),
            program_start_frames: start,
            program_end_frames: end,
            source_context: context.clone(),
        }));
    }
    Ok(AsrCheck {
        state: if !uncovered_ranges.is_empty() {
            AsrState::PartialCoverage
        } else if !has_speech
            && script
                .lines
                .iter()
                .any(|line| matches!(line.kind, LineKind::Dialogue(_)))
        {
            AsrState::Missing
        } else {
            AsrState::Measured
        },
        sha256: Some(digest(&bytes)?.to_hex()),
        segment_count,
        uncovered_ranges,
        findings,
        short_repeats,
    })
}

pub(in crate::pass) fn short_repeats(
    retained: impl Iterator<Item = ([i64; 2], [i64; 2])>,
    script: &Script,
    rate: u32,
    segments: &[(i64, i64, &str)],
    blind: &[[i64; 2]],
) -> Vec<ShortDuplicate> {
    let lines: Vec<script_review::Line<'_>> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some(script_review::Line {
                id: &line.id,
                text,
                kana: kana_axes(text).pronunciation.chars().collect(),
            }),
            _ => None,
        })
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let clips: Vec<short_duplicate::ClipFrames> = retained
        .map(|(source, program)| short_duplicate::ClipFrames { source, program })
        .collect();
    let readings: Vec<(Vec<char>, [i64; 2])> = segments
        .iter()
        .map(|(start, end, text)| {
            (
                kana_axes(text).pronunciation.chars().collect(),
                [*start, *end],
            )
        })
        .collect();
    let utterances: Vec<short_duplicate::ProgramUtterance<'_>> = readings
        .iter()
        .map(|(kana, program)| short_duplicate::ProgramUtterance {
            kana,
            program: *program,
        })
        .collect();
    short_duplicate::detect_from_program(&lines, &utterances, &clips, blind, rate)
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DuplicateKind {
    #[serde(rename = "script_duplicate")]
    Long,
    #[serde(rename = "script_short_duplicate")]
    Confirmed,
    #[serde(rename = "script_short_duplicate_candidate")]
    Candidate,
}

#[derive(Deserialize, Serialize)]
struct DuplicateFinding {
    id: String,
    kind: DuplicateKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    short_duplicate: Option<ShortDuplicate>,
    #[serde(flatten)]
    fields: serde_json::Map<String, Value>,
}

impl DuplicateFinding {
    fn from_program(repeat: &ShortDuplicate, script: &Script) -> Self {
        let dialogue = repeat.line.as_deref().and_then(|id| {
            let line = script.lines.iter().find(|line| line.id == id)?;
            match &line.kind {
                LineKind::Dialogue(text) => Some(json!({"id": line.id, "text": text})),
                _ => None,
            }
        });
        Self {
            id: repeat.id.clone(),
            kind: Self::short_kind(repeat),
            short_duplicate: Some(repeat.clone()),
            fields: serde_json::Map::from_iter([
                ("source".into(), json!(repeat.source())),
                ("dialogue".into(), dialogue.unwrap_or(Value::Null)),
                ("utterances".into(), json!([])),
                ("resolved_spans".into(), json!([])),
                ("note".into(), json!(repeat.note())),
            ]),
        }
    }

    fn short_kind(detail: &ShortDuplicate) -> DuplicateKind {
        match detail.confidence {
            Confidence::Confirmed => DuplicateKind::Confirmed,
            Confidence::Candidate => DuplicateKind::Candidate,
        }
    }

    fn absorb(&mut self, other: Self) {
        if let Some(other_detail) = other.short_duplicate {
            let mut detail = match self.short_duplicate.take() {
                Some(mut detail) => {
                    detail.absorb(other_detail);
                    detail
                }
                None => other_detail,
            };
            if self.kind == DuplicateKind::Confirmed || other.kind == DuplicateKind::Confirmed {
                detail.confidence = Confidence::Confirmed;
            }
            self.kind = Self::short_kind(&detail);
            self.fields.insert("note".into(), json!(detail.note()));
            self.short_duplicate = Some(detail);
        } else if self.kind == DuplicateKind::Candidate && other.kind == DuplicateKind::Confirmed {
            self.kind = DuplicateKind::Confirmed;
            if let Some(note) = other.fields.get("note") {
                self.fields.insert("note".into(), note.clone());
            }
        }
        if self.fields.get("dialogue").is_none_or(Value::is_null) {
            if let Some(dialogue) = other.fields.get("dialogue") {
                self.fields.insert("dialogue".into(), dialogue.clone());
            }
        }
    }

    fn covers(&self, line: &str, left: [i64; 2], right: [i64; 2]) -> bool {
        if self.kind != DuplicateKind::Long
            || self
                .fields
                .get("dialogue")
                .and_then(|row| row["id"].as_str())
                != Some(line)
        {
            return false;
        }
        let mut has_left = false;
        let mut has_right = false;
        if let Some(utterances) = self.fields.get("utterances").and_then(Value::as_array) {
            for utterance in utterances {
                let Ok(source) = <[i64; 2]>::deserialize(&utterance["source"]) else {
                    continue;
                };
                has_left |= crate::commands::util::overlaps(source, left);
                has_right |= crate::commands::util::overlaps(source, right);
            }
        }
        has_left && has_right
    }
}

struct DuplicateFindings {
    state: String,
    blocking: Vec<DuplicateFinding>,
    candidates: Vec<DuplicateFinding>,
}

impl DuplicateFindings {
    fn from_receipt(report: &BuildReceipt) -> io::Result<Self> {
        let mut rows = Self {
            state: "not_provided".into(),
            blocking: Vec::new(),
            candidates: Vec::new(),
        };
        let Some(script) = report.checks.get(script_review::CHECK_ID) else {
            return Ok(rows);
        };
        if script.check_id != script_review::CHECK_ID
            || script.target != "voice"
            || script.snapshot_sha256 != report.snapshot_sha256
            || script.timeline_sha256 != report.timeline_sha256
            || report
                .checks
                .get("voice.geometry")
                .is_none_or(|voice| voice.pcm_sha256 != script.pcm_sha256)
        {
            return Err(invalid(
                "台本重複検査が build の voice PCM に束縛されていません",
            ));
        }
        rows.state.clone_from(&script.state);
        if script.state == "measured" {
            for item in script
                .value
                .as_ref()
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("build-report の台本検査結果が不正です"))?
            {
                if matches!(
                    item["kind"].as_str(),
                    Some(
                        script_review::KIND_SCRIPT_DUPLICATE
                            | script_review::KIND_SHORT_DUPLICATE
                            | script_review::KIND_SHORT_DUPLICATE_CANDIDATE
                    )
                ) {
                    let row = DuplicateFinding::deserialize(item).or_invalid()?;
                    rows.push(row);
                }
            }
        }
        Ok(rows)
    }

    fn push(&mut self, row: DuplicateFinding) {
        if row.kind == DuplicateKind::Candidate {
            self.candidates.push(row);
        } else {
            self.blocking.push(row);
        }
    }

    fn merge(&mut self, row: DuplicateFinding) {
        let same = |other: &DuplicateFinding| other.id == row.id;
        if let Some(existing) = self.blocking.iter_mut().find(|other| same(other)) {
            existing.absorb(row);
            return;
        }
        if let Some(index) = self.candidates.iter().position(same) {
            self.candidates[index].absorb(row);
            if self.candidates[index].kind == DuplicateKind::Confirmed {
                self.blocking.push(self.candidates.remove(index));
            }
            return;
        }
        if let Some(detail) = &row.short_duplicate {
            if let (Some(line), Some((left, right))) =
                (detail.line.as_deref(), detail.source_sides())
            {
                if self
                    .blocking
                    .iter()
                    .any(|other| other.covers(line, left, right))
                {
                    return;
                }
            }
        }
        self.push(row);
    }

    fn report(self) -> io::Result<(DuplicateCheck, Vec<Value>)> {
        let to_rows = |rows: Vec<_>| -> io::Result<Vec<_>> {
            rows.into_iter()
                .map(|row| serde_json::to_value(row).or_invalid())
                .collect()
        };
        Ok((
            DuplicateCheck {
                state: self.state,
                findings: to_rows(self.blocking)?,
            },
            to_rows(self.candidates)?,
        ))
    }
}

pub(super) fn run(
    input: &Inputs<'_>,
    build: &ProbeBuild,
    report: &BuildReceipt,
    timeline: &Timeline,
    script: &Script,
    project_config: &ProjectConfig,
) -> io::Result<MechanicalChecks> {
    let post_mix_asr = input
        .post_mix_asr
        .map(|path| scan_cues(path, build, timeline, script, project_config))
        .transpose()?
        .unwrap_or_else(AsrCheck::missing);
    let mut duplicates = DuplicateFindings::from_receipt(report)?;
    for repeat in post_mix_asr.short_repeats.iter().flatten() {
        duplicates.merge(DuplicateFinding::from_program(repeat, script));
    }
    let (script_duplicate, warnings) = duplicates.report()?;
    Ok(MechanicalChecks::new(
        build.measured_status,
        post_mix_asr,
        script_duplicate,
        warnings,
    ))
}

pub(super) fn speakers(
    input: &Inputs<'_>,
    build: &ProbeBuild,
    report: &BuildReceipt,
    timeline: &otohane_io::timeline_v3::Timeline,
    script: &Script,
    project_config: &ProjectConfig,
) -> io::Result<MechanicalChecks> {
    let asr = input
        .post_mix_asr
        .map(|path| {
            scan_program_cues(
                path,
                build,
                (timeline.program_clock, timeline.program_frames),
                None,
                Some(timeline),
                script,
                project_config,
            )
        })
        .transpose()?
        .unwrap_or_else(AsrCheck::missing);
    let mut rows = Vec::new();
    let mut measured = true;
    for (speaker, qa) in &report
        .speakers
        .as_ref()
        .ok_or_else(|| invalid("missing speaker QA"))?
        .measurements
    {
        let repeats = qa.script_short_duplicate.as_ref();
        measured &= repeats.is_some();
        rows.extend(
            repeats
                .into_iter()
                .flatten()
                .map(|f| json!({"speaker":speaker,"finding":f})),
        );
        let Some(check) = qa.checks.get(script_review::CHECK_ID) else {
            measured = false;
            continue;
        };
        measured &= check.state == "measured";
        for finding in check
            .findings
            .iter()
            .filter(|finding| finding.severity != "report")
        {
            rows.push(json!({"speaker":speaker,"finding":finding}));
        }
    }
    let duplicates = DuplicateCheck {
        state: if measured { "measured" } else { "unmeasured" }.into(),
        findings: rows,
    };
    Ok(MechanicalChecks::new(
        report.status,
        asr,
        duplicates,
        vec![],
    ))
}

pub(super) struct EditEvidence<'a> {
    pub ledger: &'a EditLedgerV3,
    pub options: &'a Inputs<'a>,
    pub source: &'a SourceBinding,
    pub timeline: &'a Timeline,
    pub program: &'a Value,
    pub script: &'a Script,
    pub analysis: &'a Value,
    pub marker: Option<MarkerBinding>,
    pub dialogue_ranges: BTreeMap<Id, Vec<SourceRange>>,
    pub dialogue_positions: &'a BTreeMap<String, Vec<SourceRange>>,
    pub source_asr: &'a [SourceAsrSegment],
    pub clip_ranges: Option<ClipFrameRanges>,
    pub recorded_proofs: &'a BTreeMap<String, DropProof>,
}

pub(super) struct CheckedDropEvidence {
    pub audible: DisjointSpans<Source>,
    pub quiet_floor_dbfs: Option<f64>,
    pub non_lexical_drops: Vec<NonLexicalDrop>,
}

impl MechanicalChecks {
    fn new(
        status: Status,
        post_mix_asr: AsrCheck,
        script_duplicate: DuplicateCheck,
        warnings: Vec<Value>,
    ) -> Self {
        Self {
            blocking: status != Status::Complete
                || post_mix_asr.state != AsrState::Measured
                || !post_mix_asr.findings.is_empty()
                || script_duplicate.state != "measured"
                || !script_duplicate.findings.is_empty(),
            build_status: Some(status),
            post_mix_asr,
            script_duplicate,
            edit_findings: Vec::new(),
            performance_attributions: BTreeMap::new(),
            omitted_lines: Vec::new(),
            warnings,
        }
    }

    pub(super) fn missing_drop_gain(&mut self) {
        self.blocking = true;
        self.warnings.push(json!({
            "kind": "post_gain_drop_energy", "state": "unmeasured", "reason": "missing_applied_gain",
        }));
    }

    pub(super) fn warn_non_quiet_drop(&mut self, clip_id: &str, segment_id: &str) {
        self.warnings.push(json!({
            "kind": "non_quiet_wait_drop", "clip_id": clip_id, "segment_id": segment_id,
        }));
    }

    pub(super) fn bind_previous_asr(&mut self, previous: Self) -> io::Result<()> {
        let Self {
            post_mix_asr: previous_asr,
            script_duplicate: previous_duplicate,
            warnings: previous_warnings,
            ..
        } = previous;
        let current = &mut self.post_mix_asr;
        let restored = current.sha256.is_none();
        if restored {
            *current = AsrCheck {
                state: current.state,
                ..previous_asr
            };
        } else if previous_asr.sha256.is_some() && previous_asr.sha256 != current.sha256
            || previous_asr.sha256.is_none()
                && !previous_asr.findings.is_empty()
                && previous_asr.findings != current.findings
        {
            return Err(invalid(
                "--out の完成音 ASR と一致しません。別の --out を指定します",
            ));
        }
        let repeats = self
            .post_mix_asr
            .short_repeats
            .as_ref()
            .filter(|_| restored);
        if let Some(repeats) = repeats {
            let ids: BTreeSet<&str> = repeats.iter().map(|repeat| repeat.id.as_str()).collect();
            let mut duplicates = DuplicateFindings {
                state: self.script_duplicate.state.clone(),
                blocking: self
                    .script_duplicate
                    .findings
                    .iter()
                    .map(DuplicateFinding::deserialize)
                    .collect::<Result<_, _>>()
                    .or_invalid()?,
                candidates: Vec::new(),
            };
            let mut warnings = Vec::new();
            for row in std::mem::take(&mut self.warnings) {
                if row["kind"] == script_review::KIND_SHORT_DUPLICATE_CANDIDATE {
                    duplicates
                        .candidates
                        .push(DuplicateFinding::deserialize(row).or_invalid()?);
                } else {
                    warnings.push(row);
                }
            }
            for row in previous_duplicate
                .findings
                .into_iter()
                .chain(previous_warnings)
            {
                if row["id"].as_str().is_some_and(|id| ids.contains(id)) {
                    duplicates.merge(DuplicateFinding::deserialize(row).or_invalid()?);
                }
            }
            let (script_duplicate, candidates) = duplicates.report()?;
            warnings.extend(candidates);
            self.script_duplicate = script_duplicate;
            self.warnings = warnings;
            self.blocking |= !self.script_duplicate.findings.is_empty();
        }
        Ok(())
    }

    pub(super) fn check_edit(
        &mut self,
        evidence: EditEvidence<'_>,
        project_config: &ProjectConfig,
    ) -> io::Result<CheckedDropEvidence> {
        let EditEvidence {
            ledger,
            options: input,
            source,
            timeline,
            program,
            script,
            analysis,
            marker,
            dialogue_ranges,
            dialogue_positions,
            source_asr,
            clip_ranges,
            recorded_proofs,
        } = evidence;
        ensure!(
            ledger.binding() == source,
            "edit.v3 が build の作品・トラック・原音と一致しません"
        );
        let source_changes = retained_source_changes(ledger, program, timeline)?;
        ensure!(
            ledger.marker() == marker.as_ref(),
            "edit.v3 の Marker が build の解析と一致しません"
        );
        let clock = source.clock();
        let marker_points = analysis["observations"]
            .as_array()
            .expect("validated analysis")
            .iter()
            .filter(|observation| observation["kind"] == "marker")
            .filter_map(|observation| observation["pulses"].as_array())
            .flatten()
            .map(|pulse| {
                let frame = pulse["at"].as_i64().expect("validated Marker pulse");
                clock.at(frame).or_invalid()
            })
            .collect::<io::Result<_>>()?;
        let changed = !source_changes.spans().is_empty();
        let has_drop = ledger
            .segments()
            .iter()
            .any(|segment| matches!(segment.kind, SegmentKindV3::Drop { .. }));
        let mut audible_spans = DisjointSpans::empty(clock);
        let mut quiet_floor_dbfs = None;
        let mut loud_splice_edges = BTreeMap::new();
        if changed || has_drop {
            let (_, _, source_path) = Work::probe_track(input.work, input.track, true)?;
            let source_path = source_path.as_deref().expect("requested source path");
            if changed {
                let channels = match AudioReader::open(source_path)?.info().channels {
                    1 => Channels::Mono,
                    2 => Channels::Stereo,
                    _ => return Err(invalid("原音の形式が編集台帳と一致しません")),
                };
                let media = MediaAsset::new(
                    MediaId::new(source.source_id().as_str()).or_invalid()?,
                    clock.rate(),
                    source.frame_count(),
                    channels,
                )
                .or_invalid()?;
                let audio = AudioIdentity::new(
                    AudioRole::Edit,
                    media,
                    ContentHash::parse_hex(source.sha256()).or_invalid()?,
                    clock,
                )
                .or_invalid()?;
                let extent =
                    SourceRange::from_values(clock, 0, source.frame_count()).or_invalid()?;
                let quiet = pause_quiet_source(&audio, source_path, extent)?;
                let speech = merge_source_spans(
                    clock,
                    source_asr
                        .iter()
                        .map(|seg| seg.range)
                        .chain(dialogue_positions.values().flatten().copied())
                        .collect(),
                )?;
                if !source_changes
                    .difference(&quiet)
                    .or_invalid()?
                    .spans()
                    .is_empty()
                    || !source_changes
                        .intersection(&speech)
                        .or_invalid()?
                        .spans()
                        .is_empty()
                {
                    return Err(retained_source_mismatch());
                }
            }
            if has_drop {
                let envelope = Envelope::read_source(source_path, source)?;
                quiet_floor_dbfs = Some(envelope.quiet_floor_dbfs());
                loud_splice_edges = collect_loud_splice_evidence(ledger, &envelope)?;
                audible_spans = envelope.into_audible_spans(source)?;
            }
        }
        let (dialogue_lines, performance_lines) = script.line_ids();
        let known_clips = if has_drop || !ledger.heard_lines().is_empty() {
            // Chapter geometry is reproducible for builds published before clip evidence was archived.
            let clips = clip_ranges.unwrap_or_else(|| chapter_clip_ranges(source));
            Some(bind_clip_ranges(clips, source)?)
        } else {
            None
        };
        // Only the kind of proof the build verified counts; a drop it did not record stays unproven.
        let drop_proofs = ledger
            .segments()
            .iter()
            .filter_map(|segment| {
                let proof = recorded_proofs.get(segment.id.as_str())?;
                Some((segment.id.clone(), *proof))
            })
            .collect();
        let evidence = CheckEvidence {
            dialogue_lines,
            dialogue_ranges,
            performance_lines,
            script_lines: script_lines_for_check(script, project_config),
            audible_spans,
            non_quiet_drop_segments: BTreeSet::new(),
            loud_splice_edges,
            marker_points,
            known_clips,
            drop_proofs,
        };
        let result = check_ledger(ledger, &evidence);
        self.blocking |= result.is_blocking();
        for finding in &result.findings {
            let output = if finding.is_blocking() {
                &mut self.edit_findings
            } else {
                &mut self.warnings
            };
            output.push(FindingFormat::VerifyPack.finding(finding));
        }
        self.performance_attributions = result
            .performance_attributions
            .iter()
            .map(|(line, attribution)| {
                (
                    line.as_str().into(),
                    FindingFormat::VerifyPack.attribution(attribution),
                )
            })
            .collect();
        self.omitted_lines = ledger.omitted_lines().to_vec();
        Ok(CheckedDropEvidence {
            audible: evidence.audible_spans,
            quiet_floor_dbfs,
            non_lexical_drops: result.non_lexical_drops,
        })
    }

    pub(super) fn bind_non_lexical_drop_energy(
        &mut self,
        segment_id: &str,
        line: &AdjacentNonLexicalLine,
        non_quiet: bool,
    ) {
        let existing = self
            .edit_findings
            .iter_mut()
            .chain(&mut self.warnings)
            .find(|finding| {
                finding["kind"] == "non_lexical_line_adjacent_drop"
                    && finding["segment_id"] == segment_id
                    && finding["line_id"] == line.line_id
            });
        if let Some(finding) = existing {
            finding["post_gain_audible"] = json!(non_quiet);
        } else if non_quiet && line.claimed_silence {
            self.blocking = true;
            self.edit_findings
                .insert(0, line.finding(segment_id, Some(true)));
        }
    }

    pub(super) fn prioritize_post_gain_findings(&mut self) {
        self.edit_findings
            .sort_by_key(|finding| finding["post_gain_audible"] != true);
    }
}

fn retained_source_mismatch() -> io::Error {
    invalid("edit.v3 の採用区間・順序が build の timeline と一致しません")
}

fn retained_source_changes(
    ledger: &EditLedgerV3,
    program: &Value,
    timeline: &Timeline,
) -> io::Result<DisjointSpans<Source>> {
    let spans = ledger_spans(ledger).ok_or_else(retained_source_mismatch)?;
    if program["resolved_spans"] != json!(resolved_edits(&spans)) {
        return Err(invalid(
            "program-list.json の resolved_spans が edit.v3 と一致しません",
        ));
    }
    let wait = joined_sources(
        spans
            .iter()
            .filter(|span| span.borrowable_deletion)
            .map(|span| {
                let range = span.range;
                [range.start().value(), range.end().value()]
            }),
    );
    let mut attributed = BTreeSet::new();
    let mut retained: Vec<_> = ledger
        .resolved_segments()
        .filter_map(|(segment, range)| match &segment.kind {
            SegmentKindV3::Use {
                order,
                lines,
                performance_lines,
                ..
            } => {
                let start = range.start().value();
                if !lines.is_empty() || !performance_lines.is_empty() {
                    attributed.insert(start);
                }
                Some((*order, [start, range.end().value()]))
            }
            _ => None,
        })
        .collect();
    retained.sort_by_key(|(order, _)| *order);
    let retained_chains = joined_sources(retained.into_iter().map(|(_, range)| range));
    let timeline_sources: Vec<_> = timeline.retained_sources().collect();
    let mut remaining = timeline_sources.as_slice();
    let mut previous_end = None;
    for [start, end] in retained_chains {
        let min_start = wait
            .binary_search_by_key(&start, |range| range[1])
            .map_or(start, |index| wait[index][0]);
        let max_end = wait
            .binary_search_by_key(&end, |range| range[0])
            .map_or(end, |index| wait[index][1]);
        if let Some(count) = matching_clips(remaining, [start, end], [min_start, max_end]) {
            remaining = &remaining[count..];
        } else if previous_end != Some(min_start)
            || remaining.is_empty()
            || attributed.range(start..end).next().is_some()
        {
            return Err(retained_source_mismatch());
        }
        // A quiet chain can be trimmed away after borrowing closes the Wait
        // gap to the preceding chain. An attributed chain must still match.
        previous_end = Some(end);
    }
    if !remaining.is_empty() {
        return Err(retained_source_mismatch());
    }
    let clock = ledger.binding().clock();
    let timeline_spans = timeline_sources
        .into_iter()
        .map(|[start, end]| SourceRange::from_values(clock, start, end))
        .collect::<otohane_plan::Result<_>>()
        .or_invalid()?;
    let rendered =
        DisjointSpans::new(clock, timeline_spans).map_err(|_| retained_source_mismatch())?;
    let adopted = DisjointSpans::new(
        clock,
        spans
            .iter()
            .filter(|span| span.action == SpanAction::Keep)
            .map(|span| span.range)
            .collect(),
    )
    .or_invalid()?;
    let trimmed = adopted.difference(&rendered).or_invalid()?;
    let borrowed = rendered.difference(&adopted).or_invalid()?;
    trimmed.union(&borrowed).or_invalid()
}

fn matching_clips(
    clips: &[[i64; 2]],
    [start, end]: [i64; 2],
    [min_start, max_end]: [i64; 2],
) -> Option<usize> {
    let (&[timeline_start, mut timeline_end], rest) = clips.split_first()?;
    if timeline_start < min_start || timeline_start >= end || timeline_end > max_end {
        return None;
    }
    let mut count = 1;
    // A fully borrowed Wait can join two chains in source coordinates. Stop
    // coalescing when the next clip draws on the next chain's adopted frames.
    for &[next_start, next_end] in rest {
        if next_start != timeline_end || next_end > max_end {
            break;
        }
        timeline_end = next_end;
        count += 1;
    }
    (timeline_end > start).then_some(count)
}

fn joined_sources(ranges: impl IntoIterator<Item = [i64; 2]>) -> Vec<[i64; 2]> {
    let mut joined: Vec<[i64; 2]> = Vec::new();
    for [start, end] in ranges {
        match joined.last_mut() {
            Some(last) if last[1] == start => last[1] = end,
            _ => joined.push([start, end]),
        }
    }
    joined
}
