use otohane_foundation::config::ProjectConfig;
use std::collections::BTreeSet;

use otohane_plan::{
    decisions::{CandidateInput, DiscoveryGroupKindInput, EvidenceState, Id, SpanGroupEvidence},
    gap_discovery::{
        self, AdditionalEvidenceKind, DialogueGapRange, GapDiscovery, IndependentGapEvidence,
    },
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrTranscript, CtcEmissions, CtcFrame, Observation,
        ObservationState, ObservationValue,
    },
    snapshot::{ContentHash, VersionedContent},
    time::Source,
};
use sha2::{Digest, Sha256};

use super::{
    dialogue::{
        analyze_dialogue, merged, DialogueAnalysis, DialogueInput, DialogueMarkers, MarkerRelation,
    },
    plan_error,
};
use crate::{Error, Result};

mod tail;

pub fn analyze_with_gaps(
    input: DialogueInput<'_>,
    recorded_evidence: &[IndependentGapEvidence],
    project_config: &ProjectConfig,
) -> Result<(DialogueAnalysis, GapDiscovery)> {
    analyze_with_gaps_excluding(input, recorded_evidence, &BTreeSet::new(), project_config)
}

pub fn analyze_with_gaps_excluding(
    input: DialogueInput<'_>,
    recorded_evidence: &[IndependentGapEvidence],
    scripted_segments: &BTreeSet<usize>,
    project_config: &ProjectConfig,
) -> Result<(DialogueAnalysis, GapDiscovery)> {
    analyze_with_gaps_excluding_with_long_wait(
        input,
        recorded_evidence,
        scripted_segments,
        project_config,
        None,
    )
}

pub fn analyze_with_gaps_excluding_with_long_wait(
    input: DialogueInput<'_>,
    recorded_evidence: &[IndependentGapEvidence],
    scripted_segments: &BTreeSet<usize>,
    project_config: &ProjectConfig,
    long_wait_s: Option<f64>,
) -> Result<(DialogueAnalysis, GapDiscovery)> {
    let mut dialogue = analyze_dialogue(input, project_config)?;
    let gap_protected = gap_only_protection(&input, &dialogue, scripted_segments)?;
    let mut evidence = recorded_evidence.to_vec();
    let emission = input.emissions.and_then(|observation| {
        let ObservationState::Observed(ObservationValue::CtcEmissions(frames)) =
            observation.state()
        else {
            return None;
        };
        Some((observation, frames))
    });
    let use_winners = emission
        .and_then(|(observation, _)| observation.method())
        .map(crate::conditions::framewise_gap_evidence)
        .transpose()?
        .unwrap_or(false);
    if let Some((observation, frames)) = emission.filter(|_| use_winners) {
        evidence.extend(detect_ctc_conflicts(
            &input,
            &gap_protected,
            observation,
            frames,
        )?);
    }
    let script_segments = input.has_local_script_bindings().then(|| {
        dialogue
            .reads
            .iter()
            .flat_map(|read| read.segments.iter().copied())
            .collect::<BTreeSet<_>>()
    });
    let unbound_unverified = script_segments.as_ref().and_then(|bound| {
        let ObservationState::Observed(ObservationValue::Asr(transcript)) = input.asr.state()
        else {
            return None;
        };
        Some(
            transcript
                .segments
                .iter()
                .enumerate()
                .filter(|(index, segment)| {
                    segment.position == AsrPositionEvidence::Unverified
                        && !bound.contains(index)
                        && !scripted_segments.contains(index)
                        && crate::dialogue::retake::is_unbound_speech_or_retake_cue(
                            &segment.text,
                            project_config,
                        )
                })
                .map(|(index, _)| index)
                .collect(),
        )
    });
    let parts: Vec<_> = dialogue
        .source_ranges
        .iter()
        .filter_map(|part| {
            Some(DialogueGapRange {
                asr_index: part.asr_index?,
                range: part.range,
                scripted: part.dialogue_id.is_some(),
            })
        })
        .collect();
    let mut gaps = gap_discovery::build(
        input.snapshot,
        input.asr,
        input.envelope,
        input.audible,
        &gap_protected,
        gap_discovery::GapOptions {
            additional: &evidence,
            script_segments: script_segments.as_ref(),
            unbound_unverified: unbound_unverified.as_ref(),
            dialogue_ranges: &parts,
            long_wait_s,
        },
    )
    .map_err(plan_error)?;
    split_long_waits(&mut gaps)?;
    drop_outside_asked_by_gaps(&mut dialogue, &gaps);
    ask_between_takes(&mut dialogue, &gaps, input.audible)?;
    tail::ask_hidden_retake(&input, &mut dialogue, &gaps)?;
    for (group, reason) in gaps.candidate_groups.iter_mut().zip(&mut gaps.reasons) {
        compare_gap(
            &dialogue,
            emission.map(|(_, frames)| frames),
            use_winners,
            &mut reason.evidence,
        )?;
        if let DiscoveryGroupKindInput::SpanGroup { evidence, .. } = &mut group.kind {
            *evidence = reason.evidence.clone();
        }
    }
    Ok((dialogue, gaps))
}

