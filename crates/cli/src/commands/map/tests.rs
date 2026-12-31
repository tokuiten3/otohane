use super::*;
use otohane_io::script::Line;
use otohane_io::{analysis::SourceAsrSegment, script::LineKind};
use otohane_plan::{
    decisions::BindingInput,
    edit_v3::{
        check_ledger, BoundaryCatalog, BoundaryPoint, CheckFinding, DropReasonV3, SegmentKindV3,
        SegmentV3,
    },
    interval::DisjointSpans,
    time::{Clock, SampleRate, Source},
};
use otohane_plan::{
    decisions::SourceBinding,
    edit_v3::{BoundaryOrigin, CheckEvidence, EditLedgerV3},
    interval::SourceRange,
};

fn id(value: impl Into<String>) -> Id {
    Id::parse(value.into()).unwrap()
}

fn evidence_fixture() -> (Archive, Script) {
    let clock = Clock::<Source>::new(7, SampleRate::new(48_000).unwrap()).unwrap();
    let raw = BindingInput {
        work_id: "work".into(),
        track_id: "track".into(),
        source_id: "source".into(),
        sha256: "ab".repeat(32),
        clock,
        frame_count: 600_000,
    };
    let script = Script {
        compiled: None,
        readings: Default::default(),
        events: Default::default(),
        sha256: "cd".repeat(32),
        lines: vec![
            Line {
                id: "L1".into(),
                line_number: 1,
                kind: LineKind::Dialogue("はじめ".into()),
            },
            Line {
                id: "L2".into(),
                line_number: 2,
                kind: LineKind::Dialogue("つぎ".into()),
            },
        ],
    };
    (Archive::fixture(raw), script)
}

fn ledger(binding: &SourceBinding, take2: Span) -> EditLedgerV3 {
    let clock = binding.clock();
    let points = [0, 50_000, 336_000, 504_000, take2[0], take2[1], 600_000]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .map(|frame| BoundaryPoint {
            id: id(format!("b{frame}")),
            frame: clock.at(frame).unwrap(),
            origin: BoundaryOrigin::CandidateEdge,
        })
        .collect();
    let keep = |order, line| SegmentKindV3::Use {
        order: Some(order),
        attenuation_db: None,
        lines: vec![id(line)],
        performance_lines: vec![],
        note: None,
    };
    let wait = || SegmentKindV3::Drop {
        reason: DropReasonV3::Wait,
        content: None,
        heard: None,
        replaced_by: None,
        in_place: false,
        lines: vec![],
        performance_lines: vec![],
        note: None,
    };
    let segments = [
        (0, 50_000, keep(1, "L1")),
        (50_000, take2[0], wait()),
        (take2[0], take2[1], keep(2, "L2")),
        (take2[1], 600_000, wait()),
    ]
    .into_iter()
    .map(|(start, end, kind)| SegmentV3 {
        id: id(format!("segment-{start}-{end}")),
        start: id(format!("b{start}")),
        end: id(format!("b{end}")),
        kind,
    })
    .collect();
    EditLedgerV3::new(
        binding.clone(),
        None,
        BoundaryCatalog::new(binding, points).unwrap(),
        segments,
        Vec::new(),
    )
    .unwrap()
}

#[test]
fn a_clean_take_two_uses_recovered_ranges_without_a_dialogue_outside_finding() {
    let (mut archive, script) = evidence_fixture();
    let clock = archive.source.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    archive.asr = vec![SourceAsrSegment {
        asr_index: 0,
        id: "asr-1".into(),
        range: range(408_000, 504_000),
        text: "無駄です".into(),
        dialogue_id: Some("L2".into()),
        raw_dialogue_id: Some("L2".into()),
        position_verified: true,
    }];
    let recovered = range(336_000, 504_000);
    archive.dialogue_positions = BTreeMap::from([
        ("L1".into(), vec![range(0, 50_000)]),
        ("L2".into(), vec![range(408_000, 504_000)]),
    ]);
    let ranges = archive
        .v3_dialogue_ranges(&script, &Default::default())
        .unwrap();
    assert!(!ranges[&id("L2")].contains(&recovered));

    archive
        .dialogue_positions
        .get_mut("L2")
        .unwrap()
        .push(recovered);
    let ranges = archive
        .v3_dialogue_ranges(&script, &Default::default())
        .unwrap();
    let evidence = CheckEvidence {
        dialogue_lines: vec![id("L1"), id("L2")],
        dialogue_ranges: ranges,
        performance_lines: vec![],
        script_lines: vec![],
        audible_spans: DisjointSpans::empty(clock),
        non_quiet_drop_segments: Default::default(),
        loud_splice_edges: Default::default(),
        marker_points: vec![],
        known_clips: None,
        drop_proofs: BTreeMap::new(),
    };
    let clean = check_ledger(&ledger(&archive.source, [336_000, 504_000]), &evidence).unwrap();
    assert!(
        !clean
            .findings
            .iter()
            .any(|finding| matches!(finding, CheckFinding::DialogueLineOutsideUse { .. })),
        "{:?}",
        clean.findings
    );
    let unrelated = check_ledger(&ledger(&archive.source, [100_000, 200_000]), &evidence).unwrap();
    assert!(unrelated.findings.iter().any(|finding| matches!(
        finding,
        CheckFinding::DialogueLineOutsideUse { line_id, .. } if line_id == &id("L2")
    )));
    assert!(unrelated.is_blocking());
}

