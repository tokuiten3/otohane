use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use otohane_dsp::ctc::{ctc_forced_align, WindowOutcome};
use otohane_foundation::tempspace::resolve_temp_root;
use otohane_io::{audio::AudioReader, filesystem::publish_file, snapshot::hash_path};
use otohane_perception::{
    ctc::Model,
    g2p,
    observation::RawEmissions,
    setup,
    stage::{self, StageCommand},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::cli_args::ArgCursor;
use crate::util::{invalid, sha256_hex, InvalidResultExt};

pub(super) const SCHEMA: &str = "otohane.align.v1";
pub(super) const FILE: &str = "alignment.json";
pub(super) const VTT_FILE: &str = "alignment.vtt";
const DEFAULT_STAR_LOGP: f32 = -1.0;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(600);

pub(super) const HELP: &str = r"align: ローカルの Beatrice v4 ONNX CTC と内蔵 jpreprocess だけで台本を音声へ強制アライメントします（クラウド ASR 不要）。
  --audio FILE と --script FILE（UTF-8 テキスト、空行以外の各行を台詞行として整列）と --out DIR が必須です。
  48 kHz モノラル/ステレオ WAV・FLAC 以外の音声は FFmpeg で一時的に 48 kHz モノラル WAV へ変換して解析します。
  --out DIR に alignment.json (otohane.align.v1) を保存します。--vtt を付けると WebVTT (alignment.vtt) も出力します。
  --star-logp FLOAT は文単位間のワイルドカード対数確率（既定 -1.0、0.0 以下の有限値）です。
  --out DIR に同じ内容が既にあれば冪等に成功し、異なる内容があれば拒否します。";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignmentDocument {
    pub(super) schema: String,
    pub(super) source: AlignmentSource,
    pub(super) script: AlignmentScript,
    pub(super) provenance: AlignmentProvenance,
    pub(super) lines: Vec<AlignedLine>,
    pub(super) summary: AlignmentSummary,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignmentSource {
    pub(super) sha256: String,
    pub(super) sample_rate: u32,
    pub(super) channels: u32,
    pub(super) frames: i64,
    pub(super) duration_seconds: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignmentScript {
    pub(super) sha256: String,
    pub(super) line_count: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignmentProvenance {
    pub(super) model: String,
    pub(super) model_sha256: String,
    pub(super) g2p_dictionary_sha256: String,
    pub(super) star_logp: f32,
    pub(super) stride_seconds: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LineStatus {
    Aligned,
    Unaligned,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignedUnit {
    pub(super) unit_index: usize,
    pub(super) text: String,
    pub(super) start_seconds: f64,
    pub(super) end_seconds: f64,
    pub(super) frames: [i64; 2],
    pub(super) score: f64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignedLine {
    pub(super) line_number: usize,
    pub(super) source_line_number: usize,
    pub(super) text: String,
    pub(super) status: LineStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) start_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) end_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) frames: Option<[i64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) score: Option<f64>,
    pub(super) units: Vec<AlignedUnit>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlignmentSummary {
    pub(super) total_lines: usize,
    pub(super) aligned_lines: usize,
    pub(super) unaligned_lines: usize,
    pub(super) total_units: usize,
    pub(super) aligned_units: usize,
}

#[derive(Debug, PartialEq)]
struct AlignArgs {
    audio: PathBuf,
    script: PathBuf,
    out: PathBuf,
    vtt: bool,
    star_logp: f32,
}

fn parse_args(args: &[String]) -> io::Result<AlignArgs> {
    let mut cursor = ArgCursor::new(args);
    let mut audio: Option<PathBuf> = None;
    let mut script: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut vtt = false;
    let mut json = false;
    let mut star_logp: Option<f32> = None;

    while let Some(arg) = cursor.next() {
        let bare = !cursor.has_inline_value();
        match arg {
            "--audio" => {
                if audio.is_some() {
                    return Err(invalid("重複した引数 --audio"));
                }
                audio = Some(PathBuf::from(
                    cursor
                        .value()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| invalid("--audio に値が必要です"))?,
                ));
            }
            "--script" => {
                if script.is_some() {
                    return Err(invalid("重複した引数 --script"));
                }
                script = Some(PathBuf::from(
                    cursor
                        .value()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| invalid("--script に値が必要です"))?,
                ));
            }
            "--out" => {
                if out.is_some() {
                    return Err(invalid("重複した引数 --out"));
                }
                out = Some(PathBuf::from(
                    cursor
                        .value()
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| invalid("--out に値が必要です"))?,
                ));
            }
            "--vtt" if bare => {
                if vtt {
                    return Err(invalid("重複した引数 --vtt"));
                }
                vtt = true;
            }
            "--star-logp" => {
                if star_logp.is_some() {
                    return Err(invalid("重複した引数 --star-logp"));
                }
                let raw = cursor
                    .value()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| invalid("--star-logp に値が必要です"))?;
                let parsed: f32 = raw
                    .parse()
                    .map_err(|_| invalid(format!("--star-logp が不正です: {raw}")))?;
                if !parsed.is_finite() || parsed > 0.0 {
                    return Err(invalid(
                        "--star-logp は 0.0 以下の有限値である必要があります",
                    ));
                }
                star_logp = Some(parsed);
            }
            "--json" if bare => {
                if json {
                    return Err(invalid("重複した引数 --json"));
                }
                json = true;
            }
            other => return Err(invalid(format!("未対応の引数 {other}"))),
        }
    }

    Ok(AlignArgs {
        audio: audio.ok_or_else(|| invalid("--audio が必要です"))?,
        script: script.ok_or_else(|| invalid("--script が必要です"))?,
        out: out.ok_or_else(|| invalid("--out が必要です"))?,
        vtt,
        star_logp: star_logp.unwrap_or(DEFAULT_STAR_LOGP),
    })
}

