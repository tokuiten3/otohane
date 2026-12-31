use super::super::{DialogueOccurrence, RestartTarget, RestartWord};
use super::*;
use crate::test_scene::{self, hash, scores, Scene};
use otohane_plan::observation::ObservationValue;
use otohane_plan::time::Source;
use otohane_plan::{
    observation::{
        AsrPositionEvidence, MarkerPulse, MarkerPulses, MethodIdentity, MethodIdentityInput,
        ObservationOrigin,
    },
    snapshot::{AudioRole, InputSnapshot, VersionedContent},
};

const FRAMES: i64 = 768_000;
const MARKER: i64 = 432_000;
const WHOLE: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
const SUFFIX: [&str; 6] = ["g", "h", "i", "j", "k", "l"];
const SHORT: [&str; 3] = ["m", "n", "o"];
const fn line(
    id: &'static str,
    text: &'static str,
    labels: &'static [&'static str],
) -> super::super::ScriptLine<'static> {
    super::super::ScriptLine {
        id,
        text,
        labels,
        kana_count: Some(labels.len()),
    }
}
const SCRIPT: [super::super::ScriptLine; 3] = [
    line("L1", "L1 text", &SHORT),
    line("L2", "L2 text", &WHOLE),
    line("L3", "L3 text", &SHORT),
];
const TWIN_SCRIPT: [super::super::ScriptLine; 4] = [
    SCRIPT[0],
    SCRIPT[1],
    line("L2x", "L2x text", &WHOLE),
    SCRIPT[2],
];
const LONG_SCRIPT: [super::super::ScriptLine; 7] = [
    line("L0", "L0", &SHORT),
    line("L1", "L1", &SHORT),
    line("L2", "L2", &WHOLE),
    line("L3", "L3", &SHORT),
    line("L4", "L4", &SHORT),
    line("L5", "L5", &SHORT),
    line("L6", "L6", &SHORT),
];
const fn occ(
    dialogue_id: &'static str,
    segments: &'static [usize],
    labels: &'static [&'static str],
) -> DialogueOccurrence<'static> {
    DialogueOccurrence {
        dialogue_id,
        segments,
        labels,
    }
}
const OCCURRENCES: [DialogueOccurrence<'_>; 4] = [
    occ("L1", &[0], &SHORT),
    occ("L2", &[1], &WHOLE),
    occ("L2", &[3], &WHOLE),
    occ("L3", &[4], &SHORT),
];

const OCCURRENCES_NO_CUE: [DialogueOccurrence<'_>; 4] = [
    occ("L1", &[0], &SHORT),
    occ("L2", &[1], &WHOLE),
    occ("L2", &[2], &WHOLE),
    occ("L3", &[3], &SHORT),
];
const OCCURRENCES_DROPPED: [DialogueOccurrence<'_>; 3] = [
    occ("L1", &[0], &SHORT),
    occ("L2", &[1], &WHOLE),
    occ("L3", &[3], &SHORT),
];