#[test]
fn old_catalogs_default_to_local_v2_and_other_methods_are_rejected() {
    let map = Map {
        schema: SCHEMA.into(),
        work_id: "synthetic".into(),
        track_id: "Tr1".into(),
        analysis_id: "a".repeat(64),
        snapshot_sha256: "b".repeat(64),
        valley_method: audio::ValleyMethod::LocalV2,
        source: super::Source {
            source_id: "source".into(),
            sha256: "c".repeat(64),
            clock_id: 7,
            sample_rate: 48_000,
            frame_count: 1,
        },
        marker: None,
        boundaries: vec![],
        audible_spans: vec![],
        marker_points: vec![],
        dialogue_lines: vec![],
        performance_lines: vec![],
        takes: vec![],
        short_clips: vec![],
        chapters: vec![],
        draft_edit: DRAFT.into(),
        decision_points: vec![],
        activity_boundaries: false,
    };
    let mut value = serde_json::to_value(&map).unwrap();
    assert_eq!(value["valley_method"], "local_v2");
    value.as_object_mut().unwrap().remove("valley_method");
    let defaulted: Map = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(defaulted.valley_method, audio::ValleyMethod::LocalV2);
    value["valley_method"] = serde_json::json!("legacy");
    assert!(serde_json::from_value::<Map>(value).is_err());
    let mut invalid = serde_json::to_value(map).unwrap();
    invalid["valley_method"] = serde_json::json!("unknown");
    assert!(serde_json::from_value::<Map>(invalid).is_err());
}

#[test]
fn take_groups_populate_dialogue_ranges_without_verified_asr_positions() {
    use otohane_plan::discovery::{CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput};
    let (mut archive, script) = evidence_fixture();
    let clock = archive.source.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    archive.discovery.candidates = vec![
        CandidateInput {
            id: "t1".into(),
            start: 100_000,
            end: 200_000,
        },
        CandidateInput {
            id: "t2".into(),
            start: 300_000,
            end: 400_000,
        },
    ];
    archive.discovery.candidate_groups = vec![DiscoveryGroupInput {
        id: "group-take-L2".into(),
        kind: DiscoveryGroupKindInput::Take {
            dialogue_id: "L2".into(),
            candidate_ids: vec!["t1".into(), "t2".into()],
        },
    }];
    archive.dialogue_positions = BTreeMap::from([("L1".into(), vec![range(0, 50_000)])]);
    let ranges = archive
        .v3_dialogue_ranges(&script, &Default::default())
        .unwrap();
    assert_eq!(
        ranges[&id("L2")],
        vec![
            range(100_000, 200_000),
            range(200_000, 300_000),
            range(300_000, 400_000),
        ]
    );
}

#[test]
fn mid_line_retake_gap_bridges_only_without_intervening_lines() {
    let (mut archive, script) = evidence_fixture();
    let clock = archive.source.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    archive.dialogue_positions = BTreeMap::from([
        ("L1".into(), vec![range(150_000, 180_000)]),
        (
            "L2".into(),
            vec![range(50_000, 100_000), range(200_000, 250_000)],
        ),
    ]);
    let ranges = archive
        .v3_dialogue_ranges(&script, &Default::default())
        .unwrap();
    assert_eq!(
        ranges[&id("L2")],
        vec![range(50_000, 100_000), range(200_000, 250_000)]
    );
}

pub(crate) struct MultiSpeakerFixture {
    pub root: tempfile::TempDir,
    pub analysis_dir: PathBuf,
}

fn write_pcm24_tone_wav(path: &Path, rate: u32, frames: i64, tone: [i64; 2]) -> io::Result<()> {
    use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};
    let mut bytes = pcm24_wave_header(frames as u64, rate, 1).map_err(invalid)?;
    let mut samples = Vec::with_capacity(frames as usize);
    let freq = 440.0 * std::f64::consts::TAU / f64::from(rate);
    for frame in 0..frames {
        let sample = if tone[0] <= frame && frame < tone[1] {
            0.25 * (freq * frame as f64).sin()
        } else {
            0.0
        };
        samples.push(sample);
    }
    append_pcm24(&samples, &mut bytes);
    bytes.extend_from_slice(riff_padding(frames as u64 * 3));
    fs::write(path, bytes)
}

