use super::fixtures::{ScriptCheck, VerifyHarness, SHORT_REPEAT_ID};
use crate::support::{write_json, JsonFields};
use otohane_io::snapshot::hash_path;
use serde_json::{json, Value};
use std::path::PathBuf;

pub(super) fn verification_checks_bound_post_mix_asr_and_sealed_script_duplicates() {
    let mut build = VerifyHarness::new(false, ScriptCheck::Clean, false);
    let (answers_path, _) = build.start_with_answers();
    let manifest = build.manifest();
    let asr = build.asr_path();
    let mut transcript = json!({
        "schema":"otohane.verify.post-mix-asr.v1", "mix_sha256":manifest["mix_sha256"],
        "coverage":[[0,build.frames]],
        "segments":[
            {"text":"「リテイク」 おはようございます","range":[47980,48020]},
            {"text":"やり直し。","program_start_ms":1050.5,"program_end_ms":1051},
            {"text":"はい　ﾃｲｸ２","program_start_frames":65000,"program_end_frames":66000},
            {"text":"カット した髪も似合う","range":[67000,68000]},
        ],
    });
    let run = |value: &Value, code| {
        write_json(&asr, value);
        build.verify_answers(code, &answers_path, &asr)
    };
    let result = run(&transcript, 2);
    let found = result["mechanical_checks"]["post_mix_asr"]["findings"].rows();
    assert_eq!(
        found
            .iter()
            .map(|row| row["phrase"].text())
            .collect::<Vec<_>>(),
        ["リテイク", "やり直し", "テイク2"]
    );
    assert_eq!(found[0]["kind"], "CueWord");
    assert_eq!(
        found[0]["source_context"][0]["sources"][0]["source_frames"],
        json!([47980, 48000])
    );
    assert_eq!(
        found[0]["source_context"][1]["sources"][0]["source_frames"],
        json!([95000, 95020])
    );
    assert_eq!(found[1]["program_start_frames"], 50_424);
    assert_eq!(result["missing_clip_ids"], json!([]));
    let without_asr = build.run(2, &[("--answers", &answers_path)]);
    let previous = &result["mechanical_checks"]["post_mix_asr"];
    let omitted = &without_asr["mechanical_checks"]["post_mix_asr"];
    omitted.assert_fields(json!({
        "state": "missing", "sha256": previous["sha256"],
        "findings": previous["findings"],
    }));
    let mut recorded = json!({
        "schema":"otohane.v2-recorded-asr.v1","edit_sha256":manifest["mix_sha256"],
        "coverage":[[1000,build.frames],[0,750],[500,1000]], "segments":[{"text":"もう1回。別の台詞です。","range":[0,1000],"position_verified":true}]
    });
    let replaced = run(&recorded, 4);
    assert!(replaced["error"].text().contains("--out の完成音 ASR"));
    run(&transcript, 2);
    transcript["segments"][0]["range"][1] = json!(build.frames + 1);
    run(&transcript, 4);
    build.out = build.out.with_file_name("recorded-asr-verify");
    write_json(&asr, &recorded);
    build.verify_answers(0, &answers_path, &asr);
    recorded["edit_sha256"] = json!("0".repeat(64));
    write_json(&asr, &recorded);
    build.verify_answers(4, &answers_path, &asr);

    for (state, findings, check) in [
        ("measured", 1, ScriptCheck::Duplicate),
        ("unmeasured", 0, ScriptCheck::Unmeasured),
    ] {
        let build = VerifyHarness::new(false, check, false);
        let result = build.verify_passing(2);
        let duplicate = &result["mechanical_checks"]["script_duplicate"];
        assert_eq!(duplicate["state"], state);
        assert_eq!(duplicate["findings"].rows().len(), findings);
        assert_eq!(result["missing_clip_ids"], json!([]));
        assert_eq!(result["mechanical_checks"]["blocking"], true);
    }
}

pub(super) fn verification_blocks_confirmed_short_seam_repeats_but_only_warns_on_candidates() {
    let build = VerifyHarness::new(false, ScriptCheck::ShortRepeat, false);
    let result = build.verify_passing(2);
    let checks = &result["mechanical_checks"];
    assert_eq!(checks["blocking"], true);
    let findings = checks["script_duplicate"]["findings"].rows();
    assert_eq!(findings.len(), 1, "{findings:?}");
    findings[0].assert_fields(json!({
        "kind": "script_short_duplicate", "id": SHORT_REPEAT_ID,
    }));

    let build = VerifyHarness::new(false, ScriptCheck::ShortRepeatCandidate, false);
    let result = build.verify_passing(0);
    let checks = &result["mechanical_checks"];
    assert_eq!(checks["blocking"], false);
    assert_eq!(checks["script_duplicate"]["findings"], json!([]));
    let candidates: Vec<_> = checks["warnings"]
        .rows()
        .iter()
        .filter(|row| row["kind"] == "script_short_duplicate_candidate")
        .collect();
    assert_eq!(candidates.len(), 1, "{}", checks["warnings"]);
}

