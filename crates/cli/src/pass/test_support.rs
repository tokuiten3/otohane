use super::dialogue::{self, BindingPlace, CoarseAlignment, LineBinding, RecordedDialogue};
use otohane_plan::observation::{
    AsrPositionEvidence, CtcEmissions, CtcFrame, MarkerPulse, MarkerPulses,
};

use super::acoustics::LoadedAcoustics;
use std::collections::BTreeMap;

use otohane_plan::{
    bundle::{ChannelBundle, Channels, LagWindow, MediaAsset, MediaId, SynchronizedProcessed},
    decisions::{BindingInput, SourceBinding},
    interval::{DisjointSpans, SourceRange},
    observation::{
        MethodIdentity, MethodIdentityInput, Observation, ObservationInput, ObservationOrigin,
        ObservationState, ObservationSubject, ObservationValue,
    },
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, Source},
};

pub(super) fn hash(digit: char) -> ContentHash {
    ContentHash::parse_hex(&digit.to_string().repeat(64)).unwrap()
}

pub(crate) fn snapshot(
    clock: Clock<Source>,
    frames: i64,
    edit_hash: ContentHash,
    marker: Option<ContentHash>,
    processed: Option<ContentHash>,
) -> InputSnapshot {
    let media = |id| {
        MediaAsset::new(
            MediaId::new(id).unwrap(),
            clock.rate(),
            frames,
            Channels::Stereo,
        )
        .unwrap()
    };
    let edit = media("edit");
    let mut audio =
        vec![AudioIdentity::new(AudioRole::Edit, edit.clone(), edit_hash, clock).unwrap()];
    if let Some(sha) = marker {
        audio.push(AudioIdentity::new(AudioRole::Marker, media("marker"), sha, clock).unwrap());
    }
    let synced = processed.map(|sha| {
        let asset = media("processed");
        audio.push(AudioIdentity::new(AudioRole::Processed, asset.clone(), sha, clock).unwrap());
        let windows = (0..3).map(|i| {
            LagWindow::new(
                SourceRange::from_values(clock, i * frames / 3, (i + 1) * frames / 3).unwrap(),
                Some(0),
                Some(0),
            )
        });
        SynchronizedProcessed::new(clock, edit.clone(), asset, windows).unwrap()
    });
    InputSnapshot::new(InputSnapshotInput {
        identity: hash('c'),
        source: SourceBinding::parse(BindingInput {
            work_id: "work".into(),
            track_id: "Tr1".into(),
            source_id: "edit".into(),
            sha256: edit_hash.to_hex(),
            clock,
            frame_count: frames,
        })
        .unwrap(),
        bundle: ChannelBundle::new(clock, edit, None, synced).unwrap(),
        audio,
        config: hash('d'),
        script: hash('e'),
        profile: VersionedContent::new("profile".into(), "v1".into(), hash('b')).unwrap(),
        se_labels: None,
        se_catalog: None,
    })
    .unwrap()
}

pub(super) fn recorded(
    snapshot: &InputSnapshot,
    id: &str,
    role: AudioRole,
    value: ObservationValue,
    parameters: BTreeMap<String, String>,
) -> Observation {
    let hash = snapshot.identity();
    let version = VersionedContent::new("synthetic".into(), "v1".into(), hash).unwrap();
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: version.clone(),
        runtime: version,
        parameters,
        parameters_hash: hash,
        models: BTreeMap::new(),
        provider: "synthetic-replay".into(),
    })
    .unwrap();
    Observation::new(
        ObservationInput {
            acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                method,
                origin: ObservationOrigin::Replay { cache_key: hash },
                provenance: None,
            }),
            id: id.into(),
            snapshot_id: hash,
            subject: ObservationSubject {
                role,
                media_id: Some(snapshot.audio(role).unwrap().media().id().clone()),
                range: snapshot.bundle().extent(),
            },
            state: ObservationState::Observed(value),
        },
        snapshot,
    )
    .unwrap()
}

pub(super) fn analyze_recorded(
    track: &otohane_io::work::PreparedTrack,
    asr: &Observation,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    confirmed_clean: Option<&DisjointSpans<Source>>,
    output: &std::path::Path,
) -> std::io::Result<ContentHash> {
    super::analyze_loaded_pcm(
        track,
        &super::PcmObservations {
            marker: None,
            envelope: envelope.clone(),
            audible: audible.clone(),
        },
        super::AnalysisInputs {
            asr,
            protected,
            confirmed_clean,
            local: None,
        },
        output,
    )
}