fn gap_only_protection(
    input: &DialogueInput<'_>,
    dialogue: &DialogueAnalysis,
    scripted_segments: &BTreeSet<usize>,
) -> Result<DisjointSpans<Source>> {
    let extent = input.snapshot.bundle().extent();
    let ids: BTreeSet<_> = dialogue
        .candidate_groups
        .iter()
        .filter_map(|group| match &group.kind {
            DiscoveryGroupKindInput::Take { candidate_ids, .. } => Some(candidate_ids),
            _ => None,
        })
        .flatten()
        .collect();
    let mut exclusions = dialogue
        .candidates
        .iter()
        .filter_map(|candidate| match candidate {
            CandidateInput { id, start, end } if ids.contains(id) => {
                Some(SourceRange::from_values(extent.clock(), *start, *end).map_err(plan_error))
            }
            _ => None,
        })
        .collect::<Result<Vec<_>>>()?;
    if input.has_local_script_bindings() {
        if let ObservationState::Observed(ObservationValue::Asr(transcript)) = input.asr.state() {
            for &index in scripted_segments {
                exclusions.push(
                    transcript
                        .segments
                        .get(index)
                        .ok_or_else(|| Error::value("unknown scripted ASR segment"))?
                        .range,
                );
            }
        }
    }
    dialogue
        .protected
        .union(&merged(extent, exclusions)?)
        .map_err(plan_error)
}

fn drop_outside_asked_by_gaps(dialogue: &mut DialogueAnalysis, gaps: &GapDiscovery) {
    let asked: Vec<(i64, i64)> = gaps
        .candidates
        .iter()
        .map(|candidate| (candidate.start, candidate.end))
        .collect();
    let dropped: Vec<String> = dialogue
        .candidates
        .iter()
        .filter_map(|candidate| match candidate {
            CandidateInput { id, start, end }
                if id.starts_with("outside-")
                    && asked.iter().any(|&(a, b)| a < *end && *start < b) =>
            {
                Some(id.clone())
            }
            _ => None,
        })
        .collect();
    dialogue.candidates.retain(
        |candidate| !matches!(candidate, CandidateInput { id, .. } if dropped.contains(id)),
    );
    dialogue.candidate_groups.retain(|group| {
        !matches!(&group.kind, DiscoveryGroupKindInput::Span { candidate_id, take_candidate_id: None } if dropped.contains(candidate_id))
    });
}

