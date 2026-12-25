use crate::se::{se_prepared, SE_LABELS};
use crate::support::{
    append_text, passing_verdicts, prepared, read_json, run_verify, write_json,
    write_stereo_frames, write_wav, Fixture, JsonFields, FRAMES, RATE,
};
use otohane_io::analysis::analysis_identity;
use otohane_io::build_artifacts::{publish_build, BuildCheckout, BuildId};
use otohane_io::edit_v3::{decode_edit_v3, encode_edit_v3_without_accepts};
use otohane_io::snapshot::hash_path;
use otohane_io::timeline;
use otohane_plan::bundle::{Channels, MediaAsset, MediaId, SourceMaterial};
use otohane_plan::edit_v3::{DropReasonV3, SegmentKindV3};
use otohane_plan::interval::{DisjointSpans, ProgramRange, SourceRange};
use otohane_plan::se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId};
use otohane_plan::snapshot::{AudioRole, ContentHash};
use otohane_plan::time::Clock;
use otohane_plan::timeline::{ClipRequest, GapPurpose, ItemRequest, SilentGap, TimelineIr};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct VerifyHarness {
    pub(super) fixture: Fixture,
    pub(super) report: PathBuf,
    pub(super) out: PathBuf,
    pub(super) frames: i64,
}

#[derive(Clone, Copy)]
pub(super) enum ScriptCheck {
    Clean,
    Duplicate,
    ShortRepeat,
    ShortRepeatCandidate,
    LongDuplicateAtSeam,
    Unmeasured,
}

pub(super) const SHORT_REPEAT_ID: &str = "script_short_duplicate.143000.336000.96000";

fn short_repeat_row(confidence: &str) -> Value {
    let kind = match confidence {
        "confirmed" => "script_short_duplicate",
        _ => "script_short_duplicate_candidate",
    };
    json!({
        "id": SHORT_REPEAT_ID,
        "kind": kind,
        "source": [336_000, 360_000],
        "dialogue": null,
        "utterances": [],
        "resolved_spans": [],
        "note": "synthetic",
        "short_duplicate": {
            "id": SHORT_REPEAT_ID, "confidence": confidence, "reading": "もう", "mora": 2,
            "seam_source": [143_000, 336_000], "seam_program": [96_000, 120_000],
            "left_source": [100_000, 143_000], "right_source": [336_000, 360_000],
            "evidence": [{"kind": "source_readings", "observations": ["asr-1", "asr-2"]}],
        },
    })
}

fn long_duplicate_at_seam_row() -> Value {
    json!({
        "id": "script_duplicate.line:78c2ec51e7364a59c8f4ae0c",
        "kind": "script_duplicate",
        "source": [336_000, 360_000],
        "dialogue": {"id": "line:78c2ec51e7364a59c8f4ae0c", "text": "ね、もう一回。また、もう一回しよう。次はテイク二です。"},
        "utterances": [
            {"id": "asr-1", "text": "synthetic", "source": [100_000, 143_000], "retained_fraction": 1.0},
            {"id": "asr-2", "text": "synthetic", "source": [336_000, 360_000], "retained_fraction": 1.0},
        ],
        "resolved_spans": [],
        "note": "synthetic",
    })
}

pub(super) fn voice_ranges(last_start: i64) -> [[i64; 2]; 3] {
    [[0, 48_000], [95_000, 143_000], [last_start, FRAMES]]
}

struct PublishedEdit<'a> {
    edit: &'a mut Value,
    gain_db: f64,
    save: bool,
    drop_proofs: Option<Value>,
}

