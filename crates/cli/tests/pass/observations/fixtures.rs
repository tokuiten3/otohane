use crate::support::*;
use otohane_plan::edit_v3::{plan_voice_v3, ReadyEditLedgerV3};
use otohane_plan::interval::SourceRange;
use otohane_plan::snapshot::{AudioRole, ContentHash, InputSnapshot};
use serde_json::json;
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ObservationScenario {
    Cue,
    Dialogue,
    Machine,
    UnboundSpeech,
    Coverage,
    CoverageRetake,
    TailPickups,
    CoarseUnverified,
    ScriptedSuffix,
}

const ROMANIZATION: &str = "kokodeyorugaakemasu";
pub(super) const PHRASE: &str = "ここでよるがあけます";

struct ScenarioSpec {
    script: &'static str,
    audible: &'static [(i64, i64)],
    readings: &'static [(usize, &'static str)],
    segments: &'static [(&'static str, i64, i64, bool)],
}

impl ObservationScenario {
    fn spec(self) -> ScenarioSpec {
        use ObservationScenario::*;
        match self {
            TailPickups => ScenarioSpec {
                script: "きょうもおつかれさま\n温度。\nあしたのよていをはなします\nこれでおしまいにします\n",
                audible: &[(24000, 72000), (96000, 120000), (144000, 216000), (240000, 288000), (300000, 312000), (324000, 336000), (348000, 372000)],
                readings: &[(0,"otsukare"), (1,"ondo"), (2,"ashitayo"), (3,"owari")],
                segments: &[
                    ("きょうもおつかれさま", 24000, 72000, true),
                    ("湿度。", 96000, 120000, true),
                    ("あしたのよていをはなします", 144000, 216000, true),
                    ("これでおしまいにします", 240000, 288000, true),
                    ("もう一回", 300000, 312000, true),
                    ("温度。", 324000, 336000, true),
                    ("あしたのよていをはなします", 348000, 372000, true)
                ],
            },
            Coverage => ScenarioSpec {
                script: "ここでよるがあけます\nさしすせそ\nたたたた\nくも\nあのこと\nみるみる\nゆっくりおやすみ\nめろめろ\nまたあしたおあいしましょう\n",
                audible: &[(23040, 72960), (144000, 145920), (191040, 240960), (255360, 266880), (296640, 317760)],
                readings: &[(0, ROMANIZATION), (1,"sasisuseso"), (2,"tatatata"), (3,"ksasisusesoamr"), (5,"mirumiru"), (7,"meromero")],
                segments: &[
                    (PHRASE, 24000, 72000, true),
                    ("ごくっ", 144000, 145920, false),
                    ("あのこと", 192000, 240000, true),
                    ("さっきの", 270000, 280000, false),
                    ("ゆっくりおやすみ", 320000, 344000, true),
                    ("ではまたあしたおあいしましょう", 365000, 382000, true)
                ],
            },
            CoverageRetake => ScenarioSpec {
                script: "ここでよるがあけます\nさしすせそ\nゆっくりおやすみ\n",
                audible: &[(23040, 72960), (191040, 240960), (108480, 125760), (320000, 344000)],
                readings: &[(0, ROMANIZATION), (1,"sasisuseso")],
                segments: &[
                    (PHRASE, 24000, 72000, true),
                    (PHRASE, 192000, 240000, true),
                    ("ゆっくりおやすみ", 320000, 344000, true)
                ],
            },
            UnboundSpeech => ScenarioSpec {
                script: "ここでよるがあけます\nあのこと\n",
                audible: &[(23040, 72960), (144000, 145920), (191040, 240960)],
                readings: &[(0, ROMANIZATION)],
                segments: &[
                    (PHRASE, 24000, 72000, true),
                    ("失礼しました", 144000, 145920, true),
                    ("あのこと", 192000, 240000, true)
                ],
            },
            CoarseUnverified => ScenarioSpec {
                script: "ここでよるがあけます\nあたらしいりょこうのおはなしをあしたします\nあのこと\n",
                audible: &[(23040, 72960), (144000, 145920), (191040, 240960), (184320, 281280), (296640, 317760)],
                readings: &[(0, ROMANIZATION)],
                segments: &[
                    (PHRASE, 24000, 72000, true),
                    ("失礼しました", 144000, 145920, true),
                    ("あたらしいりょこうの", 187200, 218400, true),
                    ("おはなしをあした", 228000, 259200, false),
                    ("します", 266400, 277920, true),
                    ("あのこと", 300000, 316800, true)
                ],
            },
            ScriptedSuffix => ScenarioSpec {
                script: "ここでよるがあけます。\n先月の出来事について、こんなに降られてくらいですか。\nくらいですか?\nあのこと\n",
                audible: &[(144000, 145920), (150000, 180000), (184000, 212000), (220000, 289200), (296640, 317760), (191040, 240960)],
                readings: &[(0, ROMANIZATION), (1,"sengetsunodekigotonitsuitekonnanifuraretekuraidesuka"), (2,"kuraidesuka")],
                segments: &[
                    ("失礼しました", 144000, 145920, true),
                    ("ここでよるがあけます。先月の出来事について", 150000, 180000, true),
                    ("くらいですか?", 184000, 196000, true),
                    ("くらいですか?", 200000, 212000, true),
                    ("こんなに降られて", 220000, 250000, true),
                    ("暗いですか?", 258000, 289200, true),
                    ("あのこと", 300000, 316800, true)
                ],
            },
            Cue | Dialogue | Machine => ScenarioSpec {
                script: if matches!(self, Machine) { "ここでよるがあけます\nあのこと\n-----\n" } else { "ここでよるがあけます\nあのこと\n" },
                audible: &[(23040, 72960), (144000, 145920), (191040, 240960), (255360, 266880), (296640, 317760)],
                readings: &[(0, ROMANIZATION)],
                segments: &[
                    (PHRASE, 24000, 72000, true),
                    (PHRASE, 192000, 240000, true),
                    ("あの、あのこと", 251520, 352320, true)
                ],
            },
        }
    }
}

