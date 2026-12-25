#![cfg(test)]

mod support;
use std::{collections::BTreeSet, sync::Arc};

use otohane_plan::{
    bundle::{ChannelBundle, Channels, SourceMaterial},
    interval::{DisjointSpans, SourceRange},
    pause_bounds::{apply, JoinConstraints, KeptPauseReason, PauseBoundsFrames, PausePlan},
    se::GainDb,
    time::{Clock, SampleRate, Source},
    timeline::{ClipRequest, GapPurpose, ItemRequest, SilentGap, TimelineIr, TimelineItem},
};

const BOUNDS: PauseBoundsFrames = PauseBoundsFrames {
    min_frames: 10,
    max_frames: 20,
};

fn source() -> Clock<Source> {
    Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap()
}

fn spans(ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
    DisjointSpans::new(
        source(),
        ranges
            .iter()
            .map(|&(start, end)| SourceRange::from_values(source(), start, end).unwrap())
            .collect(),
    )
    .unwrap()
}

fn timeline(voices: &[(i64, i64)], wait: &[(i64, i64)], gap: i64) -> TimelineIr {
    let clock = source();
    let media = support::media("edit", clock.rate(), 200, Channels::Stereo);
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            ChannelBundle::new(clock, media, None, None).unwrap(),
            spans(wait),
            spans(wait),
            spans(&[]),
        )
        .unwrap(),
    );
    let mut requests = Vec::new();
    for (i, &(start, end)) in voices.iter().enumerate() {
        requests.push(ItemRequest::Voice(
            ClipRequest::new(
                format!("clip-{i}"),
                material.clone(),
                SourceRange::from_values(clock, start, end).unwrap(),
                GainDb::new(-3.0).unwrap(),
            )
            .unwrap(),
        ));
        if i == 0 && gap > 0 {
            requests.push(ItemRequest::Silence(
                SilentGap::new(gap, GapPurpose::SeSpacing, "existing").unwrap(),
            ));
        }
    }
    TimelineIr::new(
        Clock::new(2, clock.rate()).unwrap(),
        requests,
        vec![],
        vec![],
    )
    .unwrap()
}

fn geometry(ir: &TimelineIr) -> Vec<(i64, i64)> {
    ir.items()
        .iter()
        .filter_map(|item| {
            item.voice()
                .map(|voice| (voice.source().start().value(), voice.source().end().value()))
        })
        .collect()
}

fn silence(ir: &TimelineIr) -> Vec<(GapPurpose, i64)> {
    ir.items()
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Silence { gap, .. } => Some((gap.purpose(), gap.length())),
            TimelineItem::Voice(_) => None,
        })
        .collect()
}

fn plan(
    ir: &TimelineIr,
    quiet: &[(i64, i64)],
    protected: &[(i64, i64)],
    wait: &[(i64, i64)],
) -> PausePlan {
    apply(
        ir,
        BOUNDS,
        &spans(quiet),
        &spans(protected),
        &spans(wait),
        JoinConstraints::default(),
    )
    .unwrap()
}

#[test]
fn measured_wait_is_borrowed_left_then_right_before_minimal_fill() {
    let wait = [(20, 40)];
    let ir = timeline(&[(0, 20), (40, 60)], &wait, 1);
    let bounded = plan(&ir, &[(19, 27), (37, 41)], &[(22, 23)], &wait);
    assert_eq!(geometry(&bounded.ir), [(0, 22), (37, 60)]);
    assert_eq!(
        silence(&bounded.ir),
        [(GapPurpose::DeclaredPause, 2), (GapPurpose::SeSpacing, 1)]
    );
    assert_eq!(bounded.ir.length(), 48);
    assert!(bounded
        .ir
        .items()
        .iter()
        .filter_map(TimelineItem::voice)
        .all(|voice| voice.gain().db() == -3.0));
}

#[test]
fn minimum_is_monotonic_at_one_frame_resolution() {
    let ir = timeline(&[(0, 30), (50, 80)], &[], 0);
    for (before, after) in [(9, 10), (10, 10), (11, 11)] {
        let bounded = plan(&ir, &[(30 - before, 30)], &[], &[]);
        assert_eq!(bounded.ir.length(), ir.length() + after - before);
        assert_eq!(geometry(&bounded.ir), geometry(&ir));
    }
}

