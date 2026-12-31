use super::fixtures::{finding, Case, Scenario, BUILD_EDIT_ARGS, FRAMES, TRACK_MAP};
use crate::support::{
    artifact_path, assert_fields, read_json as read, source_edge, write_json as write, JsonFields,
    LedgerMutator, Rollout, RATE,
};
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};
use std::fs;

#[test]
fn check_blocks_non_lexical_wait_and_reports_the_shifted_oneshot_anchor() {
    let case = Case::fixture(Scenario::NonLexical, true);
    let root = case.root.path();
    let map = read(root.join(TRACK_MAP));
    let mut edit = read(root.join("maps/synthetic_Tr1/edit.draft.json"));
    let [head, tail] = [0, FRAMES].map(|at| source_edge(&map, at));
    let [first_end, gap_end, later_anchor, audible_end] =
        [96_000, 144_000, 240_000, 192_000].map(|at| edit.mint(at));
    let [first, performance, next] = [0, 1, 2].map(|i| map["dialogue_lines"][i].clone());
    edit["segments"] = json!([
        {"id":"first", "kind":"use", "start":head, "end":first_end, "lines":[first]},
        {"id":"gap", "kind":"drop", "start":first_end, "end":gap_end, "reason":"wait"},
        {"id":"last", "kind":"use", "start":gap_end, "end":tail, "lines":[performance,next]},
    ]);
    let anchor = "se:1:tick%20音";
    edit["se_anchors"] = json!([{"se_key":anchor,"boundary_id":later_anchor,"role":"point"}]);
    let blocked = case.check(&edit, 2);
    let gate = finding(&blocked, "non_lexical_line_adjacent_drop");
    assert_eq!(gate["detail"]["blocking"], true);
    let detail = &gate["detail"]["finding"];
    assert_eq!(detail["line_id"], performance);
    assert_fields(
        detail,
        json!({
            "segment_id": "gap", "se_anchor_ids": [anchor],
        }),
    );

    let mut unassigned = edit.clone();
    unassigned["segments"][2]["lines"] = json!([next]);
    let blocked = case.check(&unassigned, 2);
    assert_eq!(
        finding(&blocked, "non_lexical_line_adjacent_drop")["detail"]["finding"]["line_id"],
        performance
    );

    let short = map["short_clips"]
        .rows()
        .iter()
        .find(|clip| {
            clip["range"][0].as_i64().unwrap() <= 96_000
                && clip["range"][1].as_i64().unwrap() >= 144_000
        })
        .unwrap()["id"]
        .clone();
    edit.segment(1, json!({"heard": short, "content": "silence"}));
    let handwritten = case.check(&edit, 2);
    assert_eq!(
        finding(&handwritten, "unverified_heard")["detail"]["finding"]["heard"],
        short
    );
    assert_fields(
        &finding(&handwritten, "non_lexical_line_adjacent_drop")["detail"]["finding"],
        json!({"verified_non_performance": false}),
    );
    assert_eq!(case.check_heard(&edit, 0)["status"], "complete");

    edit.segment(1, json!({"end": audible_end}))
        .segment(2, json!({"start": audible_end}));
    let blocked = case.check_heard(&edit, 2);
    let gate = finding(&blocked, "non_lexical_line_adjacent_drop");
    assert_fields(
        &gate["detail"]["finding"],
        json!({
            "source_audible": true, "verified_non_performance": true,
        }),
    );
    assert_eq!(gate["detail"]["blocking"], true);
    let built = case.build_track(2);
    assert_eq!(
        finding(&built["tracks"][0], "non_lexical_line_adjacent_drop"),
        gate
    );
    assert_eq!(built["tracks"][0]["artifacts"], json!([]));

    edit["segments"][1]["content"] = json!("noise");
    let checked = case.check_heard(&edit, 0);
    let review = finding(&checked, "non_lexical_line_adjacent_drop");
    assert_eq!(review["detail"]["blocking"], false);
    assert_eq!(review["detail"]["finding"]["source_audible"], true);

    edit["segments"][1] =
        json!({"id":"restored","kind":"use","start":first_end,"end":edit["segments"][2]["start"]});
    assert_eq!(case.check(&edit, 0)["status"], "complete");
}

