use super::fixtures::{background_noise, binary, configure, prepare, timeline_ir};
use super::test_wave::wave_samples;
use otohane_plan::bundle::SourceMaterial;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::timeline::{GapPurpose, SilentGap};
use std::{fs, path::Path};

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn cutcheck_finds_a_real_click_at_the_rendered_ir_join() {
    let binary = binary();
    let temporary = tempfile::tempdir().unwrap();
    for (name, polarity) in [
        ("same-polarity", [1, 1]),
        ("opposite-polarity", [1, -1]),
        ("clean", [0, 0]),
    ] {
        let root = temporary.path().join(name);
        fs::create_dir(&root).unwrap();
        check_rendered_join(&root, &binary, polarity);
    }
}

fn check_rendered_join(root: &Path, binary: &Path, polarity: [i16; 2]) {
    use otohane_plan::timeline::SilenceInsertion;
    use otohane_plan::{decisions::Severity, measurement::MeasurementState};

    configure(root, "synthetic", "edit: edit.wav", &[]);
    let raw = root.join("edit.wav");
    wave_samples(&raw, 48_000, 2, 480_000, |frame, channel| {
        const TONE_RADIUS: u32 = 3_840;
        if [192_000, 288_000]
            .into_iter()
            .any(|cut| (cut - TONE_RADIUS..cut + TONE_RADIUS).contains(&frame))
        {
            let phase = std::f64::consts::TAU * f64::from(frame % 120) / 120.0;
            let tone = (1_100.0 * phase.sin()).round() as i16;
            let impulse = match frame {
                191_999 => 20_000,
                288_000 => -20_000,
                _ => 0,
            };
            return tone + polarity[usize::from(channel)] * impulse;
        }
        background_noise(frame)
    });
    let prepared = prepare(root, &[]);
    let snapshot = &prepared.snapshot;
    let clock = snapshot.bundle().clock();
    let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();
    let deleted = DisjointSpans::new(clock, vec![range(192_000, 288_000)]).unwrap();
    let material = SourceMaterial::new_with_borrowable_deletions(
        snapshot.bundle().clone(),
        deleted,
        DisjointSpans::empty(clock),
        DisjointSpans::empty(clock),
    )
    .unwrap();
    let ir = timeline_ir(
        material,
        0.0,
        &[("before", 0, 192_000), ("after", 288_000, 480_000)],
        vec![],
    );
    let work = prepared.load_build_work(root).unwrap();
    let measure = |ir, name: &str| {
        otohane_render::voice_build::render_with_work_and_qc_with_runtime(
            &prepared,
            ir,
            &work,
            binary,
            &root.join(name),
            None,
            Default::default(),
            None,
        )
        .unwrap()
    };
    let evidence = measure(&ir, "render");
    let result = evidence.qc.cutcheck;
    assert_eq!(
        result.context().target().ir_hash(),
        evidence.timeline_sha256
    );
    let MeasurementState::Measured(metrics) = result.state() else {
        panic!("the actual source and PCM must align: {result:?}")
    };
    assert!(metrics.m2.is_empty());
    let [junction] = metrics.junc.as_slice() else {
        panic!("expected one aligned junction: {metrics:?}")
    };
    assert_eq!(junction.jump_s, 2.0);
    if polarity == [0, 0] {
        assert!(metrics.m5.is_empty(), "{metrics:?}");
        assert!(result.findings().is_empty());
        return;
    }
    let [click] = metrics.m5.as_slice() else {
        panic!("expected a click at the join for {polarity:?}: {metrics:?}")
    };
    let frame = (click.click_at * 48_000.0).round() as i64;
    assert_eq!(frame, 192_000);
    let [finding] = result.findings() else {
        panic!("expected one review finding: {result:?}")
    };
    assert_eq!(finding.severity(), Severity::Review);
    assert!(finding.id().as_str().ends_with("seam-0"), "{finding:?}");
    assert_eq!(
        result.context().target().pcm_hash(),
        evidence.qc.seams[0].context().target().pcm_hash()
    );
    println!(
        "{polarity:?}: rendered M5 frame {frame}, click {:.1}x, level {:.1} dB, floor {:.1} dB",
        click.click, click.level_db, click.floor_db
    );

    if polarity != [1, 1] {
        return;
    }
    let spaced = ir
        .with_inserted_silence(vec![SilenceInsertion {
            at: ir.clock().at(192_000).unwrap(),
            gap: SilentGap::new(24_000, GapPurpose::SeSpacing, "spaced-join").unwrap(),
        }])
        .unwrap();
    let evidence = measure(&spaced, "render-spaced");
    let result = evidence.qc.cutcheck;
    let MeasurementState::Measured(metrics) = result.state() else {
        panic!("the spaced source and PCM must align: {result:?}")
    };
    let [click] = metrics.m5.as_slice() else {
        panic!("expected a click at one edge of the gap: {metrics:?}")
    };
    let frame = (click.click_at * 48_000.0).round() as i64;
    let edge = [192_000_i64, 216_000]
        .iter()
        .position(|edge| edge.abs_diff(frame) <= 1)
        .unwrap_or_else(|| panic!("expected a click at one edge of the gap: {metrics:?}"));
    let finding = &result.findings()[0];
    assert_eq!(finding.severity(), Severity::Review);
    assert!(
        finding.id().as_str().ends_with(&format!("seam-{edge}")),
        "{finding:?}"
    );
}