pub(super) fn write_wave(
    path: &std::path::Path,
    rate: u32,
    frames: i64,
    mut stereo: impl FnMut(i64) -> [f32; 2],
) {
    let mut bytes = otohane_audio::output::wav::float_wave_header(2, rate, frames).unwrap();
    for frame in 0..frames {
        for sample in stereo(frame) {
            bytes.extend(sample.to_le_bytes());
        }
    }
    std::fs::write(path, bytes).unwrap();
}

pub(super) fn spans(clock: Clock<Source>, ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
    DisjointSpans::new(
        clock,
        ranges
            .iter()
            .map(|&(start, end)| SourceRange::from_values(clock, start, end).unwrap())
            .collect(),
    )
    .unwrap()
}

pub(super) fn acoustics(
    clock: Clock<Source>,
    measured: &[(i64, i64)],
    quiet: &[(i64, i64)],
    protected: &[(i64, i64)],
) -> LoadedAcoustics {
    LoadedAcoustics {
        measured: spans(clock, measured),
        quiet: spans(clock, quiet),
        protected: spans(clock, protected),
        confirmed_clean: DisjointSpans::empty(clock),
        clean_evidence: None,
    }
}

pub(crate) fn dialogue_track(
    snapshot: InputSnapshot,
    texts: &[&str],
) -> otohane_io::work::PreparedTrack {
    use otohane_io::script::{Line, LineKind, Script};
    otohane_io::work::PreparedTrack {
        project: Default::default(),
        edit_audio: Default::default(),
        script: Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: snapshot.script().to_hex(),
            lines: texts
                .iter()
                .enumerate()
                .map(|(i, text)| Line {
                    id: format!("L{}", i + 1),
                    line_number: i + 1,
                    kind: LineKind::Dialogue((*text).into()),
                })
                .collect(),
        },
        snapshot,
        processed_sync: None,
        labels: None,
        continuous_se_onset: Default::default(),
        se_gain_adjustments: Default::default(),
        se_label_gain_adjustments: Default::default(),
        se_pan_adjustments: Default::default(),
        build_settings_sha256: hash('9'),
        config_file_sha256: hash('0'),
    }
}

pub(crate) struct CueAnchor<'a> {
    pub key: &'a str,
    pub frame: i64,
    pub role: otohane_plan::edit_v3::SeAnchorRole,
    pub pan: Option<otohane_plan::se::Pan>,
}

pub(super) fn edit_with_cues(
    snapshot: &InputSnapshot,
    parts: &[(
        i64,
        i64,
        Option<otohane_plan::edit_v3::DropReasonV3>,
        Option<&str>,
    )],
    cues: &[CueAnchor<'_>],
) -> otohane_plan::edit_v3::ReadyEditLedgerV3 {
    use edit_fixture::{drop, id};
    use otohane_plan::edit_v3::{
        BoundaryCatalog, BoundaryOrigin, BoundaryPoint, EditLedgerV3, SeAnchorV3, SegmentKindV3,
        SegmentV3,
    };
    let binding = snapshot.source_binding();
    let boundary = |frame| {
        id(otohane_plan::edit_v3::minted_boundary_id(
            binding.sha256(),
            frame,
        ))
    };
    let edges = parts
        .iter()
        .flat_map(|&(a, b, _, _)| [a, b])
        .chain(cues.iter().map(|cue| cue.frame))
        .collect::<std::collections::BTreeSet<_>>();
    let points = edges
        .into_iter()
        .map(|frame| BoundaryPoint {
            id: boundary(frame),
            frame: binding.clock().at(frame).unwrap(),
            origin: BoundaryOrigin::Minted,
        })
        .collect();
    let catalog = BoundaryCatalog::new(binding, points).unwrap();
    let segments = parts
        .iter()
        .enumerate()
        .map(|(i, &(a, b, reason, line))| SegmentV3 {
            id: id(format!("segment-{i}")),
            start: boundary(a),
            end: boundary(b),
            kind: reason.map_or_else(
                || SegmentKindV3::Use {
                    order: None,
                    attenuation_db: None,
                    lines: line.into_iter().map(id).collect(),
                    performance_lines: vec![],
                    note: None,
                },
                drop,
            ),
        })
        .collect();
    let anchors = cues
        .iter()
        .map(|cue| SeAnchorV3 {
            source: None,
            pan: cue.pan,
            se_key: id(cue.key),
            boundary_id: boundary(cue.frame),
            role: cue.role,
        })
        .collect();
    EditLedgerV3::new(binding.clone(), None, catalog, segments, anchors)
        .unwrap()
        .try_into()
        .unwrap()
}

#[path = "../../../plan/tests/support/mod.rs"]
pub(super) mod plan_fixture;
use plan_fixture::edit as edit_fixture;

pub(super) fn asr<'a>(
    snapshot: &InputSnapshot,
    segments: impl IntoIterator<
        Item = (
            i64,
            i64,
            otohane_plan::observation::AsrPositionEvidence,
            &'a str,
        ),
    >,
) -> ObservationValue {
    use otohane_plan::observation::{AsrSegment, AsrTranscript};
    let extent = snapshot.bundle().extent();
    let segments = segments
        .into_iter()
        .map(|(start, end, position, text)| AsrSegment {
            text: text.into(),
            position,
            range: SourceRange::from_values(extent.clock(), start, end).unwrap(),
        })
        .collect();
    ObservationValue::Asr(AsrTranscript {
        segments,
        coverage: DisjointSpans::new(extent.clock(), vec![extent]).unwrap(),
        unplaced_ranges: None,
        unaligned: vec![],
    })
}

