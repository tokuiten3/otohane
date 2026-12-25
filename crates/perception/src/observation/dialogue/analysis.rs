use super::discovery::{
    make_inside_groups, make_midline_groups, make_outside_groups, make_take_groups,
};
use super::{
    alignment::refine_restart, markers::compare_marker, occurrences::ReadDiscovery,
    recovered_reads::apply_recoveries,
};
use super::{
    envelope_coverage, marker_recovery, merged, plan_error, DialogueAnalysis, DialogueInput,
};
use crate::{Error, Result};
use otohane_foundation::config::ProjectConfig;
use otohane_plan::observation::{ObservationKind, ObservationState, ObservationValue};
use otohane_plan::snapshot::AudioRole;

pub fn analyze_dialogue(
    input: DialogueInput<'_>,
    project_config: &ProjectConfig,
) -> Result<DialogueAnalysis> {
    let extent = input.snapshot.bundle().extent();
    check_input(&input)?;
    let measured = envelope_coverage(input.envelope)?;
    if !input
        .audible
        .difference(&measured)
        .map_err(plan_error)?
        .spans()
        .is_empty()
    {
        return Err(Error::value(
            "audible ranges lack measured envelope coverage",
        ));
    }
    let quiet = measured.difference(input.audible).map_err(plan_error)?;
    let transcript = match input.asr.state() {
        ObservationState::Observed(ObservationValue::Asr(transcript)) => Some(transcript),
        _ if input.occurrences.is_empty() && input.restart_targets.is_empty() => None,
        _ => return Err(Error::value("dialogue targets require observed ASR")),
    };
    let mut output = DialogueAnalysis::new(input.protected.clone());
    let mut reads = ReadDiscovery::default();
    if let Some(transcript) = transcript {
        reads.collect(
            &input,
            transcript,
            &measured,
            &quiet,
            &mut output,
            project_config,
        )?;
        if input.has_local_script_bindings() {
            let preliminary = compare_marker(&input, &output, &measured, Some(transcript))?;
            let proposals = marker_recovery::recover(
                &input,
                transcript,
                &measured,
                &preliminary,
                &output,
                &reads.handled_midline,
            )?;
            apply_recoveries(
                &input,
                transcript,
                &measured,
                &quiet,
                &mut output,
                &mut reads,
                proposals,
            )?;
        }
        let veto = input.protected.union(input.audible).map_err(plan_error)?;
        for (index, target) in input.restart_targets.iter().enumerate() {
            if let Some(split) = refine_restart(
                &input,
                transcript,
                target,
                index,
                &veto,
                &measured,
                &mut output.alignments,
            )? {
                output.restarts.push(split);
            }
        }
    }
    let mut dialogue_protected = merged(extent, reads.protections)?;
    if !reads.unbound_ranges.is_empty() {
        let unbound_merged = merged(extent, reads.unbound_ranges)?;
        dialogue_protected = dialogue_protected
            .difference(&unbound_merged)
            .map_err(plan_error)?;
    }
    output.protected = input
        .protected
        .union(&dialogue_protected)
        .map_err(plan_error)?;
    output.markers = compare_marker(&input, &output, &measured, transcript)?;
    make_take_groups(
        &mut output,
        &reads.handled_midline,
        input.pickup_segments,
        transcript,
        project_config,
    )?;
    make_midline_groups(&mut output, &reads.midline_pieces, input.pickup_segments);
    make_inside_groups(&mut output)?;
    make_outside_groups(&mut output, &reads.extra_outside)?;
    Ok(output)
}

fn check_input(input: &DialogueInput<'_>) -> Result<()> {
    let extent = input.snapshot.bundle().extent();
    for (observation, kind, role) in [
        (Some(input.asr), ObservationKind::Asr, AudioRole::Edit),
        (
            Some(input.envelope),
            ObservationKind::Envelope,
            AudioRole::Edit,
        ),
        (
            input.emissions,
            ObservationKind::CtcEmissions,
            AudioRole::Edit,
        ),
        (input.marker, ObservationKind::Marker, AudioRole::Marker),
    ] {
        if observation.is_some_and(|o| {
            o.snapshot_id() != input.snapshot.identity()
                || o.kind() != kind
                || o.subject().role != role
                || o.subject().media_id.as_ref()
                    != input.snapshot.audio(role).map(|a| a.media().id())
        }) {
            return Err(Error::value(
                "dialogue observation kind or original audio binding differs",
            ));
        }
    }
    for spans in [input.audible, input.protected] {
        if spans.clock() != extent.clock() {
            return Err(Error::value(
                "dialogue ranges use another original audio clock",
            ));
        }
        for &span in spans.spans() {
            if !extent.contains(span).map_err(plan_error)? {
                return Err(Error::value("dialogue ranges are outside original audio"));
            }
        }
    }
    Ok(())
}
