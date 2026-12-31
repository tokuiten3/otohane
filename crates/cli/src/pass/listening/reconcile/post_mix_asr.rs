use super::*;
use crate::pass::listening::normalized_hash;
use otohane_perception::cloud_asr::EXTERNAL_RESPONSE_SCHEMA;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PostMixAsrState {
    Measured,
    PartialCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct PostMixAsrReport {
    state: PostMixAsrState,
    sha256: String,
    segment_count: usize,
    pub(super) complete: bool,
    uncovered_ranges: Vec<Frames>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackAsrResponse {
    #[serde(rename = "schema")]
    _schema: String,
    pack_sha256: String,
    source_sha256: String,
    prepared_pcm_sha256: String,
    windows: Vec<PackAsrWindow>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackAsrWindow {
    #[serde(rename = "window")]
    _window: usize,
    start_sample: u64,
    end_sample: u64,
    #[serde(rename = "start_ms")]
    _start_ms: Option<Value>,
    #[serde(rename = "end_ms")]
    _end_ms: Option<Value>,
    text: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostMixTranscript {
    schema: Option<String>,
    mix_sha256: String,
    build_id: Option<String>,
    timeline_sha256: Option<String>,
    sample_rate: Option<u32>,
    coverage: Option<Vec<Frames>>,
    unplaced_ranges: Option<Vec<Frames>>,
    segments: Vec<PostMixSegment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PostMixSegment {
    #[serde(rename = "text")]
    _text: String,
    range: Option<Frames>,
    #[serde(alias = "start")]
    program_start_frames: Option<i64>,
    #[serde(alias = "end")]
    program_end_frames: Option<i64>,
    #[serde(alias = "start_ms")]
    program_start_ms: Option<f64>,
    #[serde(alias = "end_ms")]
    program_end_ms: Option<f64>,
    #[serde(rename = "position_verified")]
    _position_verified: Option<bool>,
}

impl PostMixSegment {
    fn validate(&self, rate: u32, length: i64) -> io::Result<()> {
        let range = match (
            self.range,
            (self.program_start_frames, self.program_end_frames),
            (self.program_start_ms, self.program_end_ms),
        ) {
            (None, (None, None), (None, None)) => return Ok(()),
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
        check_asr_range(range, length)
    }
}

fn check_asr_range([start, end]: Frames, length: i64) -> io::Result<()> {
    if 0 <= start && start < end && end <= length {
        Ok(())
    } else {
        Err(invalid("完成音 ASR のフレーム範囲が mix.wav の範囲外です"))
    }
}

fn sample_16k_to_frame(sample: u64, rate: u32) -> io::Result<i64> {
    let numerator = u128::from(sample) * u128::from(rate);
    i64::try_from((numerator + 8_000) / 16_000)
        .map_err(|_| invalid("post-mix ASR frame count overflow"))
}

fn pack_asr_coverage(
    doc: Value,
    mix: &SealedMix,
    rate: u32,
    total_frames: i64,
) -> io::Result<(Vec<Frames>, usize)> {
    let response: PackAsrResponse = serde_json::from_value(doc).map_err(invalid)?;
    if normalized_hash(&response.source_sha256)? != mix.mix_sha.to_hex() {
        return Err(invalid(
            "完成音 ASR が指定の build / mix.wav に束縛されていません",
        ));
    }
    normalized_hash(&response.pack_sha256)?;
    normalized_hash(&response.prepared_pcm_sha256)?;
    let expected_floor = (total_frames as u128 * 16_000) / u128::from(rate);
    let expected_ceil = (total_frames as u128 * 16_000).div_ceil(u128::from(rate));
    let mut covered = Vec::new();
    let mut segments = 0usize;
    for window in &response.windows {
        if window.start_sample >= window.end_sample {
            return Err(invalid("完成音 ASR の窓範囲が不正です"));
        }
        let start = sample_16k_to_frame(window.start_sample, rate)?;
        let end = if u128::from(window.end_sample) == expected_floor
            || u128::from(window.end_sample) == expected_ceil
        {
            total_frames
        } else {
            sample_16k_to_frame(window.end_sample, rate)?
        };
        check_asr_range([start, end], total_frames)?;
        if window.text.is_some() {
            covered.push([start, end]);
            segments += 1;
        }
    }

    Ok((covered, segments))
}

fn transcript_coverage(
    doc: Value,
    mix: &SealedMix,
    rate: u32,
    total_frames: i64,
) -> io::Result<(Vec<Frames>, usize)> {
    let transcript: PostMixTranscript = serde_json::from_value(doc).map_err(invalid)?;
    if let Some(schema) = transcript.schema.as_deref() {
        if !matches!(
            schema,
            "otohane.verify.post-mix-asr.v1"
                | "otohane.v2-recorded-asr.v1"
                | "otohane.post-mix-asr.v1"
        ) {
            return Err(invalid("完成音 ASR の schema が不正です"));
        }
    }
    if normalized_hash(&transcript.mix_sha256)? != mix.mix_sha.to_hex()
        || transcript
            .build_id
            .as_deref()
            .is_some_and(|id| id != mix.build_id)
        || transcript
            .timeline_sha256
            .as_deref()
            .is_some_and(|sha| *sha != mix.receipt.timeline_sha256)
        || transcript.sample_rate.is_some_and(|sr| sr != rate)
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
        check_asr_range(range, total_frames)?;
    }
    for segment in &transcript.segments {
        segment.validate(rate, total_frames)?;
    }
    Ok((
        transcript.coverage.unwrap_or_default(),
        transcript.segments.len(),
    ))
}

pub(super) fn evaluate(
    bytes: &[u8],
    mix: &SealedMix,
    info: AudioInfo,
) -> io::Result<PostMixAsrReport> {
    let sha256 = sha256_hex(bytes);
    let doc = otohane_persistence::strict_json_loads(bytes).map_err(invalid)?;
    let total_frames =
        i64::try_from(info.frames).map_err(|_| invalid("mix frame count overflow"))?;
    let (covered, segment_count) =
        if doc.get("schema").and_then(Value::as_str) == Some(EXTERNAL_RESPONSE_SCHEMA) {
            pack_asr_coverage(doc, mix, info.sample_rate, total_frames)?
        } else {
            transcript_coverage(doc, mix, info.sample_rate, total_frames)?
        };
    let uncovered_ranges = subtract(vec![[0, total_frames]], covered);
    let complete = uncovered_ranges.is_empty();
    let state = if complete {
        PostMixAsrState::Measured
    } else {
        PostMixAsrState::PartialCoverage
    };
    Ok(PostMixAsrReport {
        state,
        sha256,
        segment_count,
        complete,
        uncovered_ranges,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_plan::snapshot::ContentHash;
    use serde_json::json;
    #[test]
    fn post_mix_asr_accepts_pack_asr_and_transcript_formats_and_detects_gaps() {
        let mix = SealedMix {
            path: PathBuf::new(),
            dir: PathBuf::new(),
            build_id: "bb".repeat(32),
            mix_sha: ContentHash::from([0xaa; 32]),
            receipt: crate::pass::listening::test_support::receipt(&"cc".repeat(32)),
        };
        let mix_sha = mix.mix_sha.to_hex();
        let info = AudioInfo {
            frames: 96_000,
            sample_rate: 48_000,
            channels: 2,
            sample_format: otohane_audio::media::wave::SampleFormat::Pcm24,
        };
        let pack_sha = "dd".repeat(32);
        let pcm_sha = "ee".repeat(32);

        let evaluate_doc = |doc: Value| evaluate(&serde_json::to_vec(&doc).unwrap(), &mix, info);
        let full_pack_asr = json!({
            "schema": EXTERNAL_RESPONSE_SCHEMA,
            "pack_sha256": pack_sha,
            "source_sha256": mix_sha,
            "prepared_pcm_sha256": pcm_sha,
            "windows": [
                {"window": 0, "start_sample": 0, "end_sample": 16_000, "start_ms": 0, "end_ms": 1000, "text": "はじめ"},
                {"window": 1, "start_sample": 16_000, "end_sample": 32_000, "start_ms": 1000, "end_ms": 2000, "text": ""}
            ]
        });
        let partial_pack_asr = json!({
            "schema": EXTERNAL_RESPONSE_SCHEMA,
            "pack_sha256": pack_sha,
            "source_sha256": mix_sha,
            "prepared_pcm_sha256": pcm_sha,
            "windows": [
                {"window": 0, "start_sample": 0, "end_sample": 16_000, "start_ms": 0, "end_ms": 1000, "text": "はじめ"},
                {"window": 1, "start_sample": 16_000, "end_sample": 32_000, "start_ms": 1000, "end_ms": 2000, "text": null}
            ]
        });
        let full_transcript = json!({
            "mix_sha256": mix_sha,
            "coverage": [[0, 48_000], [48_000, 96_000]],
            "segments": [{"text": "はじめ", "range": [0, 48_000]}]
        });
        let gapped_transcript = json!({
            "mix_sha256": mix_sha,
            "coverage": [[0, 30_000], [60_000, 96_000]],
            "segments": [{"text": "はじめ", "range": [0, 30_000]}]
        });
        let wrong_sha = json!({
            "mix_sha256": "ff".repeat(32),
            "coverage": [[0, 96_000]],
            "segments": []
        });
        let out_of_bounds = json!({
            "mix_sha256": mix_sha,
            "coverage": [[0, 100_000]],
            "segments": []
        });
        for (doc, count, missing) in [
            (full_pack_asr, 2, vec![]),
            (partial_pack_asr, 1, vec![[48_000, 96_000]]),
            (full_transcript, 1, vec![]),
            (gapped_transcript, 1, vec![[30_000, 60_000]]),
        ] {
            let report = evaluate_doc(doc).unwrap();
            assert_eq!(report.segment_count, count);
            assert_eq!(report.complete, missing.is_empty());
            assert_eq!(
                report.state,
                if missing.is_empty() {
                    PostMixAsrState::Measured
                } else {
                    PostMixAsrState::PartialCoverage
                }
            );
            assert_eq!(report.uncovered_ranges, missing);
        }
        assert!(evaluate_doc(wrong_sha).is_err());
        assert!(evaluate_doc(out_of_bounds).is_err());
    }
}
