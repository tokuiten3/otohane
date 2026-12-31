#![cfg(test)]

mod support;
use std::{collections::BTreeSet, sync::Arc};

use otohane_foundation::config::FadeParams;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, SourceMaterial},
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    time::{Clock, SampleRate},
    timeline::{
        Cal10Evidence, ClipRequest, FadeBranch, FadeFallback, FadeLaw, ItemRequest, RequestedFade,
        SeamTransition, TimelineIr,
    },
};

#[test]
fn confirmed_clean_and_protection_choose_exact_lengths_without_moving_the_bodies() {
    let rate = SampleRate::new(48_000).unwrap();
    let source = Clock::new(1, rate).unwrap();
    let program = Clock::new(2, rate).unwrap();
    let raw = support::media("edit", rate, 60_000, Channels::Stereo);
    let bundle = ChannelBundle::new(source, raw, None, None).unwrap();
    let span = |(start, end)| SourceRange::from_values(source, start, end).unwrap();
    let spans = |ranges: &[(i64, i64)]| {
        DisjointSpans::new(source, ranges.iter().copied().map(span).collect()).unwrap()
    };
    let empty = spans(&[]);
    let gap = spans(&[(20_000, 30_000)]);
    let known = spans(&[(0, 60_000)]);
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle,
            gap.clone(),
            gap.clone(),
            gap.clone(),
        )
        .unwrap(),
    );
    let clip = |id, range| {
        ItemRequest::Voice(
            ClipRequest::new(id, material.clone(), span(range), GainDb::unity()).unwrap(),
        )
    };
    let voice = TimelineIr::new(
        program,
        vec![
            clip("left", (10_000, 20_000)),
            clip("right", (30_000, 40_000)),
        ],
        vec![],
        vec![],
    )
    .unwrap();

    let fades =
        |measured: &DisjointSpans<_>, quiet: &DisjointSpans<_>, protected: &DisjointSpans<_>| {
            voice
                .with_cal10_fades(
                    Cal10Evidence {
                        measured,
                        quiet,
                        protected,
                    },
                    &[],
                    &BTreeSet::new(),
                    &FadeParams::default(),
                )
                .unwrap()
        };
    for (protected, branch, length) in [
        (empty.clone(), FadeBranch::OutsideDialogue, 8_688),
        (spans(&[(23_000, 23_100)]), FadeBranch::QuietHandles, 4_608),
    ] {
        let output = fades(&known, &gap, &protected);
        assert_eq!(output.items(), voice.items());
        assert_eq!(output.length(), 20_000);
        let seam = output.seams()[0];
        let choice = seam.choice.unwrap();
        assert_eq!(choice.branch, branch);
        assert_eq!(
            choice.requested,
            RequestedFade::Crossfade { frames: length }
        );
        assert!(!choice.review_required);
        let SeamTransition::Crossfade(fade) = seam.transition else {
            panic!("expected long crossfade")
        };
        assert_eq!(fade.program.len(), length);
        assert_eq!(fade.law, FadeLaw::EqualPower);
        assert_eq!(fade.left_handle.unwrap().len(), length / 2);
        assert_eq!(fade.right_handle.unwrap().len(), length / 2);
        assert_eq!(
            output.with_added_se(vec![]).unwrap().seams(),
            output.seams()
        );
    }
    let protected = spans(&[(19_999, 20_001), (29_999, 30_001)]);
    let quiet_protected = fades(&known, &known, &protected);
    assert_eq!(quiet_protected.seams()[0].transition, SeamTransition::None);
    assert!(!quiet_protected.seams()[0].choice.unwrap().review_required);

    let handle = spans(&[(29_999, 30_000)]);
    let spaced = spans(&[(18_000, 19_040), (29_999, 30_000), (30_960, 32_000)]);
    let tail = spans(&[(19_999, 20_000)]);
    for (quiet, guarded, lengths, review) in [
        (&gap, &protected, (144, 144), true),
        (&empty, &spaced, (960, 960), false),
        (&empty, &handle, (3264, 2304), false),
        (&gap, &tail, (144, 2304), true),
    ] {
        let output = fades(&known, quiet, guarded);
        let seam = output.seams()[0];
        let SeamTransition::Ramps { left, right } = seam.transition else {
            panic!("expected body ramps")
        };
        assert_eq!(
            (left.unwrap().range.len(), right.unwrap().range.len()),
            lengths
        );
        let choice = seam.choice.unwrap();
        assert_eq!(choice.branch, FadeBranch::RetainedRamps);
        assert_eq!(choice.fallback, Some(FadeFallback::ProtectedAudio));
        assert_eq!(choice.review_required, review);
    }
    let quiet_fallback = fades(&known, &known, &handle);
    let seam = quiet_fallback.seams()[0];
    let SeamTransition::Ramps { left, right } = seam.transition else {
        panic!("expected body ramps")
    };
    assert_eq!(
        (left.unwrap().range.len(), right.unwrap().range.len()),
        (3264, 2304)
    );
    assert_eq!(
        seam.choice.unwrap().fallback,
        Some(FadeFallback::ProtectedAudio)
    );
    assert_eq!(
        seam.choice.unwrap().requested,
        RequestedFade::Crossfade { frames: 4608 }
    );
    let head_protected = spans(&[(30_001, 30_002)]);
    let head = fades(&known, &gap, &head_protected);
    let SeamTransition::Crossfade(fade) = head.seams()[0].transition else {
        panic!("only the short fade avoids the protected retained head")
    };
    assert_eq!(fade.program.len(), 336);
    assert_eq!(fade.program.end(), head.seams()[0].at);
    assert!(!head.seams()[0].choice.unwrap().review_required);
    let unknown = fades(&empty, &empty, &protected);
    let seam = unknown.seams()[0];
    assert_eq!(unknown.items(), voice.items());
    assert_eq!(seam.transition, SeamTransition::None);
    assert_eq!(
        seam.choice.unwrap().fallback,
        Some(FadeFallback::Unmeasured)
    );
    assert!(seam.choice.unwrap().review_required);
}

#[test]
fn ramp_quantization_never_attributes_rounding_to_protected_audio() {
    use otohane_plan::timeline::{GapPurpose, SilentGap};

    let rate = SampleRate::new(48_000).unwrap();
    let source = Clock::new(1, rate).unwrap();
    let program = Clock::new(2, rate).unwrap();
    let media = support::media("edit", rate, 100, Channels::Mono);
    let bundle = ChannelBundle::new(source, media, None, None).unwrap();
    let known = DisjointSpans::new(source, vec![bundle.extent()]).unwrap();
    let ir = TimelineIr::new(
        program,
        vec![
            ItemRequest::Voice(
                ClipRequest::new(
                    "short",
                    support::material(bundle),
                    known.spans()[0],
                    GainDb::unity(),
                )
                .unwrap(),
            ),
            ItemRequest::Silence(SilentGap::new(48, GapPurpose::Tail, "tail").unwrap()),
        ],
        vec![],
        vec![],
    )
    .unwrap();
    let planned = ir
        .with_cal10_fades(
            Cal10Evidence {
                measured: &known,
                quiet: &known,
                protected: &DisjointSpans::empty(source),
            },
            &[],
            &BTreeSet::new(),
            &FadeParams::default(),
        )
        .unwrap();
    let seam = planned.seams()[0];
    assert_eq!(seam.affected().unwrap().len(), 96);
    assert_eq!(seam.choice.unwrap().fallback, Some(FadeFallback::ShortBody));
}
