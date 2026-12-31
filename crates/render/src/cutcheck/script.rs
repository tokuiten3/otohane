use std::{collections::BTreeMap, io, path::Path};

use otohane_io::script::{LineKind, Script};
use otohane_plan::{
    decisions::Severity,
    measurement::{MeasurementResult, MeasurementScope, MeasurementState, RenderScope},
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    Result,
};
use otohane_render::{
    postreview::cut_defects::{
        add_m1_source_coverage, line_match_with_takes, M1_SOURCE_KEPT_FRACTION,
    },
    AlignmentMetrics, LineItem, LineStatistics, NormalizedTranscript, ScriptLine, TakeBaseline,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::physical_qc::{finding, method_identity};

pub const PARAKEET_MODEL_SHA256: &str =
    "61c3e857d2532ddaeb1d23376a31e7db9c33cebfdc05eeb1efeea729bbdecf01";
pub const PARAKEET_VOCABULARY_SHA256: &str =
    "732f64c53909f2620c713f4106b487d92e6f54a6915b3cd3d1dbd32f9f4f392a";
pub const PREPROCESSING_VERSION: &str = "cutcheck-parakeet-20ms-p95-minus30.v1";
pub const PARAKEET_PROVIDER_NAME: &str = "otohane.adapters.cutcheck_asr.ParakeetASR";
pub const PARAKEET_NORMALIZATION_VERSION: &str = crate::readings::VERSION;
const MAX_TAIL_PADDING_FRAMES: usize = 48;
pub const OFF: &str = "内容照合は対象外 (opt-in OFF)";
mod cloud;
pub use cloud::CloudScriptMatch;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: String,
    snapshot_sha256: String,
    timeline_sha256: String,
    script_sha256: String,
    edit_sha256: String,
    voice_pcm_sha256: String,
    provider: String,
    provider_model_sha256: Option<String>,
    provider_vocabulary_sha256: Option<String>,
    provider_conditions_sha256: Option<String>,
    normalization: Option<String>,
    preprocessing: Option<String>,
    output_tail_padding_frames: Option<usize>,
    script_kana: BTreeMap<usize, String>,
    raw: NormalizedTranscript,
    output: NormalizedTranscript,
}

struct RecordedConditions {
    model_sha256: String,
    vocabulary_sha256: String,
    provider_sha256: String,
    normalization: String,
    preprocessing: String,
    output_tail_padding_frames: usize,
}

impl RecordedConditions {
    fn from_document(doc: &Document) -> std::result::Result<Self, String> {
        let digest = |hash: Option<&str>, name: &str| {
            hash.and_then(|digest| ContentHash::parse_hex(digest).ok())
                .filter(|digest| digest.as_bytes() != &[0; 32])
                .map(ContentHash::to_hex)
                .ok_or_else(|| format!("missing or invalid CAL-18 {name} SHA-256"))
        };
        Ok(Self {
            model_sha256: digest(doc.provider_model_sha256.as_deref(), "model")?,
            vocabulary_sha256: digest(doc.provider_vocabulary_sha256.as_deref(), "vocabulary")?,
            provider_sha256: digest(
                doc.provider_conditions_sha256.as_deref(),
                "provider conditions",
            )?,
            normalization: doc
                .normalization
                .as_deref()
                .filter(|version| !version.trim().is_empty())
                .ok_or("missing CAL-18 text normalization version")?
                .into(),
            preprocessing: doc
                .preprocessing
                .as_deref()
                .filter(|&version| version == PREPROCESSING_VERSION)
                .ok_or("missing or unsupported CAL-18 preprocessing version")?
                .into(),
            output_tail_padding_frames: doc
                .output_tail_padding_frames
                .filter(|&frames| frames <= MAX_TAIL_PADDING_FRAMES)
                .ok_or("missing or out-of-range CAL-18 output tail padding")?,
        })
    }
}

pub struct RecordedScriptMatch {
    document: Document,
    conditions: std::result::Result<RecordedConditions, String>,
    sha256: ContentHash,
}

