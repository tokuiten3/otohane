use super::fixtures::{
    accept_se_reviews, build_artifact, build_with_se_review, Case, Scenario, BUILD_EDIT_ARGS,
    FIRST, HEARD_EDIT_ARGS, SECOND,
};
use crate::support::{
    build_report, os_args, public_cli, read_json as read, write_json as write, JsonFields,
};
use otohane_io::filesystem::{clone_or_copy, CopyStrategy};
use otohane_io::snapshot::hash_path;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn copied_build_verifies_with_external_publication_references() {
    fn copy_tree(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = destination.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                clone_or_copy(&entry.path(), &target, CopyStrategy::Auto).unwrap();
            }
        }
    }

    let case = Case::render_case(Scenario::PauseBounds);
    let scratch = tempfile::tempdir().unwrap();
    let decisions = scratch.path().join("edit/decisions/run");
    fs::create_dir_all(&decisions).unwrap();
    for file in [
        "analysis",
        "maps",
        "edit-1.json",
        "edit-2.json",
        "facts-1.json",
        "facts-2.json",
        "facts-1.receipts",
        "facts-2.receipts",
    ] {
        fs::rename(case.root.path().join(file), decisions.join(file)).unwrap();
    }
    let analysis = decisions.join("analysis");
    let edit = decisions.join("edit-{n}.json");
    let maps = decisions.join("maps");
    let facts = decisions.join("facts-{n}.json");
    let build = |code| {
        let result = case.cli(
            "build",
            &[
                "--track",
                "Tr1",
                "--analysis",
                analysis.to_str().unwrap(),
                "--edit",
                edit.to_str().unwrap(),
                "--map",
                maps.to_str().unwrap(),
                "--drop-heard",
                facts.to_str().unwrap(),
            ],
            code,
        );
        PathBuf::from(result["tracks"][0]["artifacts"][0].text())
    };
    let first = build(0);
    case.record_script_match(&build_report(&first), &[(1, FIRST), (3, SECOND)], 5.5);
    let built = build(0);
    let relative_build = built
        .strip_prefix(case.root.path().canonicalize().unwrap())
        .unwrap();
    let build_id = built.file_name().unwrap().to_str().unwrap();
    let state = "output/.otohane-v2/synthetic_Tr1.json";
    let reference = format!("output/.otohane-v2/builds/synthetic_Tr1/{build_id}.json");
    let original_refs = [state, &reference].map(|path| {
        let bytes = fs::read(case.root.path().join(path)).unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        for field in [
            &value["analysis_root"],
            &value["edit_ledger"],
            &value["edit"]["catalog"],
        ] {
            assert!(Path::new(field.text()).is_absolute(), "{value}");
        }
        bytes
    });
    let canonical = tempfile::tempdir().unwrap();
    let root = canonical.path();
    copy_tree(case.root.path(), root);
    copy_tree(&decisions, &root.join("edit/decisions/run"));
    let report = root.join(relative_build).join("build-report.json");
    let check = ["--track", "Tr1", "--build-report", report.to_str().unwrap()];
    let status = ["--track", "Tr1"];
    let run = |verb, args: &[&str], code| Case::cli_at(root, verb, args, code);

    write(analysis.join("synthetic_Tr1/latest.json"), &json!("other"));
    run("status", &status, 0);
    scratch.close().unwrap();
    case.root.close().unwrap();
    run("check", &check, 0);
    run("status", &status, 0);
    assert_eq!(
        Case::verify_complete_at(root, &root.join(relative_build), "verify")["build_id"],
        build_id
    );

    fs::rename(root.join("edit/decisions/run"), root.join("reorganized")).unwrap();
    let overrides = [
        "--analysis",
        "reorganized/analysis",
        "--edit",
        "reorganized/edit-{n}.json",
        "--map",
        "reorganized/maps",
        "--drop-heard",
        "reorganized/facts-{n}.json",
    ];
    run("check", &[check.as_slice(), &overrides].concat(), 0);
    run("status", &[status.as_slice(), &overrides].concat(), 0);
    let ledger = root.join("reorganized/edit-1.json");
    let mut different = read(&ledger);
    different["segments"][0]["note"] = json!("別の編集判断");
    write(&ledger, &different);
    let stale = run("check", &[check.as_slice(), &overrides].concat(), 2);
    assert_eq!(stale["tracks"][0]["reasons"][0]["kind"], "stale_inputs");
    for (path, original) in [state, &reference].into_iter().zip(original_refs) {
        assert_eq!(fs::read(root.join(path)).unwrap(), original);
    }
    fs::OpenOptions::new()
        .append(true)
        .open(root.join(relative_build).join("mix.wav"))
        .unwrap()
        .write_all(b"changed")
        .unwrap();
    run(
        "verify",
        &[check.as_slice(), &["--out", "invalid-mix"]].concat(),
        4,
    );
}