#[test]
fn soft_unbound_audio_needs_heard_and_near_floor_activity_is_not_auto_wait() {
    let case = Case::fixture(Scenario::SoftAudio, true);
    let map = read(case.root.path().join(TRACK_MAP));
    let contains = |range: &Value, frame: i64| {
        (range[0].as_i64().unwrap()..range[1].as_i64().unwrap()).contains(&frame)
    };
    let audible = map["audible_spans"].rows();
    assert!(audible.iter().any(|span| contains(span, 216_000)));
    assert!(audible.iter().all(|span| !contains(span, 108_000)));
    let draft = read(case.root.path().join("maps/synthetic_Tr1/edit.draft.json"));
    let draft = otohane_io::edit_v3::decode_edit_v3(&draft.to_string()).unwrap();
    assert!(draft.resolved_segments().any(|(segment, range)| {
        (range.start().value()..range.end().value()).contains(&108_000)
            && matches!(
                segment.kind,
                otohane_plan::edit_v3::SegmentKindV3::Unreviewed { .. }
            )
    }));
    let short = map["short_clips"]
        .rows()
        .iter()
        .find(|clip| {
            contains(&clip["range"], 216_000)
                && clip["reasons"].rows().contains(&json!("non_asr_audible"))
        })
        .unwrap();
    let mut ledger = read(case.ledger(1));
    ledger["segments"][3].fields_mut().remove("heard");
    finding(&case.check_unproven(&ledger, 2), "missing_heard");
    ledger.segment(
        3,
        json!({"reason": "noise", "heard": map["chapters"][0]["id"], "content": null}),
    );
    let blocked = case.check_unproven(&ledger, 2);
    let inadequate = finding(&blocked, "inadequate_heard_clip");
    assert_eq!(
        inadequate["detail"]["finding"]["expected_short_clips"],
        json!([short["id"]])
    );
    finding(&blocked, "missing_drop_content");
    ledger["segments"][3]["heard"] = short["id"].clone();
    for reason in ["noise", "wait"] {
        ledger["segments"][3]["reason"] = json!(reason);
        ledger["segments"][3]["content"] = json!("performance");
        finding(
            &case.check_heard(&ledger, 2),
            "performance_dropped_as_wait_or_noise",
        );
        for content in ["noise", "silence", "staff", "breath"] {
            ledger["segments"][3]["content"] = json!(content);
            finding(&case.check_unproven(&ledger, 2), "unverified_heard");
            case.check_heard(&ledger, 0);
        }
    }
}