fn short_repeat_segments() -> Value {
    json!([
        {"text":"ね、もう一回。また、もう","range":[50_000, 96_000]},
        {"text":"もう一回しよう。次はテイク二です。","range":[120_000, 160_000]},
    ])
}

fn run_short_repeat_asr(check: ScriptCheck) -> (VerifyHarness, PathBuf, Value) {
    let build = VerifyHarness::new(false, check, false);
    let (answers_path, _) = build.start_with_answers();
    let asr = build.asr_path();
    write_json(&asr, &build.transcript(short_repeat_segments()));
    let result = build.verify_answers(2, &answers_path, &asr);
    (build, answers_path, result)
}

fn evidence_kinds(row: &Value) -> Vec<&str> {
    row["short_duplicate"]["evidence"]
        .rows()
        .iter()
        .map(|evidence| evidence["kind"].text())
        .collect()
}

pub(super) fn verification_detects_short_seam_repeats_from_post_mix_asr_and_merges_them() {
    let (build, answers_path, result) = run_short_repeat_asr(ScriptCheck::Clean);
    let checks = &result["mechanical_checks"];
    let repeats = checks["post_mix_asr"]["short_repeats"].rows();
    assert_eq!(repeats.len(), 1, "{repeats:?}");
    repeats[0].assert_fields(json!({
        "reading": "もう", "confidence": "confirmed", "seam_source": [143_000, 336_000],
    }));
    assert_eq!(checks["post_mix_asr"]["findings"], json!([]));
    assert_eq!(checks["blocking"], true);
    let findings = checks["script_duplicate"]["findings"].rows();
    assert_eq!(findings.len(), 1, "{findings:?}");
    let row = &findings[0];
    row.assert_fields(json!({
        "id": SHORT_REPEAT_ID, "kind": "script_short_duplicate",
    }));
    assert_eq!(
        row["dialogue"]["text"],
        "ね、もう一回。また、もう一回しよう。次はテイク二です。"
    );
    assert_eq!(row["utterances"], json!([]));
    assert!(row["note"].text().contains("もう"));
    assert_eq!(evidence_kinds(row), ["program_asr"]);

    let without_asr = build.run(2, &[("--answers", &answers_path)]);
    let checks = &without_asr["mechanical_checks"];
    checks["post_mix_asr"].assert_fields(json!({
        "state": "missing", "short_repeats": repeats,
    }));
    assert_eq!(checks["blocking"], true);
    assert_eq!(checks["script_duplicate"]["findings"], json!(findings));
}

pub(super) fn verification_upgrades_a_build_candidate_and_keeps_both_evidences() {
    for check in [ScriptCheck::ShortRepeatCandidate, ScriptCheck::ShortRepeat] {
        let (_, _, result) = run_short_repeat_asr(check);
        let checks = &result["mechanical_checks"];
        assert_eq!(checks["blocking"], true);
        let findings = checks["script_duplicate"]["findings"].rows();
        assert_eq!(findings.len(), 1, "{}", checks["script_duplicate"]);
        let row = &findings[0];
        assert_eq!(row["kind"], "script_short_duplicate");
        assert_eq!(row["short_duplicate"]["confidence"], "confirmed");
        assert_eq!(evidence_kinds(row), ["source_readings", "program_asr"]);
        row["short_duplicate"].assert_fields(json!({
            "left_source": [100_000, 143_000], "left_program": [50_000, 96_000],
        }));
        assert_eq!(
            row["dialogue"]["text"],
            "ね、もう一回。また、もう一回しよう。次はテイク二です。"
        );
        assert!(
            checks["warnings"]
                .rows()
                .iter()
                .all(|row| row["kind"] != "script_short_duplicate_candidate"),
            "{}",
            checks["warnings"]
        );
    }
}

pub(super) fn verification_does_not_repeat_a_short_repeat_inside_a_long_duplicate() {
    let (_, _, result) = run_short_repeat_asr(ScriptCheck::LongDuplicateAtSeam);
    let checks = &result["mechanical_checks"];
    assert_eq!(checks["blocking"], true);
    let findings = checks["script_duplicate"]["findings"].rows();
    assert_eq!(
        findings
            .iter()
            .map(|row| row["kind"].text())
            .collect::<Vec<_>>(),
        ["script_duplicate"],
        "{findings:?}"
    );
    assert_eq!(checks["post_mix_asr"]["short_repeats"].rows().len(), 1);
}

