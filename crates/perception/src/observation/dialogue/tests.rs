use super::discovery::{make_outside_groups, make_take_groups};
use super::*;
use otohane_plan::decisions::DiscoveryGroupKindInput;
use otohane_plan::observation::CtcFrame;
use otohane_plan::observation::CtcToken;
use otohane_plan::time::{Clock, SampleRate};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn a_retake_without_quiet_is_asked_and_its_retake_call_is_its_own_group() {
    let clock = Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let issue = TakeBoundaryIssue {
        range: range(0, 1),
        reason: TakeBoundaryReason::MissingQuietAfter,
    };
    let read = |index, coarse, lexical| DialogueRead {
        dialogue_id: "L1".into(),
        segments: vec![index],
        coarse,
        lexical: Some(lexical),
        retained: None,
        alignment_index: None,
        marker_recovery: None,
        boundary_issues: vec![issue],
        inside: InsideRead::default(),
        resolution: super::SourceResolution::Coarse,
    };
    let mut output = DialogueAnalysis {
        reads: vec![
            read(0, range(0, 96_000), range(4_800, 86_400)),
            read(1, range(96_000, 240_000), range(148_800, 230_400)),
        ],
        ..DialogueAnalysis::new(DisjointSpans::empty(clock))
    };
    make_take_groups(
        &mut output,
        &BTreeSet::new(),
        &[],
        None,
        &Default::default(),
    )
    .unwrap();
    make_outside_groups(&mut output, &[]).unwrap();
    let ranges: BTreeMap<_, _> = output
        .candidates
        .iter()
        .map(|candidate| (candidate.id.clone(), (candidate.start, candidate.end)))
        .collect();
    let take = output
        .candidate_groups
        .iter()
        .find_map(|group| match &group.kind {
            DiscoveryGroupKindInput::Take { candidate_ids, .. } => Some(candidate_ids),
            _ => None,
        })
        .expect("a take group");
    assert_eq!(
        take.iter().map(|id| ranges[id]).collect::<Vec<_>>(),
        [(0, 96_000), (144_000, 240_000)]
    );
    let outside: Vec<_> = output
        .candidate_groups
        .iter()
        .filter_map(|group| match &group.kind {
            DiscoveryGroupKindInput::Span {
                candidate_id,
                take_candidate_id: None,
            } => Some(ranges[candidate_id]),
            _ => None,
        })
        .collect();
    assert_eq!(outside, [(96_000, 144_000)]);
}

#[test]
fn overlapping_take_alternatives_report_the_clash_without_partial_groups() {
    let clock = Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let read = |index, coarse, retained| DialogueRead {
        dialogue_id: "L1".into(),
        segments: vec![index],
        coarse,
        lexical: Some(coarse),
        retained: Some(retained),
        alignment_index: None,
        marker_recovery: None,
        boundary_issues: Vec::new(),
        inside: InsideRead::default(),
        resolution: super::SourceResolution::Coarse,
    };
    let mut output = DialogueAnalysis {
        reads: vec![
            read(0, range(2_000, 4_000), range(1_000, 5_001)),
            read(1, range(6_000, 8_000), range(5_000, 9_000)),
            read(2, range(12_000, 14_000), range(11_000, 15_000)),
        ],
        ..DialogueAnalysis::new(DisjointSpans::empty(clock))
    };
    make_take_groups(
        &mut output,
        &BTreeSet::new(),
        &[],
        None,
        &Default::default(),
    )
    .unwrap();
    assert!(output.candidates.is_empty() && output.candidate_groups.is_empty());
}
fn lexical_at(probability: f64) -> Option<SourceRange> {
    let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let emissions = CtcEmissions {
        labels: ["-", "a", "*"].map(str::to_owned).to_vec(),
        blank_index: 0,
        frames: (0..2)
            .map(|index| CtcFrame {
                range: range(index * 10, index * 10 + 10),
                log_probs: vec![0.0; 3],
            })
            .collect(),
    };
    let tokens: Vec<_> = (0..2)
        .map(|index| CtcToken {
            label: "a".into(),
            range: range(index * 10, index * 10 + 10),
            log_probability: probability.ln(),
        })
        .collect();
    lexical_range(&tokens, &emissions).unwrap()
}

#[test]
fn lexical_range_uses_the_asr_floor_and_accepts_025() {
    assert!(lexical_at(0.25).is_some());
    assert!(lexical_at(0.19).is_none());
}
