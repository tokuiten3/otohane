#![cfg(test)]

mod support;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
    interval::{DisjointSpans, Interval, SourceRange},
    se::{resampled_length, resampled_offset, GainDb},
    time::{Clock, Program, SampleRate, Source},
    timeline::{
        ClipRequest, FadeLaw, GapPurpose, ItemRequest, SeamKind, SeamRequest, SeamTransition,
        SilentGap, TimelineIr, TransitionRequest,
    },
    Error,
};
use proptest::prelude::*;
use std::{collections::BTreeMap, sync::Arc};

fn crossfade(index: usize, before: i64, after: i64) -> SeamRequest {
    SeamRequest::new(
        index,
        TransitionRequest::Crossfade {
            before,
            after,
            law: FadeLaw::EqualPower,
        },
    )
}
fn rate() -> SampleRate {
    SampleRate::new(48_000).unwrap()
}
fn source(id: u64) -> Clock<Source> {
    Clock::new(id, rate()).unwrap()
}
fn program() -> Clock<Program> {
    Clock::new(1, rate()).unwrap()
}
fn span(clock: Clock<Source>, start: i64, end: i64) -> SourceRange {
    SourceRange::from_values(clock, start, end).unwrap()
}
fn material(id: u64, len: i64, center: bool, delete: Vec<(i64, i64)>) -> Arc<SourceMaterial> {
    let clock = source(id);
    let edit = support::media(format!("edit-{id}"), rate(), len, Channels::Stereo);
    let delivery =
        center.then(|| support::media(format!("center-{id}"), rate(), len, Channels::Mono));
    let bundle = ChannelBundle::new(clock, edit, delivery, None).unwrap();
    let deleted = DisjointSpans::new(
        clock,
        delete.into_iter().map(|(s, e)| span(clock, s, e)).collect(),
    )
    .unwrap();
    let clean = DisjointSpans::new(clock, vec![bundle.extent()])
        .unwrap()
        .difference(&deleted)
        .unwrap();
    Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle,
            deleted.clone(),
            DisjointSpans::empty(deleted.clock()),
            clean,
        )
        .unwrap(),
    )
}
fn clip(id: &str, material: Arc<SourceMaterial>, start: i64, end: i64) -> ItemRequest {
    let r = span(material.bundle().clock(), start, end);
    ItemRequest::Voice(ClipRequest::new(id, material, r, GainDb::unity()).unwrap())
}
fn render_dry(ir: &TimelineIr, input: &BTreeMap<u64, Vec<[i16; 3]>>) -> Vec<[i16; 3]> {
    assert!(
        ir.seams()
            .iter()
            .all(|s| s.transition == SeamTransition::None)
            && ir.se().is_empty()
    );
    let mut output = Vec::new();
    for item in ir.items() {
        if let Some(c) = item.voice() {
            assert_eq!(c.gain(), GainDb::unity());
            let raw = &input[&c.source().clock().id()];
            output.extend_from_slice(
                &raw[c.source().start().value() as usize..c.source().end().value() as usize],
            );
        } else {
            output.resize(output.len() + item.program().len() as usize, [0; 3]);
        }
    }
    output
}

