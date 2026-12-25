use super::support::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{AcousticEnvelope, ChannelEnvelope, EnvelopeWindow, ObservationValue},
};
use serde_json::{json, Value};

const FRAMES: i64 = 4 * RATE as i64;
const LINE: &str = "合成の台詞です";
const WINDOW: i64 = 480;

#[derive(Clone, Copy, Debug)]
enum Sound {
    MidWord,
    LeftOnly,
    RightOnly,
    AntiPhase,
    Whisper,
    Breath,
    WordOnset,
    WordEnd,
    NoValley,
    Impact,
    ImpactMono,
}

impl Sound {
    fn channels(self) -> usize {
        if matches!(self, Self::ImpactMono) {
            1
        } else {
            2
        }
    }

    fn asr_range(self) -> (i64, i64) {
        match self {
            Self::WordOnset => (48_000, 96_000),
            _ => (0, 96_000),
        }
    }

    fn audible_range(self) -> (i64, i64) {
        match self {
            Self::WordOnset | Self::WordEnd => (48_000, 96_000),
            Self::Breath => (38_400, 105_600),
            Self::NoValley => (24_000, FRAMES),
            _ => (48_000, 105_600),
        }
    }

    fn expects_warning(self) -> bool {
        matches!(
            self,
            Self::MidWord
                | Self::LeftOnly
                | Self::RightOnly
                | Self::AntiPhase
                | Self::Whisper
                | Self::NoValley
        )
    }
}

fn amplitude(dbfs: f64) -> i32 {
    (10.0_f64.powf(dbfs / 20.0) * 8_388_607.0).round() as i32
}

fn square(frame: i64, dbfs: f64) -> i32 {
    let peak = amplitude(dbfs);
    if frame % 2 == 0 {
        peak
    } else {
        -peak
    }
}

fn samples(sound: Sound, frame: i64) -> [i32; 2] {
    if matches!(sound, Sound::Impact | Sound::ImpactMono) {
        match frame {
            60_000 | 60_002 | 72_000 => return [8_350_000; 2],
            60_001 => return [8_388_607; 2],
            150_000..150_480 => return [square(frame, -1.0); 2],
            _ => (),
        }
    }
    let (start, end) = sound.audible_range();
    let level = match sound {
        _ if !(start..end).contains(&frame) => -78.0,
        Sound::Breath => -60.0,
        Sound::Whisper => -35.0,
        Sound::NoValley => -30.0,
        _ if frame >= 96_000 => -44.2,
        _ => -30.0,
    };
    let sample = square(frame, level);
    let floor = square(frame, -78.0);
    match sound {
        Sound::LeftOnly if frame >= 96_000 => [sample, floor],
        Sound::RightOnly if frame >= 96_000 => [floor, sample],
        Sound::AntiPhase => [sample, -sample],
        _ => [sample, sample],
    }
}

fn write_pcm24(path: &Path, sound: Sound) {
    io_fixture::write_pcm24(
        path,
        RATE,
        sound.channels() as u16,
        FRAMES as usize,
        |frame, channel| samples(sound, frame as i64)[channel],
    );
}

struct Case {
    root: tempfile::TempDir,
    analysis: PathBuf,
    map: PathBuf,
    ledger: PathBuf,
}