#[test]
fn range_keyed_facts_and_unique_performance_gate() {
    let case = unheard_case();
    let root = case.root.path();
    let mut ledger = read(case.ledger(1));
    ledger.segment(1, json!({"heard": "wrong-clip"}));
    let before = case.check(&ledger, 2);
    finding(&before, "missing_heard");
    finding(&before, "invalid_heard_reference");

    let run = |args: &[&str], ok: bool| -> Value {
        let out = case.command().args(args).arg("--json").output().unwrap();
        assert_eq!(out.status.success(), ok, "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let packed = run(
        &[
            "pack",
            "drop",
            ".",
            "--track",
            "Tr1",
            "--edit",
            "edit-1.json",
            "--out",
            "drop-pack",
        ],
        true,
    );
    assert_eq!(packed["pending_count"], 2);
    assert_eq!(packed["reels"], 1);
    let pack = read(root.join("drop-pack/pack.json"));
    let verdicts = |wait_class: &str, retake_class: &str| {
        let rows: Vec<Value> = pack["items"]
            .rows()
            .iter()
            .map(|item| {
                let class = if item["segment_id"] == "wait" {
                    wait_class
                } else {
                    retake_class
                };
                json!({
                    "item_id": item["item_id"],
                    "segment_id": item["segment_id"],
                    "source_range": item["source_range"],
                    "clip_wav_sha256": item["clip_wav_sha256"],
                    "class": class,
                    "heard_text": if class == "performance" { Some("演技テイク") } else { None },
                    "confidence": "high",
                })
            })
            .collect();
        json!({
            "pack_sha256": packed["pack_sha256"],
            "verdicts": rows,
        })
    };

    write(
        root.join("verdicts-self.json"),
        &verdicts("noise", "performance"),
    );
    let self_att = run(
        &[
            "attest",
            "--pack",
            "drop-pack",
            "--verdicts",
            "verdicts-self.json",
            "--out",
            "self-facts.json",
        ],
        true,
    );
    assert_eq!(self_att["authority"], "attested");
    let check_with = |facts: &str, code: i32| {
        case.cli(
            "check",
            &[
                "--track",
                "Tr1",
                "--analysis",
                "analysis",
                "--edit",
                "edit-1.json",
                "--map",
                TRACK_MAP,
                "--drop-heard",
                facts,
            ],
            code,
        )
    };
    finding(
        &check_with("self-facts.json", 2)["tracks"][0],
        "missing_heard",
    );
    let short = read(root.join(TRACK_MAP))["short_clips"][0]["id"].clone();
    let mut handwritten = ledger.clone();
    handwritten
        .segment(1, json!({"heard": short, "content": "silence"}))
        .segment(3, json!({"heard": short, "content": "noise"}));
    write(case.ledger(1), &handwritten);
    let reported = check_with("self-facts.json", 2);
    assert_eq!(
        finding(&reported["tracks"][0], "unverified_heard")["detail"]["blocking"],
        true
    );
    write(case.ledger(1), &ledger);

    write(
        root.join("verdicts-owner.json"),
        &verdicts("noise", "performance"),
    );
    let owner_att = run(
        &[
            "attest",
            "--pack",
            "drop-pack",
            "--verdicts",
            "verdicts-owner.json",
            "--owner-confirm",
            "--out",
            "owner-facts.json",
        ],
        true,
    );
    assert_eq!(owner_att["authority"], "owner_confirmed");

    finding(
        &check_with("owner-facts.json", 2)["tracks"][0],
        "unique_performance",
    );

    ledger["segments"][3]["replaced_by"] = json!("wait");
    write(case.ledger(1), &ledger);
    finding(
        &check_with("owner-facts.json", 2)["tracks"][0],
        "unique_performance",
    );

    ledger["segments"][3]["replaced_by"] = json!("second");
    ledger["segments"][0]["note"] = json!("unrelated edit note");
    write(case.ledger(1), &ledger);
    assert_eq!(
        check_with("owner-facts.json", 0)["tracks"][0]["status"],
        "complete"
    );

    let cached = run(
        &[
            "pack",
            "drop",
            ".",
            "--track",
            "Tr1",
            "--edit",
            "edit-1.json",
            "--cache",
            "owner-facts.json",
            "--out",
            "drop-pack-cached",
        ],
        true,
    );
    assert_eq!(cached["pending_count"], 0);
    assert_eq!(cached["cached_count"], 2);

    write(
        root.join("verdicts-unknown.json"),
        &verdicts("unknown", "noise"),
    );
    let unk = run(
        &[
            "attest",
            "--pack",
            "drop-pack",
            "--verdicts",
            "verdicts-unknown.json",
            "--owner-confirm",
            "--out",
            "unknown-facts.json",
        ],
        true,
    );
    assert_eq!(unk["facts_count"], 2);
    finding(
        &check_with("unknown-facts.json", 2)["tracks"][0],
        "invalid_heard_reference",
    );
    let cached_unk = run(
        &[
            "pack",
            "drop",
            ".",
            "--track",
            "Tr1",
            "--edit",
            "edit-1.json",
            "--cache",
            "unknown-facts.json",
            "--out",
            "drop-pack-unknown-cached",
        ],
        true,
    );
    assert_eq!(cached_unk["pending_count"], 1);
    assert_eq!(cached_unk["cached_count"], 1);

    let mut tampered = read(root.join("owner-facts.json"));
    tampered["facts"][0]["clip_wav_sha256"] = json!("0".repeat(64));
    write(root.join("tampered-facts.json"), &tampered);
    check_with("tampered-facts.json", 4);
}

fn command(case: &Case, args: &[&str]) -> (bool, Value) {
    let out = case.command().args(args).arg("--json").output().unwrap();
    let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    (out.status.success(), report)
}

fn accepted(case: &Case, args: &[&str]) -> Value {
    let (success, report) = command(case, args);
    assert!(success, "{report}");
    report
}

fn check_facts(case: &Case, facts: &str, code: i32) -> Value {
    case.cli(
        "check",
        &[
            "--track",
            "Tr1",
            "--analysis",
            "analysis",
            "--edit",
            "edit-1.json",
            "--map",
            TRACK_MAP,
            "--drop-heard",
            facts,
        ],
        code,
    )
}

fn unheard_case() -> Case {
    unheard(Case::fixture(Scenario::Clean, true))
}

fn unheard(case: Case) -> Case {
    for n in [1, 2] {
        fs::remove_file(case.facts(n)).unwrap();
        fs::remove_dir_all(case.facts(n).with_extension("receipts")).unwrap();
    }
    let mut ledger = read(case.ledger(1));
    for index in [1, 3] {
        ledger.segment(index, json!({"heard": null, "content": null}));
    }
    write(case.ledger(1), &ledger);
    case
}

fn drop_pack(case: &Case, extra: &[&str], out: &str) -> Value {
    let mut args = vec![
        "pack",
        "drop",
        ".",
        "--track",
        "Tr1",
        "--edit",
        "edit-1.json",
    ];
    args.extend(extra);
    args.extend(["--out", out]);
    accepted(case, &args)
}

fn recorded_session(case: &Case, dir: &str, session: &str, class: &str) -> String {
    recorded_answer(case, dir, session, class, None)
}

fn recorded_answer(
    case: &Case,
    dir: &str,
    session: &str,
    class: &str,
    model: Option<&str>,
) -> String {
    let root = case.root.path().join(dir);
    let pack = read(root.join("pack.json"));
    let mut log = Rollout::new(session, "listener-a");
    for reel in pack["reels"].rows() {
        let name = reel["wav"].text();
        let seconds = reel["duration_seconds"].as_f64().unwrap();
        log.metadata(name, seconds);
        log.listen(name, &root.join(name), &[[0.0, seconds]]);
    }
    let verdicts: Vec<_> = pack["items"]
        .rows()
        .iter()
        .map(|item| {
            json!({
                "item_id": item["item_id"], "segment_id": item["segment_id"],
                "source_range": item["source_range"], "clip_wav_sha256": item["clip_wav_sha256"],
                "class": class,
            })
        })
        .collect();
    let sha = ContentHash::of(fs::read(root.join("pack.json")).unwrap()).to_hex();
    let mut answer = json!({"pack_sha256": sha, "verdicts": verdicts});
    if let Some(model) = model {
        answer["model"] = json!(model);
    }
    log.answer(&answer.to_string());
    let path = format!("{session}.jsonl");
    log.save(case.root.path().join(&path));
    path
}

#[test]
fn log_verified_facts_are_trusted_only_with_their_receipts() {
    let case = unheard_case();
    let root = case.root.path();
    drop_pack(&case, &[], "all");
    let log = recorded_session(&case, "all", "session-1", "noise");
    let attested = accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--out",
            "facts.json",
        ],
    );
    assert_eq!(attested["authority"], "log_verified");
    assert_eq!(attested["facts_count"], 2);
    assert_eq!(
        check_facts(&case, "facts.json", 0)["tracks"][0]["status"],
        "complete"
    );

    let renamed = recorded_answer(&case, "all", "session-2", "noise", Some("listener-b"));
    let (success, mismatched) = command(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &renamed,
            "--out",
            "renamed.json",
        ],
    );
    assert!(!success);
    assert!(mismatched["error"].text().contains("model_mismatch"));
    let named = recorded_answer(&case, "all", "session-3", "noise", Some("listener-a"));
    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &named,
            "--out",
            "named.json",
        ],
    );

    let refused = |facts: &Value, reason: &str| {
        write(root.join("facts.json"), facts);
        let report = check_facts(&case, "facts.json", 4);
        assert!(report.to_string().contains(reason), "{reason}: {report}");
    };
    let facts = read(root.join("facts.json"));
    let mut reclassified = facts.clone();
    reclassified["facts"][0]["class"] = json!("staff");
    refused(&reclassified, "differs from its listening receipt");
    let mut unreceipted = facts.clone();
    unreceipted["facts"][0]
        .fields_mut()
        .remove("receipt_sha256");
    refused(&unreceipted, "without a listening receipt");
    let receipt = root
        .join("facts.receipts")
        .join(facts["facts"][0]["receipt_sha256"].text());
    let answers = receipt.join("verdicts.json");
    let saved = fs::read_to_string(&answers).unwrap();
    fs::write(&answers, saved.replace("noise", "staff")).unwrap();
    write(root.join("facts.json"), &facts);
    check_facts(&case, "facts.json", 4);
    fs::write(&answers, saved).unwrap();
    check_facts(&case, "facts.json", 0);

    write(root.join("moved.json"), &facts);
    check_facts(&case, "moved.json", 4);

    assert_eq!(
        drop_pack(&case, &["--cache", "facts.json"], "proven")["cached_count"],
        2
    );
    write(root.join("facts.json"), &reclassified);
    let partly = drop_pack(&case, &["--cache", "facts.json"], "partly");
    assert_eq!(
        (&partly["cached_count"], &partly["pending_count"]),
        (&json!(1), &json!(1))
    );
    let unproven = drop_pack(&case, &["--cache", "moved.json"], "unproven");
    assert_eq!(
        (&unproven["cached_count"], &unproven["pending_count"]),
        (&json!(0), &json!(2))
    );
}