proptest! {
    #[test]
    fn identity_preserves_all_samples(samples in prop::collection::vec(any::<[i16;3]>(), 1..200)) {
        let n = samples.len() as i64;
        let ir = TimelineIr::new(program(), vec![clip("identity", material(1,n,true,vec![]),0,n)], vec![],vec![]).unwrap();
        let input = BTreeMap::from([(1,samples.clone())]);
        prop_assert_eq!(render_dry(&ir,&input),samples);
    }

    #[test]
    fn concatenation_is_homomorphic(a in prop::collection::vec(any::<[i16;3]>(),1..100), b in prop::collection::vec(any::<[i16;3]>(),1..100)) {
        let la = a.len() as i64; let lb = b.len() as i64;
        let ca = clip("a",material(1,la,true,vec![]),0,la);
        let cb = clip("b",material(2,lb,true,vec![]),0,lb);
        let ia = TimelineIr::new(program(),vec![ca.clone()],vec![],vec![]).unwrap();
        let ib = TimelineIr::new(program(),vec![cb.clone()],vec![],vec![]).unwrap();
        let joined = TimelineIr::new(program(),vec![ca,cb],vec![],vec![]).unwrap();
        let input = BTreeMap::from([(1,a),(2,b)]);
        let mut separately = render_dry(&ia,&input); separately.extend(render_dry(&ib,&input));
        prop_assert_eq!(render_dry(&joined,&input),separately);
    }

    #[test]
    fn length_is_retained_plus_explicit_silence(a in 1_i64..300,b in 1_i64..300,gap in 1_i64..300) {
        let ir = TimelineIr::new(program(),vec![
            clip("b",material(2,b,false,vec![]),0,b),
            ItemRequest::Silence(SilentGap::new(gap,GapPurpose::SeSpacing,"se-q1").unwrap()),
            clip("a",material(1,a,false,vec![]),0,a),
        ],vec![],vec![]).unwrap();
        prop_assert_eq!(ir.length(),a+b+gap);
        prop_assert_eq!(ir.items()[0].program().start().value(),0);
        for pair in ir.items().windows(2) { prop_assert_eq!(pair[0].program().end(),pair[1].program().start()); }
    }

    #[test]
    fn intersection_matches_sample_membership(s1 in 0_i64..100,l1 in 1_i64..50,s2 in 0_i64..100,l2 in 1_i64..50) {
        let a=span(source(1),s1,s1+l1); let b=span(source(1),s2,s2+l2);
        let expected=(0..150).any(|p| (s1..s1+l1).contains(&p) && (s2..s2+l2).contains(&p));
        prop_assert_eq!(a.intersects(b).unwrap(),expected);
        prop_assert_eq!(b.intersects(a).unwrap(),expected);
        prop_assert_eq!(a.intersection(b).unwrap().is_some(),expected);
    }

    #[test]
    fn set_algebra_matches_finite_sample_sets(a in prop::collection::btree_set(0_i64..100,0..70), b in prop::collection::btree_set(0_i64..100,0..70)) {
        let clock=source(1);
        let sa=DisjointSpans::new(clock,a.iter().map(|n|span(clock,*n,*n+1)).collect()).unwrap();
        let sb=DisjointSpans::new(clock,b.iter().map(|n|span(clock,*n,*n+1)).collect()).unwrap();
        let union=sa.union(&sb).unwrap(); let intersection=sa.intersection(&sb).unwrap(); let difference=sa.difference(&sb).unwrap();
        for p in 0..100 {
            let unit=span(clock,p,p+1);
            prop_assert_eq!(union.contains(unit).unwrap(),a.contains(&p)||b.contains(&p));
            prop_assert_eq!(intersection.contains(unit).unwrap(),a.contains(&p)&&b.contains(&p));
            prop_assert_eq!(difference.contains(unit).unwrap(),a.contains(&p)&&!b.contains(&p));
        }
        prop_assert_eq!(sa.union(&sb).unwrap(),sb.union(&sa).unwrap());
        prop_assert_eq!(sa.intersection(&sb).unwrap(),sb.intersection(&sa).unwrap());
        prop_assert!(sa.difference(&sa).unwrap().spans().is_empty());
    }

    #[test]
    fn crossfade_changes_neither_total_length_nor_later_coordinates(before in 0_i64..20, after in 2_i64..20) {
        let items=vec![clip("a",material(1,300,true,vec![]),20,100),clip("b",material(2,300,true,vec![]),100,200)];
        let base=TimelineIr::new(program(),items.clone(),vec![],vec![]).unwrap();
        let ir=TimelineIr::new(program(),items,vec![crossfade(0, before, after)],vec![]).unwrap();
        prop_assert_eq!(ir.length(),base.length());
        prop_assert_eq!(ir.items(),base.items());
        if let SeamTransition::Crossfade(x)=ir.seams()[0].transition {
            prop_assert_eq!(x.program.len(),before+after);
            prop_assert_eq!(x.left_read.len(),x.program.len());
            prop_assert_eq!(x.right_read.len(),x.program.len());
            for (index,handle) in [(0,x.left_handle),(1,x.right_handle)] {
                if let Some(handle)=handle {
                    let material=ir.items()[index].voice().unwrap().material();
                    prop_assert!(!material.deleted().intersects(handle).unwrap());
                    prop_assert!(material.clean().contains(handle).unwrap());
                }
            }
        } else { prop_assert!(false); }
    }

    #[test]
    fn deleted_handle_is_rejected_even_when_clip_body_is_clean(h in 2_i64..40) {
        let items=vec![clip("a",material(1,300,true,vec![(100,100+h)]),20,100),clip("b",material(2,300,true,vec![]),100,200)];
        let result=TimelineIr::new(program(),items,vec![crossfade(0, 0, h)],vec![]);
        prop_assert_eq!(result.unwrap_err(),Error::DirtyHandle);
    }


    #[test]
    fn reordering_maps_by_source_not_recording_order(n in 1_i64..100) {
        let m=material(1,3*n,false,vec![(n,2*n)]);
        let ir=TimelineIr::new(program(),vec![clip("late",m.clone(),2*n,3*n),clip("early",m,0,n)],vec![],vec![]).unwrap();
        prop_assert_eq!(ir.map_source_point(source(1).at(2*n).unwrap()).unwrap().unwrap().value(),0);
        prop_assert_eq!(ir.map_source_point(source(1).at(0).unwrap()).unwrap().unwrap().value(),n);
        prop_assert_eq!(ir.map_source_point(source(1).at(n).unwrap()).unwrap(),None);
        prop_assert_eq!(ir.map_source_point(source(1).at(3*n).unwrap()).unwrap(),None);
    }

    #[test]
    fn rational_src_rounding_is_bounded(n in 1_i64..10_000_000, rin in prop::sample::select(vec![44_100,48_000,96_000]), rout in prop::sample::select(vec![44_100,48_000,96_000])) {
        let a=SampleRate::new(rin).unwrap(); let b=SampleRate::new(rout).unwrap();
        let ceil=resampled_length(n,a,b).unwrap() as i128;
        let floor=resampled_offset(n,a,b).unwrap() as i128;
        let exact=n as i128*rout as i128;
        prop_assert!((ceil-1)* (rin as i128) < exact && exact <= ceil*(rin as i128));
        prop_assert!(floor*(rin as i128) <= exact && exact < (floor+1)*(rin as i128));
        prop_assert!((0..=1).contains(&(ceil-floor)));
        if rin==rout { prop_assert_eq!(ceil,n as i128); }
    }
}

