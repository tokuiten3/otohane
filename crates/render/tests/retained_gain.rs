#![cfg(test)]

pub mod qc_support;
use qc_support::{material, measured_value, voice, write_pcm16};
use std::{collections::BTreeMap, fs, path::Path};

use otohane_io::work::{
    load_gain_reference, save_gain_reference, PreparationContext, PrepareOptions, PreparedTrack,
    Work,
};
use otohane_plan::{
    edit::GainReference,
    gain_plan::{GainInputIssue, GainOutcome},
    interval::{DisjointSpans, SourceRange},
    time::Clock,
    timeline::TimelineIr,
};
use otohane_render::gain::{
    RetainedGainCache, RetainedMeasurementCache, RetainedMeasurer, RetainedTrack,
};

fn write_wave(path: &Path, amplitude: i16, channels: u16) {
    let frames = 48_000u32;
    let mut samples = Vec::new();
    for frame in 0..frames {
        let level = if (12_000..24_000).contains(&frame) {
            i16::MAX
        } else {
            amplitude
        };
        let sample = if frame % 48 < 24 { level } else { -level };
        for _ in 0..channels {
            samples.push(sample);
        }
    }
    write_pcm16(path, &samples, channels);
}

fn retained(track: &PreparedTrack) -> TimelineIr {
    let bundle = track.snapshot.bundle();
    let clock = bundle.clock();
    let deleted = DisjointSpans::new(
        clock,
        vec![
            SourceRange::from_values(clock, 12_000, 24_000).unwrap(),
            SourceRange::from_values(clock, 36_000, 48_000).unwrap(),
        ],
    )
    .unwrap();
    let material = material(&track.snapshot, deleted);
    let items = [(0, 12_000), (24_000, 36_000)]
        .into_iter()
        .map(|(start, end)| voice(&material, format!("voice-{start}"), start, end))
        .collect();
    TimelineIr::new(Clock::new(2, clock.rate()).unwrap(), items, vec![], vec![]).unwrap()
}

#[test]
fn retained_bodies_feed_one_loudness_meter_and_the_full_work_gain() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("otohane.yaml"), b"schema: otohane.work.v1\nwork_id: synthetic\noutput: out\nscript: script.txt\ntracks:\n  - id: Tr1\n    audio: {edit: one.wav}\n  - id: Tr2\n    audio: {edit: two.wav, delivery: center.wav}\n").unwrap();
    fs::write(root.join("script.txt"), "合成入力\n").unwrap();
    write_wave(&root.join("one.wav"), 5000, 2);
    write_wave(&root.join("two.wav"), 10000, 2);
    write_wave(&root.join("center.wav"), 20000, 1);
    let work = Work::load(root).unwrap();
    let prepare = |track: usize| {
        work.prepare_lane(
            &work.tracks[track],
            PrepareOptions {
                clock_id: 1,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
            &PreparationContext::discover(),
        )
        .unwrap()
    };
    let one = prepare(0);
    let two = prepare(1);
    let one_ir = retained(&one);
    let two_ir = retained(&two);
    let tracks = [
        RetainedTrack {
            snapshot: &one.snapshot,
            ir: &one_ir,
        },
        RetainedTrack {
            snapshot: &two.snapshot,
            ir: &two_ir,
        },
    ];
    let incomplete = measure(root, &tracks[..1], None).unwrap();
    let GainOutcome::InvalidInputs { issues } = incomplete.outcome else {
        panic!("the gain must stop when a declared track measurement is omitted");
    };
    assert!(issues.iter().any(|issue| matches!(issue, GainInputIssue::MissingTrack { track_id } if track_id.as_str() == "Tr2")));
    let measured = measure(root, &tracks, None).unwrap();
    let GainOutcome::Ready(gain) = measured.outcome else {
        panic!("both real retained audio streams should produce the work-wide gain")
    };
    let [first, second] = measured.measurements.as_slice() else {
        panic!("expected one measurement per track")
    };
    let (first_value, second_value) = (measured_value(first), measured_value(second));
    for (index, (result, amplitude)) in [(first, 5000.0_f64), (second, 10000.0)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            result.context().target().snapshot_id(),
            tracks[index].snapshot.identity()
        );
        assert_eq!(
            measured_value(result).sample_peak_dbfs.value(),
            20.0 * (amplitude / 32768.0).log10()
        );
    }
    let second_target = second.context().target();
    assert_ne!(
        first.context().target().pcm_hash(),
        second_target.pcm_hash()
    );
    assert!(
        (second_value.integrated_lufs.value()
            - first_value.integrated_lufs.value()
            - 20.0 * 2.0f64.log10())
        .abs()
            < 1e-10
    );
    assert_eq!(gain.tracks.as_slice()[0].offset_db, 3.0);
    assert_eq!(gain.tracks.as_slice()[1].offset_db, -3.0);
    assert_eq!(gain.common_gain.db(), 12.3);
    println!(
        "CAL-03 joined 250 ms + 250 ms, loudness {:.2}/{:.2} LUFS; shared gain +{:.1} dB",
        first_value.integrated_lufs.value(),
        second_value.integrated_lufs.value(),
        gain.common_gain.db()
    );
    let binding = BTreeMap::from([("Tr2".to_owned(), two.snapshot.identity())]);
    let cache_path = root.join("out/.otohane-retained-gain");
    let cache = |publish| RetainedGainCache {
        root: &cache_path,
        editorial_binding: &binding,
        publish,
    };
    measure(root, &tracks, Some(cache(true))).unwrap();
    assert_eq!(fs::read_dir(&cache_path).unwrap().count(), 1);
    let reused = measure(root, &tracks, Some(cache(false))).unwrap();
    assert_eq!(reused.outcome, GainOutcome::Ready(gain));
    assert_eq!(
        reused.measurements[1].context().target(),
        second.context().target()
    );
    let replay = measured_value(&reused.measurements[1]);
    for (actual, expected) in [
        (replay.integrated_lufs, second_value.integrated_lufs),
        (replay.sample_peak_dbfs, second_value.sample_peak_dbfs),
    ] {
        assert_eq!(actual.value().to_bits(), expected.value().to_bits());
    }
    let config = root.join("otohane.yaml");
    let config_bytes = fs::read(&config).unwrap();
    fs::write(
        &config,
        [config_bytes.as_slice(), b"recording: {mute: []}\n"].concat(),
    )
    .unwrap();
    let unmuted = measure(root, &tracks, Some(cache(false))).unwrap();
    let uncached = measure(root, &tracks, None).unwrap();
    assert_eq!(unmuted.outcome, uncached.outcome);
    assert_eq!(
        unmuted.measurements[1].context().target(),
        uncached.measurements[1].context().target()
    );
    assert_ne!(
        unmuted.measurements[1].context().target().pcm_hash(),
        second.context().target().pcm_hash()
    );
    let unmuted_value = measured_value(&unmuted.measurements[1]);
    let uncached_value = measured_value(&uncached.measurements[1]);
    assert_eq!(
        unmuted_value.sample_peak_dbfs.value(),
        uncached_value.sample_peak_dbfs.value()
    );
    assert_eq!(
        uncached_value.sample_peak_dbfs.value(),
        20.0 * (20000.0f64 / 32768.0).log10()
    );
    fs::write(&config, config_bytes).unwrap();
    write_wave(&root.join("two.wav"), 20_000, 2);
    let stale = measure(root, &tracks, Some(cache(false))).unwrap_err();
    assert!(stale
        .to_string()
        .contains("retained voice source hash differs from the snapshot"));
    let changed = measure(root, &tracks, None).unwrap_err();
    assert!(changed
        .to_string()
        .contains("differs from the recorded SHA-256"));
    println!("cached Tr2 gain preserves both floating-point values and the PCM SHA; replaced source refused on lookup");
}