impl RecordedScriptMatch {
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        use crate::types::invalid;
        let document: Document = serde_json::from_slice(bytes).map_err(invalid)?;
        if document.schema != "otohane.cutcheck-transcript-evidence.v1"
            || document.provider.trim().is_empty()
        {
            return Err(invalid("invalid cutcheck transcript evidence identity"));
        }
        for hash in [
            &document.snapshot_sha256,
            &document.timeline_sha256,
            &document.script_sha256,
            &document.edit_sha256,
            &document.voice_pcm_sha256,
        ] {
            ContentHash::parse_hex(hash).map_err(invalid)?;
        }
        let sha256 = ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)));
        let conditions = RecordedConditions::from_document(&document);
        Ok(Self {
            document,
            conditions,
            sha256,
        })
    }

    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
}

#[derive(Debug, Serialize)]
pub struct ScriptMatch {
    pub statistics: LineStatistics,
    pub items: Vec<LineItem>,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_model_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_vocabulary_sha256: Option<String>,
    pub provider_conditions_sha256: String,
    pub normalization: String,
    pub preprocessing: String,
    pub output_tail_padding_frames: usize,
    pub transcript_evidence_sha256: String,
    pub raw: NormalizedTranscript,
    pub output: NormalizedTranscript,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_response: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discrepancies: Vec<String>,
}

#[derive(Clone, Copy)]
pub struct ScriptMatchInputs<'a> {
    pub script: &'a Script,
    pub evidence: ScriptMatchEvidence<'a>,
    pub takes: &'a BTreeMap<usize, TakeBaseline>,
    pub source: Option<&'a [otohane_io::analysis::SourceAsrSegment]>,
}

#[derive(Clone, Copy)]
pub enum ScriptMatchEvidence<'a> {
    Recorded(&'a RecordedScriptMatch),
    Cloud(&'a CloudScriptMatch, Option<&'a Value>),
}

pub(crate) struct ScriptMatchAudio<'a> {
    pub voice: &'a Path,
    pub voice_wav_sha256: ContentHash,
    pub voice_rate: u32,
    pub voice_frames: usize,
}

fn dialogue(script: &Script) -> impl Iterator<Item = (usize, &String)> {
    script.lines.iter().filter_map(|line| match &line.kind {
        LineKind::Dialogue(text) => Some((line.line_number, text)),
        _ => None,
    })
}

pub(crate) fn check_script_match(
    snapshot: &InputSnapshot,
    output_duration_s: f64,
    alignment: &MeasurementResult<AlignmentMetrics>,
    input: Option<ScriptMatchInputs<'_>>,
    audio: ScriptMatchAudio<'_>,
) -> Result<MeasurementResult<ScriptMatch>> {
    let mut conditions = BTreeMap::from([("contract".into(), "recorded-script-match.v1".into())]);
    let context = |required, conditions| {
        otohane_plan::measurement::MeasurementContext::new(
            otohane_plan::measurement::MeasurementContextInput {
                id: "voice.cutcheck.script-match".into(),
                check_id: "voice.cutcheck.script-match".into(),
                required,
                target: alignment.context().target().clone(),
                method: method_identity("cutcheck-script-match")?,
                conditions,
            },
        )
    };
    let Some(input) = input else {
        return MeasurementResult::new(
            context(false, conditions)?,
            MeasurementState::NotApplicable { reason: OFF.into() },
            vec![],
        );
    };
    let measured = match input.evidence {
        ScriptMatchEvidence::Recorded(recorded) => {
            conditions.insert(
                "recorded_transcripts_sha256".into(),
                recorded.sha256.to_hex(),
            );
            compare(snapshot, output_duration_s, alignment, &input, recorded)
        }
        ScriptMatchEvidence::Cloud(runtime, saved) => {
            conditions.insert("contract".into(), "final-asr.v1".into());
            conditions.insert("provider".into(), runtime.provider.to_string());
            cloud::compare(runtime, &input, audio, saved).map_err(|e| e.to_string())
        }
    };
    let context = context(true, conditions)?;
    crate::types::bind_measurement(context, measured, |context, result| {
        let line_finding = |item: &LineItem| {
            let coverage = item.raw_used_by_final_frac.flatten();
            let kept = coverage.is_some_and(|c| c >= M1_SOURCE_KEPT_FRACTION);
            let severity = if kept {
                Severity::Report
            } else {
                Severity::Review
            };
            let reason = format!(
                "script line {}: source score {:.3}, output score {:.3}, retained source coverage {coverage:?}",
                item.line, item.raw_s, item.final_s
            );
            finding(context, &format!("line-{}", item.line), severity, reason)
        };
        let mut findings = result
            .items
            .iter()
            .map(line_finding)
            .collect::<Result<Vec<_>>>()?;
        for (index, reason) in result.discrepancies.iter().enumerate() {
            findings.push(finding(
                context,
                &format!("content-{index}"),
                Severity::Review,
                reason.clone(),
            )?);
        }
        Ok(findings)
    })
}