pub(super) fn accepted_se_levels_survive_work_relocation() {
    let (case, built) = build_with_se_review();
    let report = build_report(&built);
    accept_se_reviews(&case, &report);
    assert_eq!(case.build_artifact(0), built);
    let session = |build: &Path| {
        read(build.join("soundcraft/render-manifest.json"))["session_sha256"].clone()
    };
    let original_session = session(&built);
    let moved = tempfile::tempdir().unwrap();
    let root = moved.path().join("relocated");
    fs::rename(case.root.path(), &root).unwrap();
    Case::cli_at(&root, "status", &["--track", "Tr1"], 0);
    let reused = build_artifact(&Case::cli_at(&root, "build", BUILD_EDIT_ARGS, 0));
    assert_eq!(reused.file_name(), built.file_name());
    assert_eq!(session(&reused), original_session);
    fs::rename(root.join("output"), moved.path().join("original-output")).unwrap();

    let draft = [BUILD_EDIT_ARGS, &["--draft"]].concat();
    assert!(Case::cli_at(&root, "build", &draft, 0)["tracks"][0]["draft_mix_sha256"].is_string());
    let rebuilt = build_artifact(&Case::cli_at(&root, "build", BUILD_EDIT_ARGS, 0));
    assert_eq!(rebuilt.file_name(), built.file_name());
    assert_ne!(session(&rebuilt), original_session);
    let report_path = rebuilt.join("build-report.json");
    assert_eq!(read(&report_path)["checks"], report["checks"]);
    let check = [
        "--track",
        "Tr1",
        "--build-report",
        report_path.to_str().unwrap(),
    ];
    Case::cli_at(&root, "check", &check, 0);
    Case::cli_at(&root, "status", &["--track", "Tr1"], 0);
}

fn seal_measured_fixture(build: &Path, receipt: &Value) -> Vec<u8> {
    let report = build.join("build-report.json");
    fs::write(&report, serde_json::to_vec_pretty(receipt).unwrap()).unwrap();
    let seal = hash_path(&report).unwrap().to_hex().into_bytes();
    let seal_path = build.join("build-report.sha256");
    fs::write(&seal_path, &seal).unwrap();
    let manifest_path = build.join("render-manifest.json");
    let mut manifest = read(&manifest_path);
    manifest["build_id"] = receipt["build_id"].clone();
    let entry = manifest["entries"]
        .rows_mut()
        .iter_mut()
        .find(|entry| entry["name"] == "build-report.sha256")
        .unwrap();
    entry["entry"]["file"] = json!({
        "bytes": seal.len(),
        "sha256": hash_path(&seal_path).unwrap().to_hex(),
    });
    write(&manifest_path, &manifest);
    seal
}

