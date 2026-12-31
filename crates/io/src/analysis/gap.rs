use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_plan::{
    discovery::{CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput},
    gap_discovery::{GapDiscovery, GapGroup, GapReasonKind},
    interval::{DisjointSpans, Interval},
    observation::{
        AsrPositionEvidence, MethodIdentity, Observation as MeasuredObservation,
        ObservationAbsence, ObservationKind, ObservationOrigin, ObservationState, ObservationValue,
    },
    snapshot::{AudioRole, ContentHash},
    time::{Coordinate, Source},
};
use sha2::{Digest, Sha256};

use crate::work::PreparedTrack;

use super::{
    invalid, AnalysisArtifact, Candidate, CandidateGeometry, Dialogue, DiscoveryGroup,
    DiscoveryGroupKind, Document, Frames, IndependentEvidence, MarkerFile, Observation, Origin,
    Pulse, RecoveredDialoguePosition, Revisions, Segment, SourceFile, State, SCHEMA,
};

pub struct AnalysisRefinements<'a> {
    pub candidates: Vec<CandidateInput>,
    pub candidate_groups: Vec<DiscoveryGroupInput>,
    pub observations: Vec<&'a MeasuredObservation>,
    pub recovered_dialogue_positions: Vec<RecoveredDialoguePosition>,
    pub evidence_sha256: ContentHash,
}

pub struct AnalysisEvidence<'a> {
    pub asr: &'a MeasuredObservation,
    pub envelope: &'a MeasuredObservation,
    pub audible: &'a DisjointSpans<Source>,
    pub protected: &'a DisjointSpans<Source>,
    pub marker: Option<&'a MeasuredObservation>,
    pub geometry: CandidateGeometry,
    pub lines: &'a BTreeMap<usize, String>,
    pub gaps: GapDiscovery,
    pub refinements: Option<AnalysisRefinements<'a>>,
}

struct MeasuredInputs<'a> {
    asr: &'a MeasuredObservation,
    envelope: &'a MeasuredObservation,
    audible: &'a DisjointSpans<Source>,
    protected: &'a DisjointSpans<Source>,
}
fn wire_origin(origin: ObservationOrigin) -> (Origin, Option<String>) {
    match origin {
        ObservationOrigin::Live => (Origin::Live, None),
        ObservationOrigin::Replay { cache_key } => (Origin::Replay, Some(cache_key.to_hex())),
    }
}
fn independent_evidence(output: &GapDiscovery) -> Vec<IndependentEvidence> {
    output
        .groups
        .iter()
        .flat_map(|group| {
            group.independent.iter().filter_map(|item| {
                let candidate_ids: Vec<_> = group
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        candidate
                            .independent_observations
                            .contains(&item.observation_id)
                    })
                    .map(|candidate| candidate.candidate_id.clone())
                    .collect();
                if candidate_ids.is_empty() {
                    return None;
                }
                let (origin, cache_key) = wire_origin(item.origin);
                Some(IndependentEvidence {
                    observation_id: item.observation_id.as_str().into(),
                    range: interval(item.range),
                    kind: super::IndependentEvidenceKind::ConflictingAlignment,
                    reason: item.reason.clone(),
                    candidate_ids,
                    method: item.method.clone(),
                    origin,
                    cache_key,
                })
            })
        })
        .collect()
}
fn gap_groups(groups: Vec<GapGroup>) -> io::Result<Vec<DiscoveryGroup>> {
    groups
        .into_iter()
        .map(|group| {
            let mut seen = BTreeSet::new();
            let reason = group
                .candidates
                .iter()
                .map(|candidate| match candidate.kind {
                    GapReasonKind::LongWait => "長い待機",
                    GapReasonKind::AudibleWithoutAsr => "ASRのない有音",
                    GapReasonKind::UnverifiedSpeechPosition => "発話位置の未確認",
                    GapReasonKind::UnboundSpeech => "台本に結び付かない発話",
                })
                .filter(|label| seen.insert(*label))
                .collect::<Vec<_>>()
                .join("、");
            Ok(DiscoveryGroup {
                group_id: group.id,
                reason,
                kind: DiscoveryGroupKind::SpanGroup {
                    candidate_ids: group
                        .candidates
                        .into_iter()
                        .map(|candidate| candidate.candidate_id)
                        .collect(),
                    evidence: group
                        .evidence
                        .try_map_ranges(|range, _| Ok::<_, io::Error>(interval(range)))?,
                },
            })
        })
        .collect()
}
fn refined_groups(extra_groups: Vec<DiscoveryGroupInput>) -> io::Result<Vec<DiscoveryGroup>> {
    let mut candidate_groups = Vec::with_capacity(extra_groups.len());
    for group in extra_groups {
        let reason = match &group.kind {
            DiscoveryGroupKindInput::Take { .. } => "複数の完走テイク".into(),
            DiscoveryGroupKindInput::Span { candidate_id, .. } => span_reason(candidate_id),
            DiscoveryGroupKindInput::MoveBefore { .. } => {
                "巻末の別録りと本編の対応するテイク".into()
            }
            _ => {
                return Err(invalid(
                    "dialogue refinement needs take, span, or move_before groups",
                ))
            }
        };
        candidate_groups.push(DiscoveryGroup {
            group_id: group.id,
            reason,
            kind: group
                .kind
                .try_map_evidence(|_| Err(invalid("unexpected span group")))?,
        });
    }

    Ok(candidate_groups)
}

