use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

use otohane_io::{
    audio::{with_verified_audio, AudioInfo, AudioReader},
    build_artifacts::BuildId,
    edit_v3::decode_edit_v3,
    filesystem::publish_directory,
    script::Script,
    snapshot::hash_path,
    work::{Track, Work},
};
use otohane_plan::{
    edit_v3::{DropContent, DropReasonV3, EditLedgerV3, SegmentKindV3},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    encode_wav_mp4,
    facts::{self, FactClass, FactKey},
    hash_audio_range, inventory,
    log_check::MediaSpec,
    merge_ranges, published_voice_spans, subtract, write_audio_ranges, Frames, VoiceSpan,
};
use crate::commands::cli_args::ArgCursor;
use crate::pass::{
    build_report,
    destinations::{pack_destination, WorkPaths},
    read,
};
use crate::util::{invalid, overlaps, sha256_hex, write_json};

pub(crate) mod asr;

pub(crate) const DROP_PACK_SCHEMA: &str = "otohane.pack.drop.v1";
pub(crate) const MIX_PACK_SCHEMA: &str = "otohane.pack.mix.v1";

pub(crate) const HELP: &str = "\
otohane pack asr (<work> --track ID [--speaker ID] [--out DIR] | --audio WAV --out DIR) [--mp4] [--json]
otohane pack drop <work> --track ID [--speaker ID] --edit FILE [--out DIR] [--cache FILE] [--context-sec SEC] [--max-reel-sec SEC] [--segment ID ...] [--mp4] [--json]
otohane pack mix (--build-report FILE | --mix-report FILE) --out DIR [--diff-from PREV_BUILD_REPORT] [--section-sec SEC] [--overlap-sec SEC] [--context-sec SEC] [--script FILE | --no-script] [--mp4] [--json]

pack は 100% オフライン・決定論的に聴取パック（WAV / 任意 MP4・時刻表・マニフェスト・回答スキーマ）を出力します。外部送信は行いません。
  pack asr   作品の指定レーンまたは --audio WAV を 16 kHz モノラルに変換し、全尺の窓と回答ひな形を出力。--mp4 で動画も追加。
  pack drop  対象 drop 区間を前後文脈（既定 3 秒）付きのリールへまとめ、区間キャッシュ未ヒット分だけを抽出。
             --cache は受領記録で証明し直せた区間だけをヒットとし、証明できない記録は未ヒットとして出力
  pack mix   公開済み build-report.json または mix-report.json の完成音を重複付きセクション（既定 12 分以下・30 秒重複）＋対応台本抜粋へ分割。--diff-from で変更箇所周辺のみ抽出";