const fn heard(labels: &'static [&'static str]) -> RestartWord<'static> {
    RestartWord {
        text: 0..2,
        pronunciation: "x",
        labels,
    }
}
const fn target(segment: usize, words: &'static [RestartWord<'static>]) -> RestartTarget<'static> {
    RestartTarget { segment, words }
}
const FIRST: RestartTarget<'static> = target(1, &[heard(&WHOLE)]);
const HEARD: &[RestartTarget<'static>] = &[FIRST, target(3, &[heard(&SUFFIX)])];
const HEARD_NO_CUE: &[RestartTarget<'static>] = &[FIRST, target(2, &[heard(&SUFFIX)])];
const HEARD_DROPPED: &[RestartTarget<'static>] = &[FIRST];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Tail,

    Dropped,

    Twin,

    Long,

    NoCue,
}

struct Fixture {
    snapshot: InputSnapshot,
    asr: Observation,
    emissions: Observation,
    envelope: Observation,
    marker: Option<Observation>,
    audible: DisjointSpans<Source>,
    protected: DisjointSpans<Source>,
}

fn ctc_class(start: i64) -> usize {
    match start {
        84_000..228_000 => 1 + ((start - 84_000) / 12_000) as usize,
        336_000..408_000 => 1 + ((start - 336_000) / 12_000) as usize,
        408_000..504_000 => 7 + ((start - 408_000) / 16_000) as usize,
        _ => 0,
    }
}

const AUDIBLE: [(i64, i64); 5] = [
    (24_000, 72_000),
    (84_000, 228_000),
    (240_000, 278_400),
    (336_000, 504_000),
    (576_000, 672_000),
];

const SEGMENTS: [(i64, i64, &str); 5] = [
    (24_000, 72_000, "L1"),
    (84_000, 228_000, "L2"),
    (240_000, 278_400, "staff"),
    (408_000, 504_000, "tail"),
    (576_000, 672_000, "L3"),
];

impl Fixture {
    fn new() -> Self {
        Self::build(true)
    }

    fn build(cue: bool) -> Self {
        let kept = |text: &str| cue || text != "staff";
        let snapshot = test_scene::snapshot(FRAMES, "track", Some(hash('a')));
        let clock = snapshot.bundle().clock();
        let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();
        let method = MethodIdentity::new(MethodIdentityInput {
            implementation: VersionedContent::new("fixture".into(), "v1".into(), hash('b'))
                .unwrap(),
            parameters: [
                ("preprocessing".into(), "mono-16k-v1".into()),
                ("window_samples".into(), "960".into()),
                ("hop_samples".into(), "960".into()),
            ]
            .into(),
            parameters_hash: hash('b'),
            models: Default::default(),
            runtime: VersionedContent::new("native".into(), "v1".into(), hash('b')).unwrap(),
            provider: "synthetic".into(),
        })
        .unwrap();
        let scene = Scene {
            snapshot: &snapshot,
            role: AudioRole::Edit,
            method: &method,
            origin: ObservationOrigin::Live,
        };
        let asr = scene.asr(
            "asr",
            DisjointSpans::new(clock, vec![range(0, FRAMES)]).unwrap(),
            SEGMENTS
                .iter()
                .filter(|(_, _, text)| kept(text))
                .map(|&(a, b, t)| (range(a, b), t, AsrPositionEvidence::ProviderVerified)),
        );
        let emissions = Self::ctc(&scene, false);
        let audible = DisjointSpans::new(
            clock,
            AUDIBLE
                .iter()
                .filter(|&&(start, _)| cue || start != 240_000)
                .map(|&(start, end)| range(start, end))
                .collect(),
        )
        .unwrap();
        let envelope = scene.observe(
            "envelope",
            test_scene::envelope(clock, 0..FRAMES, |_| (0.1, 0.2)),
        );
        let marker = Scene {
            role: AudioRole::Marker,
            ..scene
        }
        .observe(
            "marker",
            ObservationValue::Marker(MarkerPulses {
                pulses: vec![MarkerPulse {
                    at: clock.at(MARKER).unwrap(),
                    range: range(MARKER, MARKER + 1),
                    channel: 0,
                }],
            }),
        );
        Self {
            snapshot,
            asr,
            emissions,
            envelope,
            marker: Some(marker),
            audible,
            protected: DisjointSpans::empty(clock),
        }
    }

    fn range(&self, start: i64, end: i64) -> SourceRange {
        SourceRange::from_values(self.snapshot.bundle().clock(), start, end).unwrap()
    }

    fn transcript(&self, shape: Shape) -> AsrTranscript {
        let mut transcript = self.asr.asr().unwrap().clone();
        if matches!(shape, Shape::Dropped | Shape::Twin) {
            transcript.segments.remove(3);
        }
        transcript
    }

    fn ctc(scene: &Scene<'_>, silent_lead_in: bool) -> Observation {
        let labels = [
            "-", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "*",
        ];
        scene.emissions("emissions", &labels, 960, |start| {
            let silent = silent_lead_in && (336_000..408_000).contains(&start);
            scores(labels.len(), if silent { 0 } else { ctc_class(start) })
        })
    }

    fn markers(&self, pulses: &[i64]) -> DialogueMarkers {
        DialogueMarkers::Observed(
            pulses
                .iter()
                .map(|&at| MarkerMatch {
                    pulse: MarkerPulse {
                        at: self.snapshot.bundle().clock().at(at).unwrap(),
                        range: self.range(at, at + 1),
                        channel: 0,
                    },
                    relation: MarkerRelation::Uncorroborated,
                })
                .collect(),
        )
    }

    fn baseline(&self, transcript: &AsrTranscript, shape: Shape) -> DialogueAnalysis {
        let occurrences = self.input(&self.emissions, shape).occurrences;
        let reads = occurrences
            .iter()
            .map(|occurrence| {
                let coarse = transcript.segments[occurrence.segments[0]].range;
                DialogueRead {
                    lexical: Some(coarse),
                    retained: Some(coarse),
                    ..DialogueRead::coarse(
                        occurrence.dialogue_id.into(),
                        occurrence.segments.to_vec(),
                        coarse,
                    )
                }
            })
            .collect();
        DialogueAnalysis {
            reads,
            markers: self.markers(&[MARKER]),
            ..DialogueAnalysis::new(self.protected.clone())
        }
    }

    fn input<'a>(&'a self, emissions: &'a Observation, shape: Shape) -> DialogueInput<'a> {
        let (occurrences, restart_targets): (&[_], &[_]) = match shape {
            Shape::Tail | Shape::Long => (&OCCURRENCES, HEARD),
            Shape::NoCue => (&OCCURRENCES_NO_CUE, HEARD_NO_CUE),
            Shape::Dropped | Shape::Twin => (&OCCURRENCES_DROPPED, HEARD_DROPPED),
        };
        let script: &[_] = match shape {
            Shape::Twin => &TWIN_SCRIPT,
            Shape::Long => &LONG_SCRIPT,
            _ => &SCRIPT,
        };
        DialogueInput {
            snapshot: &self.snapshot,
            asr: &self.asr,
            emissions,
            envelope: &self.envelope,
            marker: self.marker.as_ref(),
            audible: &self.audible,
            protected: &self.protected,
            occurrences,
            restart_targets,
            script,
            pickup_segments: &[],
        }
    }

    fn recover_with(
        &self,
        shape: Shape,
        transcript: &AsrTranscript,
        emissions: &Observation,
        pulses: &[i64],
    ) -> Vec<RecoveryProposal> {
        let input = self.input(emissions, shape);
        let measured = super::super::envelope_coverage(input.envelope).unwrap();
        recover(
            ReadingEvidence {
                input: &input,
                transcript,
                measured: &measured,
                quiet: &measured.difference(input.audible).unwrap(),
                project_config: &Default::default(),
            },
            &self.markers(pulses),
            &self.baseline(transcript, shape),
            &BTreeSet::new(),
        )
        .unwrap()
    }

    fn proposals(&self, shape: Shape) -> Vec<RecoveryProposal> {
        self.recover_with(shape, &self.transcript(shape), &self.emissions, &[MARKER])
    }
}

#[test]
fn applying_a_prefix_preserves_missing_pronunciation_before_new_issues() {
    use super::super::{
        occurrences::ReadDiscovery, recovered_reads::apply_recoveries, TakeBoundaryIssue,
        TakeBoundaryReason,
    };
    let fixture = Fixture::new();
    let transcript = fixture.transcript(Shape::Tail);
    let mut baseline = fixture.baseline(&transcript, Shape::Tail);
    let proposals = fixture.proposals(Shape::Tail);
    let retained = proposals[0].retained;
    let original = &mut baseline.reads[proposals[0].replace_read_index.unwrap()];
    original.boundary_issues.push(TakeBoundaryIssue {
        range: original.coarse,
        reason: TakeBoundaryReason::MissingPronunciation,
    });
    let protected = DisjointSpans::new(retained.clock(), vec![retained]).unwrap();
    let mut input = fixture.input(&fixture.emissions, Shape::Tail);
    input.protected = &protected;
    let measured = super::super::envelope_coverage(input.envelope).unwrap();
    let quiet = measured.difference(input.audible).unwrap();
    apply_recoveries(
        super::super::ReadingEvidence {
            input: &input,
            transcript: &transcript,
            measured: &measured,
            quiet: &quiet,
            project_config: &Default::default(),
        },
        &mut baseline,
        &mut ReadDiscovery::default(),
        proposals,
    )
    .unwrap();
    let recovered = baseline
        .reads
        .iter()
        .find(|read| read.marker_recovery.is_some())
        .unwrap();
    assert_eq!(recovered.retained, None);
    assert_eq!(
        recovered.boundary_issues,
        [
            TakeBoundaryReason::MissingPronunciation,
            TakeBoundaryReason::ProtectedAudio
        ]
        .map(|reason| TakeBoundaryIssue {
            range: retained,
            reason
        })
    );
}

#[test]
fn marker_support_counts_a_weak_token_at_the_asr_floor() {
    let fixture = Fixture::new();
    let scene = Scene {
        snapshot: &fixture.snapshot,
        role: AudioRole::Edit,
        method: fixture.emissions.method().unwrap(),
        origin: ObservationOrigin::Live,
    };
    let labels = [
        "-", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "*",
    ];
    let emissions = scene.emissions("weak", &labels, 960, |start| {
        let class = ctc_class(start);
        let mut row = scores(labels.len(), class);
        if class == 4 {
            row[class] = 0.251_f64.ln();
        }
        row
    });
    let found = fixture.recover_with(
        Shape::Tail,
        &fixture.transcript(Shape::Tail),
        &emissions,
        &[MARKER],
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].evidence.supported_tokens, 12);
    assert_eq!(found[0].evidence.missing_supported_tokens, 6);
}

#[test]
fn recovers_a_lead_in_from_whole_line_labels_and_the_heard_tail() {
    let fixture = Fixture::new();
    let found = fixture.proposals(Shape::Tail);
    assert_eq!(found.len(), 1);
    let proposal = &found[0];
    assert_eq!(proposal.dialogue_id, "L2");
    assert_eq!(proposal.replace_read_index, Some(2));
    assert_eq!(proposal.evidence.kind, MarkerRecoveryKind::Prefix);
    assert_eq!(proposal.evidence.original_asr_indices, [3]);
    assert_eq!(proposal.evidence.missing_lexical.start().value(), 336_000);
    assert!((404_000..=408_000).contains(&proposal.evidence.missing_lexical.end().value()));
    assert_eq!(proposal.evidence.recovered_lexical.start().value(), 336_000);
    assert!((502_000..=504_000).contains(&proposal.evidence.recovered_lexical.end().value()));
    assert_eq!(proposal.evidence.missing_total_tokens, 6);
    assert!(proposal.evidence.missing_mean_probability_x10000 >= 9_000);
    assert_eq!(
        proposal.alignment.id().as_str(),
        "marker-ctc-L2-432000-278400"
    );
}

#[test]
fn recovers_a_whole_line_that_asr_dropped_without_inventing_segments() {
    let fixture = Fixture::new();
    let found = fixture.proposals(Shape::Dropped);
    assert_eq!(found.len(), 1);
    let proposal = &found[0];
    assert_eq!(proposal.dialogue_id, "L2");
    assert_eq!(proposal.evidence.kind, MarkerRecoveryKind::EntireReading);
    assert!(proposal.replace_read_index.is_none());
    assert!(proposal.evidence.original_asr_indices.is_empty());
    assert_eq!(proposal.evidence.recovered_lexical.start().value(), 336_000);

    assert!(
        proposal.evidence.search_window.len() > 4 * proposal.evidence.recovered_lexical.len() / 3
    );
}

#[test]
fn nearby_reads_on_neighbouring_lines_do_not_switch_recovery_off() {
    let fixture = Fixture::new();
    let found = fixture.proposals(Shape::Long);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].evidence.kind, MarkerRecoveryKind::Prefix);
    assert_eq!(found[0].evidence.recovered_lexical.start().value(), 336_000);
}

