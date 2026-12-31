use super::asr_fixture::asr_method;
use super::scene;
use super::scene::{hash, Scene};
use observation::dialogue::{
    DialogueInput, DialogueOccurrence, RestartTarget, RestartWord, ScriptLine,
};
use otohane_perception::observation;
use otohane_plan::discovery::{DiscoveryGroupInput, DiscoveryGroupKindInput};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{
    MethodIdentity, MethodIdentityInput, Observation, ObservationOrigin,
};
use otohane_plan::snapshot::{AudioRole, InputSnapshot};
use otohane_plan::time::Source;

pub(super) const fn word<'a>(
    text: std::ops::Range<usize>,
    pronunciation: &'a str,
    labels: &'a [&'a str],
) -> RestartWord<'a> {
    RestartWord {
        text,
        pronunciation,
        labels,
    }
}

pub(super) const fn script_line<'a>(
    id: &'a str,
    text: &'a str,
    labels: &'a [&'a str],
) -> ScriptLine<'a> {
    ScriptLine {
        id,
        text,
        labels,
        kana_count: None,
    }
}

pub(super) const fn occ<'a>(
    dialogue_id: &'a str,
    segments: &'a [usize],
    labels: &'a [&'a str],
) -> DialogueOccurrence<'a> {
    DialogueOccurrence {
        dialogue_id,
        segments,
        labels,
    }
}

pub(super) const fn target<'a>(segment: usize, words: &'a [RestartWord<'a>]) -> RestartTarget<'a> {
    RestartTarget { segment, words }
}

pub(super) fn dialogue_input<'a>(
    snapshot: &'a InputSnapshot,
    asr: &'a Observation,
    emissions: &'a Observation,
    envelope: &'a Observation,
    audible: &'a DisjointSpans<Source>,
    protected: &'a DisjointSpans<Source>,
) -> DialogueInput<'a> {
    DialogueInput {
        snapshot,
        asr,
        emissions,
        envelope,
        audible,
        protected,
        marker: None,
        occurrences: &[],
        restart_targets: &[],
        script: &[],
        pickup_segments: &[],
    }
}

impl<'a> Scene<'a> {
    pub(super) fn edit(snapshot: &'a InputSnapshot, method: &'a MethodIdentity) -> Self {
        Self {
            snapshot,
            role: AudioRole::Edit,
            method,
            origin: ObservationOrigin::Live,
        }
    }

    pub(super) fn range(&self, start: i64, end: i64) -> SourceRange {
        SourceRange::from_values(self.snapshot.bundle().clock(), start, end).unwrap()
    }

    pub(super) fn spans(&self, ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
        DisjointSpans::new(
            self.snapshot.bundle().clock(),
            ranges.iter().map(|&(a, b)| self.range(a, b)).collect(),
        )
        .unwrap()
    }

    pub(super) fn envelope(
        &self,
        id: &str,
        coverage: std::ops::Range<i64>,
        audible: impl Fn(SourceRange) -> bool,
    ) -> Observation {
        let method = MethodIdentity::new(MethodIdentityInput {
            implementation: self.method.implementation.clone(),
            parameters: [
                ("window_samples".into(), "960".into()),
                ("hop_samples".into(), "960".into()),
            ]
            .into(),
            parameters_hash: hash('1'),
            models: Default::default(),
            runtime: self.method.runtime.clone(),
            provider: "envelope".into(),
        })
        .unwrap();
        let value = scene::envelope(self.snapshot.bundle().clock(), coverage, |range| {
            let level = if audible(range) { 0.1 } else { 0.0 };
            (level, level)
        });
        Scene {
            method: &method,
            origin: ObservationOrigin::Live,
            ..*self
        }
        .observe(id, value)
    }
    pub(super) fn audible_envelope(
        &self,
        id: &str,
        coverage: std::ops::Range<i64>,
        audible: &DisjointSpans<Source>,
    ) -> Observation {
        self.envelope(id, coverage, |window| audible.contains(window).unwrap())
    }
}

pub(super) fn dialogue_fixture(frames: i64, marker: bool) -> (InputSnapshot, MethodIdentity) {
    let snapshot = scene::snapshot(frames, "Tr1", marker.then(|| hash('f')));
    (snapshot, asr_method().clone())
}

pub(super) fn analysis_input(
    snapshot: &InputSnapshot,
    dialogue: &observation::dialogue::DialogueAnalysis,
    gaps: Option<&otohane_plan::gap_discovery::GapDiscovery>,
) -> otohane_plan::discovery::AnalysisSet {
    let source = snapshot.source_binding();
    let mut candidates = dialogue.candidates.clone();
    let mut candidate_groups = dialogue.candidate_groups.clone();
    if let Some(gaps) = gaps {
        candidates.extend_from_slice(&gaps.candidates);
        candidate_groups.extend(gaps.groups.iter().map(|group| {
            DiscoveryGroupInput {
                id: group.id.clone(),
                kind: DiscoveryGroupKindInput::SpanGroup {
                    candidate_ids: group
                        .candidates
                        .iter()
                        .map(|candidate| candidate.candidate_id.clone())
                        .collect(),
                    evidence: group.evidence.clone(),
                },
            }
        }));
    }
    otohane_plan::discovery::AnalysisSet {
        binding: source.clone(),
        marker: None,
        candidates,
        candidate_groups,
        candidate_edges: vec![],
        candidate_ranges: vec![],
    }
}
