use crate::support::{
    asset, gap_drops, os_args, prepare_catalog, recorded_asset, recorded_tracks, script_line,
    voice_edit, write_config, write_json, write_wav, Fixture, JsonFields, FRAMES,
};
use otohane_io::work::PreparedTrack;
use otohane_plan::edit_v3::{DropReasonV3, ReadyEditLedgerV3, SeAnchorRole};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

pub(crate) const SE_LABELS: &str = "loop: {asset: effect, source_start_s: 0, source_end_s: 0.4, gain_db: -25, after_voice_gap_s: 0.05, end_post_roll_s: 0.2}
fast: {asset: effect, source_start_s: 0, source_end_s: 0.4, gain_db: -25, end_post_roll_s: 0.2}
accent:
  end_post_roll_s: 0.2
  patterns:
    - layers:
        - {asset: accent, source_start_s: 0, source_end_s: 0.4, at_s: 0, gain_db: -30}
";

pub(super) fn write_se_recording(
    work: &Path,
    segments: Value,
    asset_ids: &[&str],
    soundcraft: &Path,
    protected: &[[i64; 2]],
) {
    let assets: Vec<_> = asset_ids
        .iter()
        .map(|id| recorded_asset(work, id, &work.join(format!("{id}.wav")), FRAMES))
        .collect();
    let mut inputs = recorded_tracks(
        work,
        soundcraft,
        "synthetic",
        "recorded-asr.json",
        &["Tr1"],
        segments,
        FRAMES,
    );
    inputs["tracks"]["Tr1"]["protected"] = json!(protected);
    inputs["catalog"] = json!("catalog.json");
    inputs["assets"] = json!(assets);
    write_json(work.join("recording.json"), &inputs);
}

pub(super) fn se_fixture(switch: bool) -> Fixture {
    se_fixture_inner(switch, None, false)
}

pub(super) fn se_catalog(work: &Path) -> Vec<otohane_io::se::CatalogEntry> {
    ["effect", "accent"]
        .map(|id| asset(work, id, FRAMES))
        .into()
}

pub(crate) fn se_prepared(work: &Path) -> PreparedTrack {
    prepare_catalog(work, "Tr1", "synthetic", Some(&se_catalog(work)))
}

pub(super) fn track_settings(work: &Path) -> impl Fn(&str) {
    let file = work.join("otohane.yaml");
    let base = fs::read_to_string(&file).unwrap();
    move |settings| {
        let track = format!("tracks:\n  - track: Tr1\n{settings}");
        fs::write(&file, base.replace("tracks: [Tr1]", &track)).unwrap();
    }
}

pub(super) fn set_placement_gain(work: &Path, placement: &str, gain: f64) {
    track_settings(work)(&format!(
        "    se_gain_adjustments_db: {{'{placement}': {gain}}}"
    ));
}

pub(super) fn write_se_config(work: &Path, tracks: &str, delivery: bool) {
    let audio = if delivery {
        "{edit: edit.wav, delivery: center.wav}"
    } else {
        "{edit: edit.wav}"
    };
    write_config(work, tracks, audio, "se_labels: labels.yaml\n");
}

pub(super) fn se_fixture_inner(
    switch: bool,
    gain: Option<(usize, f64)>,
    delivery: bool,
) -> Fixture {
    se_fixture_with_labels(
        switch,
        gain,
        delivery,
        write_wav,
        SE_LABELS,
        "[SE: accent]\n",
    )
}