#[test]
fn an_unrelated_sound_across_the_pulse_does_not_hide_a_dropped_line() {
    let fixture = Fixture::new();
    let mut transcript = fixture.transcript(Shape::Dropped);
    let mut noise = transcript.segments[0].clone();
    noise.text = "noise".into();
    noise.range = fixture.range(296_000, 304_000);
    transcript.segments.push(noise);
    let found = fixture.recover_with(Shape::Dropped, &transcript, &fixture.emissions, &[300_000]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].evidence.kind, MarkerRecoveryKind::EntireReading);
    assert_eq!(found[0].evidence.recovered_lexical.start().value(), 336_000);
    assert_eq!(found[0].evidence.search_window.start().value(), 304_000);
}

#[test]
fn two_lines_that_fit_the_same_audio_equally_are_left_for_a_listener() {
    let fixture = Fixture::new();
    assert!(fixture.proposals(Shape::Twin).is_empty());
}

#[test]
fn several_pulses_on_one_take_collapse_into_one_recovery() {
    let fixture = Fixture::new();
    let found = fixture.recover_with(
        Shape::Tail,
        &fixture.transcript(Shape::Tail),
        &fixture.emissions,
        &[MARKER, MARKER + 4_800],
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].evidence.marker_frame, MARKER);
}