pub(super) fn verification_blocks_asr_coverage_gaps_and_empty_dialogue_transcripts() {
    let mut build = VerifyHarness::new(false, ScriptCheck::Clean, false);
    let (answers_path, _) = build.start_with_answers();
    let asr = build.asr_path();
    let mix_sha = build.manifest()["mix_sha256"].clone();
    for (out, coverage, expected) in [
        (
            "partial-asr",
            json!([[3000, build.frames - 50], [100, 2000], [1000, 2100]]),
            json!([[0, 100], [2100, 3000], [build.frames - 50, build.frames]]),
        ),
        ("empty-asr", json!([]), json!([[0, build.frames]])),
    ] {
        build.out = build.out.with_file_name(out);
        write_json(
            &asr,
            &json!({
                "schema":"otohane.v2-recorded-asr.v1", "edit_sha256":mix_sha,
                "coverage":coverage, "unplaced_ranges":[[2100,3000]],
                "segments":[{"text":"別の台詞です。","range":[150,1000],"position_verified":true}],
            }),
        );
        let result = build.verify_answers(2, &answers_path, &asr);
        let checks = &result["mechanical_checks"];
        assert_eq!(checks["blocking"], true);
        assert_eq!(checks["post_mix_asr"]["state"], "partial_coverage");
        assert_eq!(checks["post_mix_asr"]["uncovered_ranges"], expected);
        assert_eq!(checks["post_mix_asr"]["findings"], json!([]));
        assert_eq!(result["missing_clip_ids"], json!([]));
    }
    for schema in [
        "otohane.verify.post-mix-asr.v1",
        "otohane.v2-recorded-asr.v1",
    ] {
        for (case, coverage, segments, state) in [
            (
                "no-coverage",
                None,
                json!([{"text":"別の台詞です。","range":[150,1000]}]),
                "partial_coverage",
            ),
            (
                "empty-segments",
                Some(json!([[0, build.frames]])),
                json!([]),
                "missing",
            ),
            (
                "blank-text",
                Some(json!([[0, build.frames]])),
                json!([{"text":"","range":[150,1000]}, {"text":" \t　","range":[1000,2000]}]),
                "missing",
            ),
        ] {
            build.out = build.out.with_file_name(format!("{schema}-{case}"));
            let mut transcript = build.transcript(segments);
            transcript["schema"] = json!(schema);
            if let Some(coverage) = coverage {
                transcript["coverage"] = coverage;
            } else {
                transcript.fields_mut().remove("coverage");
            }
            write_json(&asr, &transcript);
            let result = build.verify_answers(2, &answers_path, &asr);
            let checks = &result["mechanical_checks"];
            assert_eq!(checks["blocking"], true);
            assert_eq!(checks["post_mix_asr"]["state"], state);
            assert_eq!(
                checks["post_mix_asr"]["sha256"],
                hash_path(&asr).unwrap().to_hex()
            );
            if state == "partial_coverage" {
                assert_eq!(
                    checks["post_mix_asr"]["uncovered_ranges"],
                    json!([[0, build.frames]])
                );
            }
        }
    }
}

pub(super) fn verification_normalizes_script_and_detects_unambiguous_cues_inside_clauses() {
    let build = VerifyHarness::new(false, ScriptCheck::Clean, false);
    let (answers_path, _) = build.start_with_answers();
    let asr = build.asr_path();
    let quiet = [
        "ね、もう1回。",
        "もういっかい。",
        "……もう１回、声を合わせよう。",
        "ね、もう一回。また、もう一回しよう。",
        "じゃあテイク20で",
        "じゃあテイク21回で",
        "次はテイク二十です",
        "次はテイクツーです",
        "初回のテイクすり合わせ",
        "階段を降りていく",
        "階段を降りていくね",
        "借りてくる",
        "あそこに箱を置いていく2人",
    ];
    let cues = [
        ("はい、リテイク", "リテイク"),
        ("じゃあリテイク", "リテイク"),
        ("リテイクで", "リテイク"),
        ("はいテイク２です", "テイク2"),
        ("じゃあテイク二で", "テイク2"),
        ("あのテイクツーも", "テイク2"),
        ("次はテイク3で", "テイク3"),
        ("ではテイク３で", "テイク3"),
        ("次はテイク三で", "テイク3"),
        ("じゃあテイクスリーで", "テイク3"),
        ("ねえテイク４から", "テイク4"),
        ("りていく", "リテイク"),
        ("あ、りてく", "リテイク"),
        ("ありてく", "リテイク"),
        ("ありていく", "リテイク"),
    ];
    let segments: Vec<_> = quiet
        .into_iter()
        .chain(cues.map(|(text, _)| text))
        .enumerate()
        .map(|(index, text)| json!({"text":text,"range":[index*100, index*100+100]}))
        .collect();
    write_json(&asr, &build.transcript(json!(segments)));
    let result = build.verify_answers(2, &answers_path, &asr);
    let findings = result["mechanical_checks"]["post_mix_asr"]["findings"].rows();
    assert!(findings.iter().all(|row| row["kind"] == "CueWord"));
    assert_eq!(
        findings
            .iter()
            .map(|row| (row["text"].text(), row["phrase"].text()))
            .collect::<Vec<_>>(),
        cues
    );
}