#[test]
fn zero_rate_negative_index_and_overflow_are_rejected() {
    assert!(SampleRate::new(0).is_err());
    assert!(source(1).at(-1).is_err());
    assert_eq!(
        source(1).at(i64::MAX).unwrap().checked_add(1),
        Err(Error::Overflow)
    );
    assert_eq!(
        resampled_length(i64::MAX, SampleRate::new(1).unwrap(), rate()),
        Err(Error::Overflow)
    );
}
#[test]
fn coordinate_identity_is_checked_at_runtime_too() {
    assert_eq!(
        Interval::new(source(1).at(0).unwrap(), source(2).at(1).unwrap()),
        Err(Error::ClockMismatch)
    );
    let other = Clock::<Source>::new(1, SampleRate::new(96_000).unwrap()).unwrap();
    assert_eq!(
        Interval::new(source(1).at(0).unwrap(), other.at(1).unwrap()),
        Err(Error::ClockMismatch)
    );
}
#[test]
fn no_channel_specific_shift_can_enter_a_bundle() {
    let edit = support::media("edit", rate(), 100, Channels::Stereo);
    let center = support::media("center", rate(), 101, Channels::Mono);
    assert_eq!(
        ChannelBundle::new(source(1), edit, Some(center), None),
        Err(Error::Synchronization)
    );
}
#[test]
fn one_source_cannot_have_two_conflicting_delete_sets() {
    let left = clip("left", material(1, 300, false, vec![(100, 200)]), 0, 100);
    let right = clip("right", material(1, 300, false, vec![]), 200, 300);
    assert!(TimelineIr::new(program(), vec![left, right], vec![], vec![]).is_err());
}
#[test]
fn overlapping_seams_are_rejected() {
    let m = material(1, 100, false, vec![]);
    let items = vec![
        clip("a", m.clone(), 0, 10),
        clip("b", m.clone(), 10, 20),
        clip("c", m, 20, 30),
    ];
    let seams = vec![
        SeamRequest::new(
            0,
            TransitionRequest::Ramps {
                left_out: 3,
                right_in: 6,
                law: FadeLaw::Linear,
            },
        ),
        SeamRequest::new(
            1,
            TransitionRequest::Ramps {
                left_out: 6,
                right_in: 3,
                law: FadeLaw::Linear,
            },
        ),
    ];
    assert_eq!(
        TimelineIr::new(program(), items, seams, vec![]),
        Err(Error::Overlap)
    );
}