const DEFAULT_DROP_CONTEXT_SEC: f64 = 3.0;
const DEFAULT_MAX_REEL_SEC: f64 = 600.0;
const REEL_GAP_SEC: f64 = 0.5;
const DEFAULT_SECTION_SEC: f64 = 720.0;
const DEFAULT_OVERLAP_SEC: f64 = 30.0;
const DEFAULT_DIFF_CONTEXT_SEC: f64 = 3.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DropReel {
    pub reel_id: String,
    pub wav: String,
    pub wav_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_duration_seconds: Option<f64>,
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: i64,
    pub duration_seconds: f64,
    pub item_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DropPackItem {
    pub item_id: String,
    pub segment_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    pub source_sha256: String,
    pub source_range: Frames,
    pub context_range: Frames,
    pub clip_wav_sha256: String,
    pub reel_id: String,
    pub reel_wav: String,
    pub reel_context_range: Frames,
    pub reel_target_range: Frames,
    pub reel_context_seconds: [f64; 2],
    pub reel_target_seconds: [f64; 2],
    pub protected: bool,
    pub reason: DropReasonV3,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub performance_lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CachedDropItem {
    pub segment_id: String,
    pub source_range: Frames,
    pub clip_wav_sha256: String,
    pub class: FactClass,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DropPack {
    pub schema: String,
    pub work_id: String,
    pub track_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    pub source_sha256: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub source_frames: i64,
    pub context_seconds: f64,
    pub max_reel_seconds: f64,
    pub gap_seconds: f64,
    pub reels: Vec<DropReel>,
    pub items: Vec<DropPackItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached_items: Vec<CachedDropItem>,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixSection {
    pub section_id: String,
    pub wav: String,
    pub wav_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mp4_duration_seconds: Option<f64>,
    pub program_range: Frames,
    pub program_seconds: [f64; 2],
    pub duration_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_excerpt: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixPack {
    pub schema: String,
    pub build_id: String,
    pub mix_sha256: String,
    pub timeline_sha256: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub program_frames: i64,
    pub section_seconds: f64,
    pub overlap_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_from_build_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_from_mix_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_sha256: Option<String>,
    pub unchanged: bool,
    pub sections: Vec<MixSection>,
    pub files: BTreeMap<String, String>,
}

fn file_name(relative: &str) -> String {
    relative.rsplit('/').next().unwrap_or_default().to_owned()
}

type Declared = (u32, u32, i64);

fn matches_declared(what: &str, declared: Declared, actual: AudioInfo) -> io::Result<()> {
    let measured = (actual.sample_rate, actual.channels, actual.frames as i64);
    if declared != measured {
        return Err(invalid(format!(
            "pack.json does not match the {what} audio: declared (rate, channels, frames) {declared:?}, measured {measured:?}"
        )));
    }
    Ok(())
}

fn media_spec(
    id: &str,
    wav: &str,
    wav_sha256: &str,
    mp4: Option<&str>,
    declared: Declared,
    mp4_duration_seconds: Option<f64>,
    wavs: &BTreeMap<String, PathBuf>,
) -> io::Result<MediaSpec> {
    let path = wavs
        .get(id)
        .cloned()
        .ok_or_else(|| invalid(format!("pack media {id} is missing")))?;
    let actual = AudioReader::open(&path)?.info();
    matches_declared(id, declared, actual)?;
    Ok(MediaSpec {
        wav_sha256: wav_sha256.into(),
        id: id.into(),
        wav: path,
        names: [Some(wav), mp4]
            .into_iter()
            .flatten()
            .map(file_name)
            .collect(),
        duration_seconds: actual.frames as f64 / f64::from(actual.sample_rate),
        mp4_duration_seconds,
    })
}

impl DropPack {
    pub(super) fn gap_frames(&self) -> i64 {
        (self.gap_seconds * f64::from(self.sample_rate)).round() as i64
    }

    pub(super) fn wavs(&self, dir: &Path) -> BTreeMap<String, PathBuf> {
        self.reels
            .iter()
            .map(|reel| (reel.reel_id.clone(), dir.join(&reel.wav)))
            .collect()
    }

    pub(super) fn matches_audio(&self, source: AudioInfo) -> io::Result<()> {
        let declared = (self.sample_rate, self.channels, self.source_frames);
        matches_declared("source", declared, source)
    }

    pub(super) fn media(&self, wavs: &BTreeMap<String, PathBuf>) -> io::Result<Vec<MediaSpec>> {
        self.reels
            .iter()
            .map(|reel| {
                if (reel.sample_rate, reel.channels) != (self.sample_rate, self.channels) {
                    return Err(invalid("pack reels differ from the pack sample rate"));
                }
                media_spec(
                    &reel.reel_id,
                    &reel.wav,
                    &reel.wav_sha256,
                    reel.mp4.as_deref(),
                    (reel.sample_rate, reel.channels, reel.frames),
                    reel.mp4_duration_seconds,
                    wavs,
                )
            })
            .collect()
    }

    pub(super) fn item_media(&self) -> BTreeMap<String, String> {
        self.items
            .iter()
            .map(|item| (item.item_id.clone(), item.reel_id.clone()))
            .collect()
    }

    pub(super) fn layout(&self) -> io::Result<Vec<Vec<Frames>>> {
        let items: BTreeMap<_, _> = self.items.iter().map(|i| (&i.item_id, i)).collect();
        let mut placed = 0;
        let mut out = Vec::with_capacity(self.reels.len());
        for reel in &self.reels {
            let mut cursor = 0;
            let mut ranges = Vec::with_capacity(reel.item_ids.len());
            for id in &reel.item_ids {
                let item = items
                    .get(id)
                    .filter(|item| item.reel_id == reel.reel_id)
                    .ok_or_else(|| invalid("pack reel lists a foreign item"))?;
                if !ranges.is_empty() {
                    cursor += self.gap_frames();
                }
                let ([start, end], [from, to]) = (item.source_range, item.context_range);
                let begin = cursor;
                cursor += to - from;
                if !(0 <= from && from <= start && start < end && end <= to)
                    || to > self.source_frames
                    || item.source_sha256 != self.source_sha256
                    || item.reel_context_range != [begin, cursor]
                    || item.reel_target_range != [begin + start - from, begin + end - from]
                {
                    return Err(invalid(format!("pack item {id} has an invalid layout")));
                }
                ranges.push([from, to]);
            }
            if cursor != reel.frames
                || reel.duration_seconds != cursor as f64 / f64::from(self.sample_rate)
            {
                return Err(invalid("pack reel duration does not match its items"));
            }
            placed += ranges.len();
            out.push(ranges);
        }
        if placed != self.items.len() || items.len() != self.items.len() {
            return Err(invalid("pack items and reels do not match"));
        }
        Ok(out)
    }
}

impl MixPack {
    pub(super) fn matches_audio(&self, mix: AudioInfo) -> io::Result<()> {
        let declared = (self.sample_rate, self.channels, self.program_frames);
        matches_declared("mix", declared, mix)
    }

    pub(super) fn wavs(&self, dir: &Path) -> BTreeMap<String, PathBuf> {
        self.sections
            .iter()
            .map(|section| (section.section_id.clone(), dir.join(&section.wav)))
            .collect()
    }

    pub(super) fn media(&self, wavs: &BTreeMap<String, PathBuf>) -> io::Result<Vec<MediaSpec>> {
        self.sections
            .iter()
            .map(|section| {
                let [start, end] = section.program_range;
                let seconds = (end - start) as f64 / f64::from(self.sample_rate);
                if start < 0
                    || start >= end
                    || end > self.program_frames
                    || section.duration_seconds != seconds
                {
                    return Err(invalid("pack section range is invalid"));
                }
                media_spec(
                    &section.section_id,
                    &section.wav,
                    &section.wav_sha256,
                    section.mp4.as_deref(),
                    (self.sample_rate, self.channels, end - start),
                    section.mp4_duration_seconds,
                    wavs,
                )
            })
            .collect()
    }

    pub(super) fn item_media(&self) -> BTreeMap<String, String> {
        self.sections
            .iter()
            .map(|section| (section.section_id.clone(), section.section_id.clone()))
            .collect()
    }
}

fn encode_movie(
    stage: &Path,
    wav: &str,
    enabled: bool,
) -> io::Result<(Option<String>, Option<String>, Option<f64>)> {
    if !enabled {
        return Ok((None, None, None));
    }
    let relative = format!("{}.mp4", wav.trim_end_matches(".wav"));
    let path = stage.join(&relative);
    let encoder = super::ffmpeg()?;
    let seconds = encode_wav_mp4(&encoder, &stage.join(wav), &path)?;
    Ok((
        Some(relative),
        Some(hash_path(&path)?.to_hex()),
        Some(seconds),
    ))
}

fn parse_positive_f64(flag: &str, value: &str) -> io::Result<f64> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| invalid(format!("{flag} must be a positive finite number")))?;
    if !parsed.is_finite() || parsed <= 0.0 {
        return Err(invalid(format!("{flag} must be a positive finite number")));
    }
    Ok(parsed)
}

fn parse_nonnegative_f64(flag: &str, value: &str) -> io::Result<f64> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| invalid(format!("{flag} must be a non-negative finite number")))?;
    if !parsed.is_finite() || parsed < 0.0 {
        return Err(invalid(format!(
            "{flag} must be a non-negative finite number"
        )));
    }
    Ok(parsed)
}

fn drop_response_schema() -> Value {
    let hash = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pack_sha256", "verdicts"],
        "properties": {
            "pack_sha256": hash,
            "verdicts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_id", "segment_id", "source_range", "clip_wav_sha256", "class"],
                    "properties": {
                        "item_id": {"type": "string", "minLength": 1},
                        "segment_id": {"type": "string", "minLength": 1},
                        "source_range": {"type": "array", "minItems": 2, "maxItems": 2, "items": {"type": "integer", "minimum": 0}},
                        "clip_wav_sha256": hash,
                        "class": {"enum": ["silence", "noise", "staff", "breath", "performance", "unknown"]},
                        "heard_text": {"type": ["string", "null"]},
                        "confidence": {"enum": ["high", "medium", "low", null]},
                        "note": {"type": ["string", "null"]}
                    }
                }
            }
        }
    })
}

