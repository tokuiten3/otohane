use std::collections::BTreeMap;

use otohane_plan::{
    decisions::Severity,
    measurement::{
        Finding, MeasurementContext, MeasurementContextInput, MeasurementResult, MeasurementScope,
        MeasurementState, RenderScope,
    },
    timeline::FadeChoice,
    Error, Result,
};

use crate::{
    gap_qc::VoiceGapMetric,
    physical_qc::{finding_with_id, method_identity},
};

const FADE_CHECK: &str = "voice.seam.fade-choice";
const PROTECTED_CHECK: &str = "voice.seam.protected_short_fade";

const COVERED_BY: &str = "review_covered_by";
const COVERED_BY_FINGERPRINT: &str = "review_covered_by_fingerprint";

fn seam_review<'a, T>(
    result: &'a MeasurementResult<T>,
    check: &str,
) -> Option<(usize, &'a T, &'a Finding)> {
    let context = result.context();
    let MeasurementScope::Rendered(RenderScope::Seam(index)) = context.target().scope() else {
        return None;
    };
    let MeasurementState::Measured(value) = result.state() else {
        return None;
    };
    let [finding] = result.findings() else {
        return None;
    };
    (context.check_id().as_str() == check && finding.severity() == Severity::Review)
        .then_some((*index, value, finding))
}

pub(crate) fn resolve(
    fade_choices: Vec<MeasurementResult<FadeChoice>>,
    seam_gaps: &[MeasurementResult<VoiceGapMetric>],
) -> Result<Vec<MeasurementResult<FadeChoice>>> {
    let mut protected = BTreeMap::<usize, &Finding>::new();

    for result in seam_gaps {
        let Some((index, VoiceGapMetric::ProtectedShortFade { .. }, review)) =
            seam_review(result, PROTECTED_CHECK)
        else {
            continue;
        };
        if review.id() == result.context().id() && protected.insert(index, review).is_some() {
            return Err(Error::Invalid("duplicate protected short fade review"));
        }
    }

    if protected.is_empty() {
        return Ok(fade_choices);
    }

    let method = method_identity("fade-choice-review")?;

    fade_choices
        .into_iter()
        .map(|result| {
            let Some((index, choice, review)) = seam_review(&result, FADE_CHECK) else {
                return Ok(result);
            };
            let Some(cover) = protected.get(&index) else {
                return Ok(result);
            };
            let context = result.context();
            if context.target() != cover.context().target() {
                return Err(Error::Invalid(
                    "overlapping seam reviews bind different targets",
                ));
            }

            let mut conditions = context.conditions().clone();
            conditions.insert(COVERED_BY.into(), cover.id().as_str().into());
            conditions.insert(COVERED_BY_FINGERPRINT.into(), cover.fingerprint().to_hex());
            let context = MeasurementContext::new(MeasurementContextInput {
                id: context.id().as_str().into(),
                check_id: context.check_id().as_str().into(),
                target: context.target().clone(),
                method: method.clone(),
                required: context.required(),
                conditions,
            })?;
            let report = finding_with_id(
                &context,
                review.id().as_str().into(),
                Severity::Report,
                review.reason().into(),
            )?;
            MeasurementResult::new(context, MeasurementState::Measured(*choice), vec![report])
        })
        .collect()
}

#[cfg(test)]
mod tests;