#[test]
fn processed_needs_measured_zero_lag_stereo_windows_in_all_thirds() {
    use otohane_plan::bundle::{LagWindow, SynchronizedProcessed};
    let original = support::media("raw", rate(), 1000, Channels::Stereo);
    let processed = support::media("processed", rate(), 1000, Channels::Stereo);
    let windows = [
        LagWindow::new(span(source(1), 0, 100), Some(0), Some(0)),
        LagWindow::new(span(source(1), 450, 550), Some(0), Some(0)),
        LagWindow::new(span(source(1), 900, 1000), Some(0), Some(0)),
    ];
    assert!(
        SynchronizedProcessed::new(source(1), original.clone(), processed.clone(), windows).is_ok()
    );
    for (left, right) in [(None, Some(0)), (Some(1), Some(1)), (Some(0), Some(1))] {
        let mut bad = windows;
        bad[1] = LagWindow::new(span(source(1), 450, 550), left, right);
        assert_eq!(
            SynchronizedProcessed::new(source(1), original.clone(), processed.clone(), bad),
            Err(Error::Synchronization)
        );
    }
    let clustered = [0, 100, 200]
        .map(|start| LagWindow::new(span(source(1), start, start + 100), Some(0), Some(0)));
    assert_eq!(
        SynchronizedProcessed::new(source(1), original, processed, clustered),
        Err(Error::Synchronization)
    );
}

#[test]
fn absent_clean_evidence_cannot_create_a_handle() {
    let base = material(1, 300, false, vec![]);
    let unclassified = support::material(base.bundle().clone());
    let ir = TimelineIr::new(
        program(),
        vec![
            clip("a", unclassified, 20, 100),
            clip("b", material(2, 300, false, vec![]), 100, 200),
        ],
        vec![crossfade(0, 0, 10)],
        vec![],
    );
    assert_eq!(ir.unwrap_err(), Error::DirtyHandle);
}

#[test]
fn se_uses_asset_rate_and_cannot_extend_program_implicitly() {
    use otohane_plan::{
        interval::AssetRange,
        se::{Pan, SeAsset, SePlacement, SePlacementId},
        time::Asset,
    };
    let r = SampleRate::new(44_100).unwrap();
    let clock = Clock::<Asset>::new(1, r).unwrap();
    let media = support::media("sfx", r, 44_100, Channels::Mono);
    let asset = SeAsset::new(clock, media).unwrap();
    let crop = AssetRange::from_values(clock, 0, 44_100).unwrap();
    let se = SePlacement::once(
        SePlacementId::new("cue-1").unwrap(),
        asset,
        crop,
        program().at(0).unwrap(),
        GainDb::unity(),
        Pan::center(),
    )
    .unwrap();
    assert_eq!(se.program().len(), 48_000);
    let short = vec![clip("voice", material(1, 100, false, vec![]), 0, 100)];
    assert_eq!(
        TimelineIr::new(program(), short, vec![], vec![se]).unwrap_err(),
        Error::OutOfBounds
    );
}

#[test]
fn explicit_end_anchor_uses_the_retained_left_side_after_reorder() {
    let m = material(1, 300, false, vec![(100, 200)]);
    let ir = TimelineIr::new(
        program(),
        vec![clip("late", m.clone(), 200, 300), clip("early", m, 0, 100)],
        vec![],
        vec![],
    )
    .unwrap();
    assert_eq!(
        ir.map_source_point(source(1).at(100).unwrap()).unwrap(),
        None
    );
    assert_eq!(
        ir.map_source_end(source(1).at(100).unwrap())
            .unwrap()
            .unwrap()
            .value(),
        200
    );
    assert_eq!(ir.map_source_end(source(1).at(200).unwrap()).unwrap(), None);
}

