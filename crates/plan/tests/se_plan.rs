#![cfg(test)]

#[path = "support/gain.rs"]
mod gain;
use otohane_plan::*;
use proptest::prelude::*;
use std::collections::BTreeMap;
#[path = "support/method.rs"]
mod method;
mod support;
use bundle::{ChannelBundle, Channels};
use interval::{AssetRange, ProgramRange};
use se::{GainDb, Pan, Playback, SeAsset, SePlacement, SePlacementId};
use se_plan::{Anchor, Cue, Duration, Layer, NextVoice, OverlapBasis, Spacing, VocabularyEntry};
use time::{Asset, Clock, Program, SampleRate, Source};
use timeline::TimelineIr;

#[test]
fn voice_to_se_to_ir_consumer() {
    let gain_minus_four = gain_from_peak(3.0);
    let gain_zero = gain_from_peak(-1.0);
    let rate = SampleRate::new(100).unwrap();
    let source = Clock::<Source>::new(1, rate).unwrap();
    let program = Clock::<Program>::new(2, rate).unwrap();
    let asset_clock = Clock::<Asset>::new(3, SampleRate::new(50).unwrap()).unwrap();
    let media = |id, rate, n| support::media(id, rate, n, Channels::Mono);
    let bundle = ChannelBundle::new(source, media("voice", rate, 200), None, None).unwrap();
    let ir = support::voice_timeline(bundle, program, &[("voice1", 0, 80), ("voice2", 80, 200)]);
    let asset = SeAsset::new(asset_clock, media("effect", asset_clock.rate(), 50)).unwrap();
    let layer = |id, offset, gain| Layer {
        id: SePlacementId::new(id).unwrap(),
        asset: asset.clone(),
        source: AssetRange::from_values(asset_clock, 0, 25).unwrap(),
        semantic_offset: 5,
        layer_offset: offset,
        gain: GainDb::new(gain).unwrap(),
        pan: Pan::new(0.5).unwrap(),
        content_hash: None,
        vocabulary: vec![],
    };
    let track_id = gain_zero.tracks.as_slice()[0].track_id.clone();
    let cues = vec![
        Cue {
            physical: Default::default(),
            id: "single".into(),
            track_id: track_id.clone(),
            anchor: Anchor::End(source.at(50).unwrap()),
            duration: Duration::Once,
            layers: vec![layer("s1", 0, -2.0), layer("s2", 10, -1.0)],
            word_gain: GainDb::new(-3.0).unwrap(),
            spacing: Some(Spacing {
                next_voice: NextVoice::Start(source.at(80).unwrap()),
                minimum_gap: 5,
                insertion_at: Some(program.at(80).unwrap()),
            }),
            spans_performed_sound: false,
            continuous_fades: [None; 2],
        },
        Cue {
            physical: Default::default(),
            id: "loop".into(),
            track_id: track_id.clone(),
            anchor: Anchor::Point(source.at(40).unwrap()),
            duration: Duration::Until {
                stop: Anchor::End(source.at(80).unwrap()),
                post_roll: 0,
            },
            layers: vec![layer("loop1", 0, 0.0)],
            word_gain: GainDb::unity(),
            spacing: None,
            spans_performed_sound: false,
            continuous_fades: [None; 2],
        },
    ];
    let result = plan(&ir, &cues, &gain_minus_four).unwrap();
    let final_ir = &result.ir;
    let placements = final_ir.se();
    assert_eq!(ir.length(), 200);
    assert_eq!(final_ir.length(), 225);
    assert_eq!(
        final_ir
            .map_source_point(source.at(80).unwrap())
            .unwrap()
            .unwrap()
            .value(),
        105
    );
    assert_eq!(placements[0].program().start().value(), 40);
    assert_eq!(placements[0].program().end().value(), 90);
    assert_eq!(placements[1].program().end().value(), 100);
    assert_eq!(placements[0].gain().db(), -9.0);
    assert_eq!(placements[0].fade_in_frames(), 0);
    assert_eq!(placements[1].fade_out_frames(), 0);
    assert_eq!(placements[1].gain().db(), -8.0);
    assert_eq!(placements[0].pan().value(), 0.5);
    assert_eq!(placements[2].playback(), Playback::Repeat);
    assert_eq!(placements[2].period_frames(), 50);
    assert_eq!(placements[2].fade_in_frames(), 6);
    assert_eq!(placements[2].fade_out_frames(), 6);
    assert_eq!(placements[2].program().end().value(), 80);
    assert_eq!(result.overlaps.len(), 1);
    assert!(result.reviews.is_empty());
    let mut missing_boundary = cues.clone();
    missing_boundary[0].spacing.as_mut().unwrap().insertion_at = Some(program.at(79).unwrap());
    let review = plan(&ir, &missing_boundary, &gain_zero).unwrap();
    assert_eq!(review.reviews.len(), 1);
    assert_eq!(review.ir.length(), 200);
    let existing = |id, at| {
        SePlacement::once(
            SePlacementId::new(id).unwrap(),
            asset.clone(),
            AssetRange::from_values(asset_clock, 0, 25).unwrap(),
            program.at(at).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap()
    };
    let bound_ir = ir
        .with_added_se(vec![existing("before", 30), existing("after", 80)])
        .unwrap();
    let bound_result = plan(&bound_ir, &cues, &gain_zero).unwrap();
    assert_eq!(bound_result.ir.se()[0].program().start().value(), 30);
    assert_eq!(bound_result.ir.se()[0].program().end().value(), 80);
    assert_eq!(bound_result.ir.se()[1].program().start().value(), 105);

    let other_clock = Clock::<Asset>::new(4, asset_clock.rate()).unwrap();
    let other_asset = SeAsset::new(other_clock, media("other", other_clock.rate(), 50)).unwrap();
    let hash1 = snapshot::ContentHash::parse_hex(&"01".repeat(32)).unwrap();
    let hash2 = snapshot::ContentHash::parse_hex(&"02".repeat(32)).unwrap();
    let mut different = cues.clone();
    different[0].layers.truncate(1);
    different[0].layers[0].content_hash = Some(hash1);
    different[1].layers[0].asset = other_asset;
    different[1].layers[0].source = AssetRange::from_values(other_clock, 0, 25).unwrap();
    different[1].layers[0].content_hash = Some(hash1);
    assert_eq!(
        plan(&ir, &different, &gain_zero).unwrap().overlaps[0].basis,
        OverlapBasis::SameAsset
    );
    different[1].layers[0].content_hash = Some(hash2);
    assert!(plan(&ir, &different, &gain_zero)
        .unwrap()
        .overlaps
        .is_empty());
    for (index, hash) in [(0, hash1), (1, hash2)] {
        let layer = &mut different[index].layers[0];
        layer.vocabulary.push(VocabularyEntry {
            asset_id: layer.asset.media().id().clone(),
            content_hash: hash,
            range: layer.source,
            thing: "water".into(),
            action: format!("action-{index}"),
        });
    }
    assert!(matches!(
        plan(&ir, &different, &gain_zero).unwrap().overlaps[0].basis,
        OverlapBasis::SameThing { .. }
    ));
    different[1].layers[0].vocabulary[0].range =
        AssetRange::from_values(other_clock, 1, 25).unwrap();
    assert!(plan(&ir, &different, &gain_zero)
        .unwrap()
        .overlaps
        .is_empty());
    let mut touching = cues.clone();
    touching[0].spacing = None;
    touching[0].anchor = Anchor::Point(source.at(130).unwrap());
    assert!(plan(&ir, &touching, &gain_zero)
        .unwrap()
        .overlaps
        .is_empty());
    let mut invalid = cues.clone();
    invalid[0].anchor = Anchor::Point(source.at(200).unwrap());
    assert!(plan(&ir, &invalid, &gain_zero).is_err());
    let mut gain_cue = cues[0].clone();
    gain_cue.layers.truncate(1);
    gain_cue.layers[0].gain = GainDb::unity();
    gain_cue.spacing = None;
    for (word, net) in [(31.0, 31.0), (-31.0, -31.0)] {
        gain_cue.word_gain = GainDb::new(word).unwrap();
        let result = plan(&ir, &[gain_cue.clone()], &gain_zero).unwrap();
        assert_eq!(result.ir.se()[0].gain().db(), net);
    }
    gain_cue.word_gain = GainDb::new(103.0).unwrap();
    let result = plan(&ir, &[gain_cue.clone()], &gain_zero).unwrap();
    assert_eq!(result.ir.se()[0].gain().db(), 103.0);
    gain_cue.word_gain = GainDb::new(31.0).unwrap();
    let existing_gain = |gain| {
        SePlacement::once(
            SePlacementId::new("existing-gain").unwrap(),
            asset.clone(),
            AssetRange::from_values(asset_clock, 0, 25).unwrap(),
            program.at(0).unwrap(),
            GainDb::new(gain).unwrap(),
            Pan::center(),
        )
    };
    let incompatible = ir
        .with_added_se(vec![existing_gain(-31.0).unwrap()])
        .unwrap();
    let result = plan(&incompatible, &[gain_cue.clone()], &gain_zero).unwrap();
    assert_eq!(
        result
            .ir
            .se()
            .iter()
            .map(|p| p.gain().db())
            .collect::<Vec<_>>(),
        vec![-31.0, 31.0]
    );
    let compatible = ir
        .with_added_se(vec![existing_gain(-29.0).unwrap()])
        .unwrap();
    let result = plan(&compatible, &[gain_cue.clone()], &gain_zero).unwrap();
    assert_eq!(
        result
            .ir
            .se()
            .iter()
            .map(|p| p.gain().db())
            .collect::<Vec<_>>(),
        vec![-29.0, 31.0]
    );
    let off_grid = Error::Invalid("SE placement gain is outside the 0.1 dB grid");
    assert_eq!(existing_gain(-2.34).unwrap_err(), off_grid);
    assert_eq!(
        SePlacement::repeat(
            SePlacementId::new("loop").unwrap(),
            asset.clone(),
            AssetRange::from_values(asset_clock, 0, 25).unwrap(),
            ProgramRange::from_values(program, 0, 30).unwrap(),
            GainDb::new(30.05).unwrap(),
            Pan::center()
        )
        .unwrap_err(),
        off_grid
    );
    gain_cue.word_gain = GainDb::new(-0.15).unwrap();
    let gain_tenth = gain_from_peak(-1.05);
    assert_eq!(gain_tenth.common_gain.db(), 0.1);
    let result = plan(&ir, &[gain_cue], &gain_tenth).unwrap();
    assert_eq!(result.ir.se()[0].gain().db(), -0.1);
}

fn se_range(result: &se_plan::SePlan, index: usize) -> (i64, i64) {
    let range = result.ir.se()[index].program();
    (range.start().value(), range.end().value())
}
fn renamed(cue: &Cue, id: &str, layer: &str) -> Cue {
    let mut copy = cue.clone();
    copy.id = id.into();
    copy.layers[0].id = SePlacementId::new(layer).unwrap();
    copy
}
struct SpacingFixture {
    ir: TimelineIr,
    source: Clock<Source>,
    cue: Cue,
    gain: gain_plan::GainPlan,
}

impl SpacingFixture {
    fn plan(&self) -> se_plan::SePlan {
        plan(&self.ir, std::slice::from_ref(&self.cue), &self.gain).unwrap()
    }
    fn mapped_point(&self, result: &se_plan::SePlan, frame: i64) -> i64 {
        result
            .ir
            .map_source_point(self.source.at(frame).unwrap())
            .unwrap()
            .unwrap()
            .value()
    }
    fn mapped_end(&self, result: &se_plan::SePlan, frame: i64) -> i64 {
        result
            .ir
            .map_source_end(self.source.at(frame).unwrap())
            .unwrap()
            .unwrap()
            .value()
    }
    fn timing(&self, previous: i64, following: Option<i64>, lead: i64) -> se_plan::CueTiming {
        let at = |n| self.ir.clock().at(n).unwrap();
        se_plan::CueTiming {
            previous_voice_end: Some(at(previous)),
            following_voice_start: following.map(at),
            minimum_after_voice: lead,
            tail_after_se: 0,
        }
    }

    fn plan_with_timing(&self, timing: &BTreeMap<String, se_plan::CueTiming>) -> se_plan::SePlan {
        se_plan::plan_with_checked_spacing(
            &self.ir,
            &self.cue.track_id,
            std::slice::from_ref(&self.cue),
            &BTreeMap::new(),
            &self.gain,
            timing,
            |_| Ok(true),
        )
        .unwrap()
    }

    fn new() -> Self {
        Self::with_geometry(100, 100, 10, false)
    }

    fn with_geometry(rate: u32, asset_rate: u32, asset_frames: i64, reverse_voice: bool) -> Self {
        let rate = SampleRate::new(rate).unwrap();
        let source = Clock::<Source>::new(1, rate).unwrap();
        let program = Clock::<Program>::new(2, rate).unwrap();
        let asset_clock = Clock::<Asset>::new(3, SampleRate::new(asset_rate).unwrap()).unwrap();
        let media = |id, rate, frames| support::media(id, rate, frames, Channels::Mono);
        let bundle = ChannelBundle::new(source, media("voice", rate, 200), None, None).unwrap();
        let mut clips = [("a", 0, 80), ("b", 80, 200)];
        if reverse_voice {
            clips.reverse();
        }
        let ir = support::voice_timeline(bundle, program, &clips);
        let first = ir.items()[0].voice().unwrap();
        let second = ir.items()[1].voice().unwrap();
        let gain = gain_from_peak(-1.0);
        let cue = Cue {
            physical: Default::default(),
            id: "single".into(),
            track_id: gain.tracks.as_slice()[0].track_id.clone(),
            anchor: Anchor::End(first.source().end()),
            duration: Duration::Once,
            layers: vec![Layer {
                id: SePlacementId::new("once").unwrap(),
                asset: SeAsset::new(
                    asset_clock,
                    media("effect", asset_clock.rate(), asset_frames),
                )
                .unwrap(),
                source: AssetRange::from_values(asset_clock, 0, asset_frames).unwrap(),
                semantic_offset: 0,
                layer_offset: 0,
                gain: GainDb::unity(),
                pan: Pan::center(),
                content_hash: None,
                vocabulary: vec![],
            }],
            word_gain: GainDb::unity(),
            spans_performed_sound: false,
            continuous_fades: [None; 2],
            spacing: Some(Spacing {
                next_voice: NextVoice::Start(second.source().start()),
                minimum_gap: 5,
                insertion_at: Some(first.program().end()),
            }),
        };
        Self {
            ir,
            source,
            cue,
            gain,
        }
    }
}

#[test]
fn rejects_a_foreign_insertion_clock_even_when_spacing_is_already_sufficient() {
    let mut f = SpacingFixture::new();
    f.cue.anchor = Anchor::Point(f.source.at(20).unwrap());
    let spacing = f.cue.spacing.as_mut().unwrap();
    let point = spacing.insertion_at.unwrap().value();
    let foreign = Clock::new(f.ir.clock().id() + 1, f.ir.clock().rate()).unwrap();
    spacing.insertion_at = Some(foreign.at(point).unwrap());
    assert!(matches!(
        plan(&f.ir, &[f.cue], &f.gain),
        Err(Error::ClockMismatch)
    ));
}

#[test]
fn end_anchor_can_precede_voice_at_the_same_boundary() {
    let f = SpacingFixture::new();
    let result = f.plan();
    assert_eq!(result.ir.se()[0].program().end().value(), 90);
    assert_eq!(f.mapped_point(&result, 80), 95);
    assert!(result.reviews.is_empty());
}

#[test]
fn explicit_voice_lead_preserves_the_anchor_and_tail_never_extends_playback() {
    use se_plan::CueTiming;

    let mut f = SpacingFixture::new();
    f.cue.spacing = None;
    f.cue.anchor = Anchor::Point(f.source.at(80).unwrap());
    let clock = f.ir.clock();
    let evaluate = |cue: &Cue, timing| {
        se_plan::plan_with_checked_spacing(
            &f.ir,
            &cue.track_id,
            std::slice::from_ref(cue),
            &BTreeMap::new(),
            &f.gain,
            &timing,
            |_| Ok(true),
        )
        .unwrap()
    };
    let no_timing = evaluate(&f.cue, BTreeMap::new());
    assert_eq!(f.plan().ir, no_timing.ir);

    let timing = |previous, following, minimum_after_voice, tail_after_se| {
        BTreeMap::from([(
            f.cue.id.clone(),
            CueTiming {
                previous_voice_end: previous,
                following_voice_start: following,
                minimum_after_voice,
                tail_after_se,
            },
        )])
    };
    let lead = evaluate(
        &f.cue,
        timing(
            Some(clock.at(80).unwrap()),
            Some(clock.at(150).unwrap()),
            20,
            0,
        ),
    );
    assert_eq!(f.mapped_end(&lead, 80), 80);
    assert_eq!(f.mapped_point(&lead, 80), 100);
    assert_eq!(lead.ir.se()[0].program().start().value(), 100);
    assert!(lead.reviews.is_empty());

    let order = evaluate(
        &f.cue,
        timing(
            Some(clock.at(65).unwrap()),
            Some(clock.at(75).unwrap()),
            20,
            0,
        ),
    );
    assert_eq!(order.ir, no_timing.ir);
    assert!(order.reviews[0]
        .reason
        .contains("following dialogue is before"));

    let mut ending = f.cue.clone();
    ending.anchor = Anchor::Point(f.source.at(195).unwrap());
    let tail = evaluate(&ending, timing(None, None, 0, 20));
    assert_eq!(tail.ir.se()[0].program().end().value(), 205);
    assert_eq!(tail.ir.length(), 225);
    ending.duration = Duration::Until {
        stop: Anchor::End(f.source.at(200).unwrap()),
        post_roll: 0,
    };
    let tail = evaluate(&ending, timing(None, None, 0, 20));
    assert_eq!(tail.ir.se()[0].program().end().value(), 200);
    assert_eq!(tail.ir.length(), 220);
}

#[test]
fn point_stop_moving_with_next_voice_leaves_a_spacing_review() {
    let mut f = SpacingFixture::new();
    f.cue.anchor = Anchor::Point(f.source.at(20).unwrap());
    f.cue.duration = Duration::Until {
        stop: Anchor::Point(f.source.at(80).unwrap()),
        post_roll: 0,
    };
    let result = f.plan();
    assert_eq!(result.ir.length(), 200);
    assert_eq!(result.ir.se()[0].program().end().value(), 80);
    assert_eq!(f.mapped_point(&result, 80), 80);
    assert_eq!(
        result.reviews,
        vec![se_plan::SpacingReview {
            cue_id: "single".into(),
            reason:
                "SE and the next voice move together, so insertion cannot provide the required gap",
        }]
    );
}

#[test]
fn spacing_cannot_extend_a_continuous_placement() {
    let f = SpacingFixture::new();
    for (start, stop, end) in [
        (20, Anchor::End(f.source.at(120).unwrap()), 120),
        (40, Anchor::Point(f.source.at(80).unwrap()), 80),
    ] {
        let mut continuous = renamed(&f.cue, "loop", "repeat");
        continuous.anchor = Anchor::Point(f.source.at(start).unwrap());
        continuous.duration = Duration::Until { stop, post_roll: 0 };
        continuous.spacing = None;
        let result = plan(&f.ir, &[f.cue.clone(), continuous], &f.gain).unwrap();
        assert_eq!(result.ir.length(), 200);
        assert_eq!(se_range(&result, 1), (start, end));
        assert_eq!(
            result.reviews,
            [se_plan::SpacingReview {
                cue_id: "single".into(),
                reason: "boundary lies inside or would extend a continuous SE"
            }]
        );
    }
}

#[test]
fn next_voice_start_requires_the_start_boundary_but_point_accepts_retained_audio() {
    let mut f = SpacingFixture::new();
    let point = f.source.at(100).unwrap();
    f.cue.spacing.as_mut().unwrap().next_voice = NextVoice::Start(point);
    assert!(matches!(
        plan(&f.ir, &[f.cue.clone()], &f.gain),
        Err(Error::Invalid(
            "next voice start is not a retained clip boundary"
        ))
    ));
    f.cue.spacing.as_mut().unwrap().next_voice = NextVoice::Point(point);
    assert!(f.plan().reviews.is_empty());
}

#[test]
fn shared_boundary_parks_the_one_shot_inside_the_inserted_gap() {
    for (previous, start, end, next) in [(80, 100, 110, 115), (65, 85, 95, 100)] {
        let mut f = SpacingFixture::new();
        let at = f.source.at(80).unwrap();
        for anchor in [Anchor::Point(at), Anchor::End(at)] {
            f.cue.anchor = anchor;
            let result = f.plan_with_timing(&BTreeMap::from([(
                f.cue.id.clone(),
                f.timing(previous, Some(80), 20),
            )]));
            assert_eq!(result.ir.items()[0].program().end().value(), 80);
            assert_eq!(se_range(&result, 0), (start, end));
            assert_eq!(f.mapped_end(&result, 80), 80);
            assert_eq!(f.mapped_point(&result, 80), next);
            assert!(result.reviews.is_empty());
        }
    }
}

#[test]
fn one_shots_sharing_a_boundary_line_up_in_script_order() {
    let f = SpacingFixture::new();
    let second = renamed(&f.cue, "second", "second-layer");
    let result = plan(&f.ir, &[f.cue.clone(), second], &f.gain).unwrap();
    assert_eq!(se_range(&result, 0), (80, 90));
    assert_eq!(se_range(&result, 1), (90, 100));
    assert_eq!(f.mapped_point(&result, 80), 105);
    assert!(result.reviews.is_empty());
}

#[test]
fn earlier_insertions_do_not_inflate_a_later_group() {
    let f = SpacingFixture::new();
    let bundle = f.ir.items()[0].voice().unwrap().material().bundle();
    let ir = support::voice_timeline(
        bundle.clone(),
        f.ir.clock(),
        &[("a", 0, 80), ("b", 80, 150), ("c", 150, 200)],
    );
    let mut first = f.cue.clone();
    first.anchor = Anchor::End(f.source.at(80).unwrap());
    let mut second = renamed(&f.cue, "second", "second-layer");
    second.anchor = Anchor::End(f.source.at(150).unwrap());
    second.spacing.as_mut().unwrap().next_voice = NextVoice::Point(f.source.at(150).unwrap());
    second.spacing.as_mut().unwrap().insertion_at = Some(f.ir.clock().at(150).unwrap());
    let third = renamed(&second, "third", "third-layer");
    let result = plan(&ir, &[first, second, third], &f.gain).unwrap();
    let se: Vec<_> = result
        .ir
        .se()
        .iter()
        .map(|p| (p.program().start().value(), p.program().end().value()))
        .collect();
    assert_eq!(se, vec![(80, 90), (165, 175), (175, 185)]);
    assert_eq!(f.mapped_point(&result, 150), 190);
    assert!(result.reviews.is_empty());
}

#[test]
fn later_group_cue_with_larger_lead_and_semantic_offset() {
    let f = SpacingFixture::new();
    let mut second = renamed(&f.cue, "second", "second-layer");
    second.layers[0].semantic_offset = 5;
    let timing = BTreeMap::from([
        (f.cue.id.clone(), f.timing(80, Some(80), 10)),
        (second.id.clone(), f.timing(80, Some(80), 30)),
    ]);
    let track = f.cue.track_id.clone();
    let result = se_plan::plan_with_checked_spacing(
        &f.ir,
        &track,
        &[f.cue.clone(), second],
        &BTreeMap::new(),
        &f.gain,
        &timing,
        |_| Ok(true),
    )
    .unwrap();
    assert_eq!(se_range(&result, 0), (90, 100));
    assert_eq!(se_range(&result, 1), (110, 120));
    assert_eq!(f.mapped_point(&result, 80), 125);
    assert!(result.reviews.is_empty());
}

#[test]
fn lead_covers_the_earliest_layer_and_orders_against_playback_end() {
    let mut f = SpacingFixture::new();
    f.cue.anchor = Anchor::End(f.source.at(80).unwrap());
    f.cue.layers[0].semantic_offset = 5;
    f.cue.spacing.as_mut().unwrap().next_voice = NextVoice::Point(f.source.at(80).unwrap());
    let timing = BTreeMap::from([(f.cue.id.clone(), f.timing(80, Some(80), 20))]);
    let result = f.plan_with_timing(&timing);
    assert_eq!(
        result
            .ir
            .items()
            .iter()
            .filter(|item| item.voice().is_none())
            .map(|item| item.program().len())
            .sum::<i64>(),
        35
    );
    assert_eq!(se_range(&result, 0), (100, 110));
    assert_eq!(f.mapped_point(&result, 80), 115);
    assert!(result.reviews.is_empty());
}

#[test]
fn leading_boundary_at_frame_zero_parks_the_first_one_shot() {
    let mut f = SpacingFixture::new();
    f.cue.anchor = Anchor::Point(f.source.at(0).unwrap());
    f.cue.spacing.as_mut().unwrap().next_voice = NextVoice::Point(f.source.at(0).unwrap());
    f.cue.spacing.as_mut().unwrap().insertion_at = Some(f.ir.clock().at(0).unwrap());
    let timing = BTreeMap::from([(f.cue.id.clone(), f.timing(0, Some(0), 20))]);
    let result = f.plan_with_timing(&timing);
    assert_eq!(se_range(&result, 0), (20, 30));
    assert_eq!(f.mapped_point(&result, 0), 35);
    assert!(result.reviews.is_empty());
}

#[test]
fn terminal_end_anchor_lead_extends_into_tail_silence() {
    let mut f = SpacingFixture::new();
    f.cue.spacing = None;
    f.cue.anchor = Anchor::End(f.source.at(200).unwrap());
    let timing = BTreeMap::from([(f.cue.id.clone(), f.timing(190, None, 20))]);
    let result = f.plan_with_timing(&timing);
    assert_eq!(se_range(&result, 0), (210, 220));
    assert_eq!(result.ir.length(), 220);
    assert!(result.reviews.is_empty());
}

#[test]
fn shared_interior_point_without_a_real_boundary_leaves_a_spacing_review() {
    let mut f = SpacingFixture::new();
    f.cue.anchor = Anchor::Point(f.source.at(90).unwrap());
    f.cue.spacing.as_mut().unwrap().next_voice = NextVoice::Point(f.source.at(90).unwrap());
    f.cue.spacing.as_mut().unwrap().insertion_at = Some(f.ir.clock().at(90).unwrap());
    let result = f.plan();
    assert_eq!(
        result.reviews,
        vec![se_plan::SpacingReview {
            cue_id: "single".into(),
            reason: "no usable boundary between cue and following voice",
        }]
    );
}

proptest! {
    #[test]
    fn placements_follow_reordered_voice_and_src_geometry(
        rate in 44_100u32..=96_000,
        asset_rate in 44_100u32..=96_000,
        asset_frames in 2i64..64,
        offset_seed in 0i64..16,
        point_offset in 20i64..60,
        post_roll in 0i64..24,
        stop_at_mix_end in any::<bool>(),
        reverse_voice in any::<bool>(),
    ) {
        let mut f = SpacingFixture::with_geometry(rate, asset_rate, asset_frames, reverse_voice);
        let second = f.ir.items()[1].voice().unwrap();
        let semantic = offset_seed % asset_frames;
        let point = second.source().start().checked_add(point_offset).unwrap();
        f.cue.anchor = Anchor::Point(point);
        f.cue.layers[0].semantic_offset = semantic;
        f.cue.spacing = None;
        let r_out = i64::from(rate);
        let r_in = i64::from(asset_rate);
        let period = (asset_frames * r_out + r_in - 1) / r_in;
        let expected_start = second.program().start().value() + point_offset - semantic * r_out / r_in;

        let once = f.plan();
        let placed = &once.ir.se()[0];
        prop_assert_eq!(placed.playback(), Playback::Once);
        prop_assert_eq!(placed.program().start().value(), expected_start);
        prop_assert_eq!(placed.program().end().value(), expected_start + period);
        prop_assert_eq!(placed.source(), f.cue.layers[0].source);

        let (stop, stop_frame) = if stop_at_mix_end {
            (Anchor::End(second.source().end()), second.program().end().value())
        } else {
            (Anchor::Point(second.source().end().checked_add(-10).unwrap()), second.program().end().value() - 10)
        };
        f.cue.duration = Duration::Until { stop, post_roll };
        let repeat = f.plan();
        let placed = &repeat.ir.se()[0];
        prop_assert_eq!(placed.playback(), Playback::Repeat);
        prop_assert_eq!(placed.period_frames(), period);
        prop_assert_eq!(placed.program().start().value(), expected_start);
        prop_assert_eq!(placed.program().end().value(), (stop_frame + post_roll).min(f.ir.length()));
        prop_assert_eq!(repeat.ir.length(), f.ir.length());
    }

    #[test]
    fn inserted_spacing_preserves_adopted_voice_order_and_ranges(
        rate in 44_100u32..=96_000,
        asset_rate in 44_100u32..=96_000,
        asset_frames in 1i64..64,
        gap in 0i64..24,
        reverse_voice in any::<bool>(),
    ) {
        let mut f = SpacingFixture::with_geometry(rate, asset_rate, asset_frames, reverse_voice);
        f.cue.spacing.as_mut().unwrap().minimum_gap = gap;
        let result = f.plan();
        let voice_ranges = |ir: &TimelineIr| {
            ir.items().iter().filter_map(|item| item.voice()).map(|clip| clip.source()).collect::<Vec<_>>()
        };
        prop_assert_eq!(voice_ranges(&result.ir), voice_ranges(&f.ir));
        prop_assert!(result.reviews.is_empty());
        let voices = result.ir.items().iter().filter_map(|item| item.voice()).collect::<Vec<_>>();
        let placed = &result.ir.se()[0];
        prop_assert_eq!(placed.program().start(), voices[0].program().end());
        prop_assert_eq!(voices[1].program().start().value() - placed.program().end().value(), gap);
        prop_assert_eq!(result.ir.length(), f.ir.length() + placed.period_frames() + gap);
    }

    #[test]
    fn silence_is_never_inserted_at_a_frame_the_caller_forbids(
        asset_frames in 1i64..64,
        gap in 0i64..24,
        lead in prop::option::of(0i64..24),
        reverse_voice in any::<bool>(),
        forbidden in prop::collection::btree_set(prop::sample::select(vec![0i64, 80, 120, 200]), 0..=4),
    ) {
        let mut f = SpacingFixture::with_geometry(48_000, 44_100, asset_frames, reverse_voice);
        f.cue.spacing.as_mut().unwrap().minimum_gap = gap;
        let boundary = f.ir.items()[0].program().end().value();
        let timing = lead
            .map(|lead| BTreeMap::from([(f.cue.id.clone(), f.timing(boundary, Some(boundary), lead))]))
            .unwrap_or_default();
        let result = se_plan::plan_with_checked_spacing(
            &f.ir,
            &f.cue.track_id,
            std::slice::from_ref(&f.cue),
            &BTreeMap::new(),
            &f.gain,
            &timing,
            |frame| Ok(!forbidden.contains(&frame.value())),
        )
        .unwrap();
        let voices = result.ir.items().iter().filter_map(|item| item.voice()).collect::<Vec<_>>();
        prop_assert_eq!(voices.len(), 2);
        if forbidden.contains(&0) {
            prop_assert_eq!(voices[0].program().start().value(), 0);
        }
        if forbidden.contains(&boundary) {
            prop_assert_eq!(voices[1].program().start(), voices[0].program().end());
        }
        if forbidden.contains(&f.ir.length()) {
            prop_assert_eq!(voices[1].program().end().value(), result.ir.length());
        }
        prop_assert!(result.ir.length() > f.ir.length() || !result.reviews.is_empty());
    }

    #[test]
    fn reapplication_rejects_duplicate_placement_without_growing_the_ir(
        asset_frames in 1i64..80,
        reverse_voice in any::<bool>(),
        spacing in any::<bool>(),
    ) {
        let mut f = SpacingFixture::with_geometry(48_000, 44_100, asset_frames, reverse_voice);
        if !spacing { f.cue.spacing = None; }
        let planned = f.plan();
        let placements = planned.ir.se().to_vec();
        let length = planned.ir.length();
        let second = plan(&planned.ir, std::slice::from_ref(&f.cue), &f.gain).unwrap_err();
        prop_assert_eq!(second, Error::DuplicateId);
        prop_assert_eq!(planned.ir.se(), placements.as_slice());
        prop_assert_eq!(planned.ir.length(), length);
    }
}

fn plan(ir: &TimelineIr, cues: &[Cue], gain: &gain_plan::GainPlan) -> Result<se_plan::SePlan> {
    se_plan::plan_with_checked_spacing(
        ir,
        &gain.tracks.as_slice()[0].track_id,
        cues,
        &BTreeMap::new(),
        gain,
        &BTreeMap::new(),
        |_| Ok(true),
    )
}

fn gain_from_peak(peak: f64) -> gain_plan::GainPlan {
    let (snapshot, measurement) = gain::producer_in_work("work", "Tr1", Some(-20.0), peak);
    let binding = snapshot.source_binding();
    let gain_plan::GainOutcome::Ready(plan) = gain_plan::plan(
        binding.work_id(),
        std::slice::from_ref(binding.track_id()),
        &[gain_plan::TrackMeasurement {
            snapshot: &snapshot,
            measurement: &measurement,
            audible: true,
        }],
    )
    .unwrap() else {
        panic!("gain plan not ready")
    };
    plan
}

#[test]
fn stream_resources_end_at_the_switch_even_during_post_roll() {
    let f = SpacingFixture::new();
    let stream = |id: &str, start, stop| {
        let mut cue = f.cue.clone();
        cue.id = id.into();
        cue.layers[0].id = SePlacementId::new(id).unwrap();
        cue.spacing = None;
        cue.anchor = Anchor::Point(f.source.at(start).unwrap());
        cue.duration = Duration::Until {
            stop: Anchor::End(f.source.at(stop).unwrap()),
            post_roll: 5,
        };
        cue.physical.insert("object".into(), "bell".into());
        cue
    };
    for (start, conflict) in [(79, true), (80, false)] {
        let result = plan(
            &f.ir,
            &[stream("first", 40, 80), stream("second", start, 120)],
            &f.gain,
        )
        .unwrap();
        assert_eq!(result.overlaps.len(), usize::from(conflict));
        if conflict {
            assert_eq!(
                result.overlaps[0].basis,
                se_plan::OverlapBasis::StreamConflict {
                    resources: vec!["object=bell".into()]
                }
            );
        }
    }
}

#[test]
fn stream_conflicts_check_same_actor_site_and_target_rules() {
    let f = SpacingFixture::new();
    let stream = |id: &str, physical: &[(&str, &str)]| {
        let mut cue = f.cue.clone();
        cue.id = id.into();
        cue.layers[0].id = SePlacementId::new(id).unwrap();
        cue.spacing = None;
        cue.anchor = Anchor::Point(f.source.at(40).unwrap());
        cue.duration = Duration::Until {
            stop: Anchor::End(f.source.at(90).unwrap()),
            post_roll: 0,
        };
        cue.physical = physical
            .iter()
            .map(|&(k, v)| ((*k).into(), (*v).into()))
            .collect();
        cue
    };
    let same_site = plan(
        &f.ir,
        &[
            stream("first", &[("actor", "hero"), ("site", "left_ear")]),
            stream("second", &[("actor", "hero"), ("site", "left_ear")]),
        ],
        &f.gain,
    )
    .unwrap();
    assert_eq!(
        same_site.overlaps[0].basis,
        se_plan::OverlapBasis::StreamConflict {
            resources: vec!["site=left_ear".into()]
        }
    );
    let diff_site = plan(
        &f.ir,
        &[
            stream("first", &[("actor", "hero"), ("site", "left_ear")]),
            stream("second", &[("actor", "hero"), ("site", "right_ear")]),
        ],
        &f.gain,
    )
    .unwrap();
    assert!(diff_site.overlaps.is_empty());

    let same_target = plan(
        &f.ir,
        &[
            stream("first", &[("target", "door")]),
            stream("second", &[("target", "door"), ("site", "knob")]),
        ],
        &f.gain,
    )
    .unwrap();
    assert_eq!(
        same_target.overlaps[0].basis,
        se_plan::OverlapBasis::StreamConflict {
            resources: vec!["target=door".into()]
        }
    );
    let diff_target_sites = plan(
        &f.ir,
        &[
            stream("first", &[("target", "door"), ("site", "knob")]),
            stream("second", &[("target", "door"), ("site", "hinge")]),
        ],
        &f.gain,
    )
    .unwrap();
    assert!(diff_target_sites.overlaps.is_empty());
}