#[test]
fn silent_audio_and_staff_cues_are_not_read_as_a_lead_in() {
    let fixture = Fixture::new();
    let transcript = fixture.transcript(Shape::Tail);
    let silent = Fixture::ctc(
        &Scene {
            snapshot: &fixture.snapshot,
            role: AudioRole::Edit,
            method: fixture.emissions.method().unwrap(),
            origin: ObservationOrigin::Live,
        },
        true,
    );
    assert!(fixture
        .recover_with(Shape::Tail, &transcript, &silent, &[MARKER])
        .is_empty());

    let mut overlapped = transcript;
    overlapped.segments[2].range = fixture.range(240_000, 404_000);
    assert!(fixture
        .recover_with(Shape::Tail, &overlapped, &fixture.emissions, &[MARKER])
        .is_empty());
}

#[test]
fn short_speech_between_the_pulse_side_and_the_tail_bounds_the_lead_in() {
    let fixture = Fixture::new();

    let mut foreign = fixture.transcript(Shape::Tail);
    foreign.segments[4].range = fixture.range(388_000, 400_000);
    assert!(fixture
        .recover_with(Shape::Tail, &foreign, &fixture.emissions, &[MARKER])
        .is_empty());

    let mut noise = fixture.transcript(Shape::Tail);
    noise.segments[2].range = fixture.range(300_000, 312_000);
    let found = fixture.recover_with(Shape::Tail, &noise, &fixture.emissions, &[MARKER]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].evidence.search_window.start().value(), 312_000);
    assert_eq!(found[0].evidence.recovered_lexical.start().value(), 336_000);
}

