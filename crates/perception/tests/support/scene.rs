use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
    decisions::{BindingInput, SourceBinding},
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
        CtcEmissions, CtcFrame, EnvelopeWindow, MethodIdentity, Observation, ObservationInput,
        ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
    },
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
};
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
                id: id.into(),
                snapshot_id: self.snapshot.identity(),
                subject: ObservationSubject {
                    role: self.role,
                    range: self.snapshot.bundle().extent(),
                    media_id: Some(self.snapshot.audio(self.role).unwrap().media().id().clone()),
                },
                method: Some(self.method.clone()),
                origin: Some(self.origin),
                state: ObservationState::Observed(value),
                provenance: None,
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

pub(crate) fn scores(count: usize, class: usize) -> Vec<f64> {
    let mut values = vec![-9.0; count];
    values[class] = -0.01;
    values
}

pub(crate) fn hash(c: char) -> ContentHash {
    ContentHash::parse_hex(&c.to_string().repeat(64)).unwrap()
}

pub(crate) fn snapshot(frames: i64, track: &str, marker: Option<ContentHash>) -> InputSnapshot {
    let clock = Clock::new(1, SampleRate::new(48000).unwrap()).unwrap();
    let audio = |name: &str, role, sha256| {
        let media = MediaAsset::new(
            MediaId::new(name).unwrap(),
            clock.rate(),
            frames,
            Channels::Stereo,
        )
        .unwrap();
        AudioIdentity::new(role, media, sha256, clock).unwrap()
    };
    let edit = audio("edit", AudioRole::Edit, hash('a'));
    let bundle = ChannelBundle::new(clock, edit.media().clone(), None, None).unwrap();
    let mut tracks = vec![edit];
    tracks.extend(marker.map(|digest| audio("marker", AudioRole::Marker, digest)));
    InputSnapshot::new(InputSnapshotInput {
        identity: hash('c'),
        source: SourceBinding::parse(BindingInput {
            work_id: "work".into(),
            track_id: track.into(),
            source_id: "edit".into(),
            sha256: hash('a').to_hex(),
            clock,
            frame_count: frames,
        })
        .unwrap(),
        bundle,
        audio: tracks,
        config: hash('d'),
        script: hash('e'),
        profile: VersionedContent::new("profile".into(), "v1".into(), hash('b')).unwrap(),
        se_labels: None,
        se_catalog: None,
    })
    .unwrap()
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