pub(super) fn envelope(
    frames: i64,
    step: usize,
    audible: &DisjointSpans<Source>,
    active_rms: f64,
) -> ObservationValue {
    use otohane_plan::observation::{AcousticEnvelope, ChannelEnvelope, EnvelopeWindow};
    let windows = (0..frames)
        .step_by(step)
        .map(|start| {
            let range =
                SourceRange::from_values(audible.clock(), start, (start + step as i64).min(frames))
                    .unwrap();
            let rms = if audible.intersects(range).unwrap() {
                active_rms
            } else {
                0.0
            };
            EnvelopeWindow {
                range,
                channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
            }
        })
        .collect();
    ObservationValue::Envelope(AcousticEnvelope { windows })
}

pub(super) fn voice_timeline(
    snapshot: &InputSnapshot,
    program_clock_id: u64,
    edges: &[i64],
) -> otohane_plan::timeline::TimelineIr {
    use otohane_plan::{
        bundle::SourceMaterial,
        se::GainDb,
        timeline::{ClipRequest, ItemRequest, TimelineIr},
    };
    let clock = snapshot.bundle().clock();
    let empty = || DisjointSpans::empty(clock);
    let material = std::sync::Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            snapshot.bundle().clone(),
            empty(),
            empty(),
            empty(),
        )
        .unwrap(),
    );
    let clips = edges
        .windows(2)
        .map(|pair| {
            let range = SourceRange::from_values(clock, pair[0], pair[1]).unwrap();
            ItemRequest::Voice(
                ClipRequest::new(
                    format!("voice-{}-{}", pair[0], pair[1]),
                    material.clone(),
                    range,
                    GainDb::unity(),
                )
                .unwrap(),
            )
        })
        .collect();
    TimelineIr::new(
        Clock::new(program_clock_id, clock.rate()).unwrap(),
        clips,
        vec![],
        vec![],
    )
    .unwrap()
}

pub(super) fn wave_asset(
    id: &str,
    path: std::path::PathBuf,
    rate: u32,
    frames: i64,
) -> otohane_io::se::CatalogEntry {
    otohane_io::se::CatalogEntry {
        id: id.into(),
        category_id: None,
        rate,
        channels: 2,
        frames: frames as u64,
        sha256: otohane_io::snapshot::hash_path(&path).unwrap().to_hex(),
        path,
    }
}

pub(super) struct DialogueFixture {
    pub track: otohane_io::work::PreparedTrack,
    pub asr: Observation,
    pub envelope: Observation,
    pub marker: Option<Observation>,
    pub audible: DisjointSpans<Source>,
    pub protected: DisjointSpans<Source>,
    pub local: RecordedDialogue,
    pub coarse: CoarseAlignment,
}