pub(crate) fn se_fixture_with_labels(
    switch: bool,
    gain: Option<(usize, f64)>,
    delivery: bool,
    write_edit: impl FnOnce(&Path, bool, f64, i64),
    labels: &str,
    one_shots: &str,
) -> Fixture {
    Fixture::with_transcript(
        false,
        false,
        48_960,
        write_edit,
        move |work| {
            write_se_config(work, "tracks: [Tr1]", delivery);
            if delivery {
                crate::support::write_frames(&work.join("center.wav"), 1, FRAMES, |frame| {
                    (((frame % 48) as f64 / 48.0 * std::f64::consts::TAU).sin() * 100.0) as i16
                });
            }
            fs::write(
                work.join("script.txt"),
                format!(
                    "はじめのことばです\n[SE: loop、以降]\n{one_shots}さかながゆうやけにおよぐ\n[SE: loop 停止]\n{}おわりのしらせです\n{}",
                    if switch { "[SE: fast、以降]\n" } else { "" },
                    if switch { "[SE: fast 停止]\n" } else { "" }
                ),
            )
            .unwrap();
            if let Some((line_number, db)) = gain {
                let script = otohane_io::script::Script::load(&work.join("script.txt")).unwrap();
                let line = script
                    .lines
                    .iter()
                    .find(|line| line.line_number == line_number)
                    .unwrap();
                set_placement_gain(work, &format!("se:{}:0", line.id), db);
            }
            fs::write(work.join("labels.yaml"), labels).unwrap();
            fs::write(work.join("catalog.json"), "local synthetic catalog").unwrap();
            for (id, amplitude) in [("effect", 2_000.0), ("accent", 2_001.0)] {
                write_wav(&work.join(format!("{id}.wav")), false, amplitude, 48_960);
            }
            let vocabulary: Vec<_> = se_catalog(work)
                .iter()
                .map(|entry| {
                    json!({"mode":"continuous","asset":entry.id,"asset_sha256":entry.sha256,
                    "source_start_s":0,"source_end_s":0.4,"thing":"bell","action":entry.id})
                })
                .collect();
            fs::write(
                work.join("vocabulary.yaml"),
                json!({
                    "schema":"biz.se-vocabulary.v1","items":vocabulary,
                })
                .to_string(),
            )
            .unwrap();
            se_prepared(work)
        },
        ["はじめのことばです", "おわりのしらせです"],
        &[(144_000, 146_400), (147_360, 148_320), (149_280, 150_240)],
    )
}

pub(super) fn selected_edit(
    track: &PreparedTrack,
    archive: &otohane_io::analysis::AnalysisArtifact,
    shorten: bool,
    frames: &[(usize, i64)],
) -> ReadyEditLedgerV3 {
    use otohane_io::script::{CueMode, LineKind};

    let anchors = frames
        .iter()
        .map(|&(line_number, frame)| {
            let line = script_line(track, line_number);
            let LineKind::Se { mode, .. } = &line.kind else {
                panic!("expected SE cue")
            };
            let role = match mode {
                CueMode::OneShot => SeAnchorRole::Point,
                CueMode::Start => SeAnchorRole::Start,
                CueMode::Stop => SeAnchorRole::Stop,
            };
            (line.id.as_str(), frame, role)
        })
        .collect::<Vec<_>>();
    let drops = if shorten {
        gap_drops(archive, DropReasonV3::Wait)
    } else {
        vec![]
    };
    voice_edit(archive, &drops, &anchors)
}

pub(super) const SE_ANCHORS: [(usize, i64); 3] = [(2, 10_000), (3, 12_000), (5, 42_000)];

pub(super) fn analyze_selected_se(
    fixture: &Fixture,
    asr: &otohane_plan::observation::Observation,
) -> (
    otohane_plan::snapshot::ContentHash,
    otohane_io::analysis::AnalysisArtifact,
) {
    let clock = fixture.track.snapshot.source_binding().clock();
    let protected = fixture
        .protected
        .union(
            &DisjointSpans::new(
                clock,
                vec![SourceRange::from_values(clock, 5_040, 6_960).unwrap()],
            )
            .unwrap(),
        )
        .unwrap();
    let empty = DisjointSpans::empty(clock);
    fixture.analyze(
        asr,
        &fixture.envelope,
        &fixture.audible,
        &protected,
        Some(&empty),
    )
}

pub(super) fn archive_selected_se(
    fixture: &Fixture,
    asr: &otohane_plan::observation::Observation,
) -> (
    otohane_plan::snapshot::ContentHash,
    otohane_io::analysis::AnalysisArtifact,
    BTreeMap<usize, String>,
) {
    let ids = SE_ANCHORS
        .iter()
        .map(|&(number, _)| {
            let line = script_line(&fixture.track, number);
            (number, line.id.clone())
        })
        .collect();
    let (analysis_id, archive) = analyze_selected_se(fixture, asr);
    (analysis_id, archive, ids)
}

pub(super) fn placement_cue(id: &str) -> &str {
    id.strip_prefix("se:")
        .and_then(|id| id.rsplit_once(':'))
        .map_or(id, |(cue, _)| cue)
}

pub(super) fn mint_source_edge(
    cli: &impl Fn(&str, &[&OsStr], i32) -> Value,
    analysis: &Path,
    track: &str,
    frame: i64,
    ledger: &mut Value,
) -> Value {
    let range = format!("{}:{}", frame, frame + 960);
    let report = cli(
        "probe",
        &os_args![
            "--track",
            track,
            "--from",
            "source",
            "--analysis",
            analysis,
            "--range",
            &range,
            "--mint"
        ],
        0,
    );
    let mint = &report["mint"];
    ledger["boundaries"].rows_mut().push(json!({
        "id": mint["id"], "frame": mint["frame"], "origin": "minted",
    }));
    mint["id"].clone()
}