fn mix_response_schema() -> Value {
    let hash = json!({"type": "string", "pattern": "^[0-9a-f]{64}$"});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pack_sha256", "sections"],
        "properties": {
            "pack_sha256": hash,
            "sections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["section_id", "status", "findings"],
                    "properties": {
                        "section_id": {"type": "string", "minLength": 1},
                        "status": {"enum": ["pass", "findings", "unknown"]},
                        "findings": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["time_seconds", "category", "severity", "detail"],
                                "properties": {
                                    "time_seconds": {"type": "number", "minimum": 0},
                                    "category": {"enum": ["cut", "gap", "click", "retake", "noise", "se", "level", "missing", "other"]},
                                    "severity": {"enum": ["high", "mid", "low"]},
                                    "detail": {"type": "string", "minLength": 1}
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn load_drop_ledger(
    work: &Work,
    track: &Track,
    speaker: Option<&str>,
    edit: &Path,
) -> io::Result<(EditLedgerV3, Track)> {
    let bytes = read(edit)?;
    if track.voices.is_empty() {
        if speaker.is_some() {
            return Err(invalid("--speaker requires a multi-speaker track"));
        }
        let ledger = decode_edit_v3(std::str::from_utf8(&bytes).map_err(invalid)?)?;
        return Ok((ledger, track.clone()));
    }
    let slots = Script::load_with_cast(&track.script, work.cast())?.voice_slots()?;

    let ledgers = otohane_io::edit_v4::decode(&bytes, &slots)?;
    let chosen = match (speaker, track.voices.len()) {
        (Some(name), _) => name.to_owned(),
        (None, 1) => track
            .voices
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| invalid("missing voice speaker"))?,
        _ => return Err(invalid("multi-speaker pack drop requires --speaker")),
    };
    let voice = ledgers
        .get(&chosen)
        .ok_or_else(|| invalid(format!("unknown speaker {chosen} in edit")))?;
    let lane = track
        .lanes()
        .into_iter()
        .find(|lane| lane.speaker.as_deref() == Some(chosen.as_str()))
        .ok_or_else(|| invalid(format!("unknown speaker {chosen} in work")))?;
    Ok((voice.edit().clone(), lane))
}

struct PendingDrop {
    item_id: String,
    segment_id: String,
    source_range: Frames,
    context_range: Frames,
    clip_wav_sha256: String,
    protected: bool,
    reason: DropReasonV3,
    lines: Vec<String>,
    performance_lines: Vec<String>,
}

struct DropSegmentMeta {
    index: usize,
    span: Frames,
    protected: bool,
    reason: DropReasonV3,
    lines: Vec<String>,
    performance_lines: Vec<String>,
}

fn run_drop(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let work_dir = cursor.value().ok_or_else(|| invalid(HELP))?;
    let mut track_name: Option<String> = None;
    let mut speaker: Option<String> = None;
    let mut edit_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut cache_path: Option<PathBuf> = None;
    let mut context_sec: Option<f64> = None;
    let mut max_reel_sec: Option<f64> = None;
    let mut segments_filter: Vec<String> = Vec::new();
    let mut mp4 = false;

    while let Some(flag) = cursor.next() {
        let bare = !cursor.has_inline_value();
        match flag {
            "--mp4" if bare => {
                if mp4 {
                    return Err(invalid("duplicate --mp4"));
                }
                mp4 = true;
                continue;
            }
            "--track" => {
                if track_name.is_some() {
                    return Err(invalid("duplicate --track"));
                }
                track_name = Some(cursor.value().ok_or_else(|| invalid(HELP))?.to_owned());
            }
            "--speaker" => {
                if speaker.is_some() {
                    return Err(invalid("duplicate --speaker"));
                }
                speaker = Some(cursor.value().ok_or_else(|| invalid(HELP))?.to_owned());
            }
            "--edit" => {
                if edit_path.is_some() {
                    return Err(invalid("duplicate --edit"));
                }
                edit_path = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--out" => {
                if out_dir.is_some() {
                    return Err(invalid("duplicate --out"));
                }
                out_dir = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--cache" => {
                if cache_path.is_some() {
                    return Err(invalid("duplicate --cache"));
                }
                cache_path = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--context-sec" => {
                if context_sec.is_some() {
                    return Err(invalid("duplicate --context-sec"));
                }
                let raw = cursor.value().ok_or_else(|| invalid(HELP))?;
                context_sec = Some(parse_nonnegative_f64("--context-sec", raw)?);
            }
            "--max-reel-sec" => {
                if max_reel_sec.is_some() {
                    return Err(invalid("duplicate --max-reel-sec"));
                }
                let raw = cursor.value().ok_or_else(|| invalid(HELP))?;
                max_reel_sec = Some(parse_positive_f64("--max-reel-sec", raw)?);
            }
            "--segment" => {
                let id = cursor.value().ok_or_else(|| invalid(HELP))?;
                if segments_filter.iter().any(|s| s == id) {
                    return Err(invalid(format!("duplicate --segment {id}")));
                }
                segments_filter.push(id.to_owned());
            }
            other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
        }
    }

    let context_sec = context_sec.unwrap_or(DEFAULT_DROP_CONTEXT_SEC);
    let max_reel_sec = max_reel_sec.unwrap_or(DEFAULT_MAX_REEL_SEC);

    let track_name = track_name.ok_or_else(|| invalid(HELP))?;
    let edit_path = edit_path.ok_or_else(|| invalid(HELP))?;
    let base = fs::canonicalize(work_dir)?;
    let work = Work::load(&base)?;
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == track_name)
        .ok_or_else(|| invalid(format!("unknown track {track_name}")))?;
    let (ledger, lane) = load_drop_ledger(&work, track, speaker.as_deref(), &edit_path)?;
    let out_dir = WorkPaths::from_work(&work).drop_pack_dir(
        &track.name,
        lane.speaker.as_deref(),
        out_dir.as_deref(),
    );
    let binding = ledger.binding();
    if binding.work_id().as_str() != work.work_id
        || binding.track_id().as_str() != lane.name
        || binding.source_id().as_str()
            != otohane_io::snapshot::source_media_id(&lane.project_id, "edit")
    {
        return Err(invalid("指定した作品・トラックと台帳が一致しません"));
    }

    let explicit = !segments_filter.is_empty();
    let reusable = match &cache_path {
        Some(path) if path.try_exists()? && !explicit => {
            facts::reusable_facts(path, &lane.audio.edit, binding.sha256())?
        }
        _ => BTreeMap::new(),
    };

    let out = pack_destination(&out_dir, &[])?;
    if out.try_exists()? {
        return Err(invalid("pack output directory must be new"));
    }

    let source_sha = binding.sha256();
    let source_sha_hex = source_sha.to_hex();
    let sample_rate = binding.clock().rate().hz();
    let total_frames = binding.frame_count();
    let pad_frames = (context_sec * f64::from(sample_rate)).round() as i64;
    let gap_frames = (REEL_GAP_SEC * f64::from(sample_rate)).round() as i64;
    let max_reel_frames = (max_reel_sec * f64::from(sample_rate)).round() as i64;

    let mut drop_segments: BTreeMap<String, DropSegmentMeta> = BTreeMap::new();
    let mut ordered_ids = Vec::new();
    for (index, (segment, range)) in ledger.resolved_segments().enumerate() {
        if let SegmentKindV3::Drop {
            reason,
            content,
            lines,
            performance_lines,
            ..
        } = &segment.kind
        {
            let id = segment.id.as_str().to_owned();
            let protected =
                !performance_lines.is_empty() || matches!(content, Some(DropContent::Performance));
            ordered_ids.push(id.clone());
            drop_segments.insert(
                id,
                DropSegmentMeta {
                    index,
                    span: [range.start().value(), range.end().value()],
                    protected,
                    reason: *reason,
                    lines: lines.iter().map(|l| l.as_str().to_owned()).collect(),
                    performance_lines: performance_lines
                        .iter()
                        .map(|l| l.as_str().to_owned())
                        .collect(),
                },
            );
        }
    }

    let selected_ids: Vec<String> = if segments_filter.is_empty() {
        ordered_ids
    } else {
        for id in &segments_filter {
            if !drop_segments.contains_key(id) {
                return Err(invalid(format!("現行台帳に drop 区間 {id} がありません")));
            }
        }
        segments_filter
    };

    let mut pack_value = Value::Null;
    let mut pack_sha = String::new();

    publish_directory(&out, |stage| {
        let mut channels = 0u32;
        let mut pending = Vec::new();
        let mut cached_items = Vec::new();

        with_verified_audio(&lane.audio.edit, source_sha, |reader| {
            let info = reader.info();
            if info.frames != total_frames as u64 || info.sample_rate != sample_rate {
                return Err(invalid("台帳の音声時計が原音と一致しません"));
            }
            channels = info.channels;

            for seg_id in &selected_ids {
                let meta = &drop_segments[seg_id];
                let clip_wav_sha256 = hash_audio_range(reader, meta.span)?;
                let context_range = [
                    (meta.span[0] - pad_frames).max(0),
                    (meta.span[1] + pad_frames).min(total_frames),
                ];
                let key = FactKey {
                    source_sha256: source_sha_hex.clone(),
                    source_range: meta.span,
                    context_range,
                    clip_wav_sha256: clip_wav_sha256.clone(),
                };
                if let Some(&class) = reusable.get(&key) {
                    cached_items.push(CachedDropItem {
                        segment_id: seg_id.clone(),
                        source_range: meta.span,
                        clip_wav_sha256,
                        class,
                    });
                    continue;
                }
                pending.push(PendingDrop {
                    item_id: format!("drop-{:04}:{}", meta.index + 1, seg_id),
                    segment_id: seg_id.clone(),
                    source_range: meta.span,
                    context_range,
                    clip_wav_sha256,
                    protected: meta.protected,
                    reason: meta.reason,
                    lines: meta.lines.clone(),
                    performance_lines: meta.performance_lines.clone(),
                });
            }

            let mut groups: Vec<Vec<PendingDrop>> = Vec::new();
            let mut current: Vec<PendingDrop> = Vec::new();
            let mut current_frames: i64 = 0;
            for item in pending {
                let len = item.context_range[1] - item.context_range[0];
                let added = if current.is_empty() {
                    len
                } else {
                    gap_frames + len
                };
                if !current.is_empty() && current_frames + added > max_reel_frames {
                    groups.push(std::mem::take(&mut current));
                    current_frames = len;
                    current.push(item);
                } else {
                    current_frames += added;
                    current.push(item);
                }
            }
            if !current.is_empty() {
                groups.push(current);
            }

            let mut reels = Vec::new();
            let mut items = Vec::new();
            if !groups.is_empty() {
                fs::create_dir_all(stage.join("reels"))?;
            }
            let rate_f = f64::from(sample_rate);
            for (reel_idx, group) in groups.into_iter().enumerate() {
                let reel_id = format!("reel-{:03}", reel_idx + 1);
                let wav_rel = format!("reels/{reel_id}.wav");
                let wav_abs = stage.join(&wav_rel);
                let ranges: Vec<Frames> = group.iter().map(|item| item.context_range).collect();
                write_audio_ranges(
                    BufWriter::new(fs::File::create_new(&wav_abs)?),
                    reader,
                    &ranges,
                    gap_frames,
                )?;
                let wav_sha256 = hash_path(&wav_abs)?.to_hex();
                let (mp4_rel, mp4_sha256, mp4_duration_seconds) =
                    encode_movie(stage, &wav_rel, mp4)?;

                let mut cursor_frame = 0i64;
                let mut item_ids = Vec::with_capacity(group.len());
                for (i, item) in group.into_iter().enumerate() {
                    if i > 0 {
                        cursor_frame += gap_frames;
                    }
                    let ctx_len = item.context_range[1] - item.context_range[0];
                    let reel_ctx_start = cursor_frame;
                    let reel_ctx_end = cursor_frame + ctx_len;
                    let target_offset = item.source_range[0] - item.context_range[0];
                    let target_len = item.source_range[1] - item.source_range[0];
                    let reel_tgt_start = reel_ctx_start + target_offset;
                    let reel_tgt_end = reel_tgt_start + target_len;
                    cursor_frame = reel_ctx_end;
                    item_ids.push(item.item_id.clone());
                    items.push(DropPackItem {
                        item_id: item.item_id,
                        segment_id: item.segment_id,
                        speaker: lane.speaker.clone(),
                        source_sha256: source_sha_hex.clone(),
                        source_range: item.source_range,
                        context_range: item.context_range,
                        clip_wav_sha256: item.clip_wav_sha256,
                        reel_id: reel_id.clone(),
                        reel_wav: wav_rel.clone(),
                        reel_context_range: [reel_ctx_start, reel_ctx_end],
                        reel_target_range: [reel_tgt_start, reel_tgt_end],
                        reel_context_seconds: [
                            reel_ctx_start as f64 / rate_f,
                            reel_ctx_end as f64 / rate_f,
                        ],
                        reel_target_seconds: [
                            reel_tgt_start as f64 / rate_f,
                            reel_tgt_end as f64 / rate_f,
                        ],
                        protected: item.protected,
                        reason: item.reason,
                        lines: item.lines,
                        performance_lines: item.performance_lines,
                    });
                }
                reels.push(DropReel {
                    reel_id,
                    wav: wav_rel,
                    wav_sha256,
                    mp4: mp4_rel,
                    mp4_sha256,
                    mp4_duration_seconds,
                    sample_rate,
                    channels,
                    frames: cursor_frame,
                    duration_seconds: cursor_frame as f64 / rate_f,
                    item_ids,
                });
            }

            write_json(&stage.join("response.schema.json"), &drop_response_schema())?;
            write_json(&stage.join("timetable.json"), &items)?;
            fs::write(
                stage.join("instructions.txt"),
                "各リールを最初から最後まで両チャンネルで聴取し、timetable.json の各対象区間（reel_target_seconds）の内容を silence / noise / staff / breath / performance / unknown のいずれかで分類してください。前後の文脈（reel_context_seconds）は判断の補助として聴いてください。確信が持てない場合は無理に断定せず unknown を返してください。pack.sha256 の値を pack_sha256 に入れ、担当した区間だけを response.schema.json に従う JSON 一つとして最終回答にしてください。判定はこの最終回答とログの聴取範囲から照合します。\n",
            )?;

            let files = inventory(stage)?;
            let pack = DropPack {
                schema: DROP_PACK_SCHEMA.into(),
                work_id: work.work_id.clone(),
                track_id: lane.name.clone(),
                speaker: lane.speaker.clone(),
                source_sha256: source_sha_hex.clone(),
                sample_rate,
                channels,
                source_frames: total_frames,
                context_seconds: context_sec,
                max_reel_seconds: max_reel_sec,
                gap_seconds: REEL_GAP_SEC,
                reels,
                items,
                cached_items,
                files,
            };
            let pack_bytes = serde_json::to_vec_pretty(&pack).map_err(invalid)?;
            pack_sha = sha256_hex(&pack_bytes);
            fs::write(stage.join("pack.json"), &pack_bytes)?;
            fs::write(stage.join("pack.sha256"), &pack_sha)?;
            pack_value = serde_json::to_value(&pack).map_err(invalid)?;
            Ok(())
        })
    })?;

    Ok(json!({
        "schema": DROP_PACK_SCHEMA,
        "pack": out,
        "pack_sha256": pack_sha,
        "reels": pack_value["reels"].as_array().map_or(0, Vec::len),
        "pending_count": pack_value["items"].as_array().map_or(0, Vec::len),
        "cached_count": pack_value["cached_items"].as_array().map_or(0, Vec::len),
    }))
}

pub(super) struct SealedMix {
    pub path: PathBuf,
    pub dir: PathBuf,
    pub build_id: String,
    pub mix_sha: ContentHash,
    pub receipt: build_report::BuildReceipt,
}

pub(super) fn load_sealed_mix(report: &Path) -> io::Result<SealedMix> {
    let report = fs::canonicalize(report)?;
    let dir = report
        .parent()
        .ok_or_else(|| invalid("report path has no parent directory"))?
        .to_path_buf();
    if report.file_name().and_then(|n| n.to_str()) == Some("mix-report.json") {
        let bytes = read(&report)?;
        let seal = ContentHash::of(&bytes);
        if read(&dir.join("mix-report.sha256"))? != seal.to_hex().as_bytes() {
            return Err(invalid("mix report digest mismatch"));
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(invalid)?;
        let source = Path::new(
            value["source_report"]
                .as_str()
                .ok_or_else(|| invalid("missing source_report"))?,
        );
        if value["schema"] != "otohane.mix.v1" || value["preview"] != false {
            return Err(invalid("pack mix requires a full mix report"));
        }
        let build_report::VerifiedReport {
            build,
            mix_sha256: dry,
            receipt,
            ..
        } = build_report::VerifiedReport::read(source)?;
        if value["build_id"] != build.to_hex() || value["source_mix_sha256"] != dry.to_hex() {
            return Err(invalid("source build mismatch"));
        }
        let path = dir.join("mix.wav");
        let mix_sha = hash_path(&path)?;
        if value["render"]["wavs"]["mix"]["wav"]["wav_sha256"] != mix_sha.to_hex() {
            return Err(invalid("finished mix SHA mismatch"));
        }
        return Ok(SealedMix {
            path,
            dir: source.parent().unwrap_or(Path::new(".")).to_path_buf(),
            build_id: build.to_hex(),
            mix_sha,
            receipt,
        });
    }
    if report.file_name().and_then(|n| n.to_str()) != Some(build_report::REPORT_FILE) {
        return Err(invalid(
            "expected build-report.json or mix-report.json path",
        ));
    }
    let build_report::VerifiedReport {
        build,
        mix_sha256: mix_sha,
        receipt,
        ..
    } = build_report::VerifiedReport::read(&report)?;
    Ok(SealedMix {
        path: dir.join("mix.wav"),
        dir,
        build_id: BuildId::to_hex(build),
        mix_sha,
        receipt,
    })
}

fn find_build_script(dir: &Path) -> Option<PathBuf> {
    let compiled = dir.join("script/active/script.yaml");
    if compiled.is_file() {
        return Some(compiled);
    }
    let plain = dir.join("script.txt");
    if plain.is_file() {
        return Some(plain);
    }
    None
}

fn split_with_overlap(
    start: i64,
    end: i64,
    section_frames: i64,
    overlap_frames: i64,
) -> Vec<Frames> {
    let step = (section_frames - overlap_frames).max(1);
    let mut out = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let seg_end = cursor + section_frames.min(end - cursor);
        out.push([cursor, seg_end]);
        if seg_end == end {
            break;
        }
        cursor += step;
    }
    out
}

fn pcm_equal_range(
    left: &mut AudioReader,
    right: &mut AudioReader,
    left_start: i64,
    right_start: i64,
    frames: i64,
) -> io::Result<bool> {
    left.seek_frame(left_start as u64)?;
    right.seek_frame(right_start as u64)?;
    let channels = left.info().channels as usize;
    let mut buf_l = vec![0.0; 4096 * channels];
    let mut buf_r = vec![0.0; 4096 * channels];
    let mut remaining = frames;
    while remaining > 0 {
        let chunk = remaining.min(4096) as usize;
        let samples = chunk * channels;
        let rl = left.read_frames(&mut buf_l[..samples])?;
        let rr = right.read_frames(&mut buf_r[..samples])?;
        if rl != chunk || rr != chunk {
            return Ok(false);
        }
        if buf_l[..samples] != buf_r[..samples] {
            return Ok(false);
        }
        remaining -= chunk as i64;
    }
    Ok(true)
}

#[derive(Clone, Debug)]
struct TimelineSlice {
    key: (String, Frames),
    program: Frames,
}

fn timeline_slices(mix: &SealedMix) -> io::Result<Vec<TimelineSlice>> {
    Ok(published_voice_spans(mix)?
        .into_iter()
        .filter(|span| span.program[1] > span.program[0] && span.source[1] > span.source[0])
        .map(|span| {
            let speaker = span.speaker.unwrap_or_else(|| "voice".into());
            TimelineSlice {
                key: (speaker, span.source),
                program: span.program,
            }
        })
        .collect())
}

fn diff_ranges(
    prev: &SealedMix,
    cur: &SealedMix,
    prev_reader: &mut AudioReader,
    cur_reader: &mut AudioReader,
) -> io::Result<Vec<Frames>> {
    if prev.mix_sha == cur.mix_sha {
        return Ok(Vec::new());
    }
    let prev_info = prev_reader.info();
    let cur_info = cur_reader.info();
    let cur_total = cur_info.frames as i64;
    if prev_info.sample_rate != cur_info.sample_rate || prev_info.channels != cur_info.channels {
        return Ok(vec![[0, cur_total]]);
    }

    let prev_slices = timeline_slices(prev)?;
    let cur_slices = timeline_slices(cur)?;
    let mut unchanged: Vec<Frames> = Vec::new();
    let mut seams = Vec::new();

    if !prev_slices.is_empty() && !cur_slices.is_empty() {
        let mut kept: Vec<(Frames, Frames)> = Vec::new();
        let mut prev_by_key: BTreeMap<(String, Frames), Vec<Frames>> = BTreeMap::new();
        for s in prev_slices {
            prev_by_key.entry(s.key).or_default().push(s.program);
        }
        for s in cur_slices {
            let cur_len = s.program[1] - s.program[0];
            if let Some(candidates) = prev_by_key.get(&s.key) {
                for &prev_prog in candidates {
                    if prev_prog[1] - prev_prog[0] == cur_len
                        && pcm_equal_range(
                            prev_reader,
                            cur_reader,
                            prev_prog[0],
                            s.program[0],
                            cur_len,
                        )?
                    {
                        unchanged.push(s.program);
                        kept.push((s.program, prev_prog));
                        break;
                    }
                }
            }
        }
        let (moved, gaps) = compare_joins(kept, prev_info.frames as i64, cur_total);
        seams = moved;
        for (gap, prev_start) in gaps {
            if pcm_equal_range(prev_reader, cur_reader, prev_start, gap[0], gap[1] - gap[0])? {
                unchanged.push(gap);
            }
        }
    } else {
        let block = (i64::from(cur_info.sample_rate) / 50).max(1);
        let common = (prev_info.frames.min(cur_info.frames)) as i64;
        let mut pos = 0i64;
        while pos < common {
            let len = block.min(common - pos);
            if pcm_equal_range(prev_reader, cur_reader, pos, pos, len)? {
                unchanged.push([pos, pos + len]);
            }
            pos += len;
        }
    }

    let mut changed = subtract(vec![[0, cur_total]], unchanged);
    let margin = i64::from(cur_info.sample_rate) / 2;
    changed.extend(
        seams
            .into_iter()
            .map(|at| [(at - margin).max(0), (at + margin).min(cur_total)]),
    );
    Ok(merge_ranges(changed))
}

fn compare_joins(
    mut kept: Vec<(Frames, Frames)>,
    prev_total: i64,
    cur_total: i64,
) -> (Vec<i64>, Vec<(Frames, i64)>) {
    kept.sort_unstable();
    kept.push(([cur_total; 2], [prev_total; 2]));
    let mut seams = Vec::new();
    let mut gaps = Vec::new();
    let mut end = (0, 0);
    for (current, previous) in kept {
        if previous[0] - current[0] != end.1 - end.0 {
            seams.extend([end.0, current[0]]);
        } else if current[0] > end.0 {
            gaps.push(([end.0, current[0]], end.1));
        }
        if current[1] >= end.0 {
            end = (current[1], previous[1]);
        }
    }
    (seams, gaps)
}

fn script_excerpt_for_range(
    text: &str,
    voice_spans: &[VoiceSpan],
    range: Frames,
    total_frames: i64,
) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }
    let hit_ids: BTreeSet<&str> = voice_spans
        .iter()
        .filter(|span| overlaps(span.program, range))
        .filter_map(|span| span.utterance_id.as_deref())
        .collect();
    let matched: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| hit_ids.iter().any(|id| line.contains(id)))
        .collect();
    if !matched.is_empty() {
        return Some(matched.join("\n"));
    }
    let start_ratio = range[0] as f64 / total_frames as f64;
    let end_ratio = range[1] as f64 / total_frames as f64;
    let n = lines.len();
    let first = ((start_ratio * n as f64).floor() as usize).saturating_sub(2);
    let last = (((end_ratio * n as f64).ceil() as usize) + 2).min(n);
    Some(lines[first..last].join("\n"))
}

