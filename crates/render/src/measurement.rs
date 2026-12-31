use otohane_plan::{
    measurement::{
        MeasurementContext, MeasurementContextInput, MeasurementTarget, RenderBinding, RenderScope,
    },
    observation::MethodIdentity,
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
    timeline::{TimelineIr, VoiceClip},
};

#[derive(Clone, Copy)]
pub struct RenderedVoice<'a> {
    pub binding: &'a RenderBinding<'a>,
    pub pcm: &'a crate::physical_qc::IdentifiedPcm,
}
impl<'a> RenderedVoice<'a> {
    pub(crate) fn report(self, method: MethodIdentity) -> RenderMeasurement<'a> {
        RenderMeasurement {
            binding: self.binding,
            ir: self.binding.ir(),
            pcm_hash: self.pcm.sha256(),
            method,
        }
    }
    pub(crate) fn target(self) -> otohane_plan::Result<MeasurementTarget> {
        self.binding.target(self.pcm.sha256(), RenderScope::Voice)
    }
}
pub(crate) struct RenderMeasurement<'a> {
    binding: &'a RenderBinding<'a>,
    pub ir: &'a TimelineIr,
    pcm_hash: ContentHash,
    pub method: MethodIdentity,
}

impl<'a> RenderMeasurement<'a> {
    pub fn seam<'c>(
        &self,
        index: usize,
        check: &str,
        required: bool,
        conditions: impl IntoIterator<Item = (&'c str, &'c str)>,
    ) -> otohane_plan::Result<MeasurementContext> {
        self.context(
            RenderScope::Seam(index),
            format!("voice.seam.{index}.{check}"),
            &format!("voice.seam.{check}"),
            required,
            conditions,
        )
    }

    pub fn context<'c>(
        &self,
        scope: RenderScope,
        id: String,
        check: &str,
        required: bool,
        conditions: impl IntoIterator<Item = (&'c str, &'c str)>,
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