pub(super) struct ReplayFixture {
    pub(super) track: otohane_io::work::PreparedTrack,
    pub(super) asr: Vec<u8>,
    pub(super) local: serde_json::Value,
    pub(super) replay: ContentHash,
}

fn build_replay(root: &Path, scenario: ObservationScenario) -> ReplayFixture {
    use otohane_io::observations::method_document;

    fs::write(
        root.join("otohane.yaml"),
        concat!(
            "work_id: local\ntracks: [Tr1]\nscript: script.txt\nediting_profile: profile.json\n",
            "audio: {edit: edit.wav, marker: marker.wav}\n",
            "marker_detection: {threshold: 0.25, min_gap_frames: 1}\noutput: output\n",
        ),
    )
    .unwrap();
    use ObservationScenario::*;
    let romanization = ROMANIZATION;
    let coverage = matches!(scenario, ObservationScenario::Coverage);
    let coverage_retake = matches!(scenario, ObservationScenario::CoverageRetake);
    let pickup = matches!(scenario, ObservationScenario::TailPickups);
    let spec = scenario.spec();
    let cue = matches!(scenario, ObservationScenario::Cue);
    if cue {
        let config = root.join("otohane.yaml");
        let yaml = fs::read_to_string(&config)
            .unwrap()
            .replace("script.txt", "script.yaml");
        fs::write(config, format!("{yaml}se_labels: labels.yaml\n")).unwrap();
        fs::write(
            root.join("script.yaml"),
            format!(
                r#"schema: voice.script.v1
variant: recording
cast: {{a: {{}}}}
timeline:
  - kind: utterance
    id: b0001
    speaker: a
    text: {PHRASE}
    cues: {{q: {{codepoint_offset: 1}}}}
    se_events:
      - {{id: se0001, label: ping, at: 'cue:q'}}
      - {{id: se0002, label: first, action: stream_start, stream: one, owner: a}}
      - {{id: se0003, label: second, action: stream_start, stream: two, owner: a}}
      - {{id: se0004, label: first, action: stream_start, stream: three, owner: a}}
      - {{id: se0005, action: stream_stop, stream: one, at: end}}
      - {{id: se0006, action: stream_stop, stream: two, at: end}}
      - {{id: se0007, action: stream_stop, stream: three, at: end}}
  - {{kind: utterance, id: b0002, speaker: a, text: あのこと}}
"#
            ),
        )
        .unwrap();
        fs::write(
            root.join("labels.yaml"),
            r#"ping: {asset: effect, source_start_s: 0, source_end_s: 0.05, gain_db: -20}
first: {asset: accent, object: bell, source_start_s: 0, source_end_s: 0.4, gain_db: -30}
second: {asset: accent, object: brush, source_start_s: 0, source_end_s: 0.4, gain_db: -30}
"#,
        )
        .unwrap();
        fs::write(root.join("catalog.json"), "synthetic").unwrap();
        for name in ["effect", "accent"] {
            crate::support::write_frames(&root.join(format!("{name}.wav")), 2, FRAMES, |_| 500);
        }
    } else {
        fs::write(root.join("script.txt"), spec.script).unwrap();
    }
    fs::write(root.join("profile.json"), b"{}").unwrap();
    write_wav_samples(&root.join("edit.wav"), |frame| {
        let audible = spec
            .audible
            .iter()
            .any(|&(start, end)| (start..end).contains(&frame));
        match (audible, frame % 8 < 4) {
            (true, true) => 2_000,
            (true, false) => -2_000,
            (false, _) => 0,
        }
    });
    write_wav_samples(&root.join("marker.wav"), |frame| {
        if !pickup && [9_600, 96_000, 195_840].contains(&frame) {
            20_000
        } else {
            0
        }
    });
    let track = if cue {
        crate::se::se_prepared(root)
    } else {
        prepared(root)
    };
    let snapshot = &track.snapshot;
    let edit_sha256 = snapshot.audio(AudioRole::Edit).unwrap().sha256();
    let asr = serde_json::to_vec(&recorded_asr_frames(
        edit_sha256.to_hex(),
        FRAMES,
        recorded_segments(spec.segments),
    ))
    .unwrap();
    fs::write(root.join("asr.json"), &asr).unwrap();
    let mut labels = vec!["-".to_owned(), "*".to_owned()];
    let mut alphabet: std::collections::BTreeSet<_> = if pickup {
        ["otsukare", "shitsudo", "ashitayo", "owari", "ondo"]
            .iter()
            .flat_map(|reading| reading.chars())
            .chain(['b', 'c'])
            .collect()
    } else {
        romanization.chars().chain(['b', 'c']).collect()
    };
    if coverage || coverage_retake {
        alphabet.extend("sasisusesotatatamirumiru".chars());
    }
    labels.extend(alphabet.into_iter().map(|label| label.to_string()));
    let mut winners = vec![0; FRAMES as usize / 960];
    let readings: &[(usize, &str)] = if pickup {
        &[
            (25, "otsukare"),
            (100, "shitsudo"),
            (150, "ashitayo"),
            (250, "owari"),
            (337, "ondo"),
            (362, "ashitayo"),
        ]
    } else {
        &[(25, romanization), (200, romanization)]
    };
    for &(row, reading) in readings {
        winners[row] = 1;
        for (index, phoneme) in reading.chars().enumerate() {
            winners[row + 4 + index * 2] = labels
                .iter()
                .position(|label| *label == phoneme.to_string())
                .unwrap();
        }
        winners[row + 4 + reading.len() * 2] = 1;
    }
    if !pickup {
        if coverage || coverage_retake {
            for (index, phoneme) in "sasisuseso".chars().enumerate() {
                winners[112 + index * 2] = labels
                    .iter()
                    .position(|label| *label == phoneme.to_string())
                    .unwrap();
            }
        }
        for (frames, phoneme) in [
            (150..151, "a"),
            (267..272, "a"),
            (272..277, "b"),
            (310..315, "a"),
            (315..320, "b"),
            (320..325, "c"),
            (325..330, "d"),
        ] {
            let winner = labels.iter().position(|label| label == phoneme).unwrap();
            winners[frames].fill(winner);
        }
        if coverage {
            for (index, phoneme) in [(78, "k"), (80, "b"), (195, "m"), (197, "r")] {
                winners[index] = labels.iter().position(|label| label == phoneme).unwrap();
            }
        }
    }
    let rows: Vec<Vec<f32>> = winners
        .into_iter()
        .map(|winner| {
            let mut row = vec![-20.0; labels.len()];
            row[winner] = 0.0;
            row
        })
        .collect();
    let rows = if coverage {
        labels.remove(1);
        rows.into_iter()
            .map(|mut row| {
                row.remove(1);
                row
            })
            .collect()
    } else {
        rows
    };
    let SyntheticCtc { method, replay } =
        publish_synthetic_ctc(root, snapshot, FRAMES, labels, rows);
    let mut readings = json!({});
    for &(index, reading) in spec.readings {
        readings[&track.script.lines[index].id] = json!(reading);
    }
    let words = match scenario {
        Dialogue | Machine => json!({"2":[
            {"start":0,"end":2,"pronunciation":"アノ","romanization":"ab"},
            {"start":3,"end":5,"pronunciation":"アノ","romanization":"ab"},
            {"start":5,"end":7,"pronunciation":"コト","romanization":"cd"}]}),
        ScriptedSuffix => json!({
            "4":[{"start":0,"end":8,"pronunciation":"コンナニフラレテ","romanization":"konnanifurarete"}],
            "5":[{"start":0,"end":2,"pronunciation":"クライ","romanization":"kurai"},
                 {"start":2,"end":4,"pronunciation":"デス","romanization":"desu"},
                 {"start":4,"end":5,"pronunciation":"カ","romanization":"ka"}]}),
        _ => json!({}),
    };
    let mut local = json!({
        "schema":"otohane.v2-recorded-local-alignment.v1",
        "snapshot_sha256":snapshot.identity().to_hex(),"asr_sha256":hash(&asr).to_hex(),
        "replay_dir":"ctc-cache","emission_method":method_document(&method),
        "g2p_dictionary_sha256":hash(b"synthetic OpenJTalk dictionary").to_hex(),
        "line_romanizations":readings,"segment_words":words,
    });
    if cue {
        local["line_words"] = json!({(&track.script.lines[0].id):[{"start":0,"end":PHRASE.chars().count(),"pronunciation":PHRASE,"romanization":romanization,"phones":romanization.chars().map(|c| c.to_string()).collect::<Vec<_>>()}]});
    }
    save_json(root.join("local.json"), &local);
    ReplayFixture {
        track,
        asr,
        local,
        replay,
    }
}

