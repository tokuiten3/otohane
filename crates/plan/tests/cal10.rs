#![cfg(test)]

mod support;
use std::{collections::BTreeSet, sync::Arc};

use otohane_foundation::config::FadeParams;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, SourceMaterial},
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    time::{Clock, Source},
    timeline::{
        cal10_edge_frames, cal10_overlap_frames, Cal10Evidence, ClipRequest, FadeBranch,
        FadeDirection, FadeFallback, FadeLaw, ItemRequest, RequestedFade, SeamTransition,
        TimelineIr,
    },
    Error,
};
use support::source;

struct TwoClips {
    voice: TimelineIr,
    known: DisjointSpans<Source>,
    gap: DisjointSpans<Source>,
}

impl TwoClips {
    fn new() -> Self {
        let raw = support::media("edit", source().rate(), 60_000, Channels::Stereo);
        let bundle = ChannelBundle::new(source(), raw, None, None).unwrap();
        let gap = spans(&[(20_000, 30_000)]);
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
            Clock::new(2, source().rate()).unwrap(),
            vec![
                clip("left", (10_000, 20_000)),
                clip("right", (30_000, 40_000)),
            ],
            vec![],
            vec![],
        )
        .unwrap();
        Self {
            voice,
            known: spans(&[(0, 60_000)]),
            gap,
        }
    }

    fn fades(
        &self,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        config: &FadeParams,
    ) -> TimelineIr {
        let evidence = Cal10Evidence {
            measured,
            quiet,
            protected,
        };
        self.voice
            .with_cal10_fades(evidence, &[], &BTreeSet::new(), config)
            .unwrap()
    }
}

fn span((start, end): (i64, i64)) -> SourceRange {
    SourceRange::from_values(source(), start, end).unwrap()
}

fn spans(ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
    DisjointSpans::new(source(), ranges.iter().copied().map(span).collect()).unwrap()
}

fn ramp_lengths(ir: &TimelineIr) -> (i64, i64) {
    let SeamTransition::Ramps {
        left: Some(left),
        right: Some(right),
    } = ir.seams()[0].transition
    else {
        panic!("expected body ramps")
    };
    (left.range.len(), right.range.len())
}