fn ask_between_takes(
    dialogue: &mut DialogueAnalysis,
    gaps: &GapDiscovery,
    audible: &DisjointSpans<Source>,
) -> Result<()> {
    use otohane_plan::decisions::DiscoveryGroupInput;
    let range_of = |candidates: &[CandidateInput], id: &str| {
        candidates.iter().find_map(|candidate| match candidate {
            CandidateInput {
                id: other,
                start,
                end,
            } if other == id => Some((*start, *end)),
            _ => None,
        })
    };
    let asked: Vec<(i64, i64)> = gaps
        .candidates
        .iter()
        .chain(&dialogue.candidates)
        .map(|candidate| (candidate.start, candidate.end))
        .collect();
    let mut added = Vec::new();
    for group in &dialogue.candidate_groups {
        let DiscoveryGroupKindInput::Take {
            dialogue_id,
            candidate_ids,
        } = &group.kind
        else {
            continue;
        };
        let mut reads: Vec<_> = candidate_ids
            .iter()
            .filter_map(|id| range_of(&dialogue.candidates, id))
            .collect();
        reads.sort();
        for pair in reads.windows(2) {
            let (start, end) = (pair[0].1, pair[1].0);
            let other_read = dialogue
                .reads
                .iter()
                .any(|read| read.coarse.start().value() < end && start < read.coarse.end().value());
            if start >= end || other_read || asked.iter().any(|&(a, b)| a < end && start < b) {
                continue;
            }
            let between =
                SourceRange::from_values(audible.clock(), start, end).map_err(plan_error)?;
            if audible.intersects(between).map_err(plan_error)? {
                added.push((dialogue_id.clone(), start, end));
            }
        }
    }
    for (line, start, end) in added {
        let id = format!("between-takes-{line}-{start}-{end}");
        dialogue.candidates.push(CandidateInput {
            id: id.clone(),
            start,
            end,
        });
        dialogue.candidate_groups.push(DiscoveryGroupInput {
            id: format!("group-{id}"),
            kind: DiscoveryGroupKindInput::Span {
                candidate_id: id,
                take_candidate_id: None,
            },
        });
    }
    Ok(())
}

fn split_long_waits(gaps: &mut GapDiscovery) -> Result<()> {
    use otohane_dsp::dialogue_gap::{LINE_GAP_KEEP_AFTER_SECONDS, LINE_GAP_KEEP_BEFORE_SECONDS};
    use otohane_plan::gap_discovery::GapReasonKind;
    let mut entries: Vec<Option<CandidateInput>> = std::mem::take(&mut gaps.candidates)
        .into_iter()
        .map(Some)
        .collect();
    let mut by_id: std::collections::HashMap<String, Vec<usize>> = std::collections::HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(CandidateInput { id, .. }) = entry {
            by_id.entry(id.clone()).or_default().push(index);
        }
    }
    for (group, reason) in gaps.candidate_groups.iter_mut().zip(&mut gaps.reasons) {
        let DiscoveryGroupKindInput::SpanGroup { candidate_ids, .. } = &mut group.kind else {
            continue;
        };
        let gap = reason.evidence.range;
        let rate = f64::from(gap.clock().rate().hz());
        let frames = |seconds: f64| (seconds * rate).round() as i64;
        let cuts = [
            gap.start().value() + frames(LINE_GAP_KEEP_AFTER_SECONDS),
            gap.end().value() - frames(LINE_GAP_KEEP_BEFORE_SECONDS),
        ];
        if cuts[0] >= cuts[1] {
            continue;
        }
        let mut ids = Vec::new();
        let mut reasons = Vec::new();
        for item in std::mem::take(&mut reason.candidates) {
            let position = by_id.get(&item.candidate_id).and_then(|indices| {
                indices
                    .iter()
                    .copied()
                    .find(|&index| entries[index].is_some())
            });
            let (Some(position), GapReasonKind::LongWait | GapReasonKind::AudibleWithoutAsr) =
                (position, item.kind)
            else {
                ids.push(item.candidate_id.clone());
                reasons.push(item);
                continue;
            };
            let CandidateInput { start, end, .. } =
                entries[position].take().expect("live candidate position");
            let mut edges = vec![start];
            edges.extend(cuts.into_iter().filter(|&cut| start < cut && cut < end));
            edges.push(end);
            for pair in edges.windows(2) {
                let id = format!(
                    "gap-{}-{}-{}-{}",
                    item.kind.id_component(),
                    if item.audible { "sound" } else { "quiet" },
                    pair[0],
                    pair[1]
                );
                by_id.entry(id.clone()).or_default().push(entries.len());
                entries.push(Some(CandidateInput {
                    id: id.clone(),
                    start: pair[0],
                    end: pair[1],
                }));
                ids.push(id.clone());
                reasons.push(otohane_plan::gap_discovery::GapCandidateReason {
                    candidate_id: id,
                    ..item.clone()
                });
            }
        }
        *candidate_ids = ids;
        reason.candidates = reasons;
    }
    gaps.candidates = entries.into_iter().flatten().collect();
    Ok(())
}