fn synthetic_asr_observation(
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    segments: &[([i64; 2], &str)],
) -> io::Result<otohane_plan::observation::Observation> {
    use otohane_plan::{
        observation::{
            AsrPositionEvidence, AsrSegment, AsrTranscript, MethodIdentity, MethodIdentityInput,
            Observation, ObservationInput, ObservationOrigin, ObservationState, ObservationSubject,
            ObservationValue,
        },
        snapshot::{AudioRole, VersionedContent},
    };
    let clock = snapshot.bundle().clock();
    let extent = snapshot.bundle().extent();
    let hash = snapshot.identity();
    let version = VersionedContent::new("synthetic".into(), "v1".into(), hash).map_err(invalid)?;
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: version.clone(),
        runtime: version,
        parameters: BTreeMap::new(),
        parameters_hash: hash,
        models: BTreeMap::new(),
        provider: "synthetic-replay".into(),
    })
    .map_err(invalid)?;
    let mut parsed_segments = Vec::with_capacity(segments.len());
    for &([start, end], text) in segments {
        parsed_segments.push(AsrSegment {
            range: SourceRange::from_values(clock, start, end).map_err(invalid)?,
            text: text.to_owned(),
            position: AsrPositionEvidence::ProviderVerified,
        });
    }
    let transcript = AsrTranscript {
        segments: parsed_segments,
        coverage: DisjointSpans::new(clock, vec![extent]).map_err(invalid)?,
        unaligned: Vec::new(),
        unplaced_ranges: Some(DisjointSpans::empty(clock)),
    };
    let media_id = snapshot
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("missing edit audio"))?
        .media()
        .id()
        .clone();
    Observation::new(
        ObservationInput {
            acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                method,
                origin: ObservationOrigin::Replay { cache_key: hash },
                provenance: None,
            }),
            id: "asr-synthetic".into(),
            snapshot_id: hash,
            subject: ObservationSubject {
                role: AudioRole::Edit,
                media_id: Some(media_id),
                range: extent,
            },
            state: ObservationState::Observed(ObservationValue::Asr(transcript)),
        },
        snapshot,
    )
    .map_err(invalid)
}

pub(in crate::commands) fn multi_speaker_fixture(
    asr_a: &[([i64; 2], &str)],
    asr_b: &[([i64; 2], &str)],
) -> io::Result<MultiSpeakerFixture> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    fs::write(
        dir.join("script.yaml"),
        "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - id: b0001\n    kind: utterance\n    speaker: a\n    text: はじめのことばです\n  - id: b0002\n    kind: utterance\n    speaker: b\n    text: つぎのことばです\n",
    )?;
    fs::write(
        dir.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {name: A}\n  b: {name: B}\nscript: script.yaml\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: a.wav, reference_lufs: -24}\n      b: {edit: b.wav, reference_lufs: -24}\n",
    )?;
    analyze_lanes(root, [asr_a, asr_b])
}
fn analyze_lanes(
    root: tempfile::TempDir,
    rows: [&[([i64; 2], &str)]; 2],
) -> io::Result<MultiSpeakerFixture> {
    let dir = root.path();
    let rate = 48_000u32;
    let frames = 4 * i64::from(rate);
    write_pcm24_tone_wav(&dir.join("a.wav"), rate, frames, [48_000, 96_000])?;
    write_pcm24_tone_wav(&dir.join("b.wav"), rate, frames, [48_000, 96_000])?;
    let work = Work::load(dir)?;
    let paths = crate::pass::destinations::WorkPaths::from_work(&work);
    let analysis_dir = paths.analysis_dir("Tr1", None);
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == "Tr1")
        .ok_or_else(|| invalid("missing Tr1"))?;
    let ctx = otohane_io::work::PreparationContext::discover();
    for (lane, asr_rows) in track.lanes().into_iter().zip(rows) {
        let prepared = work.prepare_lane(
            &lane,
            otohane_io::work::PrepareOptions {
                clock_id: 7,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
            &ctx,
        )?;
        let asr = synthetic_asr_observation(&prepared.snapshot, asr_rows)?;
        let clock = prepared.snapshot.bundle().clock();
        let lane_dir = analysis_dir.join(crate::util::project_component(&lane.project_id).as_ref());
        let id = crate::pass::analyze_loaded_pcm(
            &prepared,
            &crate::pass::observe_loaded_pcm(&prepared, &work)?,
            crate::pass::AnalysisInputs {
                asr: &asr,
                protected: &DisjointSpans::empty(clock),
                confirmed_clean: None,
                local: None,
            },
            &lane_dir,
        )?;
        crate::util::write_json(&lane_dir.join("latest.json"), &id.to_hex())?;
    }
    Ok(MultiSpeakerFixture { root, analysis_dir })
}