impl VerifyHarness {
    pub(super) fn with_drop_proofs(
        voice: [[i64; 2]; 3],
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        edit: &mut Value,
        drop_proofs: Value,
    ) -> Self {
        Self::with_voice(
            false,
            ScriptCheck::Clean,
            true,
            "complete",
            voice,
            write_edit,
            Some(PublishedEdit {
                edit,
                gain_db: 0.0,
                save: true,
                drop_proofs: Some(drop_proofs),
            }),
            None,
        )
    }
    pub(super) fn with_ledger(
        voice: [[i64; 2]; 3],
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        ledger: Option<(&mut Value, f64)>,
        extra_asr: Option<[i64; 2]>,
    ) -> Self {
        Self::with_voice(
            false,
            ScriptCheck::Clean,
            true,
            "complete",
            voice,
            write_edit,
            ledger.map(|(edit, gain_db)| PublishedEdit {
                edit,
                gain_db,
                save: true,
                drop_proofs: None,
            }),
            extra_asr,
        )
    }
    pub(super) fn with_supplied_ledger(
        voice: [[i64; 2]; 3],
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        edit: &mut Value,
    ) -> Self {
        Self::with_voice(
            false,
            ScriptCheck::Clean,
            true,
            "complete",
            voice,
            write_edit,
            Some(PublishedEdit {
                edit,
                gain_db: 0.0,
                save: false,
                drop_proofs: None,
            }),
            None,
        )
    }

    pub(super) fn save_ledger(&self, edit: &Value) -> PathBuf {
        let path = self.fixture.root.path().join("edit.v3.json");
        write_json(&path, edit);
        path
    }
    pub(super) fn asr_path(&self) -> PathBuf {
        self.fixture.root.path().join("post-mix-asr.json")
    }

    pub(super) fn new(long: bool, script_check: ScriptCheck, marker: bool) -> Self {
        Self::with_status(long, script_check, marker, "complete")
    }

