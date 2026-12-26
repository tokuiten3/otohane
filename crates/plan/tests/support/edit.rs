#![allow(
    dead_code,
    reason = "Integration tests use different subsets of these helpers"
)]
use otohane_plan::{
    decisions::{BindingInput, Id, MarkerBinding, SourceBinding},
    edit_v3::{
        plan_voice_v3, BoundaryCatalog, BoundaryOrigin, BoundaryPoint, CheckEvidence, DropReasonV3,
        EditLedgerV3, ReadyEditLedgerV3, SegmentKindV3, SegmentV3, VoicePlanInput,
    },
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    snapshot::{AudioRole, InputSnapshot},
    time::{Clock, SampleRate, Source},
};

pub fn retained_sources(
    snapshot: &InputSnapshot,
    drops: &[(i64, i64, DropReasonV3)],
    move_before: Option<((i64, i64), i64)>,
) -> Vec<SourceRange> {
    let binding = snapshot.source_binding();
    let clock = binding.clock();
    let mut edges = std::collections::BTreeSet::from([0, binding.frame_count()]);
    for &(start, end, _) in drops {
        edges.extend([start, end]);
    }
    if let Some(((start, end), before)) = move_before {
        edges.extend([start, end, before]);
    }
    let frames: Vec<_> = edges.into_iter().collect();
    let mut parts: Vec<_> = frames
        .windows(2)
        .map(|pair| {
            let (start, end) = (pair[0], pair[1]);
            let reason = drops
                .iter()
                .find(|&&(lo, hi, _)| lo <= start && end <= hi)
                .map(|&(_, _, reason)| reason);
            (start, end, reason, None)
        })
        .collect();
    if let Some(((lo, hi), before)) = move_before {
        let mut retained: Vec<_> = parts.iter_mut().filter(|part| part.2.is_none()).collect();
        retained.sort_by_key(|part| {
            if lo <= part.0 && part.1 <= hi {
                (before, false, part.0)
            } else {
                (part.0, true, part.0)
            }
        });
        for (index, part) in retained.into_iter().enumerate() {
            part.3 = Some(u32::try_from(index).unwrap());
        }
    }
    let ready = edit(snapshot, &parts);
    plan_voice_v3(
        snapshot,
        &ready,
        VoicePlanInput {
            program_clock: Clock::new(1, clock.rate()).unwrap(),
            clean: DisjointSpans::empty(clock),
            split_points: vec![],
            gain: GainDb::unity(),
            seam_requests: vec![],
        },
    )
    .unwrap()
    .items()
    .iter()
    .map(|item| item.voice().unwrap().source())
    .collect()
}

pub fn edit(
    snapshot: &InputSnapshot,
    parts: &[(i64, i64, Option<DropReasonV3>, Option<u32>)],
) -> ReadyEditLedgerV3 {
    let binding = snapshot.source_binding();
    let marker = snapshot.audio(AudioRole::Marker).map(|audio| {
        MarkerBinding::parse(
            audio.media().id().as_str().into(),
            audio.sha256().to_hex(),
            audio.clock(),
            audio.media().frames(),
            binding,
        )
        .unwrap()
    });
    let id = |name| Id::parse(name).unwrap();
    let boundary_id = |frame| id(format!("b-{frame}"));
    let mut edges = std::collections::BTreeSet::new();
    let segments = parts
        .iter()
        .map(|&(start, end, reason, order)| {
            edges.extend([start, end]);
            let kind = match reason {
                Some(reason) => drop(reason),
                None => keep(order),
            };
            SegmentV3 {
                id: id(format!("s-{start}")),
                start: boundary_id(start),
                end: boundary_id(end),
                kind,
            }
        })
        .collect();
    let catalog = BoundaryCatalog::new(
        binding,
        edges
            .into_iter()
            .map(|frame| BoundaryPoint {
                id: boundary_id(frame),
                frame: binding.clock().at(frame).unwrap(),
                origin: BoundaryOrigin::CandidateEdge,
            })
            .collect(),
    )
    .unwrap();
    ReadyEditLedgerV3::try_from(
        EditLedgerV3::new(binding.clone(), marker, catalog, segments, vec![]).unwrap(),
    )
    .unwrap()
}

pub fn id(value: impl Into<String>) -> Id {
    Id::parse(value.into()).unwrap()
}

pub fn binding_input(frames: i64) -> BindingInput {
    BindingInput {
        work_id: "work".into(),
        track_id: "track".into(),
        source_id: "raw".into(),
        sha256: "ab".repeat(32),
        clock: Clock::new(1, SampleRate::new(100).unwrap()).unwrap(),
        frame_count: frames,
    }
}

pub fn binding() -> SourceBinding {
    SourceBinding::parse(binding_input(100)).unwrap()
}

pub fn keep(order: Option<u32>) -> SegmentKindV3 {
    SegmentKindV3::Use {
        order,
        attenuation_db: None,
        lines: vec![],
        performance_lines: vec![],
        note: None,
    }
}

pub fn drop(reason: DropReasonV3) -> SegmentKindV3 {
    SegmentKindV3::Drop {
        reason,
        content: None,
        heard: None,
        replaced_by: None,
        in_place: false,
        lines: vec![],
        performance_lines: vec![],
        note: None,
    }
}

pub fn empty_evidence(clock: Clock<Source>) -> CheckEvidence {
    CheckEvidence {
        dialogue_lines: vec![],
        dialogue_ranges: Default::default(),
        performance_lines: vec![],
        script_lines: vec![],
        audible_spans: DisjointSpans::empty(clock),
        non_quiet_drop_segments: Default::default(),
        loud_splice_edges: Default::default(),
        marker_points: vec![],
        known_clips: None,
        drop_proofs: Default::default(),
    }
}
