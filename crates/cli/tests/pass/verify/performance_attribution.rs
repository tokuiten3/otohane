use super::fixtures::{
    edit_document, voice_ranges, write_stereo_pcm24, ScriptCheck, VerifyHarness,
};
use crate::support::{write_json, write_wav, JsonFields, LedgerMutator, FRAMES};
use serde_json::{json, Value};
use std::path::Path;

pub(super) fn verification_surfaces_ledger_performance_attribution_and_marker_warning() {
    let initial = VerifyHarness::new(false, ScriptCheck::Clean, true);
    let (_, performance) = initial.fixture.track.script.line_ids();
    let mut edit = edit_document(&initial);
    let build = VerifyHarness::with_supplied_ledger(voice_ranges(336_000), write_wav, &mut edit);
    let edit_path = build.save_ledger(&edit);
    build.run(2, &[("--edit", &edit_path)]);
    let (answers_path, _) = build.save_answers();
    let asr = build.clean_asr();
    let run = |value: &Value, code| {
        write_json(&edit_path, value);
        build.run(
            code,
            &[
                ("--answers", &answers_path),
                ("--edit", &edit_path),
                ("--post-mix-asr", &asr),
            ],
        )
    };
    let result = run(&edit, 0);
    let checks = &result["mechanical_checks"];
    assert_eq!(
        checks["performance_attributions"][performance[0].as_str()]["kind"],
        "Use"
    );
    assert_eq!(
        checks["performance_attributions"][performance[1].as_str()]["kind"],
        "Drop"
    );
    assert_eq!(
        checks["warnings"],
        json!([
            {"kind":"OrphanShortUse","segment_id":"use-middle","duration_ms":1000.0},
            {"kind":"MarkerInsideUse","segment_id":"use-a","source_frame":1200},
            {"kind":"non_quiet_wait_drop","clip_id":"drop-003","segment_id":"discard"}
        ])
    );
    assert_eq!(*checks, build.manifest()["mechanical_checks"]);
    let write_asymmetric_wav: fn(&Path, bool, f64, i64) = |path, _, _, audible_head| {
        write_stereo_pcm24(path, FRAMES, |frame| {
            let polarity = if frame % 4 < 2 { 1 } else { -1 };
            let left = if frame < audible_head {
                512_000
            } else {
                83_886
            };
            let right = if (95_000..99_840).contains(&frame) {
                1_492
            } else {
                84
            };
            [polarity * left, polarity * right]
        });
    };
    type WriteEdit = fn(&Path, bool, f64, i64);
    let cases: [(_, _, _, _, WriteEdit); _] = [
        (
            "non-Wait deletion",
            [[0, 48_000], [94_999, 142_999], [336_000, FRAMES]],
            false,
            None,
            write_wav,
        ),
        (
            "reordered clips",
            [[95_000, 143_000], [0, 48_000], [336_000, FRAMES]],
            false,
            None,
            write_wav,
        ),
        (
            "trimmed speech",
            [[47_000, 48_000], [95_000, 143_000], [336_000, FRAMES]],
            false,
            None,
            write_wav,
        ),
        (
            "borrowed audible Wait",
            [[0, 48_000], [95_000, 144_001], [336_000, FRAMES]],
            true,
            None,
            write_wav,
        ),
        (
            "trimmed quiet frame with ASR",
            [[0, 48_000], [95_001, 143_000], [336_000, FRAMES]],
            false,
            Some([95_000, 95_001]),
            write_wav,
        ),
        (
            "trimmed sound in quieter channel",
            [[0, 48_000], [99_840, 143_000], [336_000, FRAMES]],
            false,
            None,
            write_asymmetric_wav,
        ),
    ];
    for (case, voice, trailing_wait, extra_source_asr, write_edit) in cases {
        let mut candidate = edit.clone();
        if trailing_wait {
            candidate["segments"][4]["reason"] = json!("wait");
        }
        let changed = VerifyHarness::with_ledger(
            voice,
            write_edit,
            Some((&mut candidate, 0.0)),
            extra_source_asr,
        );
        write_json(&edit_path, &candidate);
        assert_eq!(
            changed.run(4, &[("--edit", &edit_path)])["error"],
            "edit.v3 の採用区間・順序が build の timeline と一致しません",
            "{case}"
        );
    }
    for heard in ["fabricated-1", "take-001"] {
        let mut bad_heard = edit.clone();
        bad_heard["segments"][4]["heard"] = json!(heard);
        let changed =
            VerifyHarness::with_supplied_ledger(voice_ranges(336_000), write_wav, &mut bad_heard);
        assert!(
            changed.run(2, &[("--edit", &changed.save_ledger(&bad_heard))])["mechanical_checks"]
                ["edit_findings"]
                .has_row("kind", &json!("InvalidHeardReference"))
        );
    }
    for (field, value) in [
        ("/boundaries/3/frame", json!(95_001)),
        ("/segments/2/reason", json!("wait")),
    ] {
        let mut changed = edit.clone();
        *changed.pointer_mut(field).unwrap() = value;
        assert!(run(&changed, 4)["error"]
            .text()
            .contains("build の編集台帳"));
    }
    let mut reordered = edit.clone();
    for (order, index) in [5, 0, 1, 3].into_iter().enumerate() {
        reordered["segments"][index]["order"] = json!(order + 1);
    }
    assert!(run(&reordered, 4)["error"]
        .text()
        .contains("build の編集台帳"));
    edit.segment(4, json!({"performance_lines": [], "heard": null}));
    edit["se_anchors"] = json!([{"se_key":"effect","boundary_id":"cue","role":"point"}]);
    let changed = VerifyHarness::with_supplied_ledger(voice_ranges(336_000), write_wav, &mut edit);
    let result = changed.run(2, &[("--edit", &changed.save_ledger(&edit))]);
    let checks = &result["mechanical_checks"];
    assert_eq!(
        checks["performance_attributions"][performance[1].as_str()]["kind"],
        "Unassigned"
    );
    let findings = checks["edit_findings"].rows();
    for kind in [
        "UnassignedPerformanceLine",
        "MissingHeard",
        "SeAnchorInsideDrop",
    ] {
        assert!(
            findings.iter().any(|row| row["kind"] == kind),
            "{kind}: {findings:?}"
        );
    }
    edit["source"]["sha256"] = json!("d".repeat(64));
    run(&edit, 4);
}