#[test]
fn a_pack_cannot_declare_away_part_of_its_audio() {
    let case = unheard_case();
    let root = case.root.path();
    drop_pack(&case, &[], "all");
    let genuine = read(root.join("all/pack.json"));
    let mut forged = genuine.clone();
    forged["sample_rate"] = json!(RATE * 2);
    forged["gap_seconds"] = json!(genuine["gap_seconds"].number() / 2.0);
    let reel = &mut forged["reels"][0];
    let half = genuine["reels"][0]["duration_seconds"].number() / 2.0;
    reel["sample_rate"] = json!(RATE * 2);
    reel["duration_seconds"] = json!(half);
    let bytes = serde_json::to_vec_pretty(&forged).unwrap();
    let pack_sha = ContentHash::of(&bytes).to_hex();
    fs::write(root.join("all/pack.json"), &bytes).unwrap();
    fs::write(root.join("all/pack.sha256"), &pack_sha).unwrap();
    let name = genuine["reels"][0]["wav"].text();
    let mut log = Rollout::new("half", "listener-a");
    log.metadata(name, half);
    log.listen(name, &root.join("all").join(name), &[[0.0, half]]);
    let verdicts: Vec<_> = genuine["items"]
        .rows()
        .iter()
        .map(|item| {
            json!({
                "item_id": item["item_id"], "segment_id": item["segment_id"],
                "source_range": item["source_range"], "clip_wav_sha256": item["clip_wav_sha256"],
                "class": "noise",
            })
        })
        .collect();
    let answer = json!({"pack_sha256": pack_sha, "verdicts": verdicts});
    log.answer(&answer.to_string());
    log.save(root.join("half.jsonl"));
    write(root.join("verdicts.json"), &answer);
    let refused = |report: &Value| {
        assert!(
            report["error"]
                .text()
                .contains("pack.json does not match the reel-001 audio"),
            "{report}"
        );
    };
    for proof in [["--log", "half.jsonl"], ["--verdicts", "verdicts.json"]] {
        let args = [
            &["attest", "--pack", "all"][..],
            &proof,
            &["--out", "f.json"],
        ]
        .concat();
        let (success, report) = command(&case, &args);
        assert!(!success);
        refused(&report);
    }

    write(root.join("all/pack.json"), &genuine);
    let sealed = fs::read(root.join("all/pack.json")).unwrap();
    let mut owned = answer.clone();
    owned["pack_sha256"] = json!(ContentHash::of(&sealed).to_hex());
    fs::write(
        root.join("all/pack.sha256"),
        ContentHash::of(&sealed).to_hex(),
    )
    .unwrap();
    write(root.join("verdicts.json"), &owned);
    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--verdicts",
            "verdicts.json",
            "--owner-confirm",
            "--out",
            "facts.json",
        ],
    );
    check_facts(&case, "facts.json", 0);

    let mut facts = read(root.join("facts.json"));
    let receipts = root.join("facts.receipts");
    let genuine_id = facts["facts"][0]["receipt_sha256"].text().to_owned();
    let mut longer = genuine.clone();
    longer["source_frames"] = json!(FRAMES * 2);
    for (index, pack) in [forged, longer].into_iter().enumerate() {
        let staged = receipts.join(format!("staged-{index}"));
        fs::create_dir(&staged).unwrap();
        let pack = serde_json::to_vec(&pack).unwrap();
        let mut answer = answer.clone();
        answer["pack_sha256"] = json!(ContentHash::of(&pack).to_hex());
        let verdicts = serde_json::to_vec(&answer).unwrap();
        let mut receipt = read(receipts.join(&genuine_id).join("receipt.json"));
        receipt["files"] = json!({
            "pack.json": ContentHash::of(&pack).to_hex(), "verdicts.json": ContentHash::of(&verdicts).to_hex(),
        });
        let receipt = serde_json::to_vec(&receipt).unwrap();
        let id = ContentHash::of(&receipt).to_hex();
        fs::write(staged.join("pack.json"), &pack).unwrap();
        fs::write(staged.join("verdicts.json"), &verdicts).unwrap();
        fs::write(staged.join("receipt.json"), &receipt).unwrap();
        fs::rename(&staged, receipts.join(&id)).unwrap();
        for fact in facts["facts"].rows_mut() {
            fact["receipt_sha256"] = json!(id);
            fact["pack_sha256"] = json!(ContentHash::of(&pack).to_hex());
            fact["evidence_sha256"] = json!(ContentHash::of(&verdicts).to_hex());
        }
        write(root.join("facts.json"), &facts);
        let report = check_facts(&case, "facts.json", 4);
        assert!(
            report
                .to_string()
                .contains("does not match the source audio"),
            "{report}"
        );
    }
}