impl Case {
    fn new(sound: Sound) -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path();
        fs::write(
            work.join("otohane.yaml"),
            "work_id: synthetic\ntracks: [Tr1]\nscript: script.txt\nediting_profile: profile.json\naudio: {edit: edit.wav}\noutput: output\n",
        )
        .unwrap();
        fs::write(work.join("script.txt"), format!("{LINE}\n")).unwrap();
        fs::write(work.join("profile.json"), "{}").unwrap();
        save_json(
            work.join("recording.json"),
            &profile_recording("synthetic", json!({"Tr1": {"asr": "asr.json"}})),
        );
        let (asr_start, asr_end) = sound.asr_range();
        write_pcm24(&work.join("edit.wav"), sound);
        let lines = [(LINE, asr_start, asr_end)];
        save_json(
            work.join("asr.json"),
            &recorded_verified(file_sha(&work.join("edit.wav")), FRAMES, &lines),
        );
        let track = prepared(work);
        let clock = track.snapshot.bundle().clock();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let asr = transcript_observation(&track, verified_transcript(&track, &lines));
        let (audible_start, audible_end) = sound.audible_range();
        let audible = DisjointSpans::new(clock, vec![range(audible_start, audible_end)]).unwrap();
        let envelope = recorded(
            &track,
            "envelope",
            ObservationValue::Envelope(AcousticEnvelope {
                windows: (0..FRAMES)
                    .step_by(WINDOW as usize)
                    .map(|start| {
                        let window = range(start, (start + WINDOW).min(FRAMES));
                        let rms = if audible.intersects(window).unwrap() {
                            0.031_622_776_6
                        } else {
                            0.0
                        };
                        EnvelopeWindow {
                            range: window,
                            channels: vec![ChannelEnvelope { rms, peak: rms }; sound.channels()],
                        }
                    })
                    .collect(),
            }),
            [
                ("window_samples".into(), WINDOW.to_string()),
                ("hop_samples".into(), WINDOW.to_string()),
            ]
            .into_iter()
            .collect(),
        );
        let analysis = work.join("analysis");
        let analysis_id = otohane_cli::pass::analyze_recorded(
            &track,
            &asr,
            &envelope,
            &audible,
            &DisjointSpans::empty(clock),
            None,
            &analysis,
        )
        .unwrap();
        let project = analysis.join("synthetic_Tr1");
        fs::create_dir_all(&project).unwrap();
        fs::rename(
            analysis.join(analysis_id.to_hex()),
            project.join(analysis_id.to_hex()),
        )
        .unwrap();
        fs::write(
            project.join("latest.json"),
            serde_json::to_string(&analysis_id.to_hex()).unwrap(),
        )
        .unwrap();
        let map = work.join("map");
        let report = recorded_cli(
            work,
            work,
            "map",
            &cli_args!["--track", "Tr1", "--analysis", analysis, "--out", map],
            0,
        );
        assert_eq!(report, load_json(map.join("map.json")));
        let draft = load_json(map.join("edit.draft.json"));
        let boundaries = array(&draft["boundaries"]);
        let boundary = |frame, origin: &str| {
            boundaries
                .iter()
                .find(|point| point["frame"] == frame && point["origin"] == origin)
                .unwrap_or_else(|| panic!("missing {origin} boundary at {frame}"))["id"]
                .clone()
        };
        let [line] = array(&report["dialogue_lines"]) else {
            panic!("expected one dialogue line in the map: {report}");
        };
        let use_segment = json!({
            "id": "use", "kind": "use", "start": boundary(asr_start,"reading_edge"),
            "end": boundary(asr_end,"reading_edge"), "lines": [line], "performance_lines": []
        });
        let mut segments = vec![use_segment];
        if asr_start > 0 {
            segments.insert(
                0,
                json!({
                    "id": "lead", "kind": "drop", "start": boundary(0,"source_edge"), "end": boundary(asr_start,"reading_edge"),
                    "reason": "retake", "heard": covering_clip(&report, 0, asr_start), "content": "noise"
                }),
            );
        }
        segments.push(json!({
            "id": "tail", "kind": "drop", "start": boundary(asr_end,"reading_edge"), "end": boundary(FRAMES,"source_edge"),
            "reason": "retake", "heard": covering_clip(&report, asr_end, FRAMES), "content": "noise"
        }));
        let mut ledger = draft;
        ledger["segments"] = json!(segments);
        ledger["se_anchors"] = json!([]);
        let ledger_path = work.join("edit.json");
        save_json(&ledger_path, &ledger);
        Self {
            root,
            analysis,
            map,
            ledger: ledger_path,
        }
    }

    fn check(&self, code: i32) -> Value {
        let facts = self.root.path().join("drop-facts.json");
        if code == 0 {
            owner_confirm_drops(self.root.path(), "Tr1", None, &self.ledger, &facts);
        }
        recorded_cli(
            self.root.path(),
            self.root.path(),
            "check",
            &cli_args![
                "--track",
                "Tr1",
                "--analysis",
                self.analysis,
                "--edit",
                self.ledger,
                "--map",
                self.map.join("map.json"),
                "--drop-heard",
                facts
            ],
            code,
        )["tracks"][0]
            .clone()
    }
}

fn loud_findings(report: &Value) -> Vec<Value> {
    array(&report["reasons"])
        .iter()
        .filter(|reason| reason["detail"]["finding"]["kind"] == "loud_splice_edge")
        .cloned()
        .collect()
}