#[test]
fn no_marker_or_no_saved_emissions_means_no_recovery() {
    let fixture = Fixture::new();
    let transcript = fixture.transcript(Shape::Tail);
    let emissions = &fixture.emissions;
    let mut input = fixture.input(emissions, Shape::Tail);
    let measured = super::super::envelope_coverage(input.envelope).unwrap();
    let baseline = fixture.baseline(&transcript, Shape::Tail);
    let unavailable = test_scene::unavailable_emissions(&fixture.snapshot);
    for (saved, markers) in [
        (emissions, DialogueMarkers::Unavailable),
        (&unavailable, fixture.markers(&[MARKER])),
    ] {
        input.emissions = saved;
        assert!(recover(
            ReadingEvidence {
                input: &input,
                transcript: &transcript,
                measured: &measured,
                quiet: &measured.difference(input.audible).unwrap(),
                project_config: &Default::default()
            },
            &markers,
            &baseline,
            &BTreeSet::new()
        )
        .unwrap()
        .is_empty());
    }
}

#[test]
fn repeated_recovery_produces_the_same_proposals_and_ids() {
    let fixture = Fixture::new();
    let first = fixture.proposals(Shape::Tail);
    let second = fixture.proposals(Shape::Tail);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].evidence, second[0].evidence);
    assert_eq!(first[0].alignment.id(), second[0].alignment.id());
    assert_eq!(
        first[0].alignment.origin(),
        Some(ObservationOrigin::Live),
        "forced alignment keeps the existing origin contract"
    );
}
use super::super::analyze_dialogue;

#[test]
fn marker_recovery_in_analysis_preserves_the_onset_and_replays_identically() {
    for (cue, shape, segment, alignment_id) in [
        (false, Shape::NoCue, 2, "marker-ctc-L2-432000-228000"),
        (true, Shape::Tail, 3, "marker-ctc-L2-432000-278400"),
    ] {
        let fixture = Fixture::build(cue);
        let run = || {
            let output = analyze_dialogue(
                fixture.input(&fixture.emissions, shape),
                &Default::default(),
            )
            .unwrap();
            let ids: Vec<_> = output
                .alignments
                .iter()
                .map(|a| a.id().as_str().to_owned())
                .collect();
            (output.reads, ids, output.markers)
        };
        let first = run();
        assert_eq!(first, run());
        let (reads, ids, markers) = first;
        let recovered: Vec<_> = reads
            .iter()
            .filter(|r| r.marker_recovery.is_some())
            .collect();
        assert_eq!(recovered.len(), 1, "{reads:#?}");
        assert_eq!(recovered[0].dialogue_id, "L2");
        assert_eq!(recovered[0].segments, [segment]);
        assert_eq!(recovered[0].lexical.unwrap().start().value(), 336_000);
        assert!(ids.iter().any(|id| id == alignment_id));
        assert!(
            matches!(&markers, DialogueMarkers::Observed(items)
            if items.iter().all(|m| m.relation
                == MarkerRelation::CorroboratedRestart { restart_at: 336_000 })),
            "{markers:?}"
        );
    }
}