    pub(super) fn with_status(
        long: bool,
        script_check: ScriptCheck,
        marker: bool,
        status: &str,
    ) -> Self {
        Self::with_voice(
            long,
            script_check,
            marker,
            status,
            voice_ranges(336_000),
            write_wav,
            None,
            None,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The fixture declares independent source, edit and expected render inputs"
    )]
    fn with_voice(
        long: bool,
        script_check: ScriptCheck,
        marker: bool,
        status: &str,
        voice: [[i64; 2]; 3],
        write_edit: impl FnOnce(&Path, bool, f64, i64),
        published_edit: Option<PublishedEdit<'_>>,
        extra_source_asr: Option<[i64; 2]>,
    ) -> Self {
        let fixture = Fixture::with_audio(
            false,
            false,
            48_960,
            write_edit,
            |work| {
                let mut script = "ね、もう一回。また、もう一回しよう。次はテイク二です。\n[演技: ため息]\n[演技: 咳払い]\n別の台詞です。\n".to_owned();
                if long {
                    script.push_str("[SE: accent]\n[SE: loop以降]\n[SE: loop停止]\n\n[SE: fast以降]\n[SE: fast停止]\n");
                    append_text(&work.join("otohane.yaml"), "se_labels: labels.yaml\n");
                    fs::write(work.join("labels.yaml"), SE_LABELS).unwrap();
                    fs::write(work.join("catalog.json"), "synthetic catalog").unwrap();
                    for (id, amplitude) in [("effect", 2_000.0), ("accent", 2_001.0)] {
                        write_wav(&work.join(format!("{id}.wav")), false, amplitude, 48_960);
                    }
                }
                fs::write(work.join("script.txt"), script).unwrap();
                if marker {
                    write_stereo_frames(&work.join("marker.wav"), FRAMES, |frame| {
                        if frame == 1200 {
                            16_384
                        } else {
                            0
                        }
                    });
                }
            },
            if marker {
                "{edit: edit.wav, marker: marker.wav}\nmarker_detection: {threshold: 0.25, min_gap_frames: 1}"
            } else {
                "{edit: edit.wav}"
            },
            if long { se_prepared } else { prepared },
            [
                "ね、もう一回。また、もう一回しよう。次はテイク二です。",
                "別の台詞です。",
            ],
            &[(144_000, 146_400)],
        );
        let work = fixture.root.path();
        let snapshot = &fixture.track.snapshot;
        let applied_gain_db = published_edit.as_ref().map(|published| published.gain_db);
        let save_edit = published_edit
            .as_ref()
            .is_some_and(|published| published.save);
        let drop_proofs = published_edit
            .as_ref()
            .and_then(|published| published.drop_proofs.clone());
        let published_edit = published_edit.map(|PublishedEdit { edit, .. }| {
            edit["source"]["sha256"] = json!(snapshot.source_binding().sha256());
            decode_edit_v3(&edit.to_string()).unwrap()
        });
        let bundle = snapshot.bundle();
        let clock = bundle.clock();
        let material = Arc::new(
            SourceMaterial::new_with_borrowable_deletions(
                bundle.clone(),
                DisjointSpans::empty(clock),
                DisjointSpans::empty(clock),
                DisjointSpans::empty(clock),
            )
            .unwrap(),
        );
        let program = Clock::new(8, clock.rate()).unwrap();
        let clip = |id, start, end| {
            ItemRequest::Voice(
                ClipRequest::new(
                    id,
                    material.clone(),
                    SourceRange::from_values(clock, start, end).unwrap(),
                    GainDb::unity(),
                )
                .unwrap(),
            )
        };
        let se_asset = |id, clock_id, frames| {
            let media = MediaAsset::new(
                MediaId::new(id).unwrap(),
                clock.rate(),
                frames,
                Channels::Stereo,
            )
            .unwrap();
            SeAsset::new(Clock::new(clock_id, clock.rate()).unwrap(), media).unwrap()
        };
        let [tap_id, loop_a, stop_a, loop_b, stop_b] = if long {
            let cues = fixture.track.script.lines[4..]
                .iter()
                .map(|line| line.id.as_str())
                .collect::<Vec<_>>();
            <[&str; 5]>::try_from(cues).unwrap()
        } else {
            ["tap", "loop-a", "stop-a", "loop-b", "stop-b"]
        };
        let placement = |cue| format!("se:{cue}:1");
        let [tap_placement, first_placement, second_placement] =
            [tap_id, loop_a, loop_b].map(placement);
        let asset = se_asset("effect", 9, 12_000);
        let tap_frames = if long { 91 * i64::from(RATE) } else { 12_000 };
        let tap = se_asset("tap", 10, tap_frames);
        let once = SePlacement::once(
            SePlacementId::new(&tap_placement).unwrap(),
            tap.clone(),
            tap.extent(),
            program.at(12_000).unwrap(),
            GainDb::unity(),
            Pan::center(),
        )
        .unwrap();
        let repeat = |id, start, end| {
            SePlacement::repeat(
                SePlacementId::new(id).unwrap(),
                asset.clone(),
                asset.extent(),
                ProgramRange::from_values(program, start, end).unwrap(),
                GainDb::unity(),
                Pan::center(),
            )
            .unwrap()
        };
        let gap = if long { 100 * i64::from(RATE) } else { 24_000 };
        let ir = TimelineIr::new(
            program,
            vec![
                clip("read-a", voice[0][0], voice[0][1]),
                clip("read-b", voice[1][0], voice[1][1]),
                ItemRequest::Silence(
                    SilentGap::new(gap, GapPurpose::DeclaredPause, "gap").unwrap(),
                ),
                clip("read-c", voice[2][0], voice[2][1]),
            ],
            vec![],
            vec![
                once,
                repeat(first_placement.as_str(), 33_000, 68_000),
                repeat(second_placement.as_str(), 74_000, 96_000),
            ],
        )
        .unwrap();
        let frames = ir.length();
        let published = timeline::encode(snapshot, &ir).unwrap();
        let timeline: Value = serde_json::from_slice(published.bytes.as_slice()).unwrap();
        let timeline_sha256 = published.sha256.to_hex();
        let build_id = BuildId::parse_hex(&"a".repeat(64)).unwrap();
        let mut archive = read_json(fixture.analysis_path());
        if let Some([start, end]) = extra_source_asr {
            let observations = archive["observations"].rows_mut();
            let mut extra = observations
                .iter()
                .find(|observation| observation["segments"].is_array())
                .unwrap()
                .clone();
            extra["observation_id"] = json!("quiet-edge-asr");
            extra["segments"] = json!([{
                "observation_id":"quiet-edge-reading", "start":start, "end":end,
                "text":"小声です", "classification":"dialogue", "position_verified":true
            }]);
            observations.push(extra);
        }
        if marker {
            let observations = archive["observations"].rows_mut();
            let method = observations
                .iter()
                .find(|item| item["kind"] == "envelope")
                .unwrap()["method"]
                .clone();
            observations.push(json!({
                "observation_id": "marker-pcm", "kind": "marker", "state": "observed",
                "start": 0, "end": FRAMES, "method": method, "origin": "live",
                "pulses": [{"at":1200, "start":1200, "end":1201, "channel":0}]
            }));
        }
        let archive = serde_json::to_vec(&archive).unwrap();
        let base_analysis_id = analysis_identity(snapshot.identity(), &archive).unwrap();
        let analysis_id = [
            (b"otohane.dialogue-gap-analysis.v1\0".as_slice(), "gap"),
            (
                b"otohane.line-coverage-analysis.v1\0".as_slice(),
                "coverage",
            ),
        ]
        .into_iter()
        .fold(base_analysis_id, |id, (domain, evidence)| {
            let mut digest = Sha256::new();
            digest.update(domain);
            digest.update(id.as_bytes());
            digest.update(Sha256::digest(evidence));
            ContentHash::parse_hex(&format!("{:x}", digest.finalize())).unwrap()
        });
        let resolved = if let Some(edit) = &published_edit {
            Value::Array(
                edit.resolved_segments()
                    .map(|(segment, range)| {
                        let (action, borrowable) = match segment.kind {
                            SegmentKindV3::Use { .. } => ("keep", false),
                            SegmentKindV3::Drop { reason, .. } => {
                                ("delete", reason == DropReasonV3::Wait)
                            }
                            SegmentKindV3::Unreviewed { .. } => {
                                panic!("fixture has no unreviewed segment")
                            }
                        };
                        json!({"source":[range.start().value(), range.end().value()],
                    "action":action, "borrowable_deletion":borrowable})
                    })
                    .collect(),
            )
        } else {
            json!([
                {"source":[0,24000],"action":"keep","borrowable_deletion":false},
                {"source":[24000,48000],"action":"keep","borrowable_deletion":false},
                {"source":[48000,95000],"action":"delete","borrowable_deletion":false},
                {"source":[95000,143000],"action":"keep","borrowable_deletion":false},
                {"source":[143000,336000],"action":"delete","borrowable_deletion":false},
                {"source":[336000,FRAMES],"action":"keep","borrowable_deletion":false}
            ])
        };
        publish_build(work, build_id, BuildCheckout::UncommittedOrUnknown, |stage| {
            fs::write(stage.join("timeline.json"), published.bytes.as_slice())?;
            fs::write(stage.join("analysis.json"), &archive)?;
            fs::write(stage.join("script.txt"), fs::read(work.join("script.txt"))?)?;
            write_json(stage.join("program-list.json"), &json!({
                "schema":"otohane.program-list.v2", "timeline_sha256":timeline_sha256,
                "program_frames":frames, "program_items":timeline["items"],
                "seams":timeline["seams"], "se":timeline["se"],
                "resolved_spans":resolved,
            }));
            write_json(stage.join("se-placements.json"), &json!({
                "schema":"otohane.se-placements.v2", "timeline_sha256":timeline_sha256,
                "placements":timeline["se"], "stops":[
                    {"cue_id":stop_a,"linked_start":loop_a,"source_frame":115000,"program_stop_frame":68000,"placements":[first_placement]},
                    {"cue_id":stop_b,"linked_start":loop_b,"source_frame":143000,"program_stop_frame":96000,"placements":[second_placement]},
                ],
            }));
            let mix = stage.join("mix.wav");
            write_mix(&mix, frames);
            let check = |id: &str, value: Value| json!({
                "check_id":id, "target":"voice", "snapshot_sha256":snapshot.identity().to_hex(),
                "timeline_sha256":timeline_sha256, "pcm_sha256":"b".repeat(64), "method":{},
                "required":true, "conditions":{}, "state":"measured", "reason":null,
                "value":value, "findings":[],
            });
            let mut script_receipt = check("voice.script_check", match script_check {
                ScriptCheck::Clean => json!([]),
                ScriptCheck::Duplicate => json!([{"id":"script_duplicate.test-line","kind":"script_duplicate","source":[0,2000]}]),
                ScriptCheck::ShortRepeat => json!([short_repeat_row("confirmed")]),
                ScriptCheck::ShortRepeatCandidate => json!([short_repeat_row("candidate")]),
                ScriptCheck::LongDuplicateAtSeam => json!([long_duplicate_at_seam_row()]),
                ScriptCheck::Unmeasured => Value::Null,
            });
            if matches!(script_check, ScriptCheck::Unmeasured) {
                script_receipt["state"] = json!("unmeasured");
            }
            let report = stage.join("build-report.json");
            let decisions_sha256 = if let Some(ledger) = &published_edit {
                let bytes = encode_edit_v3_without_accepts(ledger)?;
                if save_edit {
                    fs::write(stage.join("edit.json"), &bytes)?;
                }
                format!("{:x}", Sha256::digest(bytes))
            } else {
                "c".repeat(64)
            };
            let mut receipt = json!({
                "build_id":build_id.to_hex(), "snapshot_sha256":snapshot.identity().to_hex(),
                "analysis_id":analysis_id.to_hex(), "timeline_sha256":timeline_sha256,
                "decisions_sha256":decisions_sha256, "gain":{"median_lufs":-25.0,"common_gain_db":0.0,"tracks":{}},
                "status":status, "reasons":[],
                "checks":{"voice.geometry":check("voice.geometry", Value::Null), "voice.script_check":script_receipt},
                "output_wav_sha256":{"mix":hash_path(&mix)?.to_hex()},
            });
            if marker {
                receipt["edit_clip_ranges"] = json!({
                    "chapter-001":[[0,FRAMES]], "take-001":[[0,48_000]],
                    "short-001":[[140_000,340_000]],
                });
            }
            if let Some(proofs) = &drop_proofs {
                receipt["drop_proofs"] = proofs.clone();
            } else if let Some(ledger) = &published_edit {
                receipt["drop_proofs"] = ledger
                    .segments()
                    .iter()
                    .filter(|segment| {
                        matches!(segment.kind, SegmentKindV3::Drop { heard: Some(_), .. })
                    })
                    .map(|segment| (segment.id.as_str().to_owned(), json!("owner_confirmed")))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
            if let Some(gain) = applied_gain_db {
                receipt["gain"]["tracks"]["Tr1"] = json!({
                    "snapshot_sha256": snapshot.identity().to_hex(), "analysis_id": analysis_id.to_hex(),
                    "decisions_sha256": receipt["decisions_sha256"],
                    "retained_ir_sha256": timeline_sha256, "retained_pcm_sha256": "b".repeat(64),
                    "integrated_lufs": -25.0, "sample_peak_dbfs": -12.0,
                    "offset_db": 0.0, "applied_gain_db": gain,
                });
            }
            write_json(&report, &receipt);
            fs::write(stage.join("build-report.sha256"), hash_path(&report)?.to_hex())
        }).unwrap();
        Self {
            report: work.join(build_id.to_hex()).join("build-report.json"),
            out: work.join("verify"),
            fixture,
            frames,
        }
    }

    pub(super) fn run(&self, exit: i32, files: &[(&str, &Path)]) -> Value {
        let result = run_verify(
            self.fixture.root.path(),
            &self.report,
            &self.out,
            files,
            exit,
        );
        assert_eq!(
            result["status"],
            match exit {
                0 => "complete",
                2 => "incomplete",
                4 => "not_run",
                _ => panic!("fixture index is out of range"),
            }
        );
        result
    }

    pub(super) fn save_answers(&self) -> (PathBuf, Value) {
        let (path, answers) = self.passing_answers();
        write_json(&path, &answers);
        (path, answers)
    }

    pub(super) fn verify_answers(&self, exit: i32, answers: &Path, asr: &Path) -> Value {
        self.run(exit, &[("--answers", answers), ("--post-mix-asr", asr)])
    }

    pub(super) fn manifest(&self) -> Value {
        read_json(self.out.join("manifest.json"))
    }

    pub(super) fn transcript(&self, segments: Value) -> Value {
        json!({
            "schema":"otohane.verify.post-mix-asr.v1",
            "mix_sha256":read_json(&self.report)["output_wav_sha256"]["mix"],
            "coverage":[[0,self.frames]],
            "segments":segments,
        })
    }

    pub(super) fn clean_asr(&self) -> PathBuf {
        let path = self.asr_path();
        write_json(
            &path,
            &self.transcript(json!([
                {"text":"別の台詞です。","range":[0,1000]}
            ])),
        );
        path
    }

    pub(super) fn verify_passing(&self, exit: i32) -> Value {
        let (path, _) = self.start_with_answers();
        self.verify_answers(exit, &path, &self.clean_asr())
    }

    pub(super) fn start_with_answers(&self) -> (PathBuf, Value) {
        self.run(2, &[]);
        self.save_answers()
    }

    pub(super) fn passing_answers(&self) -> (PathBuf, Value) {
        let manifest = self.manifest();
        (
            self.fixture.root.path().join("answers.json"),
            passing_verdicts(&manifest),
        )
    }
}

fn write_mix(path: &Path, frames: i64) {
    write_stereo_pcm24(path, frames, |frame| {
        let sample = frame as i32 % 100_000 + 1;
        [sample, -sample]
    });
}

pub(super) fn write_stereo_pcm24(path: &Path, frames: i64, samples: impl Fn(i64) -> [i32; 2]) {
    let mut file = BufWriter::new(fs::File::create(path).unwrap());
    let data = frames as u32 * 6;
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(36 + data).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0").unwrap();
    file.write_all(&RATE.to_le_bytes()).unwrap();
    file.write_all(&(RATE * 6).to_le_bytes()).unwrap();
    file.write_all(b"\x06\0\x18\0data").unwrap();
    file.write_all(&data.to_le_bytes()).unwrap();
    for frame in 0..frames {
        for sample in samples(frame) {
            file.write_all(&sample.to_le_bytes()[..3]).unwrap();
        }
    }
    file.flush().unwrap();
}

pub(super) fn edit_document(build: &VerifyHarness) -> Value {
    let snapshot = &build.fixture.track.snapshot;
    let binding = snapshot.source_binding();
    let clock = binding.clock();
    let marker = snapshot.audio(AudioRole::Marker).unwrap();
    let (dialogue, performance) = build.fixture.track.script.line_ids();
    json!({
        "schema":"otohane.edit.v3", "work_id":"synthetic", "track_id":"Tr1",
        "source":{"source_id":binding.source_id().as_str(),"sha256":binding.sha256(),
            "clock_id":clock.id(),"sample_rate":RATE,"frame_count":FRAMES},
        "marker":{"media_id":marker.media().id().as_str(),"sha256":marker.sha256().to_hex(),
            "clock_id":clock.id(),"sample_rate":RATE,"frame_count":FRAMES},
        "boundaries":[
            {"id":"head","frame":0,"origin":"source_edge"},
            {"id":"sub","frame":24000,"origin":"quiet_valley"},
            {"id":"first-end","frame":48000,"origin":"quiet_valley"},
            {"id":"second-start","frame":95000,"origin":"quiet_valley"},
            {"id":"a","frame":143000,"origin":"quiet_valley"},
            {"id":"cue","frame":145000,"origin":"candidate_edge"},
            {"id":"b","frame":336000,"origin":"quiet_valley"},
            {"id":"tail","frame":FRAMES,"origin":"source_edge"}
        ],
        "segments":[
            {"kind":"use","id":"use-a","start":"head","end":"sub",
                "lines":[dialogue[0].as_str()],"performance_lines":[performance[0].as_str()]},
            {"kind":"use","id":"use-a-tail","start":"sub","end":"first-end"},
            {"kind":"drop","id":"discard","start":"first-end","end":"second-start","reason":"noise","heard":"drop-003","content":"noise"},
            {"kind":"use","id":"use-middle","start":"second-start","end":"a"},
            {"kind":"drop","id":"drop-a","start":"a","end":"b",
                "reason":"retake","heard":"short-001","content":"noise","note":"演技を確認して不採用","performance_lines":[performance[1].as_str()]},
            {"kind":"use","id":"use-b","start":"b","end":"tail","lines":[dialogue[1].as_str()]}
        ]
    })
}