fn observation_revision(
    recovered_dialogue_positions: &[RecoveredDialoguePosition],
    evidence_sha256: Option<ContentHash>,
    observations: &[Observation],
    inputs: MeasuredInputs<'_>,
) -> io::Result<String> {
    let mut observation_revision = Sha256::new();
    if !recovered_dialogue_positions.is_empty() {
        observation_revision.update(b"otohane.recovered-dialogue-positions.v1\0");
        observation_revision
            .update(serde_json::to_vec(&recovered_dialogue_positions).map_err(invalid)?);
    }
    if let Some(evidence_sha256) = evidence_sha256 {
        observation_revision.update(evidence_sha256.as_bytes());
    }
    let semantic_observations: Vec<_> = observations.iter().map(ObservationIdentity).collect();
    observation_revision.update(b"otohane.gap-observations.v3\0");
    observation_revision.update(serde_json::to_vec(&semantic_observations).map_err(invalid)?);
    observation_revision.update(observation_payload_hash(inputs.asr, inputs.envelope));
    for ranges in [inputs.audible, inputs.protected] {
        observation_revision.update((ranges.spans().len() as u64).to_le_bytes());
        for range in ranges.spans() {
            observation_revision.update(range.start().value().to_le_bytes());
            observation_revision.update(range.end().value().to_le_bytes());
        }
    }

    Ok(format!("{:x}", observation_revision.finalize()))
}

