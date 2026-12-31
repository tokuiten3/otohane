use super::fixtures::{
    binary, catalog_wave, configure, full_voice_ir, place_once, prepare, render, repeated,
};
use super::test_wave::wave_samples;
use otohane_plan::interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange};
use otohane_plan::se::Pan;
use otohane_plan::time::Clock;

#[test]
#[ignore = "requires the real renderer"]
fn rendered_se_qc_detects_local_oversize_silent_crops_and_quiet_switches() {
    use otohane_plan::{decisions::Severity, measurement::MeasurementState};
    use otohane_render::{
        dialogue_qc::DialogueEvidence,
        program::{archive_se_levels, check_archived_se_levels},
    };

    let binary = binary();
    let root = tempfile::tempdir().unwrap();
    let work = root.path();
    configure(work, "synthetic", "edit: edit.wav", &["tap"]);
    let rate = 48_000;
    let to_frames = |seconds: f64| (seconds * f64::from(rate)).round() as i64;
    let tone = |frame: u32, amplitude: i16| {
        if frame % 48 < 24 {
            amplitude
        } else {
            -amplitude
        }
    };
    wave_samples(&work.join("edit.wav"), rate, 2, 14 * rate, |frame, _| {
        let amplitude = match frame / rate {
            0 => 4096,
            7 | 12 => 64,
            2..=5 | 9..=11 => 24,
            _ => 0,
        };
        tone(frame, amplitude)
    });
    let (entry, asset) = catalog_wave(work, "tap", None, 3, rate, 1, 7 * rate, |frame, _| {
        tone(frame, if frame < 3 * rate { 2 } else { 2048 })
    });
    let track = prepare(work, &[entry]);
    let bundle = track.snapshot.bundle();
    let source_clock = bundle.clock();
    let program_clock = Clock::new(2, source_clock.rate()).unwrap();
    let asset_clock = asset.clock();
    let voice = full_voice_ir(bundle, 0.0);
    let crop = |start, end| {
        AssetRange::from_values(asset_clock, to_frames(start), to_frames(end)).unwrap()
    };
    let once = |id, source, at, gain| {
        place_once(
            id,
            &asset,
            source,
            program_clock.at(to_frames(at)).unwrap(),
            gain,
            Pan::center(),
        )
    };
    let repeat = |id, start, end| {
        repeated(
            id,
            &asset,
            crop(3.0, 4.0),
            ProgramRange::from_values(program_clock, to_frames(start), to_frames(end)).unwrap(),
            -38.0,
        )
    };
    let evidence_spans = |bounds: &[(f64, f64)]| {
        DisjointSpans::new(
            source_clock,
            bounds
                .iter()
                .map(|&(start, end)| {
                    SourceRange::from_values(source_clock, to_frames(start), to_frames(end))
                        .unwrap()
                })
                .collect(),
        )
        .unwrap()
    };
    let dialogue = DialogueEvidence {
        snapshot_sha256: track.snapshot.identity(),
        pairs: vec![],
        readings: &DisjointSpans::empty(source_clock),
        coverage: &evidence_spans(&[(0.0, 12.0)]),
        vocal: &evidence_spans(&[(0.0, 1.0)]),
        nonlexical: &evidence_spans(&[(7.0, 8.0)]),
    };
    let assess = |name: &str, switch, [from, to]: [f64; 2], gain| {
        let ir = voice
            .clone()
            .with_added_se(vec![
                once("lead", crop(from, to), 2.0, -25.0),
                once("whisper", crop(3.0, 3.2), 6.5, gain),
                repeat("outgoing", 7.1, switch),
                repeat("incoming", switch, 12.25),
            ])
            .unwrap();
        let output = work.join(name);
        let sc = output.join("soundcraft");
        let rendered = render(&track, &ir, work, &binary, &output).unwrap();
        let results = archive_se_levels(
            super::fixtures::se_levels(
                &super::fixtures::se_binding(&track, &ir),
                &sc,
                Some(&dialogue),
            ),
            &rendered.soundcraft,
            &binary,
            None,
        )
        .unwrap();
        let readback = check_archived_se_levels(super::fixtures::se_levels(
            &super::fixtures::se_binding(&track, &ir),
            &sc,
            Some(&dialogue),
        ))
        .unwrap();
        assert_eq!(results, readback);
        results
    };
    for (name, switch, lead, gain, expected) in [
        ("issues", 9.65, [0.0, 3.0], -10.0, true),
        ("balanced", 7.85, [3.0, 6.0], -38.0, false),
    ] {
        let results = assess(name, switch, lead, gain);
        let findings = |code: &str| {
            results
                .iter()
                .flat_map(|result| result.findings())
                .filter(|finding| finding.id().as_str().ends_with(code))
                .map(|finding| {
                    assert_eq!(finding.severity(), Severity::Review);
                    finding.id().as_str()
                })
                .collect::<Vec<_>>()
        };
        let whisper = results
            .iter()
            .find(|item| item.context().id().as_str().ends_with(".whisper"))
            .unwrap();
        let MeasurementState::Measured(whisper) = whisper.state() else {
            panic!("missing whisper measurement");
        };
        let local_lufs = whisper.levels.local_voice_lufs.unwrap();
        assert!((-56.0..-45.0).contains(&local_lufs), "{local_lufs}");
        assert!(whisper.levels.with_voice.is_none());
        let local = findings(".se_too_loud_for_local_voice");
        let slices = findings(".se_slice_mostly_silent");
        let transitions = findings(".se_transition_in_silence");
        let has_local = local
            .iter()
            .any(|id| id.ends_with(".whisper.se_too_loud_for_local_voice"));
        assert_eq!(has_local, expected, "{local:?}");
        assert_eq!(slices.len(), usize::from(expected), "{slices:?}");
        assert_eq!(transitions.len(), usize::from(expected), "{transitions:?}");
        if expected {
            assert!(whisper.levels.without_voice.is_some());
            let diff = whisper.levels.local_voice_diff_lu.unwrap();
            assert!(diff > 12.0, "{diff}");
            assert!(slices[0].ends_with(".lead.se_slice_mostly_silent"));
        }
    }
}