#[test]
fn a_later_report_never_loses_the_evidence_it_replaces() {
    let case = unheard_case();
    let root = case.root.path();
    drop_pack(&case, &[], "all");
    let log = recorded_session(&case, "all", "session-1", "noise");
    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--out",
            "first.json",
        ],
    );
    let first = read(root.join("first.json"));
    let answer = |class: &str| {
        let verdicts: Vec<_> = read(root.join("all/pack.json"))["items"]
            .rows()
            .iter()
            .map(|item| {
                json!({
                    "item_id": item["item_id"], "segment_id": item["segment_id"],
                    "source_range": item["source_range"],
                    "clip_wav_sha256": item["clip_wav_sha256"], "class": class,
                })
            })
            .collect();
        let sha = ContentHash::of(fs::read(root.join("all/pack.json")).unwrap()).to_hex();
        write(
            root.join("answer.json"),
            &json!({"pack_sha256": sha, "verdicts": verdicts}),
        );
    };
    let merge = |from: &str, extra: &[&str], out: &str| {
        let mut args = vec!["attest", "--pack", "all", "--verdicts", "answer.json"];
        args.extend(extra);
        args.extend(["--merge-cache", from, "--out", out]);
        accepted(&case, &args);
        read(root.join(out))
    };
    answer("performance");
    let reported = merge("first.json", &[], "reported.json");
    for (fact, before) in reported["facts"].rows().iter().zip(first["facts"].rows()) {
        assert_fields(
            fact,
            json!({"class": "performance", "authority": "attested"}),
        );
        let [past] = fact["history"].rows().as_slice() else {
            panic!("{fact}");
        };
        for field in [
            "class",
            "authority",
            "model",
            "log_sha256s",
            "receipt_sha256",
        ] {
            assert_eq!(past[field], before[field], "{field}");
        }
    }
    finding(
        &check_facts(&case, "reported.json", 2)["tracks"][0],
        "missing_heard",
    );
    let waiting = drop_pack(&case, &["--cache", "reported.json"], "waiting");
    assert_eq!(waiting["cached_count"], 0);

    answer("noise");
    let settled = merge("reported.json", &["--owner-confirm"], "settled.json");
    let again = merge("settled.json", &["--owner-confirm"], "again.json");
    assert_eq!(settled["facts"], again["facts"]);
    for fact in settled["facts"].rows() {
        assert_fields(
            fact,
            json!({"class": "noise", "authority": "owner_confirmed"}),
        );
        let history = fact["history"].rows();
        assert_eq!(history.len(), 2);
        for past in history.iter().chain([fact]) {
            if let Some(id) = past["receipt_sha256"].as_str() {
                assert!(root.join("again.receipts").join(id).is_dir());
            }
        }
    }
    check_facts(&case, "again.json", 0);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn a_build_from_receipted_facts_stays_verifiable() {
    let case = unheard(Case::render_case(Scenario::Clean));
    drop_pack(&case, &[], "all");
    let log = recorded_session(&case, "all", "session-1", "noise");
    for out in ["facts-1.json", "facts-2.json"] {
        accepted(
            &case,
            &["attest", "--pack", "all", "--log", &log, "--out", out],
        );
    }
    let without_facts = &BUILD_EDIT_ARGS[..BUILD_EDIT_ARGS.len() - 2];
    let unheard = case.cli("build", without_facts, 2);
    finding(&unheard["tracks"][0], "missing_heard");
    let report = artifact_path(&case.cli("build", BUILD_EDIT_ARGS, 2)).join("build-report.json");
    let edit = read(report.with_file_name("edit.json"));
    assert_eq!(edit["segments"][1]["heard"], "drop-002");
    let proofs = read(&report)["drop_proofs"].clone();
    assert!(!proofs.as_object().unwrap().is_empty());
    assert!(proofs
        .as_object()
        .unwrap()
        .values()
        .all(|proof| proof == "log_verified"));
}

