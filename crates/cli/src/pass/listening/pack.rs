use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

use otohane_io::{
    audio::{open_audio, with_verified_audio, AudioInfo, AudioReader},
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
    facts::{self, FactClass, FactKey},
    hash_audio_range, inventory,
    log_check::MediaSpec,
    merge_ranges, movie, published_voice_spans, set_once, set_switch, subtract, write_audio_ranges,
    Frames, VoiceSpan,
};
use crate::commands::cli_args::ArgCursor;
use crate::pass::{
    build_report,
    destinations::{pack_destination, WorkPaths},
    read,
};
use crate::util::{invalid, overlaps, sha256_hex, write_json};

pub(crate) mod asr;
mod drop;
mod mix;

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
    let actual = open_audio(&path)?.info();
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

struct Movie {
    path: String,
    sha256: String,
    seconds: f64,
}

fn encode_movie(stage: &Path, wav: &str) -> io::Result<Movie> {
    let relative = format!("{}.mp4", wav.trim_end_matches(".wav"));
    let path = stage.join(&relative);
    let encoder = movie::ffmpeg()?;
    let seconds = movie::encode_wav_mp4(&encoder, &stage.join(wav), &path)?;
    Ok(Movie {
        path: relative,
        sha256: hash_path(&path)?.to_hex(),
        seconds,
    })
}

fn publish_pack(out: &Path, write: impl FnOnce(&Path) -> io::Result<Value>) -> io::Result<Value> {
    let mut summary = Value::Null;
    publish_directory(out, |stage| {
        summary = write(stage)?;
        Ok(())
    })?;
    Ok(summary)
}

fn seal_pack(stage: &Path, pack: &impl Serialize) -> io::Result<String> {
    let bytes = serde_json::to_vec_pretty(pack).map_err(invalid)?;
    let sha = sha256_hex(&bytes);
    fs::write(stage.join("pack.json"), &bytes)?;
    fs::write(stage.join("pack.sha256"), &sha)?;
    Ok(sha)
}

fn parse_positive_f64(flag: &str, value: &str) -> io::Result<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| invalid(format!("{flag} must be a positive finite number")))
}

fn parse_nonnegative_f64(flag: &str, value: &str) -> io::Result<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| invalid(format!("{flag} must be a non-negative finite number")))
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

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let (sub, tail) = args.split_first().ok_or_else(|| invalid(HELP))?;
    match sub.as_str() {
        "asr" => asr::run(tail),
        "drop" => drop::run(tail),
        "mix" => mix::run(tail),
        _ => Err(invalid(HELP)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