impl DialogueFixture {
    #[expect(
        clippy::too_many_arguments,
        reason = "A dialogue fixture varies script, PCM geometry, alignment and assignment independently"
    )]
    pub fn new(
        frames: i64,
        texts: &[&str],
        segments: &[(i64, i64, AsrPositionEvidence, &str)],
        active: &[(i64, i64)],
        labels: &[&str],
        class_at: impl Fn(i64) -> usize,
        marker: Option<i64>,
        occurrences: &[(&str, &[usize])],
    ) -> Self {
        let clock = Clock::new(7, otohane_plan::time::SampleRate::new(48_000).unwrap()).unwrap();
        let snapshot = snapshot(clock, frames, hash('a'), marker.map(|_| hash('a')), None);
        let audible = spans(clock, active);
        let record = |id, role, value| {
            recorded(
                &snapshot,
                id,
                role,
                value,
                [
                    ("preprocessing".into(), "mono-16k-v1".into()),
                    ("window_samples".into(), "960".into()),
                    ("hop_samples".into(), "960".into()),
                ]
                .into(),
            )
        };
        let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();
        let asr = record(
            "asr",
            AudioRole::Edit,
            asr(&snapshot, segments.iter().copied()),
        );
        let envelope = record(
            "envelope",
            AudioRole::Edit,
            envelope(frames, 960, &audible, 0.1),
        );
        let emission_frames = (0..frames)
            .step_by(960)
            .map(|start| {
                let mut log_probs = vec![-9.; labels.len()];
                log_probs[class_at(start)] = -0.01;
                CtcFrame {
                    range: range(start, (start + 960).min(frames)),
                    log_probs,
                }
            })
            .collect();
        let emissions = record(
            "ctc-emissions",
            AudioRole::Edit,
            ObservationValue::CtcEmissions(CtcEmissions {
                labels: labels.iter().map(|label| (*label).into()).collect(),
                blank_index: 0,
                frames: emission_frames,
            }),
        );
        let marker = marker.map(|at| {
            record(
                "marker",
                AudioRole::Marker,
                ObservationValue::Marker(MarkerPulses {
                    pulses: vec![MarkerPulse {
                        at: clock.at(at).unwrap(),
                        range: range(at, at + 1),
                        channel: 0,
                    }],
                }),
            )
        });
        let local = RecordedDialogue {
            emissions,
            recording_sha256: hash('7'),
            g2p_dictionary_sha256: hash('8'),
            line_romanizations: BTreeMap::new(),
            segment_words: BTreeMap::new(),
            line_words: BTreeMap::new(),
            line_phones: BTreeMap::new(),
        };
        let mut coarse = CoarseAlignment::default();
        for &(line, indices) in occurrences {
            coarse
                .occurrences
                .entry(line.into())
                .or_default()
                .push(indices.to_vec());
            coarse.bindings.extend(indices.iter().map(|&i| {
                let binding = LineBinding {
                    line: line.into(),
                    place: BindingPlace::Positioned,
                };
                (i, binding)
            }));
        }
        Self {
            track: dialogue_track(snapshot, texts),
            asr,
            envelope,
            marker,
            audible,
            protected: DisjointSpans::empty(clock),
            local,
            coarse,
        }
    }

    pub fn refine(&self) -> dialogue::RefinedDialogue {
        dialogue::refine(
            dialogue::ObservationInputs {
                track: &self.track,
                asr: &self.asr,
                envelope: &self.envelope,
                marker: self.marker.as_ref(),
                audible: &self.audible,
                protected: &self.protected,
                coarse: &self.coarse,
                recorded: &self.local,
            },
            None,
        )
        .unwrap()
    }

    pub fn artifact(
        &self,
        refined: dialogue::RefinedDialogue,
    ) -> otohane_io::analysis::AnalysisArtifact {
        use otohane_io::analysis::{from_observations, AnalysisEvidence, AnalysisRefinements};
        let result = refined.result;
        let evidence = AnalysisRefinements {
            candidates: result.candidates,
            candidate_groups: result.candidate_groups,
            observations: std::iter::once(&self.local.emissions)
                .chain(&result.alignments)
                .collect(),
            recovered_dialogue_positions: super::analysis::recovered_positions(&result.reads),
            evidence_sha256: hash('6'),
        };
        from_observations(
            &self.track,
            AnalysisEvidence {
                asr: &self.asr,
                envelope: &self.envelope,
                audible: &self.audible,
                protected: &result.protected,
                marker: self.marker.as_ref(),
                geometry: Default::default(),
                lines: &self.coarse.lines(),
                gaps: refined.gaps,
                refinements: Some(evidence),
            },
        )
        .unwrap()
    }
}

pub(super) fn voice_plan(clock: Clock<Source>) -> otohane_plan::edit_v3::VoicePlanInput {
    otohane_plan::edit_v3::VoicePlanInput {
        program_clock: Clock::new(8, clock.rate()).unwrap(),
        clean: DisjointSpans::empty(clock),
        split_points: vec![],
        gain: otohane_plan::se::GainDb::unity(),
        seam_requests: vec![],
    }
}