fn detect_ctc_conflicts(
    input: &DialogueInput<'_>,
    protected: &DisjointSpans<Source>,
    observation: &Observation,
    emissions: &CtcEmissions,
) -> Result<Vec<IndependentGapEvidence>> {
    let (
        ObservationState::Observed(ObservationValue::Asr(asr)),
        ObservationState::Observed(ObservationValue::Envelope(envelope)),
    ) = (input.asr.state(), input.envelope.state())
    else {
        return Ok(Vec::new());
    };
    let eligible = eligible_audio(
        input.snapshot.bundle().extent(),
        asr,
        input.audible,
        protected,
    )?;
    let ranges = conflicting_windows(envelope, emissions, &eligible)?;
    let method = detector_identity(observation)?;
    ranges.into_iter().map(|range| {
        let id = format!(
            "ctc-gap-{}-{}-{}",
            observation.id().as_str(),
            range.start().value(),
            range.end().value()
        );
        Ok(IndependentGapEvidence {
            snapshot_id: input.snapshot.identity(),
            observation_id: Id::parse(id).map_err(|error| Error::value(format!("{error:?}")))?,
            range,
            kind: AdditionalEvidenceKind::ConflictingAlignment,
            method: method.clone(),
            origin: observation.origin().expect("observed emissions have an origin"),
            reason: format!(
                "CTC emission {} has a unique phonetic winner in a measured audible window outside located ASR and protected voice",
                observation.id().as_str(),
            ),
        })
    }).collect()
}

fn eligible_audio(
    extent: SourceRange,
    asr: &AsrTranscript,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
) -> Result<DisjointSpans<Source>> {
    let verified = merged(
        extent,
        asr.segments
            .iter()
            .filter(|segment| segment.position == AsrPositionEvidence::ProviderVerified)
            .map(|segment| segment.range)
            .collect(),
    )?;
    if verified.spans().is_empty() {
        return Ok(verified);
    }
    audible
        .intersection(&asr.coverage)
        .and_then(|covered| covered.difference(&verified))
        .and_then(|outside_speech| outside_speech.difference(protected))
        .map_err(plan_error)
}

fn conflicting_windows(
    envelope: &AcousticEnvelope,
    emissions: &CtcEmissions,
    eligible: &DisjointSpans<Source>,
) -> Result<Vec<SourceRange>> {
    let mut ranges: Vec<SourceRange> = Vec::new();
    let mut sound = eligible.spans().iter().peekable();
    for window in &envelope.windows {
        while sound
            .peek()
            .is_some_and(|s| s.end().value() <= window.range.start().value())
        {
            sound.next();
        }
        if sound
            .peek()
            .is_none_or(|s| !s.contains(window.range).unwrap_or(false))
        {
            continue;
        }
        let start = emissions
            .frames
            .partition_point(|f| f.range.start().value() < window.range.start().value());
        let phonetic = emissions.frames[start..]
            .iter()
            .take_while(|f| f.range.end().value() <= window.range.end().value())
            .any(|frame| {
                winner(&frame.log_probs)
                    .is_some_and(|i| i != emissions.blank_index && emissions.labels[i] != "*")
            });
        if !phonetic {
            continue;
        }
        if let Some(previous) = ranges
            .last_mut()
            .filter(|r| r.end().value() >= window.range.start().value())
        {
            if window.range.end().value() > previous.end().value() {
                *previous =
                    SourceRange::new(previous.start(), window.range.end()).map_err(plan_error)?;
            }
        } else {
            ranges.push(window.range);
        }
    }
    Ok(ranges)
}