pub(super) struct ReplayCase {
    pub(super) temporary: tempfile::TempDir,
    pub(super) data: ReplayFixture,
    pub(super) settings: serde_json::Value,
}

impl ReplayCase {
    pub(super) fn new(scenario: ObservationScenario) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir(root.join("home")).unwrap();
        let data = build_replay(root, scenario);
        let mut settings = json!({
            "schema":"otohane.v2-recorded-inputs.v1", "profile_id":"synthetic",
            "profile_version":"v1", "soundcraft":env!("CARGO_BIN_EXE_otohane"),
            "g2p_dictionary_sha256":data.local["g2p_dictionary_sha256"],
            "tracks":{"Tr1":{"asr":"asr.json","local_alignment":"local.json"}},
        });
        if scenario == ObservationScenario::Cue {
            settings["catalog"] = json!("catalog.json");
            settings["assets"] = json!(["effect","accent"].map(|id| {
                let path = root.join(format!("{id}.wav"));
                json!({"id":id,"rate":RATE,"channels":2,"frames":FRAMES,"sha256":otohane_io::snapshot::hash_path(&path).unwrap().to_hex(),"path":path})
            }));
        }
        save_json(root.join("recording.json"), &settings);
        Self {
            temporary,
            data,
            settings,
        }
    }
    pub(super) fn root(&self) -> &Path {
        self.temporary.path()
    }
    pub(super) fn save(&self) {
        save_json(self.root().join("recording.json"), &self.settings);
    }
    pub(super) fn run(
        &self,
        verb: &str,
        args: &[&std::ffi::OsStr],
        expected: i32,
    ) -> serde_json::Value {
        crate::support::recorded_cli(&self.root().join("home"), self.root(), verb, args, expected)
    }
    pub(super) fn analyze(&self) -> serde_json::Value {
        self.run(
            "analyze",
            &cli_args!["--out", self.root().join("analysis")],
            0,
        )
    }
}
pub(super) fn read_report(report: &serde_json::Value) -> (serde_json::Value, serde_json::Value) {
    let archive = artifact_path(report, 0);
    (
        load_json(archive),
        load_json(archive.with_file_name("dialogue-analysis.json")),
    )
}

pub(super) fn voice_clips(
    snapshot: &InputSnapshot,
    edit: &ReadyEditLedgerV3,
) -> Vec<(SourceRange, i64)> {
    plan_voice_v3(snapshot, edit, voice_plan(snapshot.bundle().clock()))
        .unwrap()
        .items()
        .iter()
        .filter_map(|item| item.voice())
        .map(|clip| (clip.source(), clip.program().start().value()))
        .collect()
}

pub(super) fn emitted_frames(clips: &[(SourceRange, i64)], range: SourceRange) -> i64 {
    clips
        .iter()
        .filter_map(|(clip, _)| clip.intersection(range).unwrap())
        .map(|overlap| overlap.len())
        .sum()
}