fn run_mix(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let mut build_report_path: Option<PathBuf> = None;
    let mut diff_from: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut section_sec: Option<f64> = None;
    let mut overlap_sec: Option<f64> = None;
    let mut context_sec: Option<f64> = None;
    let mut explicit_script: Option<PathBuf> = None;
    let mut no_script = false;
    let mut mp4 = false;

    while let Some(flag) = cursor.next() {
        let bare = !cursor.has_inline_value();
        match flag {
            "--no-script" if bare => {
                if no_script {
                    return Err(invalid("duplicate --no-script"));
                }
                no_script = true;
                continue;
            }
            "--mp4" if bare => {
                if mp4 {
                    return Err(invalid("duplicate --mp4"));
                }
                mp4 = true;
                continue;
            }
            "--build-report" | "--mix-report" => {
                if build_report_path.is_some() {
                    return Err(invalid("duplicate --build-report"));
                }
                build_report_path =
                    Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--diff-from" => {
                if diff_from.is_some() {
                    return Err(invalid("duplicate --diff-from"));
                }
                diff_from = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--out" => {
                if out_dir.is_some() {
                    return Err(invalid("duplicate --out"));
                }
                out_dir = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            "--section-sec" => {
                if section_sec.is_some() {
                    return Err(invalid("duplicate --section-sec"));
                }
                let raw = cursor.value().ok_or_else(|| invalid(HELP))?;
                section_sec = Some(parse_positive_f64("--section-sec", raw)?);
            }
            "--overlap-sec" => {
                if overlap_sec.is_some() {
                    return Err(invalid("duplicate --overlap-sec"));
                }
                let raw = cursor.value().ok_or_else(|| invalid(HELP))?;
                overlap_sec = Some(parse_nonnegative_f64("--overlap-sec", raw)?);
            }
            "--context-sec" => {
                if context_sec.is_some() {
                    return Err(invalid("duplicate --context-sec"));
                }
                let raw = cursor.value().ok_or_else(|| invalid(HELP))?;
                context_sec = Some(parse_nonnegative_f64("--context-sec", raw)?);
            }
            "--script" => {
                if explicit_script.is_some() {
                    return Err(invalid("duplicate --script"));
                }
                explicit_script = Some(PathBuf::from(cursor.value().ok_or_else(|| invalid(HELP))?));
            }
            other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
        }
    }

    let section_sec = section_sec.unwrap_or(DEFAULT_SECTION_SEC);
    let overlap_sec = overlap_sec.unwrap_or(DEFAULT_OVERLAP_SEC);
    let context_sec = context_sec.unwrap_or(DEFAULT_DIFF_CONTEXT_SEC);

    if no_script && explicit_script.is_some() {
        return Err(invalid("--no-script conflicts with --script"));
    }
    if overlap_sec >= section_sec {
        return Err(invalid("--overlap-sec must be less than --section-sec"));
    }
    let build_report_path = build_report_path.ok_or_else(|| invalid(HELP))?;
    let out_dir = out_dir.ok_or_else(|| invalid(HELP))?;

    let current = load_sealed_mix(&build_report_path)?;
    let previous = diff_from.as_deref().map(load_sealed_mix).transpose()?;
    let mut protected_roots: Vec<&Path> = vec![current.dir.as_path()];
    if let Some(report_dir) = current.path.parent() {
        protected_roots.push(report_dir);
    }
    if let Some(prev) = &previous {
        protected_roots.push(prev.dir.as_path());
        if let Some(report_dir) = prev.path.parent() {
            protected_roots.push(report_dir);
        }
    }
    let out = pack_destination(&out_dir, &protected_roots)?;
    if out.try_exists()? {
        return Err(invalid("pack output directory must be new"));
    }

    let script_path = if no_script {
        None
    } else {
        explicit_script.or_else(|| find_build_script(&current.dir))
    };
    let script = script_path
        .map(|path| {
            let bytes = read(&path)?;
            let sha256 = sha256_hex(&bytes);
            let text =
                String::from_utf8(bytes).map_err(|_| invalid("script file must be UTF-8"))?;
            Ok::<_, io::Error>((sha256, text, published_voice_spans(&current)?))
        })
        .transpose()?;

    let mut pack_sha = String::new();
    let mut section_count = 0usize;
    let mut unchanged = false;

    publish_directory(&out, |stage| {
        let mut info = AudioInfo {
            frames: 0,
            sample_rate: 0,
            channels: 0,
            format: 0,
        };
        let mut ranges: Vec<Frames> = Vec::new();

        with_verified_audio(&current.path, current.mix_sha, |cur_reader| {
            info = cur_reader.info();
            let total_frames = info.frames as i64;
            let section_frames = (section_sec * f64::from(info.sample_rate)).round() as i64;
            if section_frames == 0 {
                return Err(invalid("--section-sec must round to at least one frame"));
            }
            let overlap_frames = (overlap_sec * f64::from(info.sample_rate)).round() as i64;
            let context_frames = (context_sec * f64::from(info.sample_rate)).round() as i64;

            if let Some(prev) = &previous {
                let raw_diff = with_verified_audio(&prev.path, prev.mix_sha, |prev_reader| {
                    diff_ranges(prev, &current, prev_reader, cur_reader)
                })?;
                if raw_diff.is_empty() {
                    unchanged = true;
                } else {
                    let expanded: Vec<Frames> = raw_diff
                        .into_iter()
                        .map(|[a, b]| {
                            [
                                (a - context_frames).max(0),
                                (b + context_frames).min(total_frames),
                            ]
                        })
                        .collect();
                    for [a, b] in merge_ranges(expanded) {
                        ranges.extend(split_with_overlap(a, b, section_frames, overlap_frames));
                    }
                }
            } else {
                ranges = split_with_overlap(0, total_frames, section_frames, overlap_frames);
            }

            let mut sections = Vec::with_capacity(ranges.len());
            if !ranges.is_empty() {
                fs::create_dir_all(stage.join("sections"))?;
            }
            let rate_f = f64::from(info.sample_rate);
            for (index, &range) in ranges.iter().enumerate() {
                let [start, end] = range;
                let section_id = format!("section-{:03}", index + 1);
                let wav_rel = format!("sections/{section_id}.wav");
                let wav_abs = stage.join(&wav_rel);
                write_audio_ranges(
                    BufWriter::new(fs::File::create_new(&wav_abs)?),
                    cur_reader,
                    &[range],
                    0,
                )?;
                let wav_sha256 = hash_path(&wav_abs)?.to_hex();
                let (mp4_rel, mp4_sha256, mp4_duration_seconds) =
                    encode_movie(stage, &wav_rel, mp4)?;
                let excerpt = script.as_ref().and_then(|(_, text, voice_spans)| {
                    script_excerpt_for_range(text, voice_spans, range, total_frames)
                });
                let script_file = if let Some(ref body) = excerpt {
                    let rel = format!("sections/{section_id}.script.txt");
                    fs::write(stage.join(&rel), body)?;
                    Some(rel)
                } else {
                    None
                };
                sections.push(MixSection {
                    section_id,
                    wav: wav_rel,
                    wav_sha256,
                    mp4: mp4_rel,
                    mp4_sha256,
                    mp4_duration_seconds,
                    program_range: range,
                    program_seconds: [start as f64 / rate_f, end as f64 / rate_f],
                    duration_seconds: (end - start) as f64 / rate_f,
                    script_file,
                    script_excerpt: excerpt,
                });
            }
            section_count = sections.len();

            write_json(&stage.join("response.schema.json"), &mix_response_schema())?;
            fs::write(
                stage.join("instructions.txt"),
                "各セクション音声を最初から最後まで両チャンネルで聴取し、添付の台本抜粋と照合して、編集上の不自然さや瑕疵を response.schema.json に従う JSON で報告してください。pack.sha256 の値を pack_sha256 に入れ、担当したセクションだけの JSON 一つを最終回答にしてください。時刻は各セクション内の秒数で、終端は含みません。指摘がなければ pass、あれば findings です。聴けなかった区間は推測せず status: unknown と返してください。\n",
            )?;

            let files = inventory(stage)?;
            let pack = MixPack {
                schema: MIX_PACK_SCHEMA.into(),
                build_id: current.build_id.clone(),
                mix_sha256: current.mix_sha.to_hex(),
                timeline_sha256: current.receipt.timeline_sha256.clone(),
                sample_rate: info.sample_rate,
                channels: info.channels,
                program_frames: total_frames,
                section_seconds: section_sec,
                overlap_seconds: overlap_sec,
                diff_from_build_id: previous.as_ref().map(|p| p.build_id.clone()),
                diff_from_mix_sha256: previous.as_ref().map(|p| p.mix_sha.to_hex()),
                script_sha256: script.as_ref().map(|(sha256, _, _)| sha256.clone()),
                unchanged,
                sections,
                files,
            };
            let pack_bytes = serde_json::to_vec_pretty(&pack).map_err(invalid)?;
            pack_sha = sha256_hex(&pack_bytes);
            fs::write(stage.join("pack.json"), &pack_bytes)?;
            fs::write(stage.join("pack.sha256"), &pack_sha)?;
            Ok(())
        })
    })?;

    Ok(json!({
        "schema": MIX_PACK_SCHEMA,
        "pack": out,
        "pack_sha256": pack_sha,
        "build_id": current.build_id,
        "mix_sha256": current.mix_sha.to_hex(),
        "unchanged": unchanged,
        "sections": section_count,
    }))
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let (sub, tail) = args.split_first().ok_or_else(|| invalid(HELP))?;
    match sub.as_str() {
        "asr" => asr::run(tail),
        "drop" => run_drop(tail),
        "mix" => run_mix(tail),
        _ => Err(invalid(HELP)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_with_overlap_covers_entire_duration_with_configured_overlap() {
        let rate = 48_000i64;
        let total = 25 * 60 * rate;
        let sections = split_with_overlap(0, total, 12 * 60 * rate, 30 * rate);
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[0], [0, 12 * 60 * rate]);
        assert_eq!(
            sections[1],
            [11 * 60 * rate + 30 * rate, 23 * 60 * rate + 30 * rate]
        );
        assert_eq!(sections[2], [23 * 60 * rate, total]);
        assert_eq!(sections[0][1] - sections[1][0], 30 * rate);
        assert_eq!(sections[1][1] - sections[2][0], 30 * rate);
        for [a, b] in &sections {
            assert!(b - a <= 12 * 60 * rate);
        }
    }

    #[test]
    fn a_range_no_longer_than_a_section_stays_whole() {
        assert!(split_with_overlap(5, 5, 10, 2).is_empty());
        for section_frames in [10, 11, i64::MAX] {
            assert_eq!(split_with_overlap(5, 15, section_frames, 2), [[5, 15]]);
        }
        assert_eq!(split_with_overlap(5, 16, 10, 2), [[5, 15], [13, 16]]);
    }

    #[test]
    fn excerpts_without_utterance_ids_follow_the_position_in_the_mix() {
        let excerpt = |text: &str, range: Frames| script_excerpt_for_range(text, &[], range, 60);
        let text = "1\n2\n3\n4\n5\n6\n";
        for (range, expected) in [
            ([0, 20], "1\n2\n3\n4"),
            ([20, 41], "1\n2\n3\n4\n5\n6"),
            ([59, 60], "4\n5\n6"),
        ] {
            assert_eq!(excerpt(text, range).as_deref(), Some(expected));
        }
        assert_eq!(excerpt("only", [59, 60]).as_deref(), Some("only"));
        assert_eq!(excerpt("", [0, 60]), None);
    }

    #[test]
    fn removing_audio_between_unchanged_clips_marks_the_new_join() {
        let removed = vec![([0, 10], [0, 10]), ([10, 20], [20, 30])];
        assert_eq!(compare_joins(removed, 30, 20), (vec![10, 10], vec![]));
        let untouched = vec![([0, 10], [0, 10]), ([15, 20], [15, 20])];
        assert_eq!(
            compare_joins(untouched, 20, 20),
            (vec![], vec![([10, 15], 10)])
        );
        let tail_removed = vec![([0, 10], [0, 10])];
        assert_eq!(compare_joins(tail_removed, 30, 10).0, vec![10, 10]);
    }

    fn write_sealed_build(dir: &Path, build_id: &str, timeline: &Value) -> PathBuf {
        fs::create_dir_all(dir).expect("create build dir");
        let mix_path = dir.join("mix.wav");
        let frames = timeline["program_frames"].as_i64().unwrap_or(48_000);
        let mut wav = otohane_audio::output::wav::float_wave_header(2, 48_000, frames)
            .expect("float_wave_header");
        wav.resize(wav.len() + (frames as usize) * 2 * 4, 0);
        fs::write(&mix_path, wav).expect("write mix.wav");
        let mix_sha = hash_path(&mix_path).expect("hash mix").to_hex();
        let timeline_bytes = serde_json::to_vec(timeline).expect("serialize timeline");
        let timeline_sha = sha256_hex(&timeline_bytes);
        fs::write(dir.join("timeline.json"), timeline_bytes).expect("write timeline");
        let receipt = json!({
            "build_id": build_id,
            "snapshot_sha256": "11".repeat(32),
            "analysis_id": "22".repeat(32),
            "decisions_sha256": "33".repeat(32),
            "timeline_sha256": timeline_sha,
            "status": "complete",
            "gain": {"median_lufs": -23.0, "common_gain_db": 0.0, "tracks": {}},
            "reasons": [],
            "checks": {},
            "output_wav_sha256": {"mix": mix_sha}
        });
        let report_bytes = serde_json::to_vec_pretty(&receipt).expect("serialize receipt");
        let report_sha = sha256_hex(&report_bytes);
        let report_path = dir.join("build-report.json");
        fs::write(&report_path, &report_bytes).expect("write report");
        fs::write(dir.join("build-report.sha256"), &report_sha).expect("write report sha");
        report_path
    }

    #[test]
    fn regression_mix_rejects_subframe_sections() {
        let root = tempfile::tempdir().unwrap();
        let id = "ab".repeat(32);
        let report = write_sealed_build(&root.path().join(&id), &id, &json!({"program_frames": 4}));
        let out = root.path().join("pack");
        let error = run_mix(&[
            "--build-report".into(),
            report.display().to_string(),
            "--out".into(),
            out.display().to_string(),
            "--section-sec".into(),
            "0.000001".into(),
            "--overlap-sec".into(),
            "0".into(),
        ])
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "--section-sec must round to at least one frame"
        );
        assert!(!out.exists());
    }

    #[test]
    fn pack_and_reconcile_preserve_flag_error_precedence() {
        use crate::pass::listening::reconcile;
        for (command, expected) in [
            (
                "mix --mix-report x --mix-report",
                "duplicate --build-report",
            ),
            (
                "mix --section-sec bad --bad",
                "--section-sec must be a positive finite number",
            ),
            ("mix --script", HELP),
            ("drop w --track t --track", "duplicate --track"),
            ("drop w --track", HELP),
            ("reconcile --pack x --pack", "duplicate --pack"),
            (
                "reconcile --mix-report x --build-report",
                "duplicate --build-report",
            ),
            ("reconcile --post-mix-asr", reconcile::HELP),
        ] {
            let args: Vec<_> = command.split_whitespace().map(String::from).collect();
            let result = if args[0] == "reconcile" {
                reconcile::run(&args[1..])
            } else {
                run(&args)
            };
            assert_eq!(result.unwrap_err().to_string(), expected, "{command}");
        }
    }

    #[test]
    fn pack_drop_and_mix_reject_duplicate_flags() {
        for dup_drop in [
            vec![
                "drop", "w", "--track", "Tr1", "--edit", "e.json", "--mp4", "--mp4",
            ],
            vec![
                "drop",
                "w",
                "--track",
                "Tr1",
                "--edit",
                "e.json",
                "--context-sec",
                "1",
                "--context-sec",
                "2",
            ],
            vec![
                "drop",
                "w",
                "--track",
                "Tr1",
                "--edit",
                "e.json",
                "--max-reel-sec",
                "60",
                "--max-reel-sec",
                "120",
            ],
        ] {
            let args: Vec<String> = dup_drop.into_iter().map(str::to_owned).collect();
            let err = run(&args).expect_err("expected duplicate flag error");
            assert!(err.to_string().contains("duplicate"), "{err}");
        }

        for dup_mix in [
            vec![
                "mix",
                "--build-report",
                "b.json",
                "--out",
                "o",
                "--mp4",
                "--mp4",
            ],
            vec![
                "mix",
                "--build-report",
                "b.json",
                "--out",
                "o",
                "--no-script",
                "--no-script",
            ],
            vec![
                "mix",
                "--build-report",
                "b.json",
                "--out",
                "o",
                "--section-sec",
                "60",
                "--section-sec",
                "120",
            ],
            vec![
                "mix",
                "--build-report",
                "b.json",
                "--out",
                "o",
                "--overlap-sec",
                "5",
                "--overlap-sec",
                "10",
            ],
            vec![
                "mix",
                "--build-report",
                "b.json",
                "--out",
                "o",
                "--context-sec",
                "1",
                "--context-sec",
                "2",
            ],
        ] {
            let args: Vec<String> = dup_mix.into_iter().map(str::to_owned).collect();
            let err = run(&args).expect_err("expected duplicate flag error");
            assert!(err.to_string().contains("duplicate"), "{err}");
        }
    }

    #[test]
    fn pack_mix_protects_mix_report_dir_and_diff_from_dir() {
        let root = tempfile::tempdir().expect("tempdir");
        let build_id_a = "aa".repeat(32);
        let build_id_b = "bb".repeat(32);
        let build_a = root.path().join(&build_id_a);
        let build_b = root.path().join(&build_id_b);
        let timeline = json!({
            "schema": "otohane.timeline.v2",
            "program_frames": 48_000,
            "items": [],
            "seams": [],
            "se": []
        });
        let report_a = write_sealed_build(&build_a, &build_id_a, &timeline);
        let report_b = write_sealed_build(&build_b, &build_id_b, &timeline);

        let mix_dir = root.path().join("finished-mix");
        fs::create_dir(&mix_dir).expect("create mix_dir");
        fs::write(
            mix_dir.join("mix.wav"),
            fs::read(build_a.join("mix.wav")).expect("read mix.wav"),
        )
        .expect("write mix.wav");
        let mix_sha = hash_path(&mix_dir.join("mix.wav"))
            .expect("hash mix")
            .to_hex();
        let mix_report_doc = json!({
            "schema": "otohane.mix.v1",
            "preview": false,
            "source_report": report_a,
            "build_id": build_id_a,
            "source_mix_sha256": mix_sha,
            "render": {"wavs": {"mix": {"wav": {"wav_sha256": mix_sha}}}}
        });
        let mix_report_bytes = serde_json::to_vec_pretty(&mix_report_doc).expect("serialize mix");
        let mix_report_path = mix_dir.join("mix-report.json");
        fs::write(&mix_report_path, &mix_report_bytes).expect("write mix-report.json");
        fs::write(
            mix_dir.join("mix-report.sha256"),
            sha256_hex(&mix_report_bytes),
        )
        .expect("write mix-report.sha256");

        assert!(run(&[
            "mix".into(),
            "--mix-report".into(),
            mix_report_path.display().to_string(),
            "--no-script".into(),
            "--out".into(),
            mix_dir.join("sub").join("pack").display().to_string(),
        ])
        .is_err());
        assert!(!mix_dir.join("sub").exists());

        assert!(run(&[
            "mix".into(),
            "--build-report".into(),
            report_a.display().to_string(),
            "--diff-from".into(),
            report_b.display().to_string(),
            "--no-script".into(),
            "--out".into(),
            build_b.join("sub").join("pack").display().to_string(),
        ])
        .is_err());
        assert!(!build_b.join("sub").exists());
    }

    #[test]
    fn multi_speaker_lanes_select_script_lines_and_locate_findings() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = |name: &str| root.path().join(name).display().to_string();
        let build_id = "aa".repeat(32);
        let clip = |id: &str, source: [i64; 2], program: [i64; 2]| {
            json!({
                "segment": format!("{id}/0"), "utterance_id": id, "block_id": id, "role": "lead",
                "source": source, "program": program,
            })
        };
        let report = write_sealed_build(
            &root.path().join(&build_id),
            &build_id,
            &json!({
                "schema": "otohane.timeline.v3",
                "program_frames": 48_000,
                "lanes": {
                    "a": {"clips": [clip("b0001", [100, 24_100], [0, 24_000])]},
                    "b": {"clips": [clip("b0003", [500, 20_500], [28_000, 48_000])]},
                },
            }),
        )
        .display()
        .to_string();
        fs::write(path("script.txt"), "b0001 first\nb0002 cut\nb0003 last\n").expect("script");
        let pack = path("mix-pack");
        run(&[
            "mix".into(),
            "--build-report".into(),
            report.clone(),
            "--script".into(),
            path("script.txt"),
            "--section-sec".into(),
            "0.5".into(),
            "--overlap-sec".into(),
            "0".into(),
            "--out".into(),
            pack.clone(),
        ])
        .expect("pack mix");
        let packed: Value =
            serde_json::from_slice(&read(&Path::new(&pack).join("pack.json")).expect("pack.json"))
                .expect("parse pack.json");
        let excerpts: Vec<_> = packed["sections"]
            .as_array()
            .expect("sections")
            .iter()
            .map(|section| &section["script_excerpt"])
            .collect();
        assert_eq!(excerpts, ["b0001 first", "b0003 last"]);

        fs::write(
            path("verdicts.json"),
            serde_json::to_vec(&json!({
                "pack_sha256": fs::read_to_string(Path::new(&pack).join("pack.sha256"))
                    .expect("pack.sha256")
                    .trim(),
                "sections": [
                    {"section_id": "section-001", "status": "pass", "findings": []},
                    {"section_id": "section-002", "status": "findings", "findings": [
                        {"time_seconds": 0.25, "category": "noise", "severity": "mid", "detail": "x"},
                    ]},
                ],
            }))
            .expect("serialize verdicts"),
        )
        .expect("verdicts");
        super::super::attest::run(&[
            "--pack".into(),
            pack.clone(),
            "--verdicts".into(),
            path("verdicts.json"),
            "--owner-confirm".into(),
            "--out".into(),
            path("attestation.json"),
        ])
        .expect("attest mix");
        let reconciled = super::super::reconcile::run(&[
            "--build-report".into(),
            report,
            "--pack".into(),
            pack,
            "--findings".into(),
            path("attestation.json"),
        ])
        .expect("reconcile");
        assert_eq!(
            reconciled["findings"][0]["timeline_hits"],
            json!([
                {
                    "speaker": "a", "segment_id": "b0001/0", "utterance_id": "b0001",
                    "program_range": [0, 24_000], "source_range": [100, 24_100],
                    "source_frame": 24_099,
                },
                {
                    "speaker": "b", "segment_id": "b0003/0", "utterance_id": "b0003",
                    "program_range": [28_000, 48_000], "source_range": [500, 20_500],
                    "source_frame": 8_500,
                },
            ])
        );
    }

    #[test]
    fn load_drop_ledger_supports_multi_speaker_u2m_txt_script() {
        let (root, _) =
            crate::commands::map::regression_tests::u2m_multi_speaker_fixture().expect("u2m");
        let dir = root.path();
        let edit_path = dir.join("edit.v4.json");
        crate::commands::propose::run(&[
            dir.display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--out".into(),
            edit_path.display().to_string(),
        ])
        .expect("propose u2m edit.v4");
        let work = Work::load(dir).expect("load u2m work");
        let track = work.tracks.first().expect("Tr1");
        let (_, lane) =
            load_drop_ledger(&work, track, Some("a"), &edit_path).expect("load_drop_ledger u2m");
        assert_eq!(lane.speaker.as_deref(), Some("a"));
    }
}