#[test]
fn merged_facts_keep_the_log_that_proved_each_range() {
    let case = unheard_case();
    let root = case.root.path();
    drop_pack(&case, &["--segment", "wait"], "one");
    let first = recorded_session(&case, "one", "session-1", "noise");
    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "one",
            "--log",
            &first,
            "--out",
            "first.json",
        ],
    );
    let rest = drop_pack(&case, &["--cache", "first.json"], "two");
    assert_eq!(rest["cached_count"], 1);
    assert_eq!(rest["pending_count"], 1);
    let second = recorded_session(&case, "two", "session-2", "noise");
    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "two",
            "--log",
            &second,
            "--merge-cache",
            "first.json",
            "--out",
            "both.json",
        ],
    );
    let both = read(root.join("both.json"));
    let logs: Vec<_> = [&first, &second]
        .map(|log| ContentHash::of(fs::read(root.join(log)).unwrap()).to_hex())
        .to_vec();
    let recorded: Vec<_> = both["facts"]
        .rows()
        .iter()
        .map(|fact| fact["log_sha256s"].clone())
        .collect();
    assert_eq!(recorded, [json!([logs[0]]), json!([logs[1]])]);
    check_facts(&case, "both.json", 0);

    let repeated = drop_pack(
        &case,
        &["--cache", "both.json", "--segment", "wait"],
        "again",
    );
    assert_eq!(repeated["pending_count"], 1);
    let wider = drop_pack(
        &case,
        &["--cache", "both.json", "--context-sec", "0.5"],
        "wider",
    );
    assert_eq!(wider["cached_count"], 0);
}

