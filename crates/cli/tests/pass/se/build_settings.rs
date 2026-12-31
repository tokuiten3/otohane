use super::fixtures::{
    archive_selected_se, se_fixture_inner, se_prepared, selected_edit, set_placement_gain,
    SE_ANCHORS,
};
use crate::support::{binary, build_report, load_edit, replace_text, JsonFields};
use otohane_cli::pass;
use otohane_cli::workflow::{OutcomeReason, WorkflowError};
use otohane_io::work::PreparedTrack;
use serde_json::Value;
use std::path::Path;

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn build_only_settings_reuse_analysis_but_rebuild_and_stale_the_previous_build() {
    let binary = binary();
    let fixture = se_fixture_inner(false, None, true);
    let work = fixture.root.path();
    let (analysis_id, archive, ids) = archive_selected_se(&fixture, &fixture.asr);
    let ready = selected_edit(&fixture.track, &archive, true, &SE_ANCHORS);
    let finish = |track: &PreparedTrack, output: &Path, active: Option<&Path>| {
        fixture
            .pass(&binary)
            .track(track)
            .analysis(analysis_id)
            .output(output)
            .build(&active.map_or_else(|| ready.clone(), load_edit))
    };
    let status = |track: &PreparedTrack, output: &Path, active: &Path, build_id| {
        fixture
            .pass(&binary)
            .track(track)
            .analysis(analysis_id)
            .output(output)
            .check(active, build_id, false)
    };

    let net_gain = |report: &Value, id: &str| {
        report["se_projection"]["placement_sources"][id]["net_gain_db"].number()
    };

    let first = finish(&fixture.track, &fixture.output, None).unwrap();
    let build_a = first.build_id.unwrap();
    let path_a = first.artifact.unwrap();
    let active = path_a.join("edit.json");
    let report_a = build_report(&path_a);
    assert_eq!(
        report_a["build_settings_sha256"].text(),
        fixture.track.build_settings_sha256.to_hex()
    );
    let loop_id = format!("se:{}:0", ids[&2]);
    let accent_id = format!("se:{}:0", ids[&3]);
    let common = report_a["gain"]["common_gain_db"].number();
    for (id, expected) in [(&loop_id, common - 25.0), (&accent_id, common - 30.0)] {
        let actual = net_gain(&report_a, id);
        assert!(
            (actual - expected).abs() < 1e-9,
            "{id}: {actual} != {expected}"
        );
    }
    let config = work.join("otohane.yaml");
    let labels = work.join("labels.yaml");
    set_placement_gain(work, &accent_id, 4.0);
    replace_text(
        &labels,
        "gain_db: -25, after_voice_gap_s: 0.05, end_post_roll_s: 0.2",
        "gain_db: -20, after_voice_gap_s: 0.10, end_post_roll_s: 0.25",
    );
    let gained = se_prepared(work);
    assert_eq!(
        gained.snapshot.identity(),
        fixture.track.snapshot.identity()
    );
    assert_ne!(
        gained.build_settings_sha256,
        fixture.track.build_settings_sha256
    );
    let second = finish(&gained, &fixture.output, Some(&active)).unwrap();
    let build_b = second.build_id.unwrap();
    let path_b = second.artifact.unwrap();
    assert_ne!(build_b, build_a);
    let report_b = build_report(&path_b);
    assert_eq!(
        report_b["build_settings_sha256"].text(),
        gained.build_settings_sha256.to_hex()
    );
    assert_ne!(report_b["timeline_sha256"], report_a["timeline_sha256"]);
    for (id, expected) in [(&loop_id, common - 20.0), (&accent_id, common - 30.0 + 4.0)] {
        let actual = net_gain(&report_b, id);
        assert!(
            (actual - expected).abs() < 1e-9,
            "{id}: {actual} != {expected}"
        );
    }
    let stale = status(&gained, &fixture.output, &active, build_a).unwrap();
    assert_eq!(stale.status.exit_code(), 2);
    assert_eq!(stale.reasons, vec![OutcomeReason::StaleInputs]);
    let current = status(&gained, &fixture.output, &active, build_b).unwrap();
    assert_eq!(current.artifact.as_deref(), Some(path_b.as_path()));

    replace_text(
        &config,
        "output: output",
        "recording: {mute: []}\noutput: output",
    );
    let muted = se_prepared(work);
    assert_eq!(muted.snapshot.identity(), gained.snapshot.identity());
    let now_stale = status(&muted, &fixture.output, &active, build_b).unwrap();
    assert_eq!(now_stale.reasons, vec![OutcomeReason::StaleInputs]);
    let third = finish(&muted, &fixture.output, Some(&active)).unwrap();
    let build_c = third.build_id.unwrap();
    let path_c = third.artifact.unwrap();
    assert_ne!(build_c, build_b);
    let report_c = build_report(&path_c);
    assert_eq!(report_c["timeline_sha256"], report_b["timeline_sha256"]);

    replace_text(&config, "output: output", "output: moved");
    let relocated = se_prepared(work);
    let moved = otohane_io::work::Work::load(work).unwrap().output;
    let fourth = finish(&relocated, &moved, Some(&active)).unwrap();
    let path_d = fourth.artifact.unwrap();
    assert_eq!(fourth.build_id, Some(build_c));
    assert!(path_d.starts_with(&moved), "{path_d:?}");

    replace_text(
        &labels,
        "gain_db: -20, after_voice_gap_s: 0.10, end_post_roll_s: 0.25",
        "gain_db: -20, after_voice_gap_s: 0.10, end_post_roll_s: 0.25, allow_nonverbal_overlap: true",
    );
    let changed = se_prepared(work);
    assert_ne!(
        changed.snapshot.identity(),
        fixture.track.snapshot.identity()
    );
    let error = finish(&changed, &moved, Some(&active)).unwrap_err();
    assert!(matches!(
        error,
        pass::VoicePassError::Workflow(WorkflowError::StaleSnapshot)
    ));
    assert_eq!(error.status().exit_code(), 4);
    println!("label gain/timing and track gain kept the archive, rebuilt with new IDs and stale old ID; delivery mute changed the ID with the same IR; output moved under the same archive; allow_nonverbal_overlap invalidated the snapshot");
}