#[test]
fn later_tracks_keep_the_frozen_reference_and_stop_above_its_ceiling() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("otohane.yaml"), b"schema: otohane.work.v1\nwork_id: synthetic\noutput: out\nscript: script.txt\ntracks:\n  - id: Tr1\n    audio: {edit: quiet.wav}\n  - id: Tr2\n    audio: {edit: softer.wav}\n  - id: Tr3\n    audio: {edit: spiked.wav}\n").unwrap();
    fs::write(root.join("script.txt"), "合成入力\n").unwrap();
    write_wave(&root.join("quiet.wav"), 1000, 2);
    write_wave(&root.join("softer.wav"), 900, 2);
    let mut spiked: Vec<i16> = (0..48_000)
        .map(|frame| if frame % 48 < 24 { 1000 } else { -1000 })
        .collect();
    spiked[100] = i16::MAX;
    write_pcm16(&root.join("spiked.wav"), &spiked, 1);
    let work = Work::load(root).unwrap();
    let session = RetainedMeasurementCache::default();
    let measure = |track: usize, reference: Option<&GainReference>| {
        let prepared = work
            .prepare_lane(
                &work.tracks[track],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
            )
            .unwrap();
        RetainedMeasurer {
            work: &work,
            cache: None,
            session: &session,
            verified: None,
        }
        .track_with_reference(
            &RetainedTrack {
                snapshot: &prepared.snapshot,
                ir: &retained(&prepared),
            },
            -23.0,
            reference,
        )
    };
    let frozen = measure(0, None).unwrap().1.unwrap();
    assert_eq!(frozen.output_lufs, -23.0);
    assert_eq!(frozen.peak_ceiling_dbfs, -1.0);
    let path = root.join("gain-reference.json");
    save_gain_reference(&path, &frozen).unwrap();
    let reloaded = load_gain_reference(&path).unwrap().unwrap();
    assert_eq!(reloaded, frozen);
    let (evidence, reference) = measure(1, Some(&reloaded)).unwrap();
    assert_eq!(reference, Some(frozen));
    let GainOutcome::Ready(gain) = evidence.outcome else {
        panic!("a softer track must fit under the frozen reference");
    };
    assert_eq!(gain.median_lufs, frozen.voice_median_lufs);
    let overflow = measure(2, Some(&reloaded)).unwrap_err();
    assert!(
        overflow.to_string().contains("gain_reference_unreachable"),
        "{overflow}"
    );
}

fn measure(
    root: &Path,
    tracks: &[RetainedTrack<'_>],
    cache: Option<RetainedGainCache<'_>>,
) -> std::io::Result<otohane_render::gain::WorkGainEvidence> {
    let work = Work::load(root)?;
    let session = RetainedMeasurementCache::default();
    let evidence = RetainedMeasurer {
        work: &work,
        cache,
        session: &session,
        verified: None,
    }
    .work_median(tracks)?;
    session.persist();
    Ok(evidence)
}