#[test]
fn attest_refuses_existing_wav_and_input_collisions_and_is_idempotent() {
    let case = unheard_case();
    let root = case.root.path();
    drop_pack(&case, &[], "all");
    let log = recorded_session(&case, "all", "session-1", "noise");

    let existing_wav = root.join("precious.wav");
    let wav_bytes = fs::read(root.join("edit.wav")).unwrap();
    fs::write(&existing_wav, &wav_bytes).unwrap();
    let (success, refused) = command(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--out",
            "precious.wav",
        ],
    );
    assert!(
        !success
            && refused
                .to_string()
                .contains("--out already exists with different content"),
        "{refused}"
    );
    assert_eq!(fs::read(&existing_wav).unwrap(), wav_bytes);
    assert!(!root.join("precious.receipts").exists());

    let (success, log_collision) = command(
        &case,
        &["attest", "--pack", "all", "--log", &log, "--out", &log],
    );
    assert!(!success, "{log_collision}");

    let pack = read(root.join("all/pack.json"));
    let verdicts_for = |class: &str| {
        let rows: Vec<_> = pack["items"]
            .rows()
            .iter()
            .map(|item| {
                json!({
                    "item_id": item["item_id"],
                    "segment_id": item["segment_id"],
                    "source_range": item["source_range"],
                    "clip_wav_sha256": item["clip_wav_sha256"],
                    "class": class,
                })
            })
            .collect();
        let sha = ContentHash::of(fs::read(root.join("all/pack.json")).unwrap()).to_hex();
        json!({"pack_sha256": sha, "verdicts": rows})
    };
    write(root.join("verdicts.json"), &verdicts_for("noise"));
    let (success, verdict_collision) = command(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--verdicts",
            "verdicts.json",
            "--out",
            "verdicts.json",
        ],
    );
    assert!(!success, "{verdict_collision}");

    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--out",
            "facts.json",
        ],
    );
    let saved_facts = fs::read(root.join("facts.json")).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let receipts_root = root.join("facts.receipts");
        assert_eq!(
            fs::metadata(&receipts_root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for entry in fs::read_dir(&receipts_root).unwrap() {
            let entry = entry.unwrap();
            assert_eq!(
                fs::metadata(entry.path()).unwrap().permissions().mode() & 0o777,
                0o700
            );
            for child in fs::read_dir(entry.path()).unwrap() {
                let child = child.unwrap();
                assert_eq!(
                    fs::metadata(child.path()).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
    }

    accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--out",
            "facts.json",
        ],
    );
    assert_eq!(fs::read(root.join("facts.json")).unwrap(), saved_facts);

    write(root.join("other-verdicts.json"), &verdicts_for("staff"));
    let (success, overwrite) = command(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--verdicts",
            "other-verdicts.json",
            "--out",
            "facts.json",
        ],
    );
    assert!(!success, "{overwrite}");
    assert_eq!(fs::read(root.join("facts.json")).unwrap(), saved_facts);

    let (success, cache_collision) = command(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--merge-cache",
            "facts.json",
            "--out",
            "facts.json",
        ],
    );
    assert!(!success, "{cache_collision}");

    for extra in [
        &["--diagnose", "--out", "diag.json"][..],
        &["--waveform-ncc-min", "0.5", "--out", "diag.json"][..],
    ] {
        let mut args = vec!["attest", "--pack", "all", "--log", &log];
        args.extend_from_slice(extra);
        let (success, rejected) = command(&case, &args);
        assert!(!success, "{rejected}");
        assert!(!root.join("diag.json").exists());
    }

    let diagnosed = accepted(
        &case,
        &[
            "attest",
            "--pack",
            "all",
            "--log",
            &log,
            "--waveform-ncc-min",
            "0.5",
        ],
    );
    assert_eq!(diagnosed["written"], false);
    assert_eq!(diagnosed["authority"], Value::Null);
}

#[test]
fn legacy_drop_heard_v1_and_migrate_subcommand_are_rejected() {
    let case = unheard_case();
    let root = case.root.path();
    write(
        root.join("drop-heard.json"),
        &json!({
            "schema": "otohane.drop-heard.v1",
            "ledger_sha256": "ab".repeat(32),
            "source_sha256": "cd".repeat(32),
            "model": "listener-a",
            "clips": [],
        }),
    );
    let report = check_facts(&case, "drop-heard.json", 4);
    assert!(
        report.to_string().contains("unsupported drop-facts schema"),
        "{report}"
    );
    let (success, migrated) = command(
        &case,
        &[
            "attest",
            "migrate-v1",
            "--manifest",
            "drop-heard.json",
            "--source",
            "edit.wav",
            "--out",
            "drop-facts.json",
        ],
    );
    assert!(!success, "{migrated}");
}
