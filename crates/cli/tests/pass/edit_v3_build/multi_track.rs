use super::fixtures::{accept_se_reviews_at, Case, FIRST, SECOND};
use crate::support::{
    build_report, mutate_json, public_cli, public_report, read_json as read, JsonFields,
};
use otohane_io::snapshot::hash_path;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn multi_track_runner_reuses_checks_and_updates_all_approvals_atomically() {
    let case = Case::with_review_levels();
    let build_args = [
        "--analysis",
        "analysis",
        "--edit",
        "edit-{n}.json",
        "--map",
        "maps",
        "--drop-heard",
        "facts-{n}.json",
    ];
    let metrics_path = case.root.path().join("cache-metrics.json");
    let mut command = case.command();
    command.env("OTOHANE_TEST_CACHE_METRICS", &metrics_path);
    let args = build_args.iter().map(OsStr::new).collect::<Vec<_>>();
    let built = public_report(
        public_cli(command, case.root.path(), case.root.path(), "build", &args),
        "build",
        2,
    );
    assert_eq!(built["tracks"].rows().len(), 2);
    let metrics: Value = read(&metrics_path);
    assert_eq!(metrics["edit_check_computations"], 2, "{built}");
    assert_eq!(metrics["edit_check_cache_hits"], 2, "{built}");
    assert_eq!(metrics["preparation_hash_calls"], 4);

    for n in 1usize..=2 {
        let artifact = PathBuf::from(built["tracks"][n - 1]["artifacts"][0].text());
        case.record_script_match_for(
            &format!("Tr{n}"),
            &build_report(&artifact),
            &[(2, FIRST), (5, SECOND)],
            5.5,
        );
    }
    let built = case.cli("build", &build_args, 2);
    let mut reports = Vec::new();
    for n in 1usize..=2 {
        let artifact = PathBuf::from(built["tracks"][n - 1]["artifacts"][0].text());
        let report_path = artifact.join("build-report.json");
        let receipt = read(&report_path);
        accept_se_reviews_at(&case.ledger(n as u32), &receipt);
        reports.push(report_path);
    }
    let report_args = [
        "--build-report",
        reports[0].to_str().unwrap(),
        "--build-report",
        reports[1].to_str().unwrap(),
        "--edit",
        "edit-{n}.json",
        "--drop-heard",
        "facts-{n}.json",
    ];
    let checked = case.cli("check", &report_args, 0);
    for n in 1usize..=2 {
        let receipt = read(&reports[n - 1]);
        let ledger = read(case.ledger(n as u32));
        assert!(receipt["acceptance"].is_object());
        assert_eq!(
            receipt["acceptance"]["verdict"]["answers"],
            ledger["accepted_findings"]
        );
        let single = case.cli(
            "check",
            &[
                "--track",
                &format!("Tr{n}"),
                "--build-report",
                reports[n - 1].to_str().unwrap(),
                "--edit",
                &format!("edit-{n}.json"),
                "--drop-heard",
                &format!("facts-{n}.json"),
            ],
            0,
        );
        assert_eq!(checked["tracks"][n - 1], single["tracks"][0]);
    }

    let accepted = (1usize..=2)
        .map(|n| read(case.ledger(n as u32))["accepted_findings"].clone())
        .collect::<Vec<_>>();
    for n in 1usize..=2 {
        mutate_json(&case.ledger(n as u32), |edit| {
            edit["accepted_findings"] = json!([])
        });
    }
    let removed = case.cli("check", &report_args, 2);
    assert_eq!(removed["tracks"].rows().len(), 2);
    for n in 1usize..=2 {
        mutate_json(&case.ledger(n as u32), |edit| {
            edit["accepted_findings"] = accepted[n - 1].clone()
        });
    }
    let warm = case.cli("check", &report_args, 0);

    let cold_root = case.root.path().join("cold-temp-root");
    fs::create_dir(&cold_root).unwrap();
    let mut cold = case.command();
    cold.env("OTOHANE_TEMP_ROOT", &cold_root);
    let args = report_args.iter().map(OsStr::new).collect::<Vec<_>>();
    let cold = public_report(
        public_cli(cold, case.root.path(), case.root.path(), "check", &args),
        "check with a cold observation cache",
        0,
    );
    assert_eq!(cold, warm);

    let hashes =
        |dir: &Path| ["timeline.json", "mix.wav"].map(|name| hash_path(&dir.join(name)).unwrap());
    let expected_artifacts: Vec<_> = reports
        .iter()
        .map(|report| hashes(report.parent().unwrap()))
        .collect();
    let rebuilt = case.cli("build", &build_args, 0);
    for n in 1usize..=2 {
        assert_eq!(
            rebuilt["tracks"][n - 1]["artifacts"],
            built["tracks"][n - 1]["artifacts"]
        );
        let artifact = PathBuf::from(rebuilt["tracks"][n - 1]["artifacts"][0].text());
        assert_eq!(
            fs::read(artifact.join("build-report.json")).unwrap(),
            fs::read(&reports[n - 1]).unwrap()
        );
        assert_eq!(hashes(&artifact), expected_artifacts[n - 1]);
    }

    let mix = PathBuf::from(built["tracks"][1]["artifacts"][0].text()).join("mix.wav");
    let original = fs::read(&mix).unwrap();
    let mut tampered = original.clone();
    tampered.push(0);
    fs::write(&mix, tampered).unwrap();
    let invalid = case.cli("check", &report_args, 4);
    assert!(invalid["tracks"]
        .rows()
        .iter()
        .any(|track| { track["reasons"].has_row("kind", &json!("invalid_report")) }));
    fs::write(&mix, original).unwrap();
}
