use super::dialogue_fixture::{dialogue_fixture, dialogue_input};
use super::scene::{scores, Scene};
use observation::dialogue::{DialogueAnalysis, DialogueInput, DialogueOccurrence, RestartTarget};
use otohane_perception::observation;
use otohane_perception::observation::dialogue::ScriptLine;
use otohane_plan::gap_discovery::GapDiscovery;
use otohane_plan::interval::DisjointSpans;
use otohane_plan::observation::AsrPositionEvidence as Position;
use otohane_plan::observation::Observation;
use otohane_plan::snapshot::InputSnapshot;
use otohane_plan::time::Source;

const LABELS: &[&str] = &["-", "*", "a", "b", "c", "d", "e", "f", "g", "h", "s", "t"];
pub(super) const V: Position = Position::ProviderVerified;
pub(super) const U: Position = Position::Unverified;
pub(super) type Script<'a> = (&'a str, &'a [&'a str], &'a str, &'a [usize]);

pub(super) struct SceneSpec<'a> {
    pub(super) segments: &'a [(i64, i64, &'a str, Position)],
    pub(super) sounds: &'a [(i64, i64)],
    pub(super) ctc: Option<Vec<(i64, i64, usize)>>,
}

pub(super) struct LexicalScene {
    pub(super) snapshot: InputSnapshot,
    asr: Observation,
    emissions: Observation,
    envelope: Observation,
    pub(super) audible: DisjointSpans<Source>,
    protected: DisjointSpans<Source>,
}

pub(super) fn ctc_regions(slots: &[(i64, i64, &[&str])]) -> Vec<(i64, i64, usize)> {
    slots
        .iter()
        .flat_map(|&(start, end, labels)| {
            let count = labels.len() as i64;
            labels.iter().enumerate().map(move |(index, label)| {
                let class = LABELS.iter().position(|known| known == label).unwrap();
                (
                    start + (end - start) * index as i64 / count,
                    start + (end - start) * (index as i64 + 1) / count,
                    class,
                )
            })
        })
        .collect()
}

pub(super) fn lexical_scene(spec: SceneSpec<'_>) -> LexicalScene {
    const FRAMES: i64 = 360_000;
    let (snapshot, method) = dialogue_fixture(FRAMES, false);
    let scene = Scene::edit(&snapshot, &method);
    let asr = scene.asr(
        "asr-midline",
        scene.spans(&[(0, FRAMES)]),
        spec.segments
            .iter()
            .map(|&(a, b, t, p)| (scene.range(a, b), t, p)),
    );
    let audible = scene.spans(spec.sounds);
    let protected = scene.spans(&[]);
    let emissions = spec.ctc.map_or_else(
        || super::scene::unavailable_emissions(&snapshot),
        |regions| {
            let labels = LABELS;
            scene.emissions("ctc-midline", labels, 480, |start| {
                let class = regions
                    .iter()
                    .find(|&&(s, e, _)| s <= start && start < e)
                    .map_or(0, |&(_, _, class)| class);
                scores(labels.len(), class)
            })
        },
    );
    let envelope = scene.audible_envelope("envelope-midline", 0..FRAMES, &audible);
    LexicalScene {
        snapshot,
        asr,
        emissions,
        envelope,
        audible,
        protected,
    }
}

pub(super) fn analyze_scene(
    scene: &LexicalScene,
    lines: &[Script<'_>],
    targets: &[RestartTarget<'_>],
) -> (DialogueAnalysis, GapDiscovery) {
    analyze_scene_with_pickups(scene, lines, targets, &[])
}

pub(super) fn analyze_scene_with_pickups(
    scene: &LexicalScene,
    lines: &[Script<'_>],
    targets: &[RestartTarget<'_>],
    pickup_segments: &[usize],
) -> (DialogueAnalysis, GapDiscovery) {
    let occurrences: Vec<_> = lines
        .iter()
        .map(|&(id, labels, _, segments)| DialogueOccurrence {
            dialogue_id: id,
            segments,
            labels,
        })
        .collect();
    let script: Vec<_> = lines
        .iter()
        .map(|&(id, labels, text, _)| ScriptLine {
            id,
            labels,
            text,
            kana_count: None,
        })
        .collect();
    observation::gaps::analyze_with_gaps(
        DialogueInput {
            occurrences: &occurrences,
            restart_targets: targets,
            script: &script,
            pickup_segments,
            ..dialogue_input(
                &scene.snapshot,
                &scene.asr,
                &scene.emissions,
                &scene.envelope,
                &scene.audible,
                &scene.protected,
            )
        },
        &Default::default(),
        &Default::default(),
    )
    .unwrap()
}
