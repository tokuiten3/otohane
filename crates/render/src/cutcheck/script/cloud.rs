use super::*;
use crate::{
    build_timing::{self, TimingStage},
    invalid, readings,
};
use sha2::{Digest, Sha256};

type Transcribe =
    dyn Fn(&Path, ContentHash, u32, usize, Option<&Value>) -> io::Result<Value> + Send + Sync;

pub struct CloudScriptMatch {
    pub provider: Value,
    pub transcribe: Box<Transcribe>,
}

fn discrepancies(lines: &[ScriptLine], output: &str) -> Vec<String> {
    let positions: Vec<_> = lines
        .iter()
        .flat_map(|line| line.kana.chars().map(move |_| line.line))
        .collect();
    let a: Vec<_> = lines.iter().flat_map(|line| line.kana.chars()).collect();
    let b: Vec<_> = output.chars().collect();
    let mut result = vec![];
    let (mut i, mut j) = (0, 0);
    for (x, y, n) in crate::postreview::cut_defects::blocks(&a, &b)
        .into_iter()
        .chain([(a.len(), b.len(), 0)])
    {
        let (missing, extra) = (x - i, y - j);
        let kind = match (missing, extra) {
            (0, 0) => None,
            (0, k)
                if (j >= k && b[j - k..j] == b[j..y])
                    || (y + k <= b.len() && b[j..y] == b[y..y + k]) =>
            {
                Some("repetition")
            }
            (0, _) => Some("insertion"),
            (_, 0) => Some("omission"),
            _ => Some("substitution"),
        };
        if let Some(kind) = kind {
            let line = positions
                .get(i)
                .or_else(|| positions.last())
                .copied()
                .unwrap_or_default();
            result.push(format!(
                "final ASR {kind} at line {line}, kana {i}: {missing} missing, {extra} extra"
            ));
        }
        (i, j) = (x + n, y + n);
    }
    result
}

pub(super) fn compare(
    runtime: &CloudScriptMatch,
    input: &ScriptMatchInputs<'_>,
    audio: ScriptMatchAudio<'_>,
    saved: Option<&Value>,
) -> io::Result<ScriptMatch> {
    let source = input.source.ok_or_else(|| invalid("source ASR missing"))?;
    let response = build_timing::measure(TimingStage::AsrInference, || {
        (runtime.transcribe)(
            audio.voice,
            audio.voice_wav_sha256,
            audio.voice_rate,
            audio.voice_frames,
            saved,
        )
    })?;
    let document = &response["document"];
    let provider = &document["cloud_asr"];
    if response["blob_sha256"] != audio.voice_wav_sha256.to_hex()
        || !runtime.provider.as_array().map_or_else(
            || provider == &runtime.provider,
            |routes| routes.contains(provider),
        )
    {
        return Err(invalid("final ASR response identity mismatch"));
    }
    let windows = document["windows"]
        .as_array()
        .ok_or_else(|| invalid("missing ASR windows"))?;
    let lines: Vec<_> = input.script.dialogue().collect();
    let mut texts: Vec<_> = lines
        .iter()
        .map(|&(_, text)| text)
        .chain(source.iter().map(|s| s.text.as_str()))
        .collect();
    for w in windows {
        texts.push(
            w["text"]
                .as_str()
                .ok_or_else(|| invalid("invalid transcript"))?,
        );
    }
    let kana = build_timing::measure(TimingStage::JapaneseKana, || readings::hiragana(&texts))?;
    let mut readings = kana.into_iter();
    let lines: Vec<_> = lines
        .into_iter()
        .zip(&mut readings)
        .filter(|(_, k)| !k.is_empty())
        .map(|((line, text), kana)| ScriptLine {
            line: line.line_number,
            text: text.to_owned(),
            kana,
        })
        .collect();
    let mut raw = NormalizedTranscript {
        text: String::new(),
        times: vec![],
    };
    let mut ends = vec![];
    for (s, k) in source.iter().zip(&mut readings) {
        let end = s.range.end().value() as f64 / f64::from(s.range.clock().rate().hz());
        ends.extend(std::iter::repeat_n(end, k.chars().count()));
        let t = s.range.start().value() as f64 / f64::from(s.range.clock().rate().hz());
        raw.times.extend(std::iter::repeat_n(t, k.chars().count()));
        raw.text.push_str(&k);
    }
    let mut output = NormalizedTranscript {
        text: String::new(),
        times: vec![],
    };
    for (w, k) in windows.iter().zip(readings) {
        let t = w["start_sample"]
            .as_u64()
            .ok_or_else(|| invalid("invalid window"))? as f64
            / 16000.;
        output
            .times
            .extend(std::iter::repeat_n(t, k.chars().count()));
        output.text.push_str(&k);
    }
    let (items, statistics) = crate::postreview::cut_defects::match_segments(
        &lines,
        &output,
        &raw,
        input.takes,
        Some(&ends),
    )
    .map_err(invalid)?;
    let digest = |v: &Value| -> io::Result<String> {
        Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(v)?)))
    };
    Ok(ScriptMatch {
        items,
        statistics,
        discrepancies: discrepancies(&lines, &output.text),
        provider: provider["provider"]
            .as_str()
            .ok_or_else(|| invalid("missing provider"))?
            .into(),
        model: Some(
            provider["model"]
                .as_str()
                .ok_or_else(|| invalid("missing ASR model"))?
                .into(),
        ),
        provider_model_sha256: None,
        provider_vocabulary_sha256: None,
        provider_conditions_sha256: digest(provider)?,
        normalization: readings::VERSION.into(),
        preprocessing: "cloud-asr.v1/window-start-times".into(),
        output_tail_padding_frames: 0,
        transcript_evidence_sha256: digest(&response)?,
        cloud_response: Some(response),
        raw,
        output,
    })
}