#[test]
fn synthetic_mid_word_splice_warns_without_blocking_and_quiet_mint_clears_it() {
    let case = Case::new(Sound::MidWord);
    let hints = load_json(case.map.join("splice-edge-hints.json"));
    assert_eq!(hints["schema"], "otohane.splice-edge-hints.v1");
    let hint = array(&hints["hints"])
        .iter()
        .find(|hint| hint["source_frame"] == 96_000)
        .expect("mid-word map hint");
    assert_eq!(hint["origin"], "reading_edge");
    assert!(hint["before_rms_dbfs"].as_f64().unwrap() > -48.0);
    assert!(hint["after_rms_dbfs"].as_f64().unwrap() > -48.0);
    let valley = &hint["nearest_quiet_valley"];
    assert!(valley["source_frame"].as_i64().unwrap() >= 105_600);
    assert!(load_json(case.map.join("map.json"))
        .get("splice_edge_hints")
        .is_none());
    assert_eq!(load_json(&case.ledger)["schema"], "otohane.edit.v3");

    let checked = case.check(0);
    let warnings = loud_findings(&checked);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["detail"]["blocking"], false);
    assert_fields(
        &warnings[0]["detail"]["finding"],
        json!({"origin": "reading_edge", "direction": "use_to_drop"}),
    );
    assert!(
        warnings[0]["detail"]["finding"]["nearest_quiet_valley"]["source_frame"]
            .as_i64()
            .unwrap()
            >= 105_600
    );

    fs::remove_file(case.map.join("splice-edge-hints.json")).unwrap();
    assert_eq!(loud_findings(&case.check(0)), warnings);
    fs::write(case.map.join("splice-edge-hints.json"), "{}").unwrap();
    assert_eq!(loud_findings(&case.check(0)), warnings);

    let original = load_json(&case.ledger);
    let sha = original["source"]["sha256"].as_str().unwrap();
    let mut invalid_mint = original.clone();
    let invalid_id = format!("mint:{sha}:96000");
    invalid_mint["boundaries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": invalid_id, "frame": 96_000, "origin": "minted"}));
    invalid_mint["segments"][0]["end"] = json!(invalid_id);
    invalid_mint["segments"][1]["start"] = json!(invalid_id);
    save_json(&case.ledger, &invalid_mint);
    let rejected = case.check(4);
    assert!(rejected["error"]
        .as_str()
        .unwrap()
        .contains("20 ms 窓が静かではありません"));

    let candidate = valley["source_frame"].as_i64().unwrap();
    let minted_id = valley["suggested_boundary_id"].as_str().unwrap();
    let mut corrected = original;
    corrected["boundaries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": minted_id, "frame": candidate, "origin": "minted"}));
    corrected["segments"][0]["end"] = json!(minted_id);
    corrected["segments"][1]["start"] = json!(minted_id);
    save_json(&case.ledger, &corrected);
    assert!(loud_findings(&case.check(0)).is_empty());
}

#[test]
fn synthetic_stereo_whisper_breath_and_word_edges_do_not_misfire() {
    for sound in [
        Sound::LeftOnly,
        Sound::RightOnly,
        Sound::AntiPhase,
        Sound::Whisper,
        Sound::Breath,
        Sound::WordOnset,
        Sound::WordEnd,
        Sound::NoValley,
    ] {
        let case = Case::new(sound);
        let checked = case.check(0);
        let warnings = loud_findings(&checked);
        assert_eq!(
            warnings.len(),
            usize::from(sound.expects_warning()),
            "{sound:?}"
        );
        for warning in &warnings {
            assert_eq!(warning["detail"]["blocking"], false);
        }
        if matches!(sound, Sound::NoValley) {
            assert!(warnings[0]["detail"]["finding"]["nearest_quiet_valley"].is_null());
        }
    }
}

#[test]
fn map_short_clips_name_impacts_and_overloads_that_check_reads_back() {
    for (sound, channels) in [(Sound::Impact, 2), (Sound::ImpactMono, 1)] {
        let case = Case::new(sound);
        let map = load_json(case.map.join("map.json"));
        let transients: Vec<_> = array(&map["short_clips"])
            .iter()
            .flat_map(|clip| array(&clip["transients"]).iter().cloned())
            .collect();
        let impulse = transients
            .iter()
            .find(|t| t["kind"] == "impulse")
            .unwrap_or_else(|| panic!("{transients:?}"));
        assert!((150_000..150_480).contains(&impulse["source_frame"].as_i64().unwrap()));
        assert!(impulse["rms_10ms_dbfs"].as_f64().unwrap() > -6.0);
        assert!(impulse["rise_db"].as_f64().unwrap() >= 12.0);
        assert!((impulse["peak_dbfs"].as_f64().unwrap() + 1.0).abs() < 1e-5);
        assert!(impulse.get("peak_source_frame").is_none());

        let overloads: Vec<_> = transients
            .iter()
            .filter(|t| t["kind"] == "overload")
            .collect();
        assert_eq!(overloads.len(), 2, "{sound:?}: {overloads:?}");
        let first = overloads[0];
        assert_eq!(first["source_frame"].as_i64().unwrap(), 60_000);
        assert_eq!(first["last_frame"].as_i64().unwrap(), 60_002);
        assert_eq!(first["peak_source_frame"].as_i64().unwrap(), 60_001);
        assert!(first["peak_dbfs"].as_f64().unwrap().abs() < 1e-5);
        assert_eq!(first["samples"].as_u64().unwrap(), 3 * channels);
        let second = overloads[1];
        assert_eq!(second["source_frame"].as_i64().unwrap(), 72_000);
        assert_eq!(second["last_frame"].as_i64().unwrap(), 72_000);
        assert_eq!(second["peak_source_frame"].as_i64().unwrap(), 72_000);
        assert!((second["peak_dbfs"].as_f64().unwrap() + 0.04).abs() < 0.001);
        assert_eq!(second["samples"].as_u64().unwrap(), channels);
        assert_eq!(case.check(0)["status"], "complete");
    }

    let quiet = load_json(Case::new(Sound::MidWord).map.join("map.json"));
    assert!(array(&quiet["short_clips"])
        .iter()
        .all(|clip| clip.get("transients").is_none()));
}