#[test]
fn a_media_id_cannot_be_aliased_to_another_source_clock_or_metadata() {
    let original = material(1, 100, false, vec![(40, 60)]);
    let alias_bundle =
        ChannelBundle::new(source(2), original.bundle().edit().clone(), None, None).unwrap();
    let alias = support::material(alias_bundle);
    for (start, end) in [(0, 10), (40, 60)] {
        let result = TimelineIr::new(
            program(),
            vec![
                clip("original", original.clone(), 0, 10),
                clip("alias", alias.clone(), start, end),
            ],
            vec![],
            vec![],
        );
        assert!(result.is_err());
    }
    let changed = MediaAsset::new(
        original.bundle().edit().id().clone(),
        rate(),
        200,
        Channels::Stereo,
    )
    .unwrap();
    let changed_bundle = ChannelBundle::new(source(2), changed, None, None).unwrap();
    let changed_material = support::material(changed_bundle);
    assert!(TimelineIr::new(
        program(),
        vec![
            clip("original", original, 0, 10),
            clip("changed", changed_material, 100, 200)
        ],
        vec![],
        vec![]
    )
    .is_err());
}

#[test]
fn repeat_period_overflow_is_rejected_before_rendering() {
    use otohane_plan::{
        interval::{AssetRange, ProgramRange},
        se::{Pan, SeAsset, SePlacement, SePlacementId},
        time::Asset,
    };
    let one_hz = SampleRate::new(1).unwrap();
    let asset_clock = Clock::<Asset>::new(1, one_hz).unwrap();
    let media = MediaAsset::new(
        MediaId::new("huge").unwrap(),
        one_hz,
        i64::MAX,
        Channels::Mono,
    )
    .unwrap();
    let asset = SeAsset::new(asset_clock, media).unwrap();
    let crop = AssetRange::from_values(asset_clock, 0, i64::MAX).unwrap();
    let output = ProgramRange::from_values(program(), 0, 10).unwrap();
    assert_eq!(
        SePlacement::repeat(
            SePlacementId::new("cue").unwrap(),
            asset,
            crop,
            output,
            GainDb::unity(),
            Pan::center()
        )
        .unwrap_err(),
        Error::Overflow
    );
}

#[test]
fn one_sample_fades_are_not_ambiguous_curves() {
    for request in [
        TransitionRequest::Crossfade {
            before: 0,
            after: 1,
            law: FadeLaw::EqualPower,
        },
        TransitionRequest::Ramps {
            left_out: 1,
            right_in: 0,
            law: FadeLaw::Linear,
        },
    ] {
        let items = vec![
            clip("left", material(1, 100, false, vec![]), 10, 30),
            clip("right", material(2, 100, false, vec![]), 40, 60),
        ];
        assert!(
            TimelineIr::new(program(), items, vec![SeamRequest::new(0, request)], vec![]).is_err()
        );
    }
}

#[test]
fn reused_media_id_across_voice_and_se_must_bind_to_the_same_asset() {
    use otohane_plan::{
        interval::AssetRange,
        se::{Pan, SeAsset, SePlacement, SePlacementId},
        time::Asset,
    };
    let rate = rate();
    let program = program();
    let voice = clip("voice", material(1, 100, false, vec![]), 0, 100);
    let asset_clock = Clock::<Asset>::new(40, rate).unwrap();
    let crop = AssetRange::from_values(asset_clock, 0, 20).unwrap();

    let different_media = support::media("edit-1", rate, 200, Channels::Mono);
    let different_asset = SeAsset::new(asset_clock, different_media).unwrap();
    let se = SePlacement::once(
        SePlacementId::new("se-1").unwrap(),
        different_asset,
        crop,
        program.at(0).unwrap(),
        GainDb::unity(),
        Pan::center(),
    )
    .unwrap();
    assert_eq!(
        TimelineIr::new(program, vec![voice.clone()], vec![], vec![se]).unwrap_err(),
        Error::Invalid("media id has conflicting metadata across voice and SE")
    );

    let identical_media = support::media("edit-1", rate, 100, Channels::Stereo);
    let identical_asset = SeAsset::new(asset_clock, identical_media).unwrap();
    let se = SePlacement::once(
        SePlacementId::new("se-2").unwrap(),
        identical_asset,
        crop,
        program.at(0).unwrap(),
        GainDb::unity(),
        Pan::center(),
    )
    .unwrap();
    assert!(TimelineIr::new(program, vec![voice], vec![], vec![se]).is_ok());
}

#[test]
fn accepted_intervals_are_nonempty() {
    let interval = span(source(1), 0, 1);
    assert_eq!(interval.len(), 1);
    assert!(!interval.is_empty());
    assert!(SourceRange::from_values(source(1), 1, 1).is_err());
    assert!(SourceRange::from_values(source(1), 2, 1).is_err());
}

