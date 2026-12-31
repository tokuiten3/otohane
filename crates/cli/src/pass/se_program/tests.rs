use super::continuous::require_voice_overlap;
use super::layers::GainAdjustments;
use super::spacing::{
    cue_gap, needs_spacing_activity, retained_boundary, silence_insertion_is_safe, CueGap,
    CueNeighbors, CuePosition, CueTimeline, GapPlan,
};
use crate::pass::acoustics::LoadedAcoustics;
use crate::pass::test_support::{edit_with_cues, hash, snapshot, spans as source_spans};
use otohane_io::{
    script::{Line, LineKind},
    se::Binding,
};
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId},
    decisions::SourcePoint,
    edit_v3::ReadyEditLedgerV3,
    interval::{AssetRange, DisjointSpans, SourceRange},
    se::{GainDb, Pan, SeAsset, SePlacementId},
    se_plan::{self, Anchor, Cue, CueTiming, Duration, Layer, Spacing},
    time::{Clock, SampleRate, Source},
    timeline::TimelineIr,
};
use std::{collections::BTreeMap, io};

use otohane_io::{
    se::Labels,
    work::{SeLabelGainError, SeLabelGainErrorKind},
};
use otohane_plan::decisions::Id;

fn layer(id: &str, gain: f64) -> Layer {
    let rate = SampleRate::new(48_000).unwrap();
    let asset = SeAsset::new(
        Clock::new(1, rate).unwrap(),
        MediaAsset::new(MediaId::new("asset").unwrap(), rate, 48_000, Channels::Mono).unwrap(),
    )
    .unwrap();
    Layer {
        id: SePlacementId::new(id).unwrap(),
        source: AssetRange::from_values(asset.clock(), 0, 48_000).unwrap(),
        asset,
        semantic_offset: 0,
        layer_offset: 0,
        gain: GainDb::new(gain).unwrap(),
        pan: Pan::center(),
        content_hash: None,
    }
}

fn adjusted_track(
    labels: &BTreeMap<String, GainDb>,
    placements: &[(&str, f64)],
) -> otohane_io::work::PreparedTrack {
    let clock = Clock::new(1, SampleRate::new(RATE).unwrap()).unwrap();
    let mut track = crate::pass::test_support::dialogue_track(
        snapshot(clock, i64::from(RATE), hash('a'), None, None),
        &[],
    );
    track.se_label_gain_adjustments = labels.clone();
    track.se_gain_adjustments = placements
        .iter()
        .map(|(id, db)| (SePlacementId::new(*id).unwrap(), GainDb::new(*db).unwrap()))
        .collect();
    track
}

#[test]
fn gain_adjustments_basic_precedence_matrix() {
    for (label, individual, expected) in [
        (None, None, -12.0),
        (Some(6.0), None, -6.0),
        (Some(-6.0), None, -18.0),
        (Some(0.0), None, -12.0),
        (None, Some(4.0), -8.0),
        (Some(6.0), Some(4.0), -8.0),
        (Some(6.0), Some(-3.0), -15.0),
        (Some(6.0), Some(0.0), -12.0),
        (Some(6.0), Some(-0.0), -12.0),
        (Some(-6.0), Some(6.0), -6.0),
    ] {
        let labels = label
            .map(|db| ("足音".to_owned(), GainDb::new(db).unwrap()))
            .into_iter()
            .collect();
        let placements = individual
            .map(|db| ("se:a:0", db))
            .into_iter()
            .collect::<Vec<_>>();
        let track = adjusted_track(&labels, &placements);
        let mut state = GainAdjustments::new(&track);
        let mut layers = vec![layer("se:a:0", -12.0)];
        state.apply_to_layers("足音", &mut layers).unwrap();
        assert_eq!(layers[0].gain.db(), expected, "{label:?} {individual:?}");
        state.finish().unwrap();
    }
}

#[test]
fn gain_adjustments_apply_label_to_all_layers_and_override_only_selected_layer() {
    let labels = BTreeMap::from([("足音".to_owned(), GainDb::new(6.0).unwrap())]);
    let track = adjusted_track(&labels, &[("se:a:1", 0.0)]);
    let mut state = GainAdjustments::new(&track);
    let mut first = vec![layer("se:a:0", -12.0), layer("se:a:1", -18.0)];
    state.apply_to_layers("足音", &mut first).unwrap();
    assert_eq!(
        first
            .iter()
            .map(|layer| layer.gain.db())
            .collect::<Vec<_>>(),
        [-6.0, -18.0]
    );
    let mut second = vec![layer("se:b:0", -12.0), layer("se:b:1", -18.0)];
    state.apply_to_layers("足音", &mut second).unwrap();
    assert_eq!(
        second
            .iter()
            .map(|layer| layer.gain.db())
            .collect::<Vec<_>>(),
        [-6.0, -12.0]
    );
    state.finish().unwrap();
}