fn winner(probabilities: &[f64]) -> Option<usize> {
    let mut best = f64::NEG_INFINITY;
    let mut winner = None;
    for (i, &value) in probabilities.iter().enumerate() {
        if value > best {
            best = value;
            winner = Some(i);
        } else if value == best {
            winner = None;
        }
    }
    winner
}

fn detector_identity(observation: &Observation) -> Result<VersionedContent> {
    let parent = observation
        .method()
        .expect("observed emissions have a method");
    let mut hash = Sha256::new();
    hash.update(b"otohane.ctc-gap-evidence.v1\0");
    hash.update(parent.implementation.hash().to_hex());
    hash.update(parent.parameters_hash.to_hex());
    for (model, identity) in &parent.models {
        hash.update((model.len() as u64).to_le_bytes());
        hash.update(model);
        match identity {
            otohane_plan::observation::ModelIdentity::Known { sha256: digest } => {
                hash.update([1]);
                hash.update(digest.to_hex());
            }
            otohane_plan::observation::ModelIdentity::Unknown { reason } => {
                hash.update([0]);
                hash.update((reason.len() as u64).to_le_bytes());
                hash.update(reason);
            }
        }
    }
    let digest = ContentHash::parse_hex(&format!("{:x}", hash.finalize())).map_err(plan_error)?;
    VersionedContent::new("ctc-gap-conflict".into(), "v1".into(), digest).map_err(plan_error)
}

fn compare_gap(
    dialogue: &DialogueAnalysis,
    emissions: Option<&CtcEmissions>,
    use_winners: bool,
    group: &mut SpanGroupEvidence,
) -> Result<()> {
    let left = group.left_asr.as_ref().and_then(|left| {
        dialogue
            .reads
            .iter()
            .find(|read| read.segments.last() == Some(&left.index) && read.lexical.is_some())
    });
    let right = group.right_asr.as_ref().and_then(|right| {
        dialogue
            .reads
            .iter()
            .find(|read| read.segments.first() == Some(&right.index) && read.lexical.is_some())
    });
    if use_winners
        && group.alignment == EvidenceState::Unavailable
        && left.is_some()
        && right.is_some()
        && emissions.is_some_and(|frames| observed_blank(frames, group.range))
    {
        group.alignment = EvidenceState::Agree;
    }
    if let DialogueMarkers::Observed(markers) = &dialogue.markers {
        for marker in markers {
            if marker.relation == MarkerRelation::Uncorroborated
                && left.is_some()
                && right.is_some()
                && emissions
                    .is_some_and(|frames| covered_frames(frames, marker.pulse.range).is_some())
                && group
                    .range
                    .contains(marker.pulse.range)
                    .map_err(plan_error)?
            {
                group.marker = EvidenceState::Disagree;
                break;
            }
            if marker.relation == MarkerRelation::CorroboratedRestart
                && right.and_then(|read| read.lexical.map(|r| r.start().value()))
                    == marker.restart_at
            {
                group.marker = EvidenceState::Agree;
            }
        }
    }
    Ok(())
}

fn observed_blank(emissions: &CtcEmissions, range: SourceRange) -> bool {
    covered_frames(emissions, range).is_some_and(|frames| {
        frames
            .iter()
            .all(|f| winner(&f.log_probs) == Some(emissions.blank_index))
    })
}

