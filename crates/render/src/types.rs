use serde::{Deserialize, Serialize};
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptLine {
    #[serde(rename = "L")]
    pub line: usize,
    pub text: String,
    pub kana: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub text: String,
    pub tokens: Vec<(String, f64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedTranscript {
    pub text: String,
    pub times: Vec<f64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceSegment {
    pub t0: f64,
    pub t1: f64,
    pub off_s: f64,
    pub n: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignmentSummary {
    pub n_win: usize,
    pub n_matched: usize,
    pub n_gated: usize,
    pub ncc_median: f64,
    pub n_segments: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DuplicateItem {
    pub seg_pair: [usize; 2],
    pub overlap_s: f64,
    pub t_a: f64,
    pub t_b: f64,
    pub raw_t: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JunctionItem {
    pub t: f64,
    pub trans_s: [f64; 2],
    pub click_at: f64,
    pub raw_t: f64,
    pub raw_t_after: f64,
    pub jump_s: f64,
    pub click: f64,
    pub level_db: f64,
    pub floor_db: f64,
    pub ncc_a: f64,
    pub ncc_b: f64,
    pub nwin_a: usize,
    pub nwin_b: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LineItem {
    #[serde(rename = "L")]
    pub line: usize,
    pub nkana: usize,
    #[serde(rename = "final")]
    pub final_score: f64,
    #[serde(rename = "raw")]
    pub raw_score: f64,
    pub final_t: Option<[f64; 2]>,
    pub raw_t: Option<[f64; 2]>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_local: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_local: Option<f64>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub final_local_t: Option<Option<[f64; 2]>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub raw_local_t: Option<Option<[f64; 2]>>,
    pub final_s: f64,
    pub raw_s: f64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub raw_used_by_final_frac: Option<Option<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_take: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TakeBaseline {
    pub answer_id: String,
    pub spans: Vec<[f64; 2]>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LineStatistics {
    pub n_lines: usize,
    pub char_match_final: f64,
    pub char_match_raw: f64,
    pub n_low_final: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignmentMetrics {
    pub m2: Vec<DuplicateItem>,
    pub m5: Vec<JunctionItem>,
    pub junc: Vec<JunctionItem>,
    pub align: AlignmentSummary,
    pub segments: Vec<SourceSegment>,
}

use otohane_plan::{
    measurement::{
        MeasurementContext, MeasurementContextInput, MeasurementTarget, RenderBinding, RenderScope,
    },
    observation::MethodIdentity,
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
    timeline::{TimelineIr, VoiceClip},
};

pub(crate) struct RenderMeasurement<'a> {
    binding: RenderBinding<'a>,
    pub ir: &'a TimelineIr,
    pcm_hash: ContentHash,
    pub method: MethodIdentity,
}

impl<'a> RenderMeasurement<'a> {
    pub fn new(
        snapshot: &'a InputSnapshot,
        ir: &'a TimelineIr,
        ir_hash: ContentHash,
        pcm_hash: ContentHash,
        method: MethodIdentity,
    ) -> otohane_plan::Result<Self> {
        Ok(Self {
            binding: RenderBinding::new(snapshot, ir, ir_hash)?,
            ir,
            pcm_hash,
            method,
        })
    }
    pub fn seam<const N: usize>(
        &self,
        index: usize,
        check: &str,
        required: bool,
        conditions: [(&str, &str); N],
    ) -> otohane_plan::Result<MeasurementContext> {
        self.context(
            RenderScope::Seam(index),
            format!("voice.seam.{index}.{check}"),
            &format!("voice.seam.{check}"),
            required,
            conditions,
        )
    }

    pub fn context<const N: usize>(
        &self,
        scope: RenderScope,
        id: String,
        check: &str,
        required: bool,
        conditions: [(&str, &str); N],
    ) -> otohane_plan::Result<MeasurementContext> {
        MeasurementContext::new(MeasurementContextInput {
            target: self.binding.target(self.pcm_hash, scope)?,
            id,
            check_id: check.into(),
            method: self.method.clone(),
            required,
            conditions: conditions
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        })
    }
}

#[cfg(test)]
#[path = "../tests/qc_support/mod.rs"]
pub mod qc_support;

pub(crate) fn bind_measurement<T>(
    context: MeasurementContext,
    value: std::result::Result<T, String>,
    findings: impl FnOnce(
        &MeasurementContext,
        &T,
    ) -> otohane_plan::Result<Vec<otohane_plan::measurement::Finding>>,
) -> otohane_plan::Result<otohane_plan::measurement::MeasurementResult<T>> {
    use otohane_plan::measurement::{MeasurementResult, MeasurementState};
    match value {
        Ok(value) => {
            let findings = findings(&context, &value)?;
            MeasurementResult::new(context, MeasurementState::Measured(value), findings)
        }
        Err(reason) => {
            MeasurementResult::new(context, MeasurementState::Unmeasured { reason }, vec![])
        }
    }
}

pub(crate) fn render_source_matches(snapshot: &InputSnapshot, source: &AudioIdentity) -> bool {
    snapshot.audio(source.role()) == Some(source)
        && source.media().id() == snapshot.bundle().render_voice().id()
}

pub(crate) fn retained_program_spans(
    ir: &TimelineIr,
    source: &otohane_plan::interval::DisjointSpans<otohane_plan::time::Source>,
) -> otohane_plan::Result<Vec<(i64, i64)>> {
    let mut spans = source
        .spans()
        .iter()
        .flat_map(|&span| ir.map_source_span(span))
        .map(|span| span.map(|span| (span.start().value(), span.end().value())))
        .collect::<otohane_plan::Result<Vec<_>>>()?;
    spans.sort_unstable();
    Ok(spans)
}

pub(crate) fn voice_joins_across_silence(
    ir: &TimelineIr,
) -> impl Iterator<Item = (usize, &VoiceClip, &VoiceClip)> {
    let mut previous = None;
    ir.items()
        .iter()
        .enumerate()
        .filter_map(move |(index, item)| {
            let right = item.voice()?;
            let left = previous.replace(right)?;
            Some((index - 1, left, right))
        })
}

pub(crate) fn required_context(
    id: impl Into<String>,
    target: MeasurementTarget,
    method: MethodIdentity,
    conditions: std::collections::BTreeMap<String, String>,
) -> otohane_plan::Result<MeasurementContext> {
    let id = id.into();
    MeasurementContext::new(MeasurementContextInput {
        id: id.clone(),
        check_id: id,
        target,
        method,
        required: true,
        conditions,
    })
}
pub(crate) fn invalid(reason: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_string())
}