#[test]
fn confirmed_clean_and_protection_choose_exact_lengths_without_moving_the_bodies() {
    let clips = TwoClips::new();
    let fades =
        |measured: &DisjointSpans<_>, quiet: &DisjointSpans<_>, protected: &DisjointSpans<_>| {
            clips.fades(measured, quiet, protected, &FadeParams::default())
        };
    let TwoClips { voice, known, gap } = &clips;
    let empty = spans(&[]);
    for (protected, branch, length) in [
        (empty.clone(), FadeBranch::OutsideDialogue, 8_688),
        (spans(&[(23_000, 23_100)]), FadeBranch::QuietHandles, 4_608),
    ] {
        let output = fades(known, gap, &protected);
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
    let quiet_protected = fades(known, known, &protected);
    assert_eq!(quiet_protected.seams()[0].transition, SeamTransition::None);
    assert!(!quiet_protected.seams()[0].choice.unwrap().review_required);

    let handle = spans(&[(29_999, 30_000)]);
    let spaced = spans(&[(18_000, 19_040), (29_999, 30_000), (30_960, 32_000)]);
    let tail = spans(&[(19_999, 20_000)]);
    for (quiet, guarded, lengths, review) in [
        (gap, &protected, (144, 144), true),
        (&empty, &spaced, (960, 960), false),
        (&empty, &handle, (3264, 2304), false),
        (gap, &tail, (144, 2304), true),
    ] {
        let output = fades(known, quiet, guarded);
        let seam = output.seams()[0];
        assert_eq!(ramp_lengths(&output), lengths);
        let choice = seam.choice.unwrap();
        assert_eq!(choice.branch, FadeBranch::RetainedRamps);
        assert_eq!(choice.fallback, Some(FadeFallback::ProtectedAudio));
        assert_eq!(choice.review_required, review);
    }
    let quiet_fallback = fades(known, known, &handle);
    let seam = quiet_fallback.seams()[0];
    assert_eq!(ramp_lengths(&quiet_fallback), (3264, 2304));
    assert_eq!(
        seam.choice.unwrap().fallback,
        Some(FadeFallback::ProtectedAudio)
    );
    assert_eq!(
        seam.choice.unwrap().requested,
        RequestedFade::Crossfade { frames: 4608 }
    );
    let head_protected = spans(&[(30_001, 30_002)]);
    let head = fades(known, gap, &head_protected);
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

    let program = Clock::new(2, source().rate()).unwrap();
    let media = support::media("edit", source().rate(), 100, Channels::Mono);
    let bundle = ChannelBundle::new(source(), media, None, None).unwrap();
    let known = spans(&[(0, 100)]);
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
                protected: &spans(&[]),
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

#[test]
fn configured_lengths_drive_crossfades_protection_radii_and_ramps() {
    let default = FadeParams::default();
    let quiet_80 = FadeParams {
        quiet_crossfade_ms: 80.0,
        ..default
    };
    let nondialogue_200 = FadeParams {
        nondialogue_crossfade_ms: 200.0,
        ..default
    };
    let short_ramps = FadeParams {
        cut_in_ms: 35.0,
        cut_out_ms: 50.0,
        ..default
    };
    let clips = TwoClips::new();
    let TwoClips { voice, known, gap } = &clips;
    let empty = spans(&[]);
    let between_radii = spans(&[(24_500, 24_600)]);
    let inside_both_radii = spans(&[(23_000, 23_100)]);
    for (protected, config, branch, frames) in [
        (&empty, &nondialogue_200, FadeBranch::OutsideDialogue, 9_600),
        (&between_radii, &default, FadeBranch::OutsideDialogue, 8_688),
        (
            &between_radii,
            &nondialogue_200,
            FadeBranch::QuietHandles,
            4_608,
        ),
        (
            &inside_both_radii,
            &quiet_80,
            FadeBranch::QuietHandles,
            3_840,
        ),
    ] {
        let choice = clips.fades(known, gap, protected, config).seams()[0]
            .choice
            .unwrap();
        assert_eq!(choice.branch, branch);
        assert_eq!(choice.requested, RequestedFade::Crossfade { frames });
    }
    assert_ne!(
        voice.cal10_handle_windows(source(), &default).unwrap(),
        voice
            .cal10_handle_windows(source(), &nondialogue_200)
            .unwrap()
    );

    let handle = spans(&[(29_999, 30_000)]);
    assert_eq!(
        ramp_lengths(&clips.fades(known, known, &handle, &short_ramps)),
        (2_400, 1_680)
    );
    let evidence = Cal10Evidence {
        measured: known,
        quiet: &empty,
        protected: &empty,
    };
    for (direction, config, frames) in [
        (FadeDirection::Out, &default, 3_264),
        (FadeDirection::Out, &short_ramps, 2_400),
        (FadeDirection::In, &default, 2_304),
        (FadeDirection::In, &short_ramps, 1_680),
    ] {
        assert_eq!(
            cal10_edge_frames(span((10_000, 20_000)), direction, 10_000, evidence, config),
            Ok(frames)
        );
    }
}

#[test]
fn overlap_frames_follow_the_configured_length_and_reject_invalid_ones() {
    let bad_configs = [
        FadeParams {
            cut_in_ms: f64::NAN,
            ..FadeParams::default()
        },
        FadeParams {
            cut_out_ms: -1.0,
            ..FadeParams::default()
        },
        FadeParams {
            nondialogue_crossfade_ms: 5_001.0,
            ..FadeParams::default()
        },
        FadeParams {
            sounding_crossfade_ms: 0.01,
            ..FadeParams::default()
        },
        FadeParams {
            quiet_crossfade_ms: 0.01,
            ..FadeParams::default()
        },
        FadeParams {
            cut_in_ms: 0.0,
            ..FadeParams::default()
        },
        FadeParams {
            cut_out_ms: 0.99,
            ..FadeParams::default()
        },
    ];
    for cfg in bad_configs {
        assert_eq!(
            cal10_overlap_frames(48_000, &cfg),
            Err(Error::Invalid(
                "CAL-10 fade lengths must be finite and within [1, 5000] ms"
            ))
        );
    }
    let min_valid = FadeParams {
        cut_in_ms: 1.0,
        cut_out_ms: 1.0,
        quiet_crossfade_ms: 1.0,
        nondialogue_crossfade_ms: 1.0,
        sounding_crossfade_ms: 1.0,
    };
    assert_eq!(cal10_overlap_frames(48_000, &min_valid), Ok(48));
    let sounding_10 = FadeParams {
        sounding_crossfade_ms: 10.0,
        ..FadeParams::default()
    };
    for (config, frames) in [(FadeParams::default(), 336), (sounding_10, 480)] {
        assert_eq!(cal10_overlap_frames(48_000, &config), Ok(frames));
    }
}