fn assert_unused_label(state: &GainAdjustments<'_>) {
    let error = state.finish().unwrap_err();
    let cause = error
        .get_ref()
        .unwrap()
        .downcast_ref::<SeLabelGainError>()
        .unwrap();
    assert_eq!(cause.track, "Tr1");
    assert_eq!(cause.label, "足音");
    assert_eq!(cause.kind, SeLabelGainErrorKind::UnusedLabel);
}

#[test]
fn gain_adjustments_reject_unused_label_and_unused_placement() {
    let labels = BTreeMap::from([("足音".to_owned(), GainDb::new(6.0).unwrap())]);
    assert_unused_label(&GainAdjustments::new(&adjusted_track(&labels, &[])));
    let error = GainAdjustments::new(&adjusted_track(&BTreeMap::new(), &[("se:a:0", 0.0)]))
        .finish()
        .unwrap_err();
    assert!(error.to_string().contains("unknown placement"));
}

#[test]
fn empty_or_repeated_layers_do_not_hide_invalid_gains() {
    let labels = [("足音".into(), GainDb::new(6_000.).unwrap())].into();
    for applied_once in [false, true] {
        let track = adjusted_track(&labels, &[]);
        let mut state = GainAdjustments::new(&track);
        state.apply_to_layers("足音", &mut []).unwrap();
        assert_unused_label(&state);
        if applied_once {
            state
                .apply_to_layers("足音", &mut [layer("se:a:0", -12.)])
                .unwrap();
        }
        let error = state
            .apply_to_layers("足音", &mut [layer("se:b:0", 6_000.)])
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("SE gain adjustment"));
    }
}

const RATE: u32 = 48_000;

struct TimingFixture {
    ready: ReadyEditLedgerV3,
    ir: TimelineIr,
    ordinary: BTreeMap<String, Vec<SourceRange>>,
    previous: Line,
    next: Line,
    clock: Clock<Source>,
    acoustics: LoadedAcoustics,
    legacy: DisjointSpans<Source>,
    spacing: DisjointSpans<Source>,
}

fn timing_fixture(normal_next: bool) -> TimingFixture {
    let rate = SampleRate::new(RATE).unwrap();
    let clock = Clock::new(1, rate).unwrap();
    let frames = 10 * i64::from(RATE);
    let snapshot = snapshot(clock, frames, hash('a'), None, None);
    let second = i64::from(RATE);
    let next_end = if normal_next { frames } else { 7 * second };
    let mut parts = vec![
        (0, 5 * second, None, Some("line-previous")),
        (5 * second, next_end, None, Some("line-next")),
    ];
    if next_end < frames {
        parts.push((next_end, frames, None, None));
    }
    let ready = edit_with_cues(&snapshot, &parts, &[]);
    let mut split_values = vec![
        0,
        (3.64 * f64::from(RATE)) as i64,
        5 * second,
        (5.62 * f64::from(RATE)) as i64,
    ];
    if next_end < frames {
        split_values.push(next_end);
    }
    split_values.push(frames);
    let ir = crate::pass::test_support::voice_timeline(&snapshot, 8, &split_values);
    let spans = |intervals: &[(f64, f64)]| {
        source_spans(
            clock,
            &intervals
                .iter()
                .map(|&(a, b)| ((a * f64::from(RATE)) as i64, (b * f64::from(RATE)) as i64))
                .collect::<Vec<_>>(),
        )
    };
    let sustained = spans(&[(2., 3.), (6., 6.8), (7., 8.)]);
    let legacy = sustained
        .union(&spans(&[(3.62, 3.64), (5.62, 5.64)]))
        .unwrap();
    let measured = source_spans(clock, &[(0, frames)]);
    let acoustics = LoadedAcoustics {
        quiet: measured.difference(&legacy).unwrap(),
        measured: measured.clone(),
        protected: DisjointSpans::empty(clock),
        confirmed_clean: DisjointSpans::empty(clock),
        clean_evidence: None,
    };
    let spacing = crate::pass::se_spacing_activity::derive_spacing_activity(
        &acoustics,
        &measured.difference(&sustained).unwrap(),
        &sustained,
        &DisjointSpans::empty(clock),
    )
    .unwrap();
    assert_eq!(spacing, sustained);
    TimingFixture {
        ready,
        ir,
        ordinary: BTreeMap::from([(
            "line-next".into(),
            vec![SourceRange::from_values(clock, 7 * second, 8 * second).unwrap()],
        )]),
        previous: Line {
            id: "line-previous".into(),
            line_number: 1,
            kind: LineKind::Dialogue("previous".into()),
        },
        next: Line {
            id: "line-next".into(),
            line_number: 3,
            kind: LineKind::Dialogue("next".into()),
        },
        clock,
        acoustics,
        legacy,
        spacing,
    }
}