pub(super) fn published_qc_verifies_across_executables_and_preserves_the_original_seal() {
    let (case, built) = build_with_se_review();
    let report_path = built.join("build-report.json");
    let check = [
        "--track",
        "Tr1",
        "--build-report",
        report_path.to_str().unwrap(),
    ];
    let update = [&check[..], HEARD_EDIT_ARGS].concat();
    let status = ["--track", "Tr1"];
    let mut receipt = read(&report_path);
    let other_binary = json!("a".repeat(64));
    assert_ne!(receipt["executable"]["binary_sha256"], other_binary);
    receipt["executable"]["binary_sha256"] = other_binary;
    let seal = seal_measured_fixture(&built, &receipt);
    for (verb, args) in [("status", status.as_slice()), ("check", check.as_slice())] {
        assert_eq!(
            case.cli(verb, args, 2)["tracks"][0]["reasons"],
            receipt["reasons"]
        );
    }

    accept_se_reviews(&case, &receipt);
    case.cli("check", &update, 0);
    let accepted = read(&report_path);
    assert!(accepted["acceptance"].is_object());
    assert_eq!(accepted["executable"], receipt["executable"]);
    for (field, value) in [("status", json!("incomplete")), ("executable", Value::Null)] {
        let mut tampered = accepted.clone();
        tampered[field] = value;
        write(&report_path, &tampered);
        for (verb, args) in [("status", status.as_slice()), ("check", check.as_slice())] {
            let result = case.cli(verb, args, 4);
            assert_eq!(result["tracks"][0]["reasons"][0]["kind"], "invalid_report");
        }
    }
    write(&report_path, &accepted);
    let ledger = case.ledger(1);
    let mut edit = read(&ledger);
    edit["accepted_findings"][0]["reason"] = json!("編集意図に沿うため受領");
    write(&ledger, &edit);
    assert_eq!(case.build_artifact(0), built);
    assert_eq!(fs::read(built.join("build-report.sha256")).unwrap(), seal);
    let rebuilt = read(&report_path);
    assert_eq!(rebuilt["executable"], receipt["executable"]);
    assert_eq!(
        rebuilt["acceptance"]["verdict"]["answers"],
        edit["accepted_findings"]
    );
    case.cli("check", &check, 0);
    case.cli("status", &status, 0);
}

pub(super) fn rebuild_restores_missing_report_from_another_executable() {
    let case = Case::render_case(Scenario::PauseBounds);
    let first = case.build_artifact(0);
    case.record_script_match(&build_report(&first), &[(1, FIRST), (3, SECOND)], 5.5);

    let current = Path::new(env!("CARGO_BIN_EXE_otohane"));
    let alternate = case.root.path().join("otohane-alternate");
    clone_or_copy(current, &alternate, CopyStrategy::Auto).unwrap();
    fs::set_permissions(&alternate, fs::metadata(current).unwrap().permissions()).unwrap();
    if cfg!(target_os = "macos") {
        let result = Command::new("codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                "otohane-test-alternate",
            ])
            .arg(&alternate)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    } else {
        fs::OpenOptions::new()
            .append(true)
            .open(&alternate)
            .unwrap()
            .write_all(b"otohane-test-alternate")
            .unwrap();
    }
    let publisher_sha = hash_path(&alternate).unwrap();
    assert_ne!(publisher_sha, hash_path(current).unwrap());
    let built = build_artifact(&Case::cli_with(
        &alternate,
        case.root.path(),
        "build",
        BUILD_EDIT_ARGS,
        0,
    ));
    let report = built.join("build-report.json");
    let original = fs::read(&report).unwrap();
    let executable = built.join("executable.json");
    assert_eq!(read(&executable), read(&report)["executable"]);
    assert_eq!(read(&executable)["binary_sha256"], publisher_sha.to_hex());
    let manifest = read(built.join("render-manifest.json"));
    let entry = manifest["entries"].row("name", &json!("executable.json"));
    assert_eq!(
        entry["entry"]["file"]["sha256"],
        hash_path(&executable).unwrap().to_hex()
    );
    let seal = built.join("build-report.sha256");
    let original_sha = hash_path(&report).unwrap().to_hex();
    assert_eq!(fs::read_to_string(&seal).unwrap(), original_sha);

    let status = ["--track", "Tr1"];
    let check = ["--track", "Tr1", "--build-report", report.to_str().unwrap()];
    let mut tampered = read(&report);
    tampered["executable"]["binary_sha256"] = json!(hash_path(current).unwrap().to_hex());
    write(&report, &tampered);
    assert_eq!(
        case.cli("status", &status, 4)["tracks"][0]["reasons"][0]["kind"],
        "invalid_report"
    );
    fs::rename(&report, case.root.path().join("removed-build-report.json")).unwrap();

    assert_eq!(case.build_artifact(0), built);
    assert_eq!(fs::read(&report).unwrap(), original);
    assert_eq!(fs::read_to_string(&seal).unwrap(), original_sha);
    for (verb, args) in [("status", status.as_slice()), ("check", check.as_slice())] {
        assert_eq!(case.cli(verb, args, 0)["tracks"][0]["status"], "complete");
    }
}