#[test]
fn no_fade_cut_reaches_the_seam_consumer() {
    let m = material(1, 200, false, vec![]);
    let ir = TimelineIr::new(
        program(),
        vec![clip("left", m.clone(), 0, 50), clip("right", m, 100, 150)],
        vec![],
        vec![],
    )
    .unwrap();
    let observed: Vec<_> = ir
        .seams()
        .iter()
        .map(|s| (s.boundary_index, s.at.value(), s.kind, s.transition))
        .collect();
    assert_eq!(
        observed,
        vec![(0, 50, SeamKind::VoiceToVoice, SeamTransition::None)]
    );
    let samples: Vec<_> = (0..200).map(|n| [n; 3]).collect();
    let mut expected = samples[..50].to_vec();
    expected.extend_from_slice(&samples[100..150]);
    assert_eq!(render_dry(&ir, &BTreeMap::from([(1, samples)])), expected);
}

#[test]
fn explicit_silence_boundaries_keep_their_kind_with_and_without_ramps() {
    let m = material(1, 200, false, vec![]);
    let items = vec![
        clip("left", m.clone(), 0, 50),
        ItemRequest::Silence(SilentGap::new(10, GapPurpose::DeclaredPause, "pause").unwrap()),
        ItemRequest::Silence(SilentGap::new(20, GapPurpose::SeSpacing, "cue").unwrap()),
        clip("right", m, 100, 150),
    ];
    let plain = TimelineIr::new(program(), items.clone(), vec![], vec![]).unwrap();
    let boundaries: Vec<_> = plain
        .seams()
        .iter()
        .map(|s| (s.at.value(), s.kind, s.transition))
        .collect();
    assert_eq!(
        boundaries,
        vec![
            (50, SeamKind::VoiceToSilence, SeamTransition::None),
            (60, SeamKind::SilenceToSilence, SeamTransition::None),
            (80, SeamKind::SilenceToVoice, SeamTransition::None),
        ]
    );
    let ramps = TimelineIr::new(
        program(),
        items,
        vec![
            SeamRequest::new(
                0,
                TransitionRequest::Ramps {
                    left_out: 2,
                    right_in: 0,
                    law: FadeLaw::Linear,
                },
            ),
            SeamRequest::new(
                2,
                TransitionRequest::Ramps {
                    left_out: 0,
                    right_in: 2,
                    law: FadeLaw::Linear,
                },
            ),
        ],
        vec![],
    )
    .unwrap();
    assert_eq!(ramps.items(), plain.items());
    assert_eq!(ramps.seams()[0].kind, SeamKind::VoiceToSilence);
    assert_eq!(ramps.seams()[1], plain.seams()[1]);
    assert_eq!(ramps.seams()[2].kind, SeamKind::SilenceToVoice);
    assert!(matches!(
        ramps.seams()[0].transition,
        SeamTransition::Ramps {
            left: Some(_),
            right: None
        }
    ));
    assert!(matches!(
        ramps.seams()[2].transition,
        SeamTransition::Ramps {
            left: None,
            right: Some(_)
        }
    ));
}

#[test]
fn contiguous_same_gain_source_rejects_equal_power_instead_of_rewriting_it() {
    let m = material(1, 1000, false, vec![]);
    let items = vec![clip("left", m.clone(), 0, 50), clip("right", m, 50, 100)];
    let request = |law| {
        vec![SeamRequest::new(
            0,
            TransitionRequest::Crossfade {
                before: 5,
                after: 0,
                law,
            },
        )]
    };
    assert_eq!(
        TimelineIr::new(
            program(),
            items.clone(),
            request(FadeLaw::EqualPower),
            vec![]
        ),
        Err(Error::Invalid(
            "equal-power crossfade of contiguous same-gain source"
        ))
    );
    let linear =
        TimelineIr::new(program(), items.clone(), request(FadeLaw::Linear), vec![]).unwrap();
    let SeamTransition::Crossfade(fade) = linear.seams()[0].transition else {
        panic!("linear fade was rewritten")
    };
    assert_eq!(fade.law, FadeLaw::Linear);
    assert_eq!(fade.left_read, span(source(1), 45, 50));
    assert_eq!(fade.left_read, fade.right_read);
    let plain = TimelineIr::new(program(), items, vec![], vec![]).unwrap();
    assert_eq!(linear.items(), plain.items());
    assert_eq!(linear.length(), plain.length());
}