fn timing_binding(voice: Option<&str>, post: Option<&str>, tail: Option<&str>) -> Binding {
    let temp = tempfile::tempdir().unwrap();
    let asset = temp.path().join("synthetic-se.wav");
    let frames = 9_600;
    crate::pass::test_support::write_wave(&asset, RATE, frames, |_| [0.0; 2]);
    let mut fields =
        String::from("asset: synthetic-se, source_start_s: 0, source_end_s: 0.2, gain_db: -12");
    for (name, value) in [
        ("after_voice_gap_s", voice),
        ("after_se_gap_s", post),
        ("end_post_roll_s", tail),
    ] {
        if let Some(value) = value {
            fields.push_str(&format!(", {name}: {value}"));
        }
    }
    let labels = temp.path().join("labels.yaml");
    std::fs::write(&labels, format!("test: {{{fields}}}\n")).unwrap();
    let catalog = [crate::pass::test_support::wave_asset(
        "synthetic-se",
        asset,
        RATE,
        frames,
    )];
    Labels::load_in_work(&labels, temp.path(), &catalog)
        .unwrap()
        .bindings
        .remove("test")
        .unwrap()
}

fn short_layer() -> Layer {
    let mut value = layer("se:test:0", -12.0);
    value.source = AssetRange::from_values(value.asset.clock(), 0, 9_600).unwrap();
    value
}

fn timing_cue(fixture: &TimingFixture, source_frame: i64, spacing: Option<Spacing>) -> Cue {
    let extent = SourceRange::from_values(fixture.clock, 0, 10 * i64::from(RATE)).unwrap();
    let point = SourcePoint::on_range(
        fixture.clock.at(source_frame).unwrap(),
        Id::parse("sample".into()).unwrap(),
        extent,
    )
    .unwrap();
    Cue {
        physical: Default::default(),
        id: "se:test".into(),
        anchor: Anchor::Point(point.sample()),
        duration: Duration::Once,
        layers: vec![short_layer()],
        word_gain: GainDb::unity(),
        spacing,
        allow_nonverbal_overlap: false,
        continuous_fades: [None, None],
    }
}

fn planned_length(cue: Cue, timing: Option<CueTiming>, fixture: &TimingFixture) -> i64 {
    let timings = timing
        .map(|value| BTreeMap::from([(cue.id.clone(), value)]))
        .unwrap_or_default();
    se_plan::plan(&fixture.ir, &[cue], GainDb::unity(), &timings, |_| Ok(true))
        .unwrap()
        .ir
        .length()
}

impl TimingFixture {
    fn gap(
        &self,
        binding: &Binding,
        override_s: Option<f64>,
        anchor: i64,
        previous: bool,
        next: bool,
        audible: &DisjointSpans<Source>,
    ) -> GapPlan {
        let gap = cue_gap(
            binding,
            CuePosition {
                gap_override_s: override_s,
                anchor_program: Some(anchor),
                stop: None,
            },
            CueNeighbors {
                previous: previous.then_some(&self.previous),
                next: next.then_some(&self.next),
                switch_in: false,
                switch_out: false,
            },
            CueTimeline {
                ready: &self.ready,
                dialogue_positions: &self.ordinary,
                ir: &self.ir,
                audible: Some(audible),
                acoustics: Some(&self.acoustics),
            },
            &mut vec![],
        )
        .unwrap();
        match gap {
            CueGap::Planned(plan) => plan,
            CueGap::Review { reason, .. } => panic!("{reason}"),
        }
    }
}

#[test]
fn spacing_activity_removes_unnecessary_after_voice_silence() {
    let fixture = timing_fixture(false);
    let binding = timing_binding(Some("0.5"), None, None);
    let resolve = |audible| fixture.gap(&binding, None, 4 * i64::from(RATE), true, true, audible);
    let old = resolve(&fixture.legacy);
    let new = resolve(&fixture.spacing);
    assert_eq!(
        old.timing.unwrap().previous_voice_end.unwrap().value(),
        (3.64 * f64::from(RATE)) as i64
    );
    assert_eq!(
        new.timing.unwrap().previous_voice_end.unwrap().value(),
        3 * i64::from(RATE)
    );
    assert_eq!(
        planned_length(
            timing_cue(&fixture, 4 * i64::from(RATE), None),
            old.timing,
            &fixture
        ),
        10 * i64::from(RATE) + 6_720
    );
    assert_eq!(
        planned_length(
            timing_cue(&fixture, 4 * i64::from(RATE), None),
            new.timing,
            &fixture
        ),
        10 * i64::from(RATE)
    );
}