fn round_ms(seconds: f64) -> f64 {
    (seconds * 1000.0).round() / 1000.0
}

fn is_sentence_terminator(c: char) -> bool {
    matches!(c, '。' | '？' | '！' | '?' | '!')
}

fn split_sentence_units(line: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        current.push(c);
        if is_sentence_terminator(c) {
            while chars.peek().copied().is_some_and(is_sentence_terminator) {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                units.push(trimmed.to_owned());
            }
            current.clear();
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        units.push(trimmed.to_owned());
    }
    units
}

fn parse_script_lines(text: &str) -> Vec<(usize, String)> {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    stripped
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some((idx + 1, trimmed.to_owned()))
            }
        })
        .collect()
}

fn prepare_48k_audio(audio: &Path, scratch: &Path) -> io::Result<(PathBuf, u32, u32, i64)> {
    if let Ok(reader) = AudioReader::open(audio) {
        let info = reader.info();
        if info.sample_rate == 48_000 && matches!(info.channels, 1 | 2) {
            let frames = i64::try_from(info.frames).or_invalid()?;
            return Ok((audio.to_owned(), info.sample_rate, info.channels, frames));
        }
    }
    let ffmpeg = setup::local_ffmpeg().or_invalid()?;
    let prepared = scratch.join("align-48k.wav");
    let mut source = OsString::from("file:");
    source.push(audio);
    let mut args: Vec<OsString> = [
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-protocol_whitelist",
        "file",
        "-i",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(source);
    args.extend(
        ["-vn", "-ac", "1", "-ar", "48000", "-c:a", "pcm_s24le"]
            .iter()
            .map(OsString::from),
    );
    args.push(prepared.as_os_str().to_os_string());
    let spec = StageCommand {
        program: ffmpeg.as_os_str().to_os_string(),
        args,
        environment: stage::media_environment(scratch),
        stdout: None,
    };
    stage::run(
        "align-prepare",
        &spec,
        FFMPEG_TIMEOUT,
        &AtomicBool::new(false),
    )
    .map_err(|error| invalid(format!("FFmpeg による 48 kHz 変換に失敗しました ({error})")))?;
    let reader = AudioReader::open(&prepared)?;
    let info = reader.info();
    let frames = i64::try_from(info.frames).or_invalid()?;
    Ok((prepared, info.sample_rate, info.channels, frames))
}

fn is_non_spoken_symbol(c: char) -> bool {
    matches!(
        c,
        '\u{309B}' | '\u{309C}'
            | '\u{2600}'..='\u{27BF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

struct AlignMetadata {
    source_sha256: String,
    source_sample_rate: u32,
    source_channels: u32,
    source_frames: i64,
    script_sha256: String,
    g2p_dictionary_sha256: String,
    star_logp: f32,
}

type UnitSpans = BTreeMap<(usize, usize), Vec<(i64, i64, f64)>>;

fn align_emissions(
    emissions: &RawEmissions,
    script_lines: &[(usize, String)],
    meta: AlignMetadata,
) -> io::Result<AlignmentDocument> {
    let total_frames = emissions.rows.len();
    let classes = emissions.labels.len();
    if total_frames == 0 || classes == 0 {
        return Err(invalid("CTC emission matrix is empty"));
    }
    let label_index: HashMap<&str, i32> = emissions
        .labels
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx != emissions.blank_index)
        .map(|(idx, label)| (label.as_str(), idx as i32))
        .collect();

    let star = classes;
    let star_id = star as i32;
    let mut targets: Vec<i32> = vec![star_id];
    let mut owners: Vec<Option<(usize, usize)>> = vec![None];
    let mut parsed_units: Vec<Vec<String>> = Vec::with_capacity(script_lines.len());

    for (line_idx, (_, text)) in script_lines.iter().enumerate() {
        let units = split_sentence_units(text);
        for (unit_idx, unit_text) in units.iter().enumerate() {
            let cleaned: String = unit_text
                .chars()
                .filter(|&c| !is_non_spoken_symbol(c))
                .collect();
            let morphemes = g2p::morphemes(&cleaned).or_invalid()?;
            let mut unit_phones = Vec::new();
            for m in morphemes {
                for phone in m.phones {
                    if let Some(&id) = label_index.get(phone.as_str()) {
                        unit_phones.push(id);
                    }
                }
            }
            if unit_phones.is_empty() {
                continue;
            }
            for id in unit_phones {
                targets.push(id);
                owners.push(Some((line_idx, unit_idx)));
            }
            targets.push(star_id);
            owners.push(None);
        }
        parsed_units.push(units);
    }

    let stride_seconds = f64::from(emissions.stride) / f64::from(emissions.model_sample_rate);
    let frames_per_ctc_step = (i64::from(meta.source_sample_rate) * i64::from(emissions.stride))
        / i64::from(emissions.model_sample_rate);

    let mut unit_spans: UnitSpans = BTreeMap::new();
    if targets.len() > 1 {
        let mut flat = Vec::with_capacity(total_frames * classes);
        for row in &emissions.rows {
            if row.len() != classes {
                return Err(invalid("CTC emission row width mismatch"));
            }
            flat.extend_from_slice(row);
        }
        let outcomes = ctc_forced_align(
            &flat,
            classes,
            total_frames,
            &[(0, total_frames, targets.clone())],
            emissions.blank_index,
            star,
            meta.star_logp,
            1,
        )
        .map_err(invalid)?;
        let Some(outcome) = outcomes.into_iter().next() else {
            return Err(invalid("missing CTC alignment outcome"));
        };
        let aligned = match outcome {
            WindowOutcome::Aligned(aligned) => aligned,
            WindowOutcome::Infeasible(reason) => {
                return Err(invalid(format!("強制アライメントに失敗しました: {reason}")));
            }
        };
        if aligned.tokens.len() != targets.len() || aligned.spans.len() != targets.len() * 2 {
            return Err(invalid("CTC alignment token count mismatch"));
        }
        for (idx, owner) in owners.iter().enumerate() {
            let Some(key) = owner else {
                continue;
            };
            let start = aligned.spans[idx * 2];
            let end = aligned.spans[idx * 2 + 1];
            let s_idx = usize::try_from(start).or_invalid()?;
            let e_idx = usize::try_from(end).or_invalid()?;
            let score = if e_idx > s_idx && e_idx <= aligned.scores.len() {
                let sum: f64 = aligned.scores[s_idx..e_idx]
                    .iter()
                    .map(|&v| f64::from(v))
                    .sum();
                sum / (e_idx - s_idx) as f64
            } else {
                0.0
            };
            unit_spans
                .entry(*key)
                .or_default()
                .push((start, end, score));
        }
    }

    let mut lines = Vec::with_capacity(script_lines.len());
    let mut total_units = 0usize;
    let mut aligned_units = 0usize;
    let mut aligned_lines = 0usize;

    for (line_idx, ((source_line_number, text), units)) in
        script_lines.iter().zip(parsed_units).enumerate()
    {
        total_units += units.len();
        let mut out_units = Vec::new();
        for (unit_idx, unit_text) in units.into_iter().enumerate() {
            if let Some(spans) = unit_spans.get(&(line_idx, unit_idx)) {
                let start_ctc = spans.first().map(|s| s.0).unwrap_or(0);
                let end_ctc = spans.last().map(|s| s.1).unwrap_or(start_ctc);
                let mean_score = spans.iter().map(|s| s.2).sum::<f64>() / spans.len().max(1) as f64;
                let start_frame = (start_ctc * frames_per_ctc_step).min(meta.source_frames);
                let end_frame =
                    (end_ctc * frames_per_ctc_step).clamp(start_frame, meta.source_frames);
                out_units.push(AlignedUnit {
                    unit_index: unit_idx,
                    text: unit_text,
                    start_seconds: round_ms(start_ctc as f64 * stride_seconds),
                    end_seconds: round_ms(end_ctc as f64 * stride_seconds),
                    frames: [start_frame, end_frame],
                    score: (mean_score * 10000.0).round() / 10000.0,
                });
                aligned_units += 1;
            }
        }
        let (status, start_seconds, end_seconds, frames, score) =
            if let (Some(first), Some(last)) = (out_units.first(), out_units.last()) {
                aligned_lines += 1;
                let mean = out_units.iter().map(|u| u.score).sum::<f64>() / out_units.len() as f64;
                (
                    LineStatus::Aligned,
                    Some(first.start_seconds),
                    Some(last.end_seconds),
                    Some([first.frames[0], last.frames[1]]),
                    Some((mean * 10000.0).round() / 10000.0),
                )
            } else {
                (LineStatus::Unaligned, None, None, None, None)
            };
        lines.push(AlignedLine {
            line_number: line_idx + 1,
            source_line_number: *source_line_number,
            text: text.clone(),
            status,
            start_seconds,
            end_seconds,
            frames,
            score,
            units: out_units,
        });
    }

    let model_name = emissions
        .worker_identity
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("prj-beatrice/japanese-hubert-base-phoneme-ctc-v4")
        .to_owned();
    let duration_seconds = round_ms(meta.source_frames as f64 / f64::from(meta.source_sample_rate));

    Ok(AlignmentDocument {
        schema: SCHEMA.into(),
        source: AlignmentSource {
            sha256: meta.source_sha256,
            sample_rate: meta.source_sample_rate,
            channels: meta.source_channels,
            frames: meta.source_frames,
            duration_seconds,
        },
        script: AlignmentScript {
            sha256: meta.script_sha256,
            line_count: script_lines.len(),
        },
        provenance: AlignmentProvenance {
            model: model_name,
            model_sha256: emissions.model_sha256.to_hex(),
            g2p_dictionary_sha256: meta.g2p_dictionary_sha256,
            star_logp: meta.star_logp,
            stride_seconds,
        },
        summary: AlignmentSummary {
            total_lines: script_lines.len(),
            aligned_lines,
            unaligned_lines: script_lines.len() - aligned_lines,
            total_units,
            aligned_units,
        },
        lines,
    })
}

fn format_vtt_timestamp(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms % 3_600_000) / 60_000;
    let seconds = (ms % 60_000) / 1_000;
    let millis = ms % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

fn escape_vtt_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                escaped.push(' ');
            }
            '\n' => escaped.push(' '),
            other => escaped.push(other),
        }
    }
    escaped
}

