use otohane_plan::{
    bundle::Channels,
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
        CtcEmissions, CtcFrame, EnvelopeWindow, MethodIdentity, Observation, ObservationInput,
        ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
    },
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, Source},
};
#[path = "../../../plan/tests/support/mod.rs"]
pub(crate) mod plan_fixture;

pub(crate) struct Scene<'a> {
    pub snapshot: &'a InputSnapshot,
    pub role: AudioRole,
    pub method: &'a MethodIdentity,
    pub origin: ObservationOrigin,
}

impl Scene<'_> {
    pub fn observe(&self, id: &str, value: ObservationValue) -> Observation {
        Observation::new(
            ObservationInput {
                acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                    method: self.method.clone(),
                    origin: self.origin,
                    provenance: None,
                }),
                id: id.into(),
                snapshot_id: self.snapshot.identity(),
                subject: ObservationSubject {
                    role: self.role,
                    range: self.snapshot.bundle().extent(),
                    media_id: Some(self.snapshot.audio(self.role).unwrap().media().id().clone()),
                },
                state: ObservationState::Observed(value),
            },
            self.snapshot,
        )
        .unwrap()
    }

    pub fn asr<'a>(
        &self,
        id: &str,
        coverage: DisjointSpans<Source>,
        segments: impl IntoIterator<Item = (SourceRange, &'a str, AsrPositionEvidence)>,
    ) -> Observation {
        self.observe(
            id,
            ObservationValue::Asr(AsrTranscript {
                coverage,
                segments: segments
                    .into_iter()
                    .map(|(range, text, position)| AsrSegment {
                        range,
                        text: text.into(),
                        position,
                    })
                    .collect(),
                unaligned: Vec::new(),
                unplaced_ranges: None,
            }),
        )
    }

    pub fn emissions(
        &self,
        id: &str,
        labels: &[&str],
        hop: usize,
        scores: impl Fn(i64) -> Vec<f64>,
    ) -> Observation {
        let extent = self.snapshot.bundle().extent();
        self.observe(
            id,
            ObservationValue::CtcEmissions(CtcEmissions {
                labels: labels.iter().map(|s| s.to_string()).collect(),
                blank_index: 0,
                frames: (0..extent.len())
                    .step_by(hop)
                    .map(|start| CtcFrame {
                        range: SourceRange::from_values(extent.clock(), start, start + hop as i64)
                            .unwrap(),
                        log_probs: scores(start),
                    })
                    .collect(),
            }),
        )
    }
}

pub(crate) fn unavailable_emissions(snapshot: &InputSnapshot) -> Observation {
    use otohane_plan::observation::{ObservationAbsence, ObservationKind};
    Observation::new(
        ObservationInput {
            id: "absent-ctc".into(),
            snapshot_id: snapshot.identity(),
            subject: ObservationSubject {
                role: AudioRole::Edit,
                range: snapshot.bundle().extent(),
                media_id: Some(
                    snapshot
                        .audio(AudioRole::Edit)
                        .unwrap()
                        .media()
                        .id()
                        .clone(),
                ),
            },
            method: None,
            origin: None,
            provenance: None,
            state: ObservationState::NotObserved {
                requested: ObservationKind::CtcEmissions,
                reason: ObservationAbsence::NotRequested,
            },
        },
        snapshot,
    )
    .unwrap()
}

pub(crate) fn scores(count: usize, class: usize) -> Vec<f64> {
    let mut values = vec![-9.0; count];
    values[class] = -0.01;
    values
}

pub(crate) fn hash(c: char) -> ContentHash {
    ContentHash::parse_hex(&c.to_string().repeat(64)).unwrap()
}

pub(crate) fn snapshot(frames: i64, track: &str, marker: Option<ContentHash>) -> InputSnapshot {
    let clock = plan_fixture::source();
    let raw = plan_fixture::binding("work", track, "edit", hash('a'), clock, frames);
    let mut input = InputSnapshotInput {
        identity: hash('c'),
        config: hash('d'),
        script: hash('e'),
        profile: VersionedContent::new("profile".into(), "v1".into(), hash('b')).unwrap(),
        ..plan_fixture::bound_input(raw, Channels::Stereo, None)
    };
    if let Some(digest) = marker {
        let media = plan_fixture::media("marker", clock.rate(), frames, Channels::Stereo);
        input
            .audio
            .push(AudioIdentity::new(AudioRole::Marker, media, digest, clock).unwrap());
    }
    InputSnapshot::new(input).unwrap()
}

pub(crate) fn envelope(
    clock: Clock<Source>,
    coverage: std::ops::Range<i64>,
    levels: impl Fn(SourceRange) -> (f64, f64),
) -> ObservationValue {
    let windows = coverage
        .step_by(960)
        .map(|start| {
            let range = SourceRange::from_values(clock, start, start + 960).unwrap();
            let (rms, peak) = levels(range);
            EnvelopeWindow {
                range,
                channels: vec![ChannelEnvelope { rms, peak }; 2],
            }
        })
        .collect();
    ObservationValue::Envelope(AcousticEnvelope { windows })
}