#[test]
fn spacing_activity_uses_breath_instead_of_a_spike_after_se() {
    let fixture = timing_fixture(false);
    let binding = timing_binding(None, Some("0.5"), None);
    let resolve = |audible| fixture.gap(&binding, None, 5 * i64::from(RATE), false, true, audible);
    let old = resolve(&fixture.legacy);
    let new = resolve(&fixture.spacing);
    let old_next = old.spacing.unwrap().next_voice;
    let new_next = new.spacing.unwrap().next_voice;
    assert_eq!(old_next.value(), (5.62 * f64::from(RATE)) as i64);
    assert_eq!(new_next.value(), 6 * i64::from(RATE));
    assert_eq!(
        planned_length(
            timing_cue(&fixture, 5 * i64::from(RATE), old.spacing),
            None,
            &fixture
        ),
        10 * i64::from(RATE) + 3_840
    );
    assert_eq!(
        planned_length(
            timing_cue(&fixture, 5 * i64::from(RATE), new.spacing),
            None,
            &fixture
        ),
        10 * i64::from(RATE)
    );
}

#[test]
fn retained_boundary_program_frame_is_the_mapped_source_point() {
    let mid_clip = timing_fixture(true);
    let clip_start = timing_fixture(false);
    for (fixture, audible, expected) in [
        (&mid_clip, Some(&mid_clip.spacing), 7),
        (&clip_start, None, 5),
    ] {
        let (source, program) = retained_boundary(
            &fixture.next,
            &fixture.ready,
            &fixture.ordinary,
            &fixture.ir,
            audible,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(source.value(), expected * i64::from(RATE));
        assert_eq!(fixture.ir.map_source_point(source).unwrap(), Some(program));
    }
}

#[test]
fn end_post_roll_is_unchanged_by_spacing_activity_and_never_trims_existing_tail() {
    let fixture = timing_fixture(false);
    let binding = timing_binding(None, None, Some("0.5"));
    let resolve = |audible| {
        fixture.gap(
            &binding,
            None,
            (9.5 * f64::from(RATE)) as i64,
            false,
            false,
            audible,
        )
    };
    let old = resolve(&fixture.legacy);
    let new = resolve(&fixture.spacing);
    assert_eq!(old.timing.unwrap().tail_after_se, 24_000);
    assert_eq!(new.timing.unwrap().tail_after_se, 24_000);
    assert_eq!(
        planned_length(
            timing_cue(&fixture, (9.5 * f64::from(RATE)) as i64, None),
            old.timing,
            &fixture
        ),
        10 * i64::from(RATE) + i64::from(RATE) / 5
    );
    assert_eq!(
        planned_length(
            timing_cue(&fixture, (9.5 * f64::from(RATE)) as i64, None),
            new.timing,
            &fixture
        ),
        10 * i64::from(RATE) + i64::from(RATE) / 5
    );
    let existing = resolve(&fixture.spacing);
    assert_eq!(
        planned_length(
            timing_cue(&fixture, 8 * i64::from(RATE), None),
            existing.timing,
            &fixture
        ),
        10 * i64::from(RATE)
    );
}

#[test]
fn insertion_safety_keeps_legacy_quiet_and_adds_channel_activity() {
    let fixture = timing_fixture(false);
    let at = |seconds: f64| {
        fixture
            .ir
            .clock()
            .at((seconds * f64::from(RATE)) as i64)
            .unwrap()
    };
    let safe = |seconds, spacing| {
        silence_insertion_is_safe(&fixture.ir, at(seconds), Some(&fixture.acoustics), spacing)
            .unwrap()
    };
    assert!(!fixture
        .spacing
        .intersects(
            SourceRange::from_values(fixture.clock, at(5.62).value(), at(5.62).value() + 1)
                .unwrap()
        )
        .unwrap());
    assert!(!safe(5.62, Some(&fixture.spacing)));
    assert!(safe(3.64, Some(&fixture.spacing)));
    let guarded = LoadedAcoustics {
        measured: fixture.acoustics.measured.clone(),
        quiet: fixture.acoustics.quiet.clone(),
        protected: source_spans(fixture.clock, &[(at(3.64).value() - 1, at(3.64).value())]),
        confirmed_clean: DisjointSpans::empty(fixture.clock),
        clean_evidence: None,
    };
    assert!(!silence_insertion_is_safe(&fixture.ir, at(3.64), Some(&guarded), None).unwrap());
    let single_ear = source_spans(fixture.clock, &[(at(3.64).value(), at(3.7).value())]);
    assert!(!safe(3.64, Some(&single_ear)));
    let other = source_spans(Clock::new(2, fixture.clock.rate()).unwrap(), &[(0, 1)]);
    assert!(silence_insertion_is_safe(
        &fixture.ir,
        at(3.64),
        Some(&fixture.acoustics),
        Some(&other)
    )
    .is_err());
}

#[test]
fn continuous_se_overlap_still_uses_legacy_activity() {
    let fixture = timing_fixture(false);
    let start = (3.6 * f64::from(RATE)) as i64;
    let end = (3.7 * f64::from(RATE)) as i64;
    require_voice_overlap(
        &fixture.previous,
        &fixture.ir,
        Some(&fixture.legacy),
        start,
        end,
    )
    .unwrap();
    assert!(require_voice_overlap(
        &fixture.previous,
        &fixture.ir,
        Some(&fixture.spacing),
        start,
        end
    )
    .is_err());
}

#[test]
fn standalone_gap_override_sets_post_gap_and_requests_spacing_activity() {
    use otohane_audio::output::wav::float_wave_header;
    use otohane_io::work::{PrepareOptions, Work};

    let fixture = timing_fixture(false);
    for (authored, override_s, expected) in [
        (None, None, None),
        (None, Some(0.45), Some(21_600)),
        (Some("0.2"), Some(0.6), Some(28_800)),
    ] {
        let binding = timing_binding(None, authored, None);
        let resolved = fixture.gap(
            &binding,
            override_s,
            5 * i64::from(RATE),
            false,
            true,
            &fixture.spacing,
        );
        assert_eq!(
            resolved.spacing.map(|spacing| spacing.minimum_gap),
            expected
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\ntracks: [Tr1]\nscript: script.yaml\noutput: output\nse: {labels: labels.yaml}\naudio: {edit: edit.wav}\n",
    )
    .unwrap();
    std::fs::write(root.join("catalog.json"), "{}").unwrap();
    std::fs::write(
        root.join("labels.yaml"),
        "test: {asset: synthetic-se, source_start_s: 0, source_end_s: 0.2, gain_db: -12}\n",
    )
    .unwrap();
    let mut edit_wav = float_wave_header(2, RATE, i64::from(RATE)).unwrap();
    edit_wav.resize(edit_wav.len() + RATE as usize * 8, 0);
    std::fs::write(root.join("edit.wav"), edit_wav).unwrap();
    let se_wav = root.join("synthetic-se.wav");
    let mut se_bytes = float_wave_header(2, RATE, 9_600).unwrap();
    se_bytes.resize(se_bytes.len() + 9_600 * 8, 0);
    std::fs::write(&se_wav, se_bytes).unwrap();
    let catalog = [otohane_io::se::CatalogEntry {
        id: "synthetic-se".into(),
        category_id: None,
        path: se_wav.clone(),
        rate: RATE,
        channels: 2,
        frames: 9_600,
        sha256: otohane_io::snapshot::hash_path(&se_wav).unwrap().to_hex(),
    }];
    let prepare_needs_spacing = |mode: &str, extra: &str| {
        std::fs::write(
            root.join("script.yaml"),
            format!(
                "schema: otohane.script.v1\nvariant: recording\ncast: {{a: {{}}}}\ntimeline:\n  - {{id: b0001, kind: utterance, speaker: a, text: 前です}}\n  - {{id: b0002, kind: se_event, mode: {mode}{extra}, se: {{id: se0001, label: test}}}}\n  - {{id: b0003, kind: utterance, speaker: a, text: 後です}}\n"
            ),
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let track = work
            .prepare_lane(
                &work.tracks[0],
                PrepareOptions {
                    clock_id: 7,
                    catalog_path: Some(root.join("catalog.json")),
                    catalog: &catalog,
                    sync_profile: None,
                },
                &otohane_io::work::PreparationContext::discover(),
            )
            .unwrap();
        needs_spacing_activity(&track, SampleRate::new(RATE).unwrap()).unwrap()
    };
    assert!(!prepare_needs_spacing("standalone_gap", ""));
    assert!(!prepare_needs_spacing("concurrent_next", ""));
    assert!(prepare_needs_spacing(
        "standalone_gap",
        ", gap_override_s: 0.45"
    ));
}