pub fn from_observations(
    track: &PreparedTrack,
    inputs: AnalysisEvidence<'_>,
) -> io::Result<AnalysisArtifact> {
    let snapshot = &track.snapshot;
    let binding = snapshot.source_binding();
    if track.script.sha256 != snapshot.script().to_hex() {
        return Err(invalid("analysis script differs from the snapshot"));
    }

    let independent_gap_evidence = independent_evidence(&inputs.gaps);
    let GapDiscovery {
        candidates: raw,
        groups,
    } = inputs.gaps;
    let mut candidates: Vec<_> = raw.into_iter().map(Candidate::Range).collect();
    let mut candidate_groups = gap_groups(groups)?;
    let dialogue: Vec<_> = track
        .script
        .dialogue()
        .map(|(line, text)| Dialogue {
            dialogue_id: line.id.clone(),
            text: text.to_owned(),
        })
        .collect();
    let marker = snapshot.audio(AudioRole::Marker).map(|audio| MarkerFile {
        media_id: audio.media().id().as_str().into(),
        sha256: audio.sha256().to_hex(),
        sample_rate: audio.media().rate().hz(),
        frame_count: audio.media().frames(),
    });
    let mut asr_summary = observation_summary(inputs.asr);
    for (index, line) in inputs.lines {
        let segment = asr_summary
            .segments
            .as_mut()
            .and_then(|segments| segments.get_mut(*index))
            .ok_or_else(|| invalid("dialogue alignment returned an unknown ASR segment"))?;
        segment.dialogue_id = Some(line.clone());
    }
    let mut observations = vec![asr_summary, observation_summary(inputs.envelope)];
    if let Some(observation) = inputs.marker {
        if observation.snapshot_id() != snapshot.identity()
            || observation.kind() != ObservationKind::Marker
            || observation.subject().role != AudioRole::Marker
        {
            return Err(invalid("Marker observation has a different input binding"));
        }
        observations.push(observation_summary(observation));
    }

    let (recovered_dialogue_positions, evidence_sha256) = if let Some(refined) = inputs.refinements
    {
        candidates.extend(refined.candidates.into_iter().map(Candidate::Range));
        candidate_groups.extend(refined_groups(refined.candidate_groups)?);
        for observation in refined.observations {
            if observation.snapshot_id() != snapshot.identity()
                || !matches!(
                    observation.kind(),
                    ObservationKind::CtcEmissions | ObservationKind::CtcAlignment
                )
            {
                return Err(invalid(
                    "dialogue observation has a different snapshot or kind",
                ));
            }
            observations.push(observation_summary(observation));
        }

        (
            refined.recovered_dialogue_positions,
            Some(refined.evidence_sha256),
        )
    } else {
        (Vec::new(), None)
    };
    let observation_revision = observation_revision(
        &recovered_dialogue_positions,
        evidence_sha256,
        &observations,
        MeasuredInputs {
            asr: inputs.asr,
            envelope: inputs.envelope,
            audible: inputs.audible,
            protected: inputs.protected,
        },
    )?;
    let document = Document {
        schema: SCHEMA.into(),
        work_id: binding.work_id().as_str().into(),
        track_id: binding.track_id().as_str().into(),
        source: SourceFile {
            source_id: binding.source_id().as_str().into(),
            sha256: binding.sha256().to_hex(),
            sample_rate: binding.clock().rate().hz(),
            frame_count: binding.frame_count(),
        },
        marker,
        provenance: Revisions {
            script_revision: snapshot.script().to_hex(),
            observation_revision,
            rule_revision: "otohane.gap-discovery.v1".into(),
            profile_revision: snapshot.profile().hash().to_hex(),
        },
        dialogue,
        observations,
        candidates,
        candidate_groups,
        independent_gap_evidence,
        candidate_edges: inputs.geometry.edges,
        candidate_ranges: inputs.geometry.ranges,
        recovered_dialogue_positions,
    };
    let mut bytes = serde_json::to_vec_pretty(&document).map_err(invalid)?;
    bytes.push(b'\n');
    document.into_artifact(bytes, snapshot)
}

fn span_reason(candidate_id: &str) -> String {
    if candidate_id.starts_with("between-takes-") {
        "同じ台詞の読みと読みの間の音（リテイクの合図・咳払い・言いかけ）".into()
    } else if candidate_id.starts_with("hidden-retake-call-") {
        "言い直しの前のリテイクの合図（CTC）".into()
    } else if candidate_id.starts_with("hidden-retake-") {
        "台本の先の行の読みが混じった発話（CTC）".into()
    } else if candidate_id.starts_with("inside-cue-") {
        "読みの中のリテイクの合図".into()
    } else if candidate_id.starts_with("inside-restart-") {
        "読みの中の言いかけ・言い直し".into()
    } else if candidate_id.starts_with("inside-speech-") {
        "読みの中の台本にない発話".into()
    } else {
        "読みの ASR 区間のうち、台本の言葉の外の発話".into()
    }
}

struct ObservationIdentity<'a>(&'a Observation);

impl serde::Serialize for ObservationIdentity<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let observation = self.0;
        let mut out = serializer.serialize_map(None)?;
        out.serialize_entry("observation_id", &observation.observation_id)?;
        out.serialize_entry("kind", &observation.kind)?;
        out.serialize_entry("start", &observation.start)?;
        out.serialize_entry("end", &observation.end)?;
        if let Some(method) = &observation.method {
            out.serialize_entry("method", &MethodProjection(method))?;
        }
        out.serialize_entry("state", &observation.state)?;
        if let Some(segments) = &observation.segments {
            out.serialize_entry("segments", segments)?;
        }
        if let Some(pulses) = &observation.pulses {
            out.serialize_entry("pulses", pulses)?;
        }
        if let Some(code) = &observation.code {
            out.serialize_entry("code", code)?;
        }
        if let Some(reason) = &observation.reason {
            out.serialize_entry("reason", reason)?;
        }
        if let Some(provenance) = &observation.provenance {
            if !provenance.output_hashes.is_empty() {
                out.serialize_entry("output_hashes", &provenance.output_hashes)?;
            }
        }
        out.end()
    }
}

struct MethodProjection<'a>(&'a MethodIdentity);