pub(crate) fn covered_frames(emissions: &CtcEmissions, range: SourceRange) -> Option<&[CtcFrame]> {
    let start = emissions
        .frames
        .partition_point(|f| f.range.end().value() <= range.start().value());
    let end = emissions
        .frames
        .partition_point(|f| f.range.start().value() < range.end().value());
    let frames = &emissions.frames[start..end];
    let covered = frames.first()?.range.start().value() <= range.start().value()
        && frames.last()?.range.end().value() >= range.end().value()
        && frames
            .windows(2)
            .all(|pair| pair[0].range.end() == pair[1].range.start());
    covered.then_some(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_plan::{
        observation::{AsrSegment, EnvelopeWindow},
        time::{Clock, SampleRate},
    };

    #[test]
    fn verified_speech_is_removed_before_merging_ctc_windows() {
        let clock = Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let extent = range(0, 50);
        let segment = |range, position| AsrSegment {
            text: "声".into(),
            range,

            position,
        };
        let asr = AsrTranscript {
            unplaced_ranges: None,
            coverage: DisjointSpans::new(clock, vec![extent]).unwrap(),
            segments: vec![
                segment(range(0, 10), AsrPositionEvidence::Unverified),
                segment(range(10, 16), AsrPositionEvidence::ProviderVerified),
                segment(range(14, 20), AsrPositionEvidence::ProviderVerified),
            ],
            unaligned: Vec::new(),
        };
        let windows: Vec<_> = (0..50)
            .step_by(10)
            .map(|start| range(start, start + 10))
            .collect();
        let envelope = AcousticEnvelope {
            windows: windows
                .iter()
                .map(|&range| EnvelopeWindow {
                    range,
                    channels: vec![],
                })
                .collect(),
        };
        let emissions = CtcEmissions {
            labels: vec!["-".into(), "a".into(), "*".into()],
            blank_index: 0,
            frames: windows
                .into_iter()
                .map(|range| CtcFrame {
                    range,
                    log_probs: vec![-5.0, -0.1, -5.0],
                })
                .collect(),
        };
        let audible = DisjointSpans::new(clock, vec![extent]).unwrap();
        let protected = DisjointSpans::new(clock, vec![range(40, 50)]).unwrap();
        let previous_mask = audible.difference(&protected).unwrap();
        assert_eq!(
            conflicting_windows(&envelope, &emissions, &previous_mask).unwrap(),
            [range(0, 40)]
        );

        let eligible = eligible_audio(extent, &asr, &audible, &protected).unwrap();
        assert_eq!(
            conflicting_windows(&envelope, &emissions, &eligible).unwrap(),
            [range(0, 10), range(20, 40)]
        );
        println!("CTC adjacent windows 0..40 -> 0..10 and 20..40; verified ASR 10..20 and protection 40..50 excluded");
    }

    #[test]
    fn analyze_with_gaps_excluding_with_long_wait_respects_preset_threshold() {
        use otohane_plan::{
            bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
            decisions::{BindingInput, SourceBinding},
            gap_discovery::GapReasonKind,
            observation::{
                ChannelEnvelope, MethodIdentity, MethodIdentityInput, ObservationInput,
                ObservationOrigin, ObservationSubject,
            },
            snapshot::{AudioIdentity, AudioRole, InputSnapshot, InputSnapshotInput},
        };
        use std::collections::BTreeMap;

        let rate = SampleRate::new(1_000).expect("sample rate");
        let clock = Clock::new(1, rate).expect("clock");
        let frames = 10_000_i64;
        let sha = ContentHash::from([1_u8; 32]);
        let edit = MediaAsset::new(
            MediaId::new("edit").expect("media id"),
            rate,
            frames,
            Channels::Stereo,
        )
        .expect("media asset");
        let raw = BindingInput {
            work_id: "work".into(),
            track_id: "Tr1".into(),
            source_id: "edit".into(),
            sha256: sha.to_hex(),
            clock,
            frame_count: frames,
        };
        let snapshot = InputSnapshot::new(InputSnapshotInput {
            identity: ContentHash::from([3_u8; 32]),
            source: SourceBinding::parse(raw).expect("binding"),
            bundle: ChannelBundle::new(clock, edit.clone(), None, None).expect("bundle"),
            audio: vec![AudioIdentity::new(AudioRole::Edit, edit, sha, clock).expect("audio id")],
            config: ContentHash::from([4_u8; 32]),
            script: ContentHash::from([5_u8; 32]),
            profile: VersionedContent::new(
                "profile".into(),
                "v1".into(),
                ContentHash::from([6_u8; 32]),
            )
            .expect("profile"),
            se_labels: None,
            se_catalog: None,
        })
        .expect("snapshot");

        let extent = snapshot.bundle().extent();
        let seg1 = SourceRange::from_values(clock, 0, 1_000).expect("seg1");
        let seg2 = SourceRange::from_values(clock, 5_000, 6_000).expect("seg2");
        let audible = DisjointSpans::new(clock, vec![seg1, seg2]).expect("audible");
        let protected = DisjointSpans::empty(clock);

        let hash = ContentHash::from([0xaa_u8; 32]);
        let make_obs = |id: &str,
                        value: ObservationValue,
                        parameters: &[(&str, &str)]|
         -> Observation {
            let method = MethodIdentity::new(MethodIdentityInput {
                implementation: VersionedContent::new("synthetic-meter".into(), "v1".into(), hash)
                    .expect("impl"),
                parameters: parameters
                    .iter()
                    .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
                parameters_hash: hash,
                models: BTreeMap::new(),
                runtime: VersionedContent::new("synthetic-runtime".into(), "v1".into(), hash)
                    .expect("runtime"),
                provider: "synthetic".into(),
            })
            .expect("method");
            Observation::new(
                ObservationInput {
                    id: id.into(),
                    snapshot_id: snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Edit,
                        media_id: Some(snapshot.bundle().edit().id().clone()),
                        range: extent,
                    },
                    method: Some(method),
                    origin: Some(ObservationOrigin::Live),
                    provenance: None,
                    state: ObservationState::Observed(value),
                },
                &snapshot,
            )
            .expect("observation")
        };

        let asr = make_obs(
            "asr",
            ObservationValue::Asr(AsrTranscript {
                unplaced_ranges: None,
                coverage: DisjointSpans::new(clock, vec![extent]).expect("coverage"),
                segments: vec![
                    AsrSegment {
                        text: "声".into(),
                        range: seg1,
                        position: AsrPositionEvidence::ProviderVerified,
                    },
                    AsrSegment {
                        text: "声".into(),
                        range: seg2,
                        position: AsrPositionEvidence::ProviderVerified,
                    },
                ],
                unaligned: Vec::new(),
            }),
            &[],
        );
        let mut windows = Vec::new();
        for start in (0..frames).step_by(500) {
            let range = SourceRange::from_values(clock, start, start + 500).expect("window range");
            let rms = if audible.intersects(range).expect("intersects") {
                0.1
            } else {
                0.0001
            };
            windows.push(EnvelopeWindow {
                range,
                channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
            });
        }
        let envelope = make_obs(
            "env",
            ObservationValue::Envelope(AcousticEnvelope { windows }),
            &[("window_samples", "500"), ("hop_samples", "500")],
        );

        let input = DialogueInput {
            snapshot: &snapshot,
            asr: &asr,
            emissions: None,
            envelope: &envelope,
            marker: None,
            audible: &audible,
            protected: &protected,
            occurrences: &[],
            restart_targets: &[],
            script: &[],
            script_readings: &[],
            script_kana_counts: &[],
            pickup_segments: &[],
        };
        let empty = BTreeSet::new();
        let config = ProjectConfig::default();

        let (_, default_gaps) =
            analyze_with_gaps_excluding_with_long_wait(input, &[], &empty, &config, Some(5.0))
                .expect("default gaps");
        let (_, narration_gaps) =
            analyze_with_gaps_excluding_with_long_wait(input, &[], &empty, &config, Some(3.0))
                .expect("narration gaps");

        let has_long_wait = |gaps: &GapDiscovery| {
            gaps.reasons.iter().any(|reason| {
                reason
                    .candidates
                    .iter()
                    .any(|candidate| candidate.kind == GapReasonKind::LongWait)
            })
        };
        assert!(!has_long_wait(&default_gaps));
        assert!(has_long_wait(&narration_gaps));
    }
}