fn render_vtt(document: &AlignmentDocument) -> String {
    let mut out = String::from("WEBVTT\n\n");
    let mut prev_end_ms: u64 = 0;
    for line in &document.lines {
        for unit in &line.units {
            let raw_start = (unit.start_seconds.max(0.0) * 1000.0).round() as u64;
            let raw_end = (unit.end_seconds.max(0.0) * 1000.0).round() as u64;
            let start_ms = raw_start.max(prev_end_ms);
            let end_ms = raw_end.max(start_ms + 1);
            out.push_str(&format!(
                "{} --> {}\n{}\n\n",
                format_vtt_timestamp(start_ms),
                format_vtt_timestamp(end_ms),
                escape_vtt_text(&unit.text)
            ));
            prev_end_ms = end_ms;
        }
    }
    out
}

fn existing_matches(path: &Path, expected: &[u8]) -> io::Result<bool> {
    use std::io::Read;
    let file = otohane_io::filesystem::open_source(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!(
            "output is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut actual = Vec::with_capacity(expected.len());
    file.take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)?;
    Ok(actual == expected)
}

fn ensure_output_ready(path: &Path, expected: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            if existing_matches(path, expected)? {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "published {} differs from the expected bytes",
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("output")
                    ),
                ))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn publish_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    match publish_file(path, |file| file.write_all(bytes)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if existing_matches(path, bytes)? {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "published {} differs from the expected bytes",
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("output")
                    ),
                ))
            }
        }
        Err(error) => Err(error),
    }
}