impl serde::Serialize for MethodProjection<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let method = self.0;
        let mut out = serializer.serialize_map(Some(5))?;
        out.serialize_entry("implementation", &method.implementation)?;
        out.serialize_entry("parameters", &method.parameters)?;
        out.serialize_entry("parameters_hash", &method.parameters_hash)?;
        out.serialize_entry("models", &method.models)?;
        out.serialize_entry("provider", &method.provider)?;
        out.end()
    }
}

fn interval<C: Coordinate>(range: Interval<C>) -> Frames {
    Frames {
        start: range.start().value(),
        end: range.end().value(),
    }
}

fn observation_summary(observation: &MeasuredObservation) -> Observation {
    let range = observation.subject().range;
    let (origin, cache_key) = observation
        .origin()
        .map(wire_origin)
        .map_or((None, None), |(origin, key)| (Some(origin), key));
    let mut output = Observation {
        observation_id: observation.id().as_str().into(),
        kind: observation.kind(),
        start: range.start().value(),
        end: range.end().value(),
        method: observation.method().cloned(),
        origin,
        cache_key,
        provenance: observation.provenance().cloned(),
        state: State::Observed,
        segments: None,
        pulses: None,
        code: None,
        reason: None,
    };
    match observation.state() {
        ObservationState::Observed(value) => {
            if let ObservationValue::Asr(asr) = value {
                output.segments = Some(
                    asr.segments
                        .iter()
                        .enumerate()
                        .map(|(index, segment)| Segment {
                            observation_id: format!("{}-{index}", observation.id().as_str()),
                            start: segment.range.start().value(),
                            end: segment.range.end().value(),
                            text: segment.text.clone(),
                            classification: "speech".into(),
                            position_verified: segment.position
                                == AsrPositionEvidence::ProviderVerified,
                            dialogue_id: None,
                        })
                        .collect(),
                );
            }
            if let ObservationValue::Marker(marker) = value {
                output.pulses = Some(
                    marker
                        .pulses
                        .iter()
                        .map(|pulse| Pulse {
                            at: pulse.at.value(),
                            start: pulse.range.start().value(),
                            end: pulse.range.end().value(),
                            channel: pulse.channel,
                        })
                        .collect(),
                );
            }
        }
        ObservationState::NotObserved { reason, .. } => {
            output.state = State::NotObserved;
            output.reason = Some(match reason {
                ObservationAbsence::NotRequested => "not requested".into(),
                ObservationAbsence::NotApplicable { reason } => reason.clone(),
            });
        }
        ObservationState::Failed { failure, .. } => {
            output.state = State::Failed;
            output.code = Some(failure.code.clone());
            output.reason = Some(failure.reason.clone());
        }
    }
    output
}

fn observation_payload_hash(
    asr: &MeasuredObservation,
    envelope: &MeasuredObservation,
) -> impl AsRef<[u8]> {
    let mut hash = Sha256::new();
    let add_range = |hash: &mut Sha256, range: otohane_plan::interval::SourceRange| {
        hash.update(range.start().value().to_le_bytes());
        hash.update(range.end().value().to_le_bytes());
    };
    let add_text = |hash: &mut Sha256, text: &str| {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text.as_bytes());
    };
    hash.update(b"otohane.gap-evidence.v2\0");
    if let Some(asr) = asr.asr() {
        hash.update((asr.coverage.spans().len() as u64).to_le_bytes());
        for &range in asr.coverage.spans() {
            add_range(&mut hash, range);
        }
        hash.update((asr.segments.len() as u64).to_le_bytes());
        for _ in &asr.segments {
            hash.update([0]);
            hash.update(0_u64.to_le_bytes());
        }
        hash.update((asr.unaligned.len() as u64).to_le_bytes());
        for item in &asr.unaligned {
            add_text(&mut hash, &item.text);
            add_range(&mut hash, item.window);
        }
        match &asr.unplaced_ranges {
            None => hash.update([0]),
            Some(ranges) => {
                hash.update([1]);
                hash.update((ranges.spans().len() as u64).to_le_bytes());
                for &range in ranges.spans() {
                    add_range(&mut hash, range);
                }
            }
        }
    }
    if let Some(envelope) = envelope.envelope() {
        hash.update((envelope.windows.len() as u64).to_le_bytes());
        for window in &envelope.windows {
            add_range(&mut hash, window.range);
            for channel in &window.channels {
                hash.update(channel.rms.to_bits().to_le_bytes());
                hash.update(channel.peak.to_bits().to_le_bytes());
            }
        }
    }
    hash.finalize()
}