pub(super) fn stale_published_checks_allow_rebuild_with_current_findings_accepted() {
    let (case, built) = build_with_se_review();
    let measured = build_report(&built);
    accept_se_reviews(&case, &measured);
    let status = ["--track", "Tr1"];
    let verify_stale = |verb, args: &[&str]| {
        let result = case.cli(verb, args, 2);
        assert_eq!(
            result["tracks"][0]["reasons"],
            json!([{"kind":"stale_inputs"}])
        );
    };

    let report = built.join("build-report.json");
    let check = ["--track", "Tr1", "--build-report", report.to_str().unwrap()];
    let mut older = measured.clone();
    let accepted = read(case.ledger(1))["accepted_findings"][0]["finding_id"].clone();
    let old_finding = older["checks"]
        .fields_mut()
        .values_mut()
        .flat_map(|check| check["findings"].rows_mut())
        .find(|finding| finding["id"] == accepted)
        .unwrap();
    old_finding["fingerprint"] = json!("b".repeat(64));
    seal_measured_fixture(&built, &older);
    verify_stale("check", &[&check[..], HEARD_EDIT_ARGS].concat());

    older["checks"]
        .fields_mut()
        .remove("voice.cutcheck.alignment");
    seal_measured_fixture(&built, &older);
    verify_stale("status", &status);
    verify_stale("check", &check);

    let legacy_id = "c".repeat(64);
    let legacy = built.with_file_name(&legacy_id);
    older["build_id"] = json!(legacy_id);
    seal_measured_fixture(&built, &older);
    fs::rename(&built, &legacy).unwrap();
    let state = case.root.path().join("output/.otohane-v2");
    let latest = state.join("synthetic_Tr1.json");
    let mut reference = read(&latest);
    reference["build_id"] = json!(legacy_id);
    write(&latest, &reference);
    let legacy_report = legacy.join("build-report.json");
    verify_stale("status", &status);
    verify_stale(
        "check",
        &[
            "--track",
            "Tr1",
            "--build-report",
            legacy_report.to_str().unwrap(),
        ],
    );

    assert_eq!(case.build_artifact(0), built);
    case.cli("status", &status, 0);
}

fn check_output(executable: &Path, root: &Path, report: &Path, edit: &str) -> std::process::Output {
    let mut command = Command::new(executable);
    command
        .current_dir(root)
        .env("OTOHANE_RECORDING", root.join("recording.json"));
    let args = os_args![
        "--track",
        "Tr1",
        "--build-report",
        report,
        "--edit",
        edit,
        "--drop-heard",
        "facts-1.json"
    ];
    public_cli(command, root, root, "check", &args)
}

pub(super) fn installed_release_reuses_qc_but_a_different_binary_remeasures() {
    let Some(attested) = std::env::var_os("OTOHANE_ATTESTED_TEST_BINARY") else {
        return;
    };
    let attested = PathBuf::from(attested);
    let case = Case::with_review_levels();
    let build = || {
        build_artifact(&Case::cli_with(
            &attested,
            case.root.path(),
            "build",
            BUILD_EDIT_ARGS,
            2,
        ))
    };
    case.record_script_match(&build_report(&build()), &[(2, FIRST), (5, SECOND)], 5.5);
    let built = build();
    let report = built.join("build-report.json");
    let receipt = read(&report);
    assert!(receipt["executable"]["source_commit"].is_string());
    let original_seal = fs::read(built.join("build-report.sha256")).unwrap();
    accept_se_reviews(&case, &receipt);

    for (executable, expected, reused) in [
        (attested.as_path(), "otohane: published_qc=reused", true),
        (
            Path::new(env!("CARGO_BIN_EXE_otohane")),
            "otohane: published_qc=remeasure_start",
            false,
        ),
    ] {
        let output = check_output(executable, case.root.path(), &report, "edit-1.json");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stderr.contains(expected),
            "{stderr}"
        );
        if reused {
            assert!(!stderr.contains("remeasure_start"), "{stderr}");
        }
    }
    let final_receipt = read(&report);
    final_receipt.assert_fields(json!({
        "executable": receipt["executable"], "checks": receipt["checks"],
        "output_wav_sha256": receipt["output_wav_sha256"],
    }));
    assert_eq!(
        fs::read(built.join("build-report.sha256")).unwrap(),
        original_seal
    );
    assert!(final_receipt["report_sha256"].is_string());
}