fn compare(
    snapshot: &InputSnapshot,
    output_duration_s: f64,
    alignment: &MeasurementResult<AlignmentMetrics>,
    input: &ScriptMatchInputs<'_>,
    recorded: &RecordedScriptMatch,
) -> std::result::Result<ScriptMatch, String> {
    let target = alignment.context().target();
    let document = &recorded.document;
    let conditions = recorded.conditions.as_ref().map_err(String::clone)?;
    if document.provider != PARAKEET_PROVIDER_NAME
        || conditions.model_sha256 != PARAKEET_MODEL_SHA256
        || conditions.vocabulary_sha256 != PARAKEET_VOCABULARY_SHA256
        || conditions.normalization != PARAKEET_NORMALIZATION_VERSION
    {
        return Err("recorded CAL-18 provider, model, vocabulary, or normalization differs from the pinned conditions".into());
    }
    let edit = snapshot
        .audio(AudioRole::Edit)
        .ok_or("missing edit audio")?;
    if target.scope() != &MeasurementScope::Rendered(RenderScope::Voice)
        || target.snapshot_id() != snapshot.identity()
        || document.snapshot_sha256 != target.snapshot_id().to_hex()
        || target.ir_hash().map(ContentHash::to_hex).as_deref() != Some(&document.timeline_sha256)
        || target.pcm_hash().map(ContentHash::to_hex).as_deref() != Some(&document.voice_pcm_sha256)
        || document.script_sha256 != snapshot.script().to_hex()
        || input.script.sha256 != document.script_sha256
        || document.edit_sha256 != edit.sha256().to_hex()
    {
        return Err(
            "recorded transcripts differ from the snapshot, script, IR, or rendered voice PCM"
                .into(),
        );
    }
    if dialogue(input.script)
        .map(|(line, _)| line)
        .ne(document.script_kana.keys().copied())
    {
        return Err("recorded script readings do not cover the snapshot dialogue lines".into());
    }
    let lines: Vec<_> = dialogue(input.script)
        .filter_map(|(line, text)| {
            let kana = &document.script_kana[&line];
            (!kana.is_empty()).then(|| ScriptLine {
                line,
                text: text.clone(),
                kana: kana.clone(),
            })
        })
        .collect();
    let raw_duration_s = edit.media().frames() as f64 / f64::from(edit.clock().rate().hz());
    for (transcript, duration) in [
        (&document.raw, raw_duration_s),
        (&document.output, output_duration_s),
    ] {
        if transcript
            .times
            .iter()
            .any(|&time| !time.is_finite() || !(0.0..=duration).contains(&time))
            || transcript.times.windows(2).any(|pair| pair[0] > pair[1])
        {
            return Err(
                "recorded transcript times are unordered or outside the measured audio".into(),
            );
        }
    }
    let (mut items, statistics) =
        line_match_with_takes(&lines, &document.output, &document.raw, input.takes)
            .map_err(|error| error.to_string())?;
    let segments = match alignment.state() {
        MeasurementState::Measured(result) => Some(result.segments.as_slice()),
        _ => None,
    };
    add_m1_source_coverage(&mut items, segments);
    Ok(ScriptMatch {
        statistics,
        items,
        provider: document.provider.clone(),
        model: None,
        provider_model_sha256: Some(conditions.model_sha256.clone()),
        provider_vocabulary_sha256: Some(conditions.vocabulary_sha256.clone()),
        provider_conditions_sha256: conditions.provider_sha256.clone(),
        normalization: conditions.normalization.clone(),
        preprocessing: conditions.preprocessing.clone(),
        output_tail_padding_frames: conditions.output_tail_padding_frames,
        transcript_evidence_sha256: recorded.sha256.to_hex(),
        raw: document.raw.clone(),
        output: document.output.clone(),
        cloud_response: None,
        discrepancies: vec![],
    })
}