#[test]
fn multi_speaker_map_without_speaker_writes_all_lanes_without_escaping() {
    let fixture = multi_speaker_fixture(
        &[([48_000, 96_000], "はじめのことばです")],
        &[([48_000, 96_000], "つぎのことばです")],
    )
    .expect("multi_speaker_fixture");
    let batch_out = fixture.root.path().join("maps");
    let report = super::run(MapArguments {
        speaker: None,
        work: fixture.root.path().to_path_buf(),
        track: "Tr1".into(),
        analysis: Some(fixture.analysis_dir.clone()),
        out: Some(batch_out.clone()),
    })
    .expect("batch map");
    assert_eq!(report["schema"], serde_json::json!("otohane.map.batch.v1"));
    assert_eq!(report["speakers"], serde_json::json!(["a", "b"]));
    for speaker in ["a", "b"] {
        let manifest_path = batch_out.join(speaker).join(MANIFEST);
        assert!(
            manifest_path.is_file(),
            "missing {}",
            manifest_path.display()
        );
        assert!(!manifest_path.display().to_string().contains("%3A"));
        assert!(batch_out.join(speaker).join(DRAFT).is_file());
        assert_eq!(
            report["voices"][speaker]["speaker"],
            serde_json::json!(speaker)
        );
    }

    let single_out = fixture.root.path().join("map-a");
    let single = super::run(MapArguments {
        speaker: Some("a".into()),
        work: fixture.root.path().to_path_buf(),
        track: "Tr1".into(),
        analysis: Some(fixture.analysis_dir),
        out: Some(single_out.clone()),
    })
    .expect("single map");
    assert_eq!(single["schema"], serde_json::json!(SCHEMA));
    assert!(single_out.join(MANIFEST).is_file());
}

pub(crate) fn u2m_multi_speaker_fixture() -> io::Result<MultiSpeakerFixture> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    fs::write(
        dir.join("script.txt"),
        "トラック1：挨拶\n葵：はじめのことばです\n凛：つぎのことばです\n",
    )?;
    fs::write(
            dir.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {name: 葵}\n  b: {name: 凛}\nscript: script.txt\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: a.wav, reference_lufs: -24}\n      b: {edit: b.wav, reference_lufs: -24}\n",
        )?;
    analyze_lanes(
        root,
        [
            &[([48000, 96000], "はじめのことばです")],
            &[([48000, 96000], "つぎのことばです")],
        ],
    )
}

#[test]
fn map_uses_work_paths_defaults_when_analysis_and_out_omitted() {
    let fixture = multi_speaker_fixture(
        &[([48_000, 96_000], "はじめのことばです")],
        &[([48_000, 96_000], "つぎのことばです")],
    )
    .expect("multi_speaker_fixture");
    let report = run(MapArguments {
        speaker: None,
        work: fixture.root.path().to_path_buf(),
        track: "Tr1".into(),
        analysis: None,
        out: None,
    })
    .expect("map with WorkPaths defaults");
    assert_eq!(report["schema"], serde_json::json!("otohane.map.batch.v1"));
    let default_map = fixture
        .root
        .path()
        .join("build")
        .join("tracks")
        .join("Tr1")
        .join("map");
    assert!(default_map.join("a").join(MANIFEST).is_file());
    assert!(default_map.join("b").join(MANIFEST).is_file());
}

#[test]
fn map_and_propose_lane_support_multi_speaker_u2m_txt_scripts() {
    let MultiSpeakerFixture { root, analysis_dir } =
        u2m_multi_speaker_fixture().expect("u2m fixture");
    let dir = root.path();
    let work = Work::load(dir).expect("load u2m work");
    let track = work.tracks.iter().find(|t| t.name == "Tr1").expect("Tr1");

    let batch_out = dir.join("u2m-maps");
    let report = run(MapArguments {
        speaker: None,
        work: dir.to_path_buf(),
        track: "Tr1".into(),
        analysis: None,
        out: Some(batch_out.clone()),
    })
    .expect("batch map u2m txt");
    assert_eq!(report["speakers"], serde_json::json!(["a", "b"]));

    let single_out = dir.join("u2m-map-a");
    let single = run(MapArguments {
        speaker: Some("a".into()),
        work: dir.to_path_buf(),
        track: "Tr1".into(),
        analysis: None,
        out: Some(single_out.clone()),
    })
    .expect("single map u2m txt");
    assert_eq!(single["schema"], serde_json::json!(SCHEMA));

    let lane_a = track.lanes().into_iter().next().expect("lane a");
    let proposal = propose_lane(
        &work,
        &lane_a,
        &analysis_dir,
        Some(&single_out.join(MANIFEST)),
        None,
    )
    .expect("propose_lane u2m txt");
    assert_eq!(proposal.unadopted, 0);
}