#[test]
fn maximum_counts_existing_silence_and_only_removes_pure_quiet() {
    let ir = timeline(&[(0, 35), (50, 85)], &[], 5);
    let bounded = plan(&ir, &[(18, 35), (50, 67)], &[], &[]);
    assert_eq!(geometry(&bounded.ir), [(0, 18), (52, 85)]);
    assert_eq!(bounded.ir.length(), 56);
    let clock = ir.items()[0].voice().unwrap().source().clock();
    let trimmed_left = SourceRange::from_values(clock, 18, 35).unwrap();
    let trimmed_right = SourceRange::from_values(clock, 50, 52).unwrap();
    let right_clip = bounded.ir.items()[2].voice().unwrap();
    right_clip.material().handle(trimmed_left).unwrap();
    right_clip.material().handle(trimmed_right).unwrap();

    let protected = [(25, 33)];
    let ir = timeline(&[(0, 35), (50, 85)], &[], 0);
    let bounded = plan(&ir, &[(8, 35), (50, 60)], &protected, &[]);
    assert_eq!(bounded.ir, ir);
    assert_eq!(bounded.kept[0].reason, KeptPauseReason::NonQuietBreath);
    let all_quiet_left = plan(&ir, &[(0, 35), (50, 60)], &[], &[]);
    assert_eq!(all_quiet_left.ir, ir);
}

#[test]
fn maximum_trims_the_opposite_side_of_an_all_quiet_clip() {
    for (clips, quiet, expected) in [
        (
            [(0, 35), (50, 65)],
            [(18, 35), (50, 65)],
            [(0, 23), (50, 65)],
        ),
        (
            [(0, 15), (50, 85)],
            [(0, 15), (50, 67)],
            [(0, 15), (62, 85)],
        ),
    ] {
        let ir = timeline(&clips, &[], 0);
        let bounded = plan(&ir, &quiet, &[], &[]);
        assert_eq!(geometry(&bounded.ir), expected);
        assert_eq!(bounded.ir.length(), ir.length() - 12);
    }
}

#[test]
fn maximum_keeps_both_clips_if_the_all_quiet_clip_would_need_trimming() {
    let ir = timeline(&[(0, 35), (50, 85)], &[], 0);
    let bounded = plan(&ir, &[(18, 35), (50, 85)], &[], &[]);
    assert_eq!(bounded.ir, ir);
}