fn publish_outputs(out: &Path, json_bytes: &[u8], vtt_bytes: Option<&[u8]>) -> io::Result<()> {
    let json_path = out.join(FILE);
    let vtt_path = vtt_bytes.map(|_| out.join(VTT_FILE));
    ensure_output_ready(&json_path, json_bytes)?;
    if let (Some(path), Some(bytes)) = (vtt_path.as_deref(), vtt_bytes) {
        ensure_output_ready(path, bytes)?;
    }
    publish_bytes(&json_path, json_bytes)?;
    if let (Some(path), Some(bytes)) = (vtt_path.as_deref(), vtt_bytes) {
        publish_bytes(path, bytes)?;
    }
    Ok(())
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let parsed = parse_args(args)?;
    let script_bytes = fs::read(&parsed.script)?;
    let script_text = String::from_utf8(script_bytes.clone()).or_invalid()?;
    let script_sha256 = sha256_hex(&script_bytes);
    let script_lines = parse_script_lines(&script_text);

    let source_sha = hash_path(&parsed.audio)?;
    let scratch_root = resolve_temp_root(None)?;
    fs::create_dir_all(&scratch_root)?;
    let scratch = tempfile::tempdir_in(&scratch_root)?;
    let (prepared_wav, sample_rate, channels, source_frames) =
        prepare_48k_audio(&parsed.audio, scratch.path())?;

    let root = setup::model_root(None).or_invalid()?;
    let model = Model::load(root)?;
    let duration_secs = u64::try_from(source_frames).unwrap_or(0) / u64::from(sample_rate).max(1);
    let deadline = Instant::now() + Duration::from_secs(900 + duration_secs);
    let emissions = model.infer(&prepared_wav, scratch.path(), source_sha, deadline)?;

    let g2p_id = g2p::identity();
    let g2p_dict_sha = g2p_id["g2p_dictionary_digest"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let document = align_emissions(
        &emissions,
        &script_lines,
        AlignMetadata {
            source_sha256: source_sha.to_hex(),
            source_sample_rate: sample_rate,
            source_channels: channels,
            source_frames,
            script_sha256,
            g2p_dictionary_sha256: g2p_dict_sha,
            star_logp: parsed.star_logp,
        },
    )?;

    let json_bytes = serde_json::to_vec_pretty(&document).or_invalid()?;
    let vtt = parsed.vtt.then(|| render_vtt(&document));
    publish_outputs(&parsed.out, &json_bytes, vtt.as_deref().map(str::as_bytes))?;
    serde_json::to_value(&document).or_invalid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_perception::emission::EMISSION_SCHEMA;
    use otohane_plan::snapshot::ContentHash;
    use serde_json::json;

    const TEST_VOCAB: &str = "- UNK SOS EOS a i u e o I U k g s z t d n h b p m y r w f j v N cl sh ch ts ky gy hy by py my ny ry fy ty dy kw gw pau sil";

    fn synthetic_emissions(sequence: &[(&str, usize)]) -> RawEmissions {
        let labels: Vec<String> = TEST_VOCAB.split_whitespace().map(str::to_owned).collect();
        let classes = labels.len();
        let index: HashMap<&str, usize> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l.as_str(), i))
            .collect();
        let mut rows = Vec::new();
        for &(label, count) in sequence {
            let target = index[label];
            for step in 0..count {
                let mut row = vec![-12.0f32; classes];
                row[target] = if target == 0 {
                    -0.2 - (step as f32) * 0.01
                } else {
                    -0.05
                };
                rows.push(row);
            }
        }
        let frames = rows.len();
        RawEmissions {
            schema: EMISSION_SCHEMA.into(),
            labels,
            blank_index: 0,
            rows,
            matrix_sha256: ContentHash::from([1u8; 32]),
            model_sha256: ContentHash::from([2u8; 32]),
            source_sha256: ContentHash::from([3u8; 32]),
            sample_rate: 48_000,
            source_frames: (frames as i64) * 960,
            stride: 320,
            model_sample_rate: 16_000,
            worker_identity: json!({"name": "test-ctc"}),
        }
    }

    #[test]
    fn split_sentence_units_groups_japanese_and_ascii_terminators() {
        assert_eq!(
            split_sentence_units("こんにちは。元気ですか？！はい！"),
            vec!["こんにちは。", "元気ですか？！", "はい！"]
        );
        assert_eq!(split_sentence_units("  テスト  "), vec!["テスト"]);
        assert!(split_sentence_units("   ").is_empty());
    }

    #[test]
    fn align_emissions_places_lines_and_handles_non_phonetic_lines() {
        let emissions = synthetic_emissions(&[("-", 5), ("a", 4), ("-", 6), ("i", 5), ("-", 5)]);
        let script = parse_script_lines("あ。\n\n……\nい。\n");
        let doc = align_emissions(
            &emissions,
            &script,
            AlignMetadata {
                source_sha256: "a".repeat(64),
                source_sample_rate: 48_000,
                source_channels: 1,
                source_frames: emissions.source_frames,
                script_sha256: "b".repeat(64),
                g2p_dictionary_sha256: "c".repeat(64),
                star_logp: -1.0,
            },
        )
        .unwrap();

        assert_eq!(doc.summary.total_lines, 3);
        assert_eq!(doc.summary.aligned_lines, 2);
        assert_eq!(doc.summary.unaligned_lines, 1);

        assert_eq!(doc.lines[0].status, LineStatus::Aligned);
        assert_eq!(doc.lines[0].source_line_number, 1);
        assert_eq!(doc.lines[0].start_seconds, Some(0.1));
        assert_eq!(doc.lines[0].end_seconds, Some(0.18));

        assert_eq!(doc.lines[1].status, LineStatus::Unaligned);
        assert_eq!(doc.lines[1].source_line_number, 3);
        assert!(doc.lines[1].units.is_empty());

        assert_eq!(doc.lines[2].status, LineStatus::Aligned);
        assert_eq!(doc.lines[2].source_line_number, 4);
        assert_eq!(doc.lines[2].start_seconds, Some(0.3));
        assert_eq!(doc.lines[2].end_seconds, Some(0.4));

        let vtt = render_vtt(&doc);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:00.100 --> 00:00:00.180\nあ。\n"));
        assert!(vtt.contains("00:00:00.300 --> 00:00:00.400\nい。\n"));
    }

    #[test]
    fn parse_args_validates_required_and_optional_flags() {
        let ok = parse_args(&[
            "--audio".into(),
            "in.wav".into(),
            "--script".into(),
            "s.txt".into(),
            "--out".into(),
            "out".into(),
            "--vtt".into(),
            "--star-logp".into(),
            "-0.5".into(),
            "--json".into(),
        ])
        .unwrap();
        assert_eq!(
            ok,
            AlignArgs {
                audio: PathBuf::from("in.wav"),
                script: PathBuf::from("s.txt"),
                out: PathBuf::from("out"),
                vtt: true,
                star_logp: -0.5,
            }
        );

        assert!(parse_args(&["--audio".into(), "in.wav".into()]).is_err());
        assert!(parse_args(&[
            "--audio".into(),
            "in.wav".into(),
            "--script".into(),
            "s.txt".into(),
            "--out".into(),
            "out".into(),
            "--star-logp".into(),
            "0.5".into(),
        ])
        .is_err());

        for bad in [
            vec![
                "--audio=".into(),
                "--script".into(),
                "s.txt".into(),
                "--out".into(),
                "out".into(),
            ],
            vec![
                "--audio".into(),
                "in.wav".into(),
                "--script=".into(),
                "--out".into(),
                "out".into(),
            ],
            vec![
                "--audio".into(),
                "in.wav".into(),
                "--script".into(),
                "s.txt".into(),
                "--out=".into(),
            ],
            vec![
                "--audio".into(),
                "in.wav".into(),
                "--script".into(),
                "s.txt".into(),
                "--out".into(),
                "out".into(),
                "--vtt=true".into(),
            ],
            vec![
                "--audio".into(),
                "--script".into(),
                "s.txt".into(),
                "--out".into(),
                "out".into(),
            ],
            vec![
                "--audio".into(),
                "in.wav".into(),
                "--script".into(),
                "s.txt".into(),
                "--out".into(),
                "out".into(),
                "--json=1".into(),
            ],
            vec![
                "--audio".into(),
                "in.wav".into(),
                "--script".into(),
                "s.txt".into(),
                "--out".into(),
                "out".into(),
                "--json".into(),
                "--json".into(),
            ],
        ] {
            assert!(parse_args(&bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn render_vtt_escapes_markup_and_normalizes_newlines() {
        let doc = AlignmentDocument {
            schema: SCHEMA.into(),
            source: AlignmentSource {
                sha256: "a".repeat(64),
                sample_rate: 48_000,
                channels: 1,
                frames: 48_000,
                duration_seconds: 1.0,
            },
            script: AlignmentScript {
                sha256: "b".repeat(64),
                line_count: 1,
            },
            provenance: AlignmentProvenance {
                model: "test-ctc".into(),
                model_sha256: "c".repeat(64),
                g2p_dictionary_sha256: "d".repeat(64),
                star_logp: -1.0,
                stride_seconds: 0.02,
            },
            lines: vec![AlignedLine {
                line_number: 1,
                source_line_number: 1,
                text: "A & B <c> --> d\ne\r\nf\rg".into(),
                status: LineStatus::Aligned,
                start_seconds: Some(0.1),
                end_seconds: Some(0.5),
                frames: Some([4800, 24000]),
                score: Some(-0.1),
                units: vec![AlignedUnit {
                    unit_index: 0,
                    text: "A & B <c> --> d\ne\r\nf\rg".into(),
                    start_seconds: 0.1,
                    end_seconds: 0.5,
                    frames: [4800, 24000],
                    score: -0.1,
                }],
            }],
            summary: AlignmentSummary {
                total_lines: 1,
                aligned_lines: 1,
                unaligned_lines: 0,
                total_units: 1,
                aligned_units: 1,
            },
        };
        let vtt = render_vtt(&doc);
        assert_eq!(
            vtt,
            "WEBVTT\n\n00:00:00.100 --> 00:00:00.500\nA &amp; B &lt;c&gt; --&gt; d e f g\n\n"
        );
    }

    #[test]
    fn align_emissions_ignores_non_spoken_symbols() {
        let emissions = synthetic_emissions(&[("-", 5), ("a", 4), ("-", 5)]);
        let script = parse_script_lines("あ♡♪★゛🎵。\n♡♪★\n");
        let doc = align_emissions(
            &emissions,
            &script,
            AlignMetadata {
                source_sha256: "a".repeat(64),
                source_sample_rate: 48_000,
                source_channels: 1,
                source_frames: emissions.source_frames,
                script_sha256: "b".repeat(64),
                g2p_dictionary_sha256: "c".repeat(64),
                star_logp: -1.0,
            },
        )
        .unwrap();
        assert_eq!(doc.lines[0].status, LineStatus::Aligned);
        assert_eq!(doc.lines[1].status, LineStatus::Unaligned);
    }

    #[test]
    fn combining_voiced_marks_survive_symbol_filtering() {
        let keep =
            |text: &str| -> String { text.chars().filter(|&c| !is_non_spoken_symbol(c)).collect() };
        let phones = |text: &str| -> Vec<String> {
            g2p::morphemes(&keep(text))
                .unwrap()
                .into_iter()
                .flat_map(|morpheme| morpheme.phones)
                .collect()
        };
        assert_eq!(keep("あ゛ん゜"), "あん");
        assert_eq!(phones("か\u{3099}っこう"), phones("がっこう"));
        assert_eq!(phones("あ\u{3099}"), phones("あ"));
    }

    #[test]
    fn publish_bytes_is_idempotent_and_protects_existing_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        publish_bytes(&path, b"{\"ok\":true}").unwrap();
        publish_bytes(&path, b"{\"ok\":true}").unwrap();
        assert!(publish_bytes(&path, b"{\"ok\":false}").is_err());
    }

    #[test]
    fn publish_outputs_prechecks_vtt_before_writing_json_and_rejects_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("out");
        fs::create_dir_all(&out).expect("mkdir out");
        fs::write(out.join(VTT_FILE), b"WEBVTT\n\nold\n").expect("write conflicting vtt");

        assert!(publish_outputs(&out, b"{\"ok\":true}", Some(b"WEBVTT\n\nnew\n")).is_err());
        assert!(
            !out.join(FILE).exists(),
            "alignment.json must not be written when alignment.vtt conflicts"
        );

        #[cfg(unix)]
        {
            let target = dir.path().join("target.json");
            fs::write(&target, b"{\"ok\":true}").expect("write target");
            let link_out = dir.path().join("link-out");
            fs::create_dir_all(&link_out).expect("mkdir link_out");
            #[expect(
                clippy::disallowed_methods,
                reason = "test symlink rejection in publish_outputs"
            )]
            std::os::unix::fs::symlink(&target, link_out.join(FILE)).expect("symlink json");
            assert!(publish_outputs(&link_out, b"{\"ok\":true}", None).is_err());
        }
    }

    const TRUTH: &str = include_str!("../../tests/data/retake-cue/truth.json");
    const SCRIPT: &str = include_str!("../../tests/data/retake-cue/script.txt");
    const EMISSIONS: &[u8] = include_bytes!("../../tests/data/retake-cue/emissions.ctc");
    const DUET_TRUTH: &str = include_str!("../../tests/data/dialogue-duet/truth.json");
    const DUET_SCRIPT_A: &str = include_str!("../../tests/data/dialogue-duet/script_a.txt");
    const DUET_SCRIPT_B: &str = include_str!("../../tests/data/dialogue-duet/script_b.txt");
    const DUET_EMISSIONS_A: &[u8] =
        include_bytes!("../../tests/data/dialogue-duet/emissions_a.ctc");
    const DUET_EMISSIONS_B: &[u8] =
        include_bytes!("../../tests/data/dialogue-duet/emissions_b.ctc");
    const CTC_FRAME: i64 = 960;
    const TOLERANCE: i64 = 48_000 * 20 / 100;

    fn segment_from(truth_json: &str, id: &str, field: &str) -> [i64; 2] {
        let truth: Value = serde_json::from_str(truth_json).unwrap();
        let segment = truth["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["id"] == id)
            .unwrap();
        serde_json::from_value(segment[field].clone()).unwrap()
    }

    fn segment(id: &str, field: &str) -> [i64; 2] {
        segment_from(TRUTH, id, field)
    }

    fn decode_emissions(raw: &[u8]) -> RawEmissions {
        let split = raw.iter().position(|&byte| byte == b'\n').unwrap();
        let header: Value = serde_json::from_slice(&raw[..split]).unwrap();
        let labels: Vec<String> = serde_json::from_value(header["labels"].clone()).unwrap();
        let values: Vec<f32> = raw[split + 1..]
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        let mut emissions = synthetic_emissions(&[]);
        emissions.rows = values.chunks(labels.len()).map(<[f32]>::to_vec).collect();
        assert_eq!(header["frames"], emissions.rows.len());
        emissions.labels = labels;
        emissions.source_frames = header["source_frames"].as_i64().unwrap();
        emissions
    }

    fn recorded_emissions() -> RawEmissions {
        decode_emissions(EMISSIONS)
    }

    fn align_with_script(emissions: &RawEmissions, script: &str) -> AlignmentDocument {
        align_emissions(
            emissions,
            &parse_script_lines(script),
            AlignMetadata {
                source_sha256: "a".repeat(64),
                source_sample_rate: 48_000,
                source_channels: 1,
                source_frames: emissions.source_frames,
                script_sha256: "b".repeat(64),
                g2p_dictionary_sha256: "c".repeat(64),
                star_logp: DEFAULT_STAR_LOGP,
            },
        )
        .unwrap()
    }

    fn align_recorded(emissions: &RawEmissions) -> AlignmentDocument {
        align_with_script(emissions, SCRIPT)
    }

    fn assert_near(actual: [i64; 2], expected: [i64; 2]) {
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() <= TOLERANCE),
            "{actual:?} is not within {TOLERANCE} frames of {expected:?}"
        );
    }

    #[test]
    fn recorded_retake_fixture_matches_its_truth() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/retake-cue");
        let truth: Value = serde_json::from_str(TRUTH).unwrap();
        for (name, sha) in truth["sha256"].as_object().unwrap() {
            assert_eq!(
                hash_path(&root.join(name)).unwrap().to_hex(),
                sha.as_str().unwrap()
            );
        }
        let audio =
            otohane_audio::media::audio_io::read_audio_f32(&root.join("recording.flac")).unwrap();
        assert_eq!(
            (audio.info.channels, audio.info.frames),
            (1, truth["frames"].as_i64().unwrap())
        );
        let samples = audio.samples;
        let mut end = 0;
        for id in ["intro", "false-start", "cue", "keep"] {
            let [start, stop] = segment(id, "frames").map(|frame| frame as usize);
            assert!(samples[end..start].iter().all(|&sample| sample == 0.0));
            let [first, last] = segment(id, "speech").map(|frame| frame as usize);
            assert!(start <= first && first < last && last <= stop);
            end = stop;
        }
        assert!(samples[end..].iter().all(|&sample| sample == 0.0));
    }

    #[test]
    fn recorded_retake_keeps_the_final_take_out_of_the_false_start() {
        let document = align_recorded(&recorded_emissions());
        let keep_end = segment("keep", "speech")[1];
        assert!(
            (document.lines[1].frames.unwrap()[1] - keep_end).abs() <= TOLERANCE,
            "final take end {:?} is not within {TOLERANCE} frames of {keep_end}",
            document.lines[1].frames.unwrap()
        );
    }

    #[test]
    fn recorded_retake_aligns_every_line_after_the_dropped_takes_are_cut() {
        let mut emissions = recorded_emissions();
        let cut = [
            segment("false-start", "frames")[0] / CTC_FRAME,
            segment("keep", "frames")[0] / CTC_FRAME,
        ];
        emissions.rows.drain(cut[0] as usize..cut[1] as usize);
        let removed = (cut[1] - cut[0]) * CTC_FRAME;
        emissions.source_frames -= removed;
        let document = align_recorded(&emissions);
        assert_near(
            document.lines[0].frames.unwrap(),
            segment("intro", "speech"),
        );
        assert_near(
            document.lines[1].frames.unwrap(),
            segment("keep", "speech").map(|frame| frame - removed),
        );
    }

    fn duet_segment(speaker: &str, id: &str, field: &str) -> [i64; 2] {
        let truth: Value = serde_json::from_str(DUET_TRUTH).unwrap();
        let segment = truth["speakers"][speaker]["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["id"] == id)
            .unwrap();
        serde_json::from_value(segment[field].clone()).unwrap()
    }

    #[test]
    fn recorded_duet_fixture_matches_its_truth() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/dialogue-duet");
        let truth: Value = serde_json::from_str(DUET_TRUTH).unwrap();
        for (name, sha) in truth["sha256"].as_object().unwrap() {
            assert_eq!(
                hash_path(&root.join(name)).unwrap().to_hex(),
                sha.as_str().unwrap()
            );
        }
        for (speaker, file, ids) in [
            ("a", "speaker_a.flac", &["a1", "a2", "a3"][..]),
            (
                "b",
                "speaker_b.flac",
                &["b1", "b2-false", "b2-cue", "b2-keep"][..],
            ),
        ] {
            let expected_frames = truth["speakers"][speaker]["frames"].as_i64().unwrap();
            let audio = otohane_audio::media::audio_io::read_audio_f32(&root.join(file)).unwrap();
            assert_eq!(
                (audio.info.channels, audio.info.frames),
                (1, expected_frames)
            );
            let samples = audio.samples;
            let mut end = 0;
            for id in ids {
                let [start, stop] = duet_segment(speaker, id, "frames").map(|f| f as usize);
                assert!(
                    samples[end..start].iter().all(|&sample| sample == 0.0),
                    "{speaker}:{id} non-zero before {start}"
                );
                let [first, last] = duet_segment(speaker, id, "speech").map(|f| f as usize);
                assert!(start <= first && first < last && last <= stop);
                end = stop;
            }
            assert!(samples[end..].iter().all(|&sample| sample == 0.0));
        }
    }

    #[test]
    fn recorded_duet_aligns_both_speakers_across_turns_and_retake_cut() {
        let doc_a = align_with_script(&decode_emissions(DUET_EMISSIONS_A), DUET_SCRIPT_A);
        for (idx, id) in ["a1", "a2", "a3"].into_iter().enumerate() {
            assert_near(
                doc_a.lines[idx].frames.unwrap(),
                duet_segment("a", id, "speech"),
            );
        }

        let doc_b = align_with_script(&decode_emissions(DUET_EMISSIONS_B), DUET_SCRIPT_B);
        assert!(
            (doc_b.lines[1].frames.unwrap()[1] - duet_segment("b", "b2-keep", "speech")[1]).abs()
                <= TOLERANCE
        );

        let cut = [
            duet_segment("b", "b2-false", "frames")[0] / CTC_FRAME,
            duet_segment("b", "b2-keep", "frames")[0] / CTC_FRAME,
        ];
        let removed = (cut[1] - cut[0]) * CTC_FRAME;

        let mut em_b = decode_emissions(DUET_EMISSIONS_B);
        em_b.rows.drain(cut[0] as usize..cut[1] as usize);
        em_b.source_frames -= removed;
        let cut_b = align_with_script(&em_b, DUET_SCRIPT_B);

        assert_near(
            cut_b.lines[0].frames.unwrap(),
            duet_segment("b", "b1", "speech"),
        );
        assert_near(
            cut_b.lines[1].frames.unwrap(),
            duet_segment("b", "b2-keep", "speech").map(|f| f - removed),
        );
    }
}
