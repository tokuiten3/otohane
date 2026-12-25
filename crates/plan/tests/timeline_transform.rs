#![cfg(test)]

mod support;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, SourceMaterial},
    interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange},
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    time::{Asset, Clock, Program, SampleRate, Source},
    timeline::{
        ClipRequest, FadeLaw, GapPurpose, ItemRequest, SeamRequest, SeamTransition,
        SilenceInsertion, SilentGap, TimelineIr, TransitionRequest,
    },
    Error,
};
use std::sync::Arc;
fn rate() -> SampleRate {
    SampleRate::new(48_000).unwrap()
}
fn program() -> Clock<Program> {
    Clock::new(1, rate()).unwrap()
}
fn voice(transition: Option<TransitionRequest>) -> TimelineIr {
    let clock = Clock::<Source>::new(1, rate()).unwrap();
    let edit = support::media("edit", rate(), 100, Channels::Stereo);
    let center = support::media("center", rate(), 100, Channels::Mono);
    let bundle = ChannelBundle::new(clock, edit, Some(center), None).unwrap();
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle,
            DisjointSpans::empty(clock),
            DisjointSpans::empty(clock),
            DisjointSpans::new(
                clock,
                vec![SourceRange::from_values(clock, 0, 100).unwrap()],
            )
            .unwrap(),
        )
        .unwrap(),
    );
    let items = [("left", 0, 40), ("right", 60, 100)]
        .into_iter()
        .map(|(id, start, end)| {
            ItemRequest::Voice(
                ClipRequest::new(
                    id,
                    material.clone(),
                    SourceRange::from_values(clock, start, end).unwrap(),
                    GainDb::unity(),
                )
                .unwrap(),
            )
        })
        .collect();
    let seams = transition
        .into_iter()
        .map(|request| SeamRequest::new(0, request))
        .collect();
    TimelineIr::new(program(), items, seams, vec![]).unwrap()
}
fn insertion(at: i64, length: i64) -> SilenceInsertion {
    SilenceInsertion {
        at: program().at(at).unwrap(),
        gap: SilentGap::new(length, GapPurpose::SeSpacing, "cue").unwrap(),
    }
}
fn placement(id: &str, start: i64, end: Option<i64>) -> SePlacement {
    let clock = Clock::<Asset>::new(1, rate()).unwrap();
    let asset = SeAsset::new(clock, support::media("effect", rate(), 8, Channels::Mono)).unwrap();
    let crop = AssetRange::from_values(clock, 0, 8).unwrap();
    if let Some(end) = end {
        SePlacement::repeat(
            SePlacementId::new(id).unwrap(),
            asset,
            crop,
            ProgramRange::from_values(program(), start, end).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap()
    } else {
        SePlacement::once(
            SePlacementId::new(id).unwrap(),
            asset,
            crop,
            program().at(start).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap()
    }
}
#[test]
fn boundary_silence_preserves_voice_adoption_ids_and_channel_geometry() {
    let original = voice(None);
    let moved = original
        .with_inserted_silence(vec![insertion(40, 10)])
        .unwrap();
    assert_eq!(original.length(), 80);
    assert_eq!(moved.length(), 90);
    let clips: Vec<_> = moved.items().iter().filter_map(|i| i.voice()).collect();
    for (old, new) in original
        .items()
        .iter()
        .filter_map(|i| i.voice())
        .zip(clips.iter())
    {
        assert_eq!(old.id(), new.id());
        assert_eq!(old.source(), new.source());
        assert_eq!(old.material(), new.material());
        assert_eq!(old.gain(), new.gain());
    }
    assert_eq!(clips[0].program().end().value(), 40);
    assert_eq!(clips[1].program().start().value(), 50);
    assert_eq!(
        moved
            .seams()
            .iter()
            .map(|s| s.at.value())
            .collect::<Vec<_>>(),
        [40, 50]
    );
    assert!(moved
        .seams()
        .iter()
        .all(|s| s.transition == SeamTransition::None));
    let extended = moved.with_inserted_silence(vec![insertion(50, 5)]).unwrap();
    assert_eq!(extended.length(), 95);
    assert_eq!(
        extended
            .items()
            .last()
            .unwrap()
            .voice()
            .unwrap()
            .program()
            .start()
            .value(),
        55
    );
}
#[test]
fn voice_or_silence_interiors_duplicate_points_and_wrong_clocks_are_rejected() {
    let ir = voice(None);
    assert!(ir.with_inserted_silence(vec![insertion(20, 10)]).is_err());
    let extended = ir.with_inserted_silence(vec![insertion(40, 10)]).unwrap();
    assert!(extended
        .with_inserted_silence(vec![insertion(45, 10)])
        .is_err());
    assert_eq!(
        ir.with_inserted_silence(vec![insertion(40, 10), insertion(40, 5)]),
        Err(Error::DuplicateId)
    );
    let mut wrong = insertion(40, 10);
    wrong.at = Clock::<Program>::new(2, rate()).unwrap().at(40).unwrap();
    assert_eq!(
        ir.with_inserted_silence(vec![wrong]),
        Err(Error::ClockMismatch)
    );
    assert_eq!(
        ir.with_inserted_silence(vec![insertion(0, i64::MAX)]),
        Err(Error::Overflow)
    );
}
#[test]
fn existing_fades_move_as_a_whole_but_are_never_changed_to_allow_a_gap() {
    let ir = voice(Some(TransitionRequest::Ramps {
        left_out: 2,
        right_in: 2,
        law: FadeLaw::Linear,
    }));
    assert!(ir.with_inserted_silence(vec![insertion(40, 10)]).is_err());
    let moved = ir.with_inserted_silence(vec![insertion(0, 5)]).unwrap();
    let seam = moved.seams().last().unwrap();
    assert_eq!(seam.at.value(), 45);
    let SeamTransition::Ramps {
        left: Some(left),
        right: Some(right),
    } = seam.transition
    else {
        panic!("fade changed")
    };
    assert_eq!(
        (left.range.start().value(), left.range.end().value()),
        (43, 45)
    );
    assert_eq!(
        (right.range.start().value(), right.range.end().value()),
        (45, 47)
    );
    assert_eq!(moved.with_added_se(vec![]).unwrap(), moved);
    let crossfade = voice(Some(TransitionRequest::Crossfade {
        before: 2,
        after: 2,
        law: FadeLaw::EqualPower,
    }));
    let moved = crossfade
        .with_inserted_silence(vec![insertion(0, 5)])
        .unwrap();
    let SeamTransition::Crossfade(old) = crossfade.seams()[0].transition else {
        panic!("missing crossfade")
    };
    let source = crossfade.items()[0].voice().unwrap().source().clock();
    let left_body = crossfade
        .map_source_point(source.at(39).unwrap())
        .unwrap()
        .unwrap();
    let right_body = crossfade
        .map_source_point(source.at(60).unwrap())
        .unwrap()
        .unwrap();
    assert!(old.program.contains_point(left_body).unwrap());
    assert!(old.program.contains_point(right_body).unwrap());
    assert_eq!((left_body.value(), right_body.value()), (39, 40));
    assert!(crossfade
        .map_source_point(source.at(40).unwrap())
        .unwrap()
        .is_none());
    let SeamTransition::Crossfade(new) = moved.seams().last().unwrap().transition else {
        panic!("crossfade changed")
    };
    assert_eq!(new.left_read, old.left_read);
    assert_eq!(new.right_read, old.right_read);
    assert_eq!(new.law, old.law);
    assert_eq!(new.program.start().value(), old.program.start().value() + 5);
}
#[test]
fn existing_se_is_shifted_without_stretching_and_overlap_insertion_is_rejected() {
    let original = voice(None)
        .with_added_se(vec![
            placement("one", 5, None),
            placement("loop", 40, Some(80)),
        ])
        .unwrap();
    let moved = original
        .with_inserted_silence(vec![insertion(40, 10)])
        .unwrap();
    assert_eq!(moved.se()[0], original.se()[0]);
    assert_eq!(
        (
            moved.se()[1].program().start().value(),
            moved.se()[1].program().end().value()
        ),
        (50, 90)
    );
    assert_eq!(moved.se()[1].source(), original.se()[1].source());
    assert_eq!(moved.se()[1].period_frames(), 8);
    let crossing = voice(None)
        .with_added_se(vec![placement("crossing", 37, None)])
        .unwrap();
    assert!(crossing
        .with_inserted_silence(vec![insertion(40, 10)])
        .is_err());
}
#[test]
fn added_se_uses_the_existing_identity_geometry_and_duplicate_validation() {
    let original = voice(None);
    let added = original
        .with_added_se(vec![placement("one", 5, None)])
        .unwrap();
    assert_eq!(added.items(), original.items());
    assert_eq!(added.seams(), original.seams());
    assert_eq!(
        added.with_added_se(vec![placement("one", 20, None)]),
        Err(Error::DuplicateId)
    );
    assert_eq!(
        original.with_added_se(vec![placement("outside", 75, None)]),
        Err(Error::OutOfBounds)
    );
}