#[test]
fn continuous_se_includes_its_stop_frame_and_mid_line_skips_the_minimum() {
    let ir = timeline(&[(0, 30), (50, 80), (100, 130)], &[], 0);
    let bounded = apply(
        &ir,
        BOUNDS,
        &spans(&[(10, 30), (50, 58)]),
        &spans(&[]),
        &spans(&[]),
        JoinConstraints {
            mid_line_joins: Some(&BTreeSet::from([1])),
            continuous_se_program_spans: &[(0, 30)],
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(bounded.ir, ir);
    assert_eq!(bounded.kept[0].reason, KeptPauseReason::ContinuousSe);
    assert_eq!(bounded.kept[1].reason, KeptPauseReason::MidLine);
}

#[test]
fn continuous_se_keeps_short_join_without_wait_or_silence() {
    let wait = [(20, 40)];
    let ir = timeline(&[(0, 20), (40, 60)], &wait, 0);
    let bounded = apply(
        &ir,
        BOUNDS,
        &spans(&[(19, 23)]),
        &spans(&[]),
        &spans(&wait),
        JoinConstraints {
            continuous_se_program_spans: &[(10, 30)],
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(bounded.ir, ir);
    assert_eq!(bounded.kept[0].reason, KeptPauseReason::ContinuousSe);
}

#[test]
fn short_join_uses_dialogue_spacing_to_choose_wait_and_fill() {
    let wait = [(20, 40)];
    let ir = timeline(&[(0, 20), (40, 60)], &wait, 0);
    let bounded = |quiet, dialogue| {
        apply(
            &ir,
            BOUNDS,
            &spans(quiet),
            &spans(&[]),
            &spans(&wait),
            JoinConstraints {
                dialogue: Some(&spans(dialogue)),
                ..JoinConstraints::default()
            },
        )
        .unwrap()
        .ir
    };
    let distant = [(0, 12), (45, 60)];
    let quiet = [(18, 23), (38, 41)];
    assert_eq!(bounded(&[(20, 23), (38, 40)], &distant), ir);

    let borrowed = bounded(&quiet, &distant);
    assert_eq!(geometry(&borrowed), [(0, 23), (38, 60)]);
    assert!(silence(&borrowed).is_empty());

    let filled = bounded(&quiet, &[(0, 18), (41, 60)]);
    assert_eq!(geometry(&filled), geometry(&borrowed));
    assert_eq!(silence(&filled), [(GapPurpose::DeclaredPause, 2)]);
}

#[test]
fn restoring_full_dropped_wait_reconnects_source_without_synthetic_silence() {
    let wait = [(20, 22)];
    let ir = timeline(&[(0, 20), (22, 60)], &wait, 0);
    let bounded = apply(
        &ir,
        BOUNDS,
        &spans(&wait),
        &spans(&[]),
        &spans(&wait),
        JoinConstraints {
            dialogue: Some(&spans(&[(0, 20), (22, 60)])),
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(geometry(&bounded.ir), [(0, 22), (22, 60)]);
    assert!(silence(&bounded.ir).is_empty());
}

#[test]
fn dialogue_spacing_walks_retained_clips_and_counts_earlier_silence() {
    let ir = timeline(&[(0, 20), (40, 44), (60, 80)], &[], 2);
    let bounded = apply(
        &ir,
        BOUNDS,
        &spans(&[]),
        &spans(&[]),
        &spans(&[]),
        JoinConstraints {
            dialogue: Some(&spans(&[(0, 20), (44, 60), (60, 80)])),
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(geometry(&bounded.ir), geometry(&ir));
    assert_eq!(
        silence(&bounded.ir),
        [(GapPurpose::DeclaredPause, 8), (GapPurpose::SeSpacing, 2)]
    );
}

#[test]
fn discontinuous_join_measures_and_trims_both_contiguous_chains() {
    let ir = timeline(&[(0, 30), (30, 34), (50, 53), (53, 85)], &[], 0);
    let measured = plan(&ir, &[(25, 34), (50, 61)], &[], &[]);
    assert_eq!(measured.ir, ir);

    let trimmed = plan(&ir, &[(17, 34), (50, 78)], &[(17, 18), (77, 78)], &[]);
    assert_eq!(geometry(&trimmed.ir), [(0, 18), (57, 85)]);
    assert_eq!(trimmed.ir.length(), ir.length() - 23);
    assert_eq!(trimmed.kept[0].reason, KeptPauseReason::NonQuietBreath);
}

#[test]
fn contiguous_split_is_untouched_and_reordered_clips_cannot_borrow_twice() {
    let contiguous = timeline(&[(0, 30), (30, 80)], &[], 0);
    for quiet in [&[][..], &[(10, 50)][..]] {
        assert_eq!(plan(&contiguous, quiet, &[], &[]).ir, contiguous);
    }

    let wait = [(20, 32)];
    let reordered = timeline(&[(0, 20), (60, 80), (32, 52)], &wait, 0);
    let bounded = plan(&reordered, &wait, &[], &wait);
    assert_eq!(geometry(&bounded.ir), [(0, 30), (60, 80), (30, 52)]);
    assert_eq!(bounded.ir.length(), reordered.length() + 20);
}

#[test]
fn se_anchor_in_quiet_counts_toward_minimum_and_remains_addressable() {
    let ir = timeline(&[(0, 30), (50, 80)], &[], 0);
    let bounded = |quiet| {
        apply(
            &ir,
            BOUNDS,
            &spans(quiet),
            &spans(&[]),
            &spans(&[]),
            JoinConstraints {
                pinned_source: Some(&spans(&[(29, 30)])),
                ..JoinConstraints::default()
            },
        )
        .unwrap()
        .ir
    };
    assert_eq!(bounded(&[(20, 30)]), ir);
    assert_eq!(
        geometry(&bounded(&[(14, 30), (50, 62)])),
        [(0, 30), (58, 80)]
    );
    assert_eq!(bounded(&[(5, 30)]), ir);
}

#[test]
fn mid_line_skips_maximum_trim_and_explicit_target() {
    let ir = timeline(&[(0, 40), (50, 90)], &[], 5);
    let target = std::collections::BTreeMap::from([(2, 0)]);
    let bounded = apply(
        &ir,
        PauseBoundsFrames {
            min_frames: 2,
            max_frames: 6,
        },
        &spans(&[(10, 40), (50, 80)]),
        &spans(&[]),
        &spans(&[]),
        JoinConstraints {
            targets: Some(&target),
            mid_line_joins: Some(&BTreeSet::from([0])),
            ..JoinConstraints::default()
        },
    )
    .unwrap();
    assert_eq!(bounded.ir, ir);
    assert_eq!(
        bounded.kept.iter().map(|k| k.reason).collect::<Vec<_>>(),
        [KeptPauseReason::MidLine]
    );
}
