use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_plan::{
    decisions::{CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput},
    gap_discovery::{
        self, AdditionalEvidenceKind, GapDiscovery, GapReasonKind, IndependentGapEvidence,
    },
    interval::{DisjointSpans, Interval},
    observation::{
        AsrPositionEvidence, MethodIdentity, Observation as MeasuredObservation,
        ObservationAbsence, ObservationKind, ObservationOrigin, ObservationState, ObservationValue,
    },
    snapshot::{AudioRole, ContentHash},
    time::{Coordinate, Source},
};
use sha2::{Digest, Sha256};

use crate::{script::LineKind, work::PreparedTrack};

use super::{
    invalid, AnalysisArtifact, Candidate, CandidateGeometry, Dialogue, DiscoveryGroup,
    DiscoveryGroupKind, Document, Frames, IndependentEvidence, MarkerFile, Observation, Origin,
    Pulse, RecoveredDialoguePosition, Revisions, Segment, SourceFile, State, SCHEMA,
};

pub struct AnalysisRefinements<'a> {
    pub gaps: GapDiscovery,
    pub candidates: Vec<CandidateInput>,
    pub candidate_groups: Vec<DiscoveryGroupInput>,
    pub observations: Vec<&'a MeasuredObservation>,
    pub recovered_dialogue_positions: Vec<RecoveredDialoguePosition>,
    pub evidence_sha256: ContentHash,
}

