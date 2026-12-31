#![cfg(test)]

pub mod qc_support;
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId},
    decisions::{Id, Severity},
    interval::{AssetRange, DisjointSpans, SourceRange},
    measurement::MeasurementState,
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    time::Clock,
    timeline::TimelineIr,
};
use otohane_render::dialogue_qc::{check_dialogue_gaps, DialogueEvidence, DialoguePair};
use qc_support::{material, snapshot, voice};

#[test]
fn twelve_second_gap_uses_vocal_coverage_and_real_quiet_windows() {
    const RATE: i64 = 48_000;
    let snapshot = snapshot(2, 14 * RATE);
    let hash = snapshot.identity();
    let bundle = snapshot.bundle();
    let source = bundle.clock();
    let rate = source.rate();
    let program = Clock::new(2, rate).unwrap();
    let asset_clock = Clock::new(3, rate).unwrap();
    let effect = MediaAsset::new(
        MediaId::new("effect").unwrap(),
        rate,
        RATE,
        Channels::Stereo,
    )
    .unwrap();
    let empty = DisjointSpans::empty(source);
    let material = material(&snapshot, empty.clone());
    let ir = TimelineIr::new(
        program,
        vec![voice(&material, "voice", 0, 14 * RATE)],
        vec![],
        vec![SePlacement::once(
            SePlacementId::new("one-shot").unwrap(),
            SeAsset::new(asset_clock, effect).unwrap(),
            AssetRange::from_values(asset_clock, 0, RATE).unwrap(),
            program.at(6 * RATE).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap()],
    )
    .unwrap();
    let mut samples = vec![0.002_f64; 2 * 14 * RATE as usize];
    for frame in [345_600, 537_600] {
        samples[(frame * 2)..((frame + 960) * 2)].fill(0.0);
    }
    let voice = qc_support::voice_wav(&samples);
    let range = |start, end| SourceRange::from_values(source, start, end).unwrap();
    let coverage = DisjointSpans::new(source, vec![bundle.extent()]).unwrap();
    let breath = DisjointSpans::new(source, vec![range(9 * RATE, 9 * RATE + 960)]).unwrap();
    let partial =
        DisjointSpans::new(source, vec![range(0, 4 * RATE), range(5 * RATE, 14 * RATE)]).unwrap();
    let mut pair = DialoguePair {
        previous_id: Id::parse("line1".into()).unwrap(),
        previous: range(0, RATE),
        next_id: Id::parse("line2".into()).unwrap(),
        next: range(13 * RATE, 14 * RATE),
    };
    let check =
        |pairs: &[DialoguePair], coverage: &DisjointSpans<_>, nonlexical: &DisjointSpans<_>| {
            check_dialogue_gaps(
                otohane_render::RenderedVoice {
                    binding: &otohane_plan::measurement::RenderBinding::new(&snapshot, &ir, hash)
                        .unwrap(),
                    pcm: &voice.pcm,
                },
                &DialogueEvidence {
                    snapshot_sha256: hash,
                    pairs: pairs.to_vec(),
                    readings: &DisjointSpans::new(
                        source,
                        pairs
                            .iter()
                            .flat_map(|pair| [pair.previous, pair.next])
                            .collect(),
                    )
                    .unwrap(),
                    coverage,
                    vocal: &empty,
                    nonlexical,
                },
            )
            .unwrap()
            .pop()
            .unwrap()
        };
    let result = check(std::slice::from_ref(&pair), &coverage, &empty);
    let metric = qc_support::measured_value(&result);
    assert_eq!(metric.longest_without_vocal, (RATE, 13 * RATE));
    assert_eq!(metric.longest_also_without_se, (7 * RATE, 13 * RATE));
    let deletion = metric.proposed_delete.as_ref().unwrap();
    assert_eq!(deletion.program, (346_080, 538_080));
    assert_eq!(deletion.source, deletion.program);
    assert_eq!(result.findings()[0].severity(), Severity::Review);

    let with_breath = check(std::slice::from_ref(&pair), &coverage, &breath);
    assert!(with_breath.findings().is_empty());
    let missing = check(std::slice::from_ref(&pair), &partial, &empty);
    assert!(missing.blocks_completion());
    assert!(matches!(
        missing.state(),
        MeasurementState::Unmeasured { .. }
    ));
    pair.next = range(13 * RATE - 1, 14 * RATE);
    assert!(check(&[pair], &coverage, &empty).findings().is_empty());
    println!("CAL-07: 576000 frames is review and 575999 is clear; CAL-08: one-shot protects placement, quiet windows select 346080..538080");
}
