use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

use otohane_dsp::ctc::{ctc_forced_align, torch_mean_ranges, WindowOutcome};
use otohane_plan::{
    observation::{
        asr_position_from_metrics, AsrPositionEvidence, ASR_MAX_MORA_PER_SECOND, ASR_MIN_CTC_SCORE,
    },
    snapshot::ContentHash,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    cloud_asr::{validate_descriptor, ALIGNED_SCHEMA, TRANSCRIPT_SCHEMA},
    digest::is_sha256_hex,
    observation::RawEmissions,
    observation_windows::ObservationPreparation,
    Error, Result,
};

pub(crate) const STAR_LOGP: f32 = -0.50;
const PAD_START_S: f64 = 0.10;
const PAD_END_S: f64 = 0.20;
const WIN_GAP_S: f64 = 1.0;
const WIN_MIN_S: f64 = 30.0;
const WIN_MAX_S: f64 = 240.0;
const CTC_ALIGNER: &str = "otohane-dsp/v1";
const CTC_THREADS: usize = 1;

/// Legacy emissions can store the wildcard anywhere in their alphabet.
pub(crate) fn wildcard_index(labels: &[String]) -> usize {
    labels
        .iter()
        .position(|label| label == "*")
        .unwrap_or(labels.len())
}

#[derive(Debug, Deserialize, Serialize)]
struct TranscriptWindow {
    window: usize,
    start_sample: u64,
    end_sample: u64,
    text: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RawTranscript {
    schema: String,
    cloud_asr: Value,
    source_frames: i64,
    source_sample_rate: u32,
    audio_prep: Value,
    preparation: ObservationPreparation,
    windows: Vec<TranscriptWindow>,
}

impl RawTranscript {
    pub fn from_document(value: Value) -> Result<Self> {
        if value["schema"] != TRANSCRIPT_SCHEMA {
            return Err(Error::value("unknown ASR transcript schema"));
        }
        let raw: Self = serde_json::from_value(value)?;
        raw.preparation.validate()?;
        validate_descriptor(&raw.cloud_asr)?;
        if u64::try_from(raw.source_frames).ok() != Some(raw.preparation.source_frames)
            || u64::from(raw.source_sample_rate) != raw.preparation.source_sample_rate
            || raw.windows.len() != raw.preparation.windows_16k.len()
            || raw
                .windows
                .iter()
                .zip(&raw.preparation.windows_16k)
                .enumerate()
                .any(|(i, (window, &(start, end)))| {
                    (window.window, window.start_sample, window.end_sample) != (i, start, end)
                })
            || raw.audio_prep["ffmpeg_sha256"] != raw.preparation.ffmpeg_sha256
            || raw.audio_prep["filter"] != raw.preparation.filter
            || raw.audio_prep["samples_16k"] != raw.preparation.samples_16k
            || raw.audio_prep["window_policy"]
                != serde_json::to_value(&raw.preparation.window_policy)?
            || raw.audio_prep["prepared_pcm_sha256"] != raw.preparation.prepared_pcm_sha256
            || !raw.audio_prep["input16k_sha256"]
                .as_str()
                .is_some_and(is_sha256_hex)
        {
            return Err(Error::value(
                "raw transcript geometry, schema or preparation mismatch",
            ));
        }
        Ok(raw)
    }
}

pub struct AsrUnit {
    text: String,
    src: String,
    window: usize,
    approx: [f64; 2],
}

impl AsrUnit {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn src(&self) -> &str {
        &self.src
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Morpheme {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub pronunciation: String,
    pub romanization: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<String>,
}

pub fn validate_morphemes(text: &str, items: &[Morpheme]) -> Result<()> {
    let chars: Vec<_> = text.chars().collect();
    if chars.is_empty() || chars.len() > 5000 {
        return Err(Error::value("invalid G2P text length"));
    }
    let mut previous = 0;
    for item in items {
        if item.start < previous
            || item.start >= item.end
            || item.end > chars.len()
            || !item
                .text
                .chars()
                .eq(chars[item.start..item.end].iter().copied())
        {
            return Err(Error::runtime("invalid G2P morpheme"));
        }
        previous = item.end;
    }
    Ok(())
}

pub fn split_transcript_windows(raw: &RawTranscript) -> Result<Vec<AsrUnit>> {
    let mut out = Vec::new();
    for window in &raw.windows {
        let a = window.start_sample as f64 / 16_000.0;
        let b = window.end_sample as f64 / 16_000.0;
        let pieces: Vec<_> = window
            .text
            .split_inclusive(['。', '？', '！', '?', '!', '…'])
            .map(crate::python::python_trim)
            .filter(|piece| !piece.is_empty())
            .map(|piece| (piece, piece.chars().count()))
            .collect();
        let total = pieces.iter().map(|(_, count)| count).sum::<usize>();
        let mut cursor = a;
        for (index, (text, count)) in pieces.into_iter().enumerate() {
            if count > 5000 {
                return Err(Error::value("ASR unit exceeds the G2P text limit"));
            }
            let end = cursor + (b - a) * count as f64 / total as f64;
            out.push(AsrUnit {
                text: text.into(),
                src: format!("w{:04}#{index}", window.window),
                window: window.window,
                approx: [cursor, end],
            });
            cursor = end;
        }
    }
    out.sort_by(|a, b| {
        a.approx[0]
            .total_cmp(&b.approx[0])
            .then_with(|| a.approx[1].total_cmp(&b.approx[1]))
            .then_with(|| a.src.cmp(&b.src))
    });
    Ok(out)
}

pub struct AlignedAsrDocument {
    value: Value,
    pub(crate) source_sha256: ContentHash,
}

impl AlignedAsrDocument {
    pub fn as_value(&self) -> &Value {
        &self.value
    }
}

pub fn alignment_identity(raw: &RawTranscript, emission: &RawEmissions, g2p: &Value) -> Value {
    let mut aligner = aligner_identity(&emission.worker_identity, g2p);
    if let Value::Object(fields) = &mut aligner {
        fields.shift_insert(
            1,
            "emission_sha256".into(),
            json!(emission.matrix_sha256.to_hex()),
        );
    }
    json!({
        "cloud_asr": raw.cloud_asr,
        "audio_prep": raw.audio_prep,
        "aligner": aligner,
    })
}

pub fn aligner_identity(emission: &Value, g2p: &Value) -> Value {
    json!({
            "emission": emission,
            "g2p": g2p, "star_logp": STAR_LOGP, "pads_s": [PAD_START_S, PAD_END_S],
            "min_score": ASR_MIN_CTC_SCORE, "max_mora_per_s": ASR_MAX_MORA_PER_SECOND,
            "window": {"gap_s": WIN_GAP_S, "min_s": WIN_MIN_S, "max_s": WIN_MAX_S},
            "ctc": CTC_ALIGNER, "ctc_threads": CTC_THREADS,
    })
}

pub(crate) fn source_frame(raw: &RawEmissions, index: usize, upper: bool) -> Result<i64> {
    let numerator = (index as u128)
        .checked_mul(u128::from(raw.stride))
        .and_then(|x| x.checked_mul(u128::from(raw.sample_rate)))
        .ok_or_else(|| Error::value("emission source frame overflow"))?;
    let rate = u128::from(raw.model_sample_rate);
    if rate == 0 || raw.source_frames < 0 {
        return Err(Error::value("invalid emission source geometry"));
    }
    let frame = if upper {
        numerator.div_ceil(rate)
    } else {
        numerator / rate
    };
    Ok(frame.min(raw.source_frames as u128) as i64)
}

fn word_tokens(word: &Morpheme, labels: &[String], blank: usize) -> Result<Vec<i32>> {
    let index = |label: &str| {
        labels
            .iter()
            .position(|candidate| candidate == label)
            .filter(|&index| index != blank)
            .map(|index| i32::try_from(index).map_err(|_| Error::value("CTC alphabet too large")))
            .transpose()
    };
    if !word.phones.is_empty() {
        if word.phones.iter().any(|phone| {
            phone.is_empty()
                || phone.chars().any(char::is_whitespace)
                || phone == "-"
                || phone == "*"
        }) {
            return Err(Error::runtime("invalid G2P phone label"));
        }
        return word
            .phones
            .iter()
            .filter_map(|phone| index(phone).transpose())
            .collect();
    }
    word.romanization
        .chars()
        .filter_map(|ch| {
            let mut utf8 = [0; 4];
            index(ch.encode_utf8(&mut utf8)).transpose()
        })
        .collect()
}

struct UnitReading {
    tokens: Vec<i32>,
    mora: usize,
    unmodelled: usize,
}

#[derive(Serialize)]
struct AlignedUnit<'a> {
    text: &'a str,
    src: &'a str,
    start_frame: i64,
    end_frame: i64,
    score: f64,
    mora_per_s: Option<f64>,
    flags: Vec<&'static str>,
}

pub fn align_asr_windows(
    raw: &RawTranscript,
    units: &[AsrUnit],
    emission: &RawEmissions,
    readings: &BTreeMap<String, Vec<Morpheme>>,
    g2p: &Value,
) -> Result<AlignedAsrDocument> {
    static LETTERS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\p{L}|\p{N}").expect("static letter and number regex"));
    if raw.source_frames != emission.source_frames
        || raw.source_sample_rate != emission.sample_rate
        || emission.model_sample_rate == 0
        || emission.stride == 0
    {
        return Err(Error::value("transcript and emission geometry mismatch"));
    }
    let class = |label: &str| {
        emission
            .labels
            .iter()
            .position(|v| v == label)
            .ok_or_else(|| Error::value(format!("missing CTC label {label}")))
    };
    let blank = class("-")?;
    let star = wildcard_index(&emission.labels);
    if blank != emission.blank_index {
        return Err(Error::value("emission blank index mismatch"));
    }
    let star_token = i32::try_from(star).map_err(|_| Error::value("CTC alphabet too large"))?;
    let mut letters = 0i64;
    let mut unmodelled = 0usize;
    let mut unit_readings = Vec::with_capacity(units.len());
    for unit in units {
        let words = readings
            .get(&unit.text)
            .ok_or_else(|| Error::value("missing unit morphemes"))?;
        let mut tokens = Vec::new();
        let mut mora = 0;
        let mut missing = 0;
        for word in words {
            tokens.extend(word_tokens(word, &emission.labels, blank)?);
            mora += word
                .pronunciation
                .chars()
                .filter(|&ch| !"ャュョァィゥェォ".contains(ch))
                .count();
            if word.romanization.is_empty() && word.phones.is_empty() {
                missing += word.text.chars().count();
            }
        }
        unit_readings.push(UnitReading {
            tokens,
            mora,
            unmodelled: missing,
        });
    }

    let rows = emission.rows.len();
    let classes = emission.labels.len();
    if emission
        .rows
        .iter()
        .any(|row| row.len() != classes || row.iter().any(|x| x.is_nan() || *x > 0.0))
    {
        return Err(Error::value("invalid CTC emission matrix"));
    }
    let matrix = emission.rows.iter().flatten().copied().collect::<Vec<_>>();
    let rate = f64::from(emission.model_sample_rate) / f64::from(emission.stride);
    let coverage = rows as f64 / rate;
    let mut bounds = vec![0.0];
    let mut start = 0.0;
    for pair in units.windows(2) {
        let [left, right] = [pair[0].approx, pair[1].approx];
        let gap = right[0] - left[1];
        let mid = (left[1] + right[0]) / 2.0;
        if mid > start
            && ((gap >= WIN_GAP_S && mid - start >= WIN_MIN_S) || right[1] - start >= WIN_MAX_S)
        {
            bounds.push(mid);
            start = mid;
        }
    }
    bounds.push(coverage);
    let grid = |seconds: f64| {
        (seconds * f64::from(emission.model_sample_rate) / f64::from(emission.stride))
            .round_ties_even() as usize
    };
    let round2 = |x: f64| (x * 100.0).round_ties_even() / 100.0;
    let mut cursor = 0;
    let mut failed = 0;
    let mut windows = Vec::new();
    let mut aligned_units = Vec::new();
    let mut unplaced = BTreeSet::new();
    let mut unplaced_units = Vec::new();
    let mut reject = |index: usize, reason: &str| {
        unplaced.insert(units[index].window);
        unplaced_units.push(json!({"src": units[index].src, "reason": reason}));
    };
    for (number, bounds) in bounds.windows(2).enumerate() {
        let [a, b] = [bounds[0], bounds[1]];
        let first_member = cursor;
        while let Some(unit) = units.get(cursor) {
            let middle = (unit.approx[0] + unit.approx[1]) / 2.0;
            if middle >= b || middle >= coverage {
                break;
            }
            cursor += 1;
        }
        if first_member == cursor {
            continue;
        }
        let members = first_member..cursor;
        let (lo, hi) = (grid(a), grid(b).min(rows));
        let mut targets = vec![star_token];
        let mut owners = vec![None];
        for index in members.clone() {
            let reading = &unit_readings[index];
            letters +=
                LETTERS.find_iter(&units[index].text).count() as i64 - reading.unmodelled as i64;
            unmodelled += reading.unmodelled;
            if !reading.tokens.is_empty() {
                targets.extend_from_slice(&reading.tokens);
                targets.push(star_token);
                owners.extend(std::iter::repeat_n(Some(index), reading.tokens.len()));
                owners.push(None);
            }
        }
        let outcome = if hi <= lo {
            WindowOutcome::Infeasible("empty_emission_window".into())
        } else {
            ctc_forced_align(
                &matrix,
                classes,
                rows,
                &[(lo, hi, targets.clone())],
                blank,
                star,
                STAR_LOGP,
                CTC_THREADS,
            )
            .map_err(Error::value)?
            .pop()
            .ok_or_else(|| Error::value("missing CTC outcome"))?
        };
        let aligned = match outcome {
            WindowOutcome::Infeasible(reason) => {
                failed += 1;
                for index in members.clone() {
                    reject(index, &reason);
                }
                windows.push(json!({"window": number, "range_s": [a, b], "units": members.len(), "error": reason}));
                continue;
            }
            WindowOutcome::Aligned(aligned) => aligned,
        };
        if aligned.tokens != targets
            || aligned.spans.len() != 2 * targets.len()
            || aligned.scores.len() != hi - lo
        {
            return Err(Error::value("CTC token spans do not match the targets"));
        }
        let mut spans = BTreeMap::<usize, Vec<(usize, usize)>>::new();
        let mut previous = 0;
        for (span, owner) in aligned.spans.as_chunks::<2>().0.iter().zip(owners) {
            let (first, last) = (span[0] as usize, span[1] as usize);
            if span[0] < 0 || first < previous || first >= last || last > hi - lo {
                return Err(Error::value("CTC token span outside its window"));
            }
            previous = last;
            if let Some(index) = owner {
                spans.entry(index).or_default().push((first, last));
            }
        }
        for index in members.clone().filter(|index| !spans.contains_key(index)) {
            reject(index, "no_tokens");
        }
        let mut positions = spans.iter().peekable();
        let mut previous_end = None;
        while let Some((&index, ranges)) = positions.next() {
            let first = ranges[0].0;
            let last = ranges[ranges.len() - 1].1;
            let left = previous_end.map_or(0, |end: usize| (end + first).div_ceil(2));
            let right = positions
                .peek()
                .map_or(hi - lo, |(_, next)| (last + next[0].0) / 2);
            let st = first.saturating_sub(grid(PAD_START_S)).max(left);
            let en = last.saturating_add(grid(PAD_END_S)).min(right);
            previous_end = Some(last);
            let start_frame = source_frame(emission, lo + st, false)?;
            let end_frame = source_frame(emission, lo + en, true)?;
            let mean = torch_mean_ranges(&aligned.scores, ranges).map_err(Error::value)?;
            let score = (mean * 10_000.0).round_ties_even() / 10_000.0;
            if !score.is_finite() {
                return Err(Error::value("nonfinite CTC score"));
            }
            if end_frame <= start_frame {
                reject(index, "empty_source_range");
                continue;
            }
            let seconds = (last - first) as f64 * f64::from(emission.stride)
                / f64::from(emission.model_sample_rate);
            let mora_per_s =
                (seconds > 0.0).then(|| round2(unit_readings[index].mora as f64 / seconds));
            let mut flags = Vec::new();
            if score < ASR_MIN_CTC_SCORE {
                flags.push("low_score");
            }
            if !mora_per_s
                .is_some_and(|speed| (0.0..=f64::from(ASR_MAX_MORA_PER_SECOND)).contains(&speed))
            {
                flags.push("squeezed");
            }
            if unit_readings[index].unmodelled != 0 {
                flags.push("unmodelled_chars");
            }
            if asr_position_from_metrics(score, mora_per_s) == AsrPositionEvidence::Unverified {
                reject(index, "unverified");
            }
            aligned_units.push(AlignedUnit {
                text: &units[index].text,
                src: &units[index].src,
                start_frame,
                end_frame,
                score,
                mora_per_s,
                flags,
            });
        }
        windows.push(json!({"window": number, "range_s": [round2(a), round2(b)],
            "units": members.len(), "aligned": spans.len()}));
    }
    for index in cursor..units.len() {
        reject(index, "no_emission_coverage");
    }

    let mut union: Vec<[u64; 2]> = Vec::new();
    for index in unplaced {
        let (start, end) = raw.preparation.windows_source[index];
        match union.last_mut() {
            Some(last) if start <= last[1] => last[1] = last[1].max(end),
            _ => union.push([start, end]),
        }
    }
    aligned_units.sort_by_key(|unit| (unit.start_frame, unit.end_frame, unit.src));
    Ok(AlignedAsrDocument {
        source_sha256: emission.source_sha256,
        value: json!({
            "schema": ALIGNED_SCHEMA, "source_frames": raw.source_frames, "source_sample_rate": raw.source_sample_rate,
            "preparation": raw.preparation, "identity": alignment_identity(raw, emission, g2p),
            "transcript_windows": raw.windows, "units": aligned_units, "units_total": units.len(),
            "align_stats": {"windows": windows.len(), "failed_windows": failed,
                "modelled_letters": letters, "unmodelled_chars": unmodelled},
            "align_windows": windows, "unplaced_ranges": union, "unplaced_units": unplaced_units,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(romanization: &str, phones: &[&str]) -> Morpheme {
        Morpheme {
            start: 0,
            end: 1,
            text: "x".into(),
            pronunciation: "x".into(),
            romanization: romanization.into(),
            phones: phones.iter().map(|phone| (*phone).to_owned()).collect(),
        }
    }

    #[test]
    fn exact_phones_resolve_multichar_and_uppercase_labels_without_splitting() {
        let labels = [
            "-", "*", "k", "o", "N", "n", "i", "ch", "w", "a", "cl", "sh", "ts", "ky", "I", "U",
        ]
        .map(str::to_owned)
        .to_vec();
        let phones = [
            "k", "o", "N", "n", "i", "ch", "i", "w", "a", "cl", "sh", "ts", "ky", "I", "U",
        ];
        let tokens = word_tokens(&word("", &phones), &labels, 0).unwrap();
        assert_eq!(tokens, [2, 3, 4, 5, 6, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15]);
        assert!(!labels
            .iter()
            .any(|label| ["c", "h", "s", "t", "y"].contains(&label.as_str())));
    }

    #[test]
    fn phone_labels_reject_blank_wildcard_empty_and_whitespace() {
        let labels = ["-", "*", "a"].map(str::to_owned).to_vec();
        for phone in ["", " ", "a a", "-", "*"] {
            assert!(
                word_tokens(&word("", &[phone]), &labels, 0).is_err(),
                "{phone:?}"
            );
        }
    }

    #[test]
    fn romanization_is_only_the_empty_phone_fallback() {
        let labels = ["-", "*", "a", "k", "ch"].map(str::to_owned).to_vec();
        assert_eq!(word_tokens(&word("akx", &[]), &labels, 0).unwrap(), [2, 3]);
        assert!(word_tokens(&word("", &[]), &labels, 0).unwrap().is_empty());
    }
}