pub enum GapEvidence<'a> {
    Independent(&'a [IndependentGapEvidence]),
    Refined(Box<AnalysisRefinements<'a>>),
}

#[expect(
    clippy::too_many_arguments,
    reason = "The artifact joins separate measured observations, spans and script geometry"
)]
pub fn from_observations(
    track: &PreparedTrack,
    asr: &MeasuredObservation,
    envelope: &MeasuredObservation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    marker_observation: Option<&MeasuredObservation>,
    candidate_geometry: CandidateGeometry,
    lines: &BTreeMap<usize, String>,
    evidence: GapEvidence<'_>,
) -> io::Result<AnalysisArtifact> {
    let (output, refinements, recovered_dialogue_positions) = match evidence {
        GapEvidence::Independent(additional) => (
            gap_discovery::build(
                &track.snapshot,
                asr,
                envelope,
                audible,
                protected,
                gap_discovery::GapOptions {
                    additional,
                    long_wait_s: track.project.settings.long_wait_s,
                    ..Default::default()
                },
            )
            .map_err(invalid)?,
            None,
            Vec::new(),
        ),
        GapEvidence::Refined(refined) => (
            refined.gaps,
            Some((
                refined.candidates,
                refined.candidate_groups,
                refined.observations,
                refined.evidence_sha256,
            )),
            refined.recovered_dialogue_positions,
        ),
    };
    let snapshot = &track.snapshot;
    let binding = snapshot.source_binding();
    if track.script.sha256 != snapshot.script().to_hex() {
        return Err(invalid("analysis script differs from the snapshot"));
    }
    let independent_gap_evidence = output
        .reasons
        .iter()
        .flat_map(|reason| {
            reason.independent.iter().filter_map(|item| {
                let candidate_ids: Vec<_> = reason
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
                let kind = match item.kind {
                    AdditionalEvidenceKind::IndependentNonPerformance => "non_performance",
                    AdditionalEvidenceKind::ConflictingAlignment => "conflicting_alignment",
                    _ => return None,
                };
                let (origin, cache_key) = match item.origin {
                    ObservationOrigin::Live => (Origin::Live, None),
                    ObservationOrigin::Replay { cache_key } => {
                        (Origin::Replay, Some(cache_key.to_hex()))
                    }
                };
                Some(IndependentEvidence {
                    observation_id: item.observation_id.as_str().into(),
                    range: interval(item.range),
                    kind: kind.into(),
                    reason: item.reason.clone(),
                    candidate_ids,
                    method: item.method.clone(),
                    origin,
                    cache_key,
                })
            })
        })
        .collect::<Vec<_>>();
    let dialogue: Vec<_> = track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some(Dialogue {
                dialogue_id: line.id.clone(),
                text: text.clone(),
            }),
            _ => None,
        })
        .collect();
    let marker = snapshot.audio(AudioRole::Marker).map(|audio| MarkerFile {
        media_id: audio.media().id().as_str().into(),
        sha256: audio.sha256().to_hex(),
        sample_rate: audio.media().rate().hz(),
        frame_count: audio.media().frames(),
    });
    let reasons: BTreeMap<_, _> = output
        .reasons
        .iter()
        .map(|reason| {
            let mut seen = BTreeSet::new();
            let text = reason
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
            (reason.group_id.as_str(), text)
        })
        .collect();
    let mut candidates: Vec<Candidate> = output
        .candidates
        .into_iter()
        .map(Candidate::Range)
        .collect();
    let mut candidate_groups = output
        .candidate_groups
        .into_iter()
        .map(|group| {
            let DiscoveryGroupKindInput::SpanGroup {
                candidate_ids,
                evidence,
            } = group.kind
            else {
                return Err(invalid("gap planner returned a non-span discovery group"));
            };
            let reason = reasons
                .get(group.id.as_str())
                .ok_or_else(|| invalid("missing gap group reason"))?;
            Ok(DiscoveryGroup {
                group_id: group.id,
                reason: reason.clone(),
                kind: DiscoveryGroupKind::SpanGroup {
                    candidate_ids,
                    evidence: evidence
                        .try_map_ranges(|range, _| Ok::<_, io::Error>(interval(range)))?,
                },
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let mut asr_summary = observation_summary(asr);
    for (index, line) in lines {
        let segment = asr_summary
            .segments
            .as_mut()
            .and_then(|segments| segments.get_mut(*index))
            .ok_or_else(|| invalid("dialogue alignment returned an unknown ASR segment"))?;
        segment.dialogue_id = Some(line.clone());
    }
    let mut observations = vec![asr_summary, observation_summary(envelope)];
    if let Some(observation) = marker_observation {
        if observation.snapshot_id() != snapshot.identity()
            || observation.kind() != ObservationKind::Marker
            || observation.subject().role != AudioRole::Marker
        {
            return Err(invalid("Marker observation has a different input binding"));
        }
        observations.push(observation_summary(observation));
    }
    let mut observation_revision = Sha256::new();
    if !recovered_dialogue_positions.is_empty() {
        observation_revision.update(b"otohane.recovered-dialogue-positions.v1\0");
        observation_revision
            .update(serde_json::to_vec(&recovered_dialogue_positions).map_err(invalid)?);
    }
    if let Some((extra_candidates, extra_groups, extra_observations, evidence_sha256)) = refinements
    {
        candidates.extend(extra_candidates.into_iter().map(Candidate::Range));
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
        for observation in extra_observations {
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
        observation_revision.update(evidence_sha256.as_bytes());
    }
    let semantic_observations: Vec<_> = observations.iter().map(ObservationIdentity).collect();
    observation_revision.update(b"otohane.gap-observations.v3\0");
    observation_revision.update(serde_json::to_vec(&semantic_observations).map_err(invalid)?);
    observation_revision.update(observation_payload_hash(asr, envelope));
    for ranges in [audible, protected] {
        observation_revision.update((ranges.spans().len() as u64).to_le_bytes());
        for range in ranges.spans() {
            observation_revision.update(range.start().value().to_le_bytes());
            observation_revision.update(range.end().value().to_le_bytes());
        }
    }
    let document = Document {
        schema: SCHEMA.into(),
        work_id: binding.work_id().as_str().into(),
        track_id: binding.track_id().as_str().into(),
        source: SourceFile {
            source_id: binding.source_id().as_str().into(),
            sha256: binding.sha256().into(),
            sample_rate: binding.clock().rate().hz(),
            frame_count: binding.frame_count(),
        },
        marker,
        provenance: Revisions {
            script_revision: snapshot.script().to_hex(),
            observation_revision: format!("{:x}", observation_revision.finalize()),
            rule_revision: "otohane.gap-discovery.v1".into(),
            profile_revision: snapshot.profile().hash().to_hex(),
        },
        dialogue,
        observations,
        candidates,
        candidate_groups,
        independent_gap_evidence,
        candidate_edges: candidate_geometry.edges,
        candidate_ranges: candidate_geometry.ranges,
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
    let (origin, cache_key) = match observation.origin() {
        Some(ObservationOrigin::Live) => (Some(Origin::Live), None),
        Some(ObservationOrigin::Replay { cache_key }) => {
            (Some(Origin::Replay), Some(cache_key.to_hex()))
        }
        None => (None, None),
    };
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
    if let ObservationState::Observed(ObservationValue::Asr(asr)) = asr.state() {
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
    if let ObservationState::Observed(ObservationValue::Envelope(envelope)) = envelope.state() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{Line, LineKind, Script};
    use otohane_foundation::config::ProjectConfig;
    use otohane_plan::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
        decisions::{BindingInput, SourceBinding},
        interval::SourceRange,
        observation::{
            AcousticEnvelope, AsrSegment, AsrTranscript, ChannelEnvelope, EnvelopeWindow,
            MethodIdentityInput, ObservationInput, ObservationSubject,
        },
        snapshot::{AudioIdentity, InputSnapshot, InputSnapshotInput, VersionedContent},
        time::{Clock, SampleRate},
    };
    use std::sync::Arc;

    #[test]
    fn independent_gap_evidence_respects_project_long_wait_s() {
        let rate = SampleRate::new(48_000).expect("rate");
        let clock = Clock::new(7, rate).expect("clock");
        let total_frames = 480_000;
        let hash = |c: char| ContentHash::parse_hex(&c.to_string().repeat(64)).expect("hash");
        let binding = SourceBinding::parse(BindingInput {
            work_id: "SYNTHETIC".into(),
            track_id: "Tr1".into(),
            source_id: "raw-Tr1".into(),
            sha256: hash('a').to_hex(),
            clock,
            frame_count: total_frames,
        })
        .expect("binding");
        let media = MediaAsset::new(
            MediaId::new("raw-Tr1").expect("media id"),
            rate,
            total_frames,
            Channels::Mono,
        )
        .expect("media");
        let edit = AudioIdentity::new(AudioRole::Edit, media.clone(), hash('a'), clock)
            .expect("audio identity");
        let bundle = ChannelBundle::new(clock, media, None, None).expect("bundle");
        let snapshot = InputSnapshot::new(InputSnapshotInput {
            identity: hash('1'),
            config: hash('b'),
            script: hash('c'),
            profile: VersionedContent::new("profile".into(), "1".into(), hash('d'))
                .expect("profile"),
            source: binding,
            bundle,
            audio: vec![edit],
            se_labels: None,
            se_catalog: None,
        })
        .expect("snapshot");

        let extent = snapshot.bundle().extent();
        let range = |start, end| SourceRange::from_values(clock, start, end).expect("range");
        let spans = |items: &[(i64, i64)]| {
            DisjointSpans::new(clock, items.iter().map(|&(a, b)| range(a, b)).collect())
                .expect("spans")
        };

        // Speech at [0, 48_000] and [216_000, 264_000] leaves a 3.5 s quiet wait (168_000 frames).
        let asr_value = ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            coverage: spans(&[(0, total_frames)]),
            segments: vec![
                AsrSegment {
                    text: "a".into(),
                    range: range(0, 48_000),
                    position: AsrPositionEvidence::ProviderVerified,
                },
                AsrSegment {
                    text: "b".into(),
                    range: range(216_000, 264_000),
                    position: AsrPositionEvidence::ProviderVerified,
                },
            ],
            unaligned: vec![],
        });
        let audible = spans(&[(0, 48_000), (216_000, 264_000)]);
        let protected = spans(&[]);
        let env_value = ObservationValue::Envelope(AcousticEnvelope {
            windows: (0..total_frames)
                .step_by(480)
                .map(|start| {
                    let r = range(start, start + 480);
                    let rms = if audible.intersects(r).expect("intersects") {
                        0.1
                    } else {
                        0.0
                    };
                    EnvelopeWindow {
                        range: r,
                        channels: vec![ChannelEnvelope { rms, peak: rms }],
                    }
                })
                .collect(),
        });
        let make_obs = |id: &str, value: ObservationValue, params: BTreeMap<String, String>| {
            let method = MethodIdentity::new(MethodIdentityInput {
                implementation: VersionedContent::contract(id, "1").expect("impl"),
                runtime: VersionedContent::contract("test", "1").expect("runtime"),
                parameters: params,
                parameters_hash: hash('e'),
                models: BTreeMap::new(),
                provider: "test".into(),
            })
            .expect("method");
            MeasuredObservation::new(
                ObservationInput {
                    id: id.into(),
                    snapshot_id: snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Edit,
                        media_id: Some(MediaId::new("raw-Tr1").expect("id")),
                        range: extent,
                    },
                    method: Some(method),
                    origin: Some(ObservationOrigin::Live),
                    state: ObservationState::Observed(value),
                    provenance: None,
                },
                &snapshot,
            )
            .expect("observation")
        };
        let asr = make_obs("asr", asr_value, BTreeMap::new());
        let envelope = make_obs(
            "env",
            env_value,
            BTreeMap::from([
                ("window_samples".into(), "480".into()),
                ("hop_samples".into(), "480".into()),
            ]),
        );

        let build_with_wait = |long_wait_s: f64| {
            let mut project = ProjectConfig::default();
            project.settings.long_wait_s = Some(long_wait_s);
            let track = PreparedTrack {
                project: Arc::new(project),
                edit_audio: Default::default(),
                snapshot: snapshot.clone(),
                script: Script {
                    compiled: None,
                    readings: Default::default(),
                    events: Default::default(),
                    sha256: snapshot.script().to_hex(),
                    lines: vec![Line {
                        id: "line-1".into(),
                        line_number: 1,
                        kind: LineKind::Dialogue("声".into()),
                    }],
                },
                processed_sync: None,
                labels: None,
                continuous_se_onset: Default::default(),
                se_gain_adjustments: Default::default(),
                se_label_gain_adjustments: Default::default(),
                se_pan_adjustments: Default::default(),
                build_settings_sha256: hash('9'),
                config_file_sha256: hash('0'),
            };
            let artifact = from_observations(
                &track,
                &asr,
                &envelope,
                &audible,
                &protected,
                None,
                CandidateGeometry::default(),
                &BTreeMap::new(),
                GapEvidence::Independent(&[]),
            )
            .expect("from_observations");
            crate::analysis::decode(artifact.bytes, &track.snapshot).expect("decode analysis")
        };

        let default_wait = build_with_wait(5.0);
        assert!(
            default_wait.input.candidates.is_empty(),
            "3.5 s gap must not be flagged when long_wait_s = 5.0"
        );

        let short_wait = build_with_wait(3.0);
        assert!(
            !short_wait.input.candidates.is_empty(),
            "3.5 s gap must be flagged when long_wait_s = 3.0"
        );
    }
}
