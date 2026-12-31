use super::support::*;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const TRACKS: [&str; 4] = ["Tr3", "Tr1", "Tr4", "Tr2"];

struct ParallelFixture {
    _root: tempfile::TempDir,
    work: PathBuf,
    analysis: PathBuf,
    edits: PathBuf,
    maps: PathBuf,
    output: PathBuf,
    temp: PathBuf,
    home: PathBuf,
    recording: PathBuf,
}

impl ParallelFixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let analysis = root.path().join("analysis");
        let edits = root.path().join("edits");
        let maps = root.path().join("maps");
        let output = work.join("output");
        let temp = root.path().join("temp");
        let home = root.path().join("home");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(
            work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: parallel-fixture\noutput: output\nscript: 'script/Tr{n}.txt'\naudio: {edit: 'recording/Tr{n}.wav'}\ntracks: [Tr3, Tr1, Tr4, Tr2]\n",
        )
        .unwrap();
        fs::create_dir_all(work.join("script")).unwrap();
        fs::create_dir_all(work.join("recording")).unwrap();
        for track in TRACKS {
            fs::write(
                work.join(format!("script/{track}.txt")),
                "台詞です\n別の台詞です\n",
            )
            .unwrap();
            write_wav(
                &work.join(format!("recording/{track}.wav")),
                2_000.0,
                48_960,
            );
        }
        let sha = file_sha(&work.join("recording/Tr3.wav"));
        let asr = recorded_verified(
            sha,
            FRAMES,
            &[("台詞です", 0, 48_000), ("別の台詞です", 336_000, FRAMES)],
        );
        write_json(work.join("recorded-asr.json"), &asr);
        let recording = work.join("recording.json");
        Self::write_recording(&recording, Path::new("/usr/bin/true"));
        Self {
            _root: root,
            work,
            analysis,
            edits,
            maps,
            output,
            temp,
            home,
            recording,
        }
    }

    fn write_recording(path: &Path, soundcraft: &Path) {
        let tracks: serde_json::Map<_, _> = TRACKS
            .iter()
            .map(|&track| {
                (
                    track.into(),
                    json!({
                        "asr":"recorded-asr.json", "protected":[[0,48960],[335040,336480]]
                    }),
                )
            })
            .collect();
        write_json(path, &recording_inputs(soundcraft, json!(tracks)));
    }

    fn enable_soundcraft(&self) {
        Self::write_recording(&self.recording, &super::support::binary());
    }

    fn compare_jobs(&self, verb: &str, args: &[&OsStr], expected: i32) {
        assert_same_run(&self.run(verb, args, 1), &self.run(verb, args, 4), expected);
    }

    fn run(&self, verb: &str, args: &[&OsStr], jobs: usize) -> Output {
        let mut command = cli_command();
        command.arg(verb).arg(&self.work).args(args);
        if !matches!(verb, "map" | "verify") {
            command.arg("--jobs").arg(jobs.to_string());
        }
        command
            .arg("--json")
            .env("HOME", &self.home)
            .env("OTOHANE_HOME", self.home.join(".otohane"))
            .env("OTOHANE_RECORDING", &self.recording)
            .env("OTOHANE_TEMP_ROOT", &self.temp)
            .env("OTOHANE_BUILD_CACHE_DIR", self.temp.join("build-cache"))
            .output()
            .unwrap()
    }

    fn reset_analysis(&self) {
        if self.analysis.exists() {
            fs::remove_dir_all(&self.analysis).unwrap();
        }
        self.reset_build();
    }

    fn reset_build(&self) {
        for path in [&self.output, &self.temp] {
            if path.exists() {
                fs::remove_dir_all(path).unwrap();
            }
        }
    }

    fn analyze(&self, jobs: usize) -> Output {
        self.run("analyze", &os_args!["--out", self.analysis], jobs)
    }

    fn prepare_build_inputs(&self) {
        for track in TRACKS {
            let project = format!("parallel-fixture_{track}");
            let map_root = self.maps.join(track);
            let args = os_args![
                "--track",
                track,
                "--analysis",
                self.analysis,
                "--out",
                map_root
            ];
            let output = self.run("map", &args, 1);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let map = read_json(map_root.join("map.json"));
            let authored = keep_edit(&map_root, &map);
            fs::create_dir_all(self.edits.join(&project)).unwrap();
            fs::create_dir_all(self.maps.join(&project)).unwrap();
            write_json(self.edits.join(&project).join("edit.json"), &authored);
            otohane_foundation::clone_copy::clone_copy2(
                map_root.join("map.json"),
                self.maps.join(&project).join("map.json"),
            )
            .unwrap();
        }
    }

    fn compare_builds(&self, expected: i32, before_parallel: impl FnOnce()) -> Value {
        self.reset_build();
        let serial = self.build(1);
        let artifacts = manifest(&self.output);
        self.reset_build();
        before_parallel();
        let parallel = self.build(4);
        assert_same_run(&serial, &parallel, expected);
        assert_eq!(artifacts, manifest(&self.output));
        assert_no_staging(&self.output, &parallel);
        public_report(parallel, "build", expected)
    }

    fn build(&self, jobs: usize) -> Output {
        let args = os_args![
            "--analysis",
            self.analysis,
            "--edit",
            self.edits,
            "--map",
            self.maps
        ];
        self.run("build", &args, jobs)
    }
}

fn manifest(root: &Path) -> BTreeMap<String, (u64, String)> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, (u64, String)>) {
        let mut entries = fs::read_dir(dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                visit(root, &path, out);
            } else if metadata.is_file() {
                let bytes = fs::read(&path).unwrap();
                out.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    (bytes.len() as u64, format!("{:x}", Sha256::digest(bytes))),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    if root.exists() {
        visit(root, root, &mut out);
    }
    out
}

#[test]
fn check_locks_output_before_resolving_a_requested_build() {
    let fixture = ParallelFixture::new();
    let lock = fixture.output.join(".otohane/locks/work-run.lock");
    fs::create_dir_all(&lock).unwrap();
    let report = fixture.work.join("missing/build-report.json");
    let output = fixture.run(
        "check",
        &os_args!["--track", "Tr3", "--build-report", report],
        1,
    );
    assert_eq!(output.status.code(), Some(4));
    let result = String::from_utf8(output.stdout).unwrap();
    assert!(result.contains("work-run lock failed"), "{result}");
}
fn assert_no_staging(output_root: &Path, run: &Output) {
    const STAGING: &[u8] = b".otohane/staging";
    assert!(!output_root.join(".otohane/staging").exists());
    assert!(!run
        .stdout
        .windows(STAGING.len())
        .any(|bytes| bytes == STAGING));
    for path in manifest(output_root).keys() {
        let bytes = fs::read(output_root.join(path)).unwrap();
        assert!(
            !bytes.windows(STAGING.len()).any(|bytes| bytes == STAGING),
            "{path} refers to the staging root"
        );
    }
}

fn assert_same_run(jobs1: &Output, jobs4: &Output, expected: i32) {
    for output in [jobs1, jobs4] {
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(jobs1.stdout, jobs4.stdout, "jobs changed report bytes");
    serde_json::from_slice::<Value>(&jobs1.stdout).unwrap();
}

#[test]
fn parallel_analyze_check_status_and_partial_failure_are_byte_identical() {
    let fixture = ParallelFixture::new();

    fixture.reset_analysis();
    let analyze1 = fixture.analyze(1);
    let analysis_manifest1 = manifest(&fixture.analysis);
    let state_manifest1 = manifest(&fixture.output);
    fixture.reset_analysis();
    let analyze4 = fixture.analyze(4);
    assert_same_run(&analyze1, &analyze4, 0);
    assert_eq!(analysis_manifest1, manifest(&fixture.analysis));
    assert_eq!(state_manifest1, manifest(&fixture.output));
    let analyzed = public_report(analyze4, "analyze", 0);
    assert_eq!(
        array(&analyzed["tracks"])
            .iter()
            .map(|track| track["track"].as_str().unwrap())
            .collect::<Vec<_>>(),
        TRACKS
    );

    fixture.compare_jobs("check", &[], 0);
    fixture.compare_jobs("status", &[], 2);

    let mut recording = read_json(&fixture.recording);
    recording["tracks"]["Tr1"]["asr"] = json!("missing-asr.json");
    write_json(&fixture.recording, &recording);
    fixture.reset_analysis();
    let failed1 = fixture.analyze(1);
    fixture.reset_analysis();
    let failed4 = fixture.analyze(4);
    assert_same_run(&failed1, &failed4, 4);
    let failed = public_report(failed4, "analyze", 4);
    assert_fields(
        &failed["tracks"][1],
        json!({"track": "Tr1", "status": "not_run"}),
    );
    assert_eq!(failed["tracks"][0]["status"], "complete");
    assert_eq!(failed["tracks"][2]["status"], "complete");
    assert_eq!(failed["tracks"][3]["status"], "complete");
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn parallel_build_check_and_status_publish_identical_artifacts() {
    let fixture = ParallelFixture::new();
    fixture.reset_analysis();
    let analyze1 = fixture.analyze(1);
    fixture.reset_analysis();
    let analyze4 = fixture.analyze(4);
    assert_same_run(&analyze1, &analyze4, 0);
    fixture.prepare_build_inputs();
    fixture.enable_soundcraft();

    let built = fixture.compare_builds(0, || {});
    let reports = array(&built["tracks"])
        .iter()
        .map(|track| {
            PathBuf::from(
                track["artifacts"][0]
                    .as_str()
                    .expect("published build artifact"),
            )
            .join("build-report.json")
        })
        .collect::<Vec<_>>();

    fixture.compare_jobs("status", &[], 0);
    fixture.compare_jobs("check", &[], 0);

    let mut args = os_args!["--edit", fixture.edits, "--map", fixture.maps].to_vec();
    for report in &reports {
        args.extend([OsStr::new("--build-report"), report.as_os_str()]);
    }
    fixture.compare_jobs("check", &args, 0);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn parallel_build_one_track_failure_matches_serial_attempts_and_artifacts() {
    let fixture = ParallelFixture::new();
    fixture.reset_analysis();
    fixture.analyze(1);
    fixture.prepare_build_inputs();
    fixture.enable_soundcraft();
    let mut recording = read_json(&fixture.recording);
    recording["tracks"]["Tr1"]["script_match"] = json!("missing-script-match.json");
    write_json(&fixture.recording, &recording);

    let built = fixture.compare_builds(4, || {
        let crashed = fixture
            .output
            .join(".otohane/staging/run-crashed/parallel-fixture_Tr3");
        fs::create_dir_all(&crashed).unwrap();
        fs::write(crashed.join("mix.wav"), b"partial").unwrap();
    });
    assert_fields(
        &built["tracks"][1],
        json!({"track": "Tr1", "status": "not_run"}),
    );
    assert!(array(&built["tracks"][1]["artifacts"]).is_empty());
    for (index, track) in array(&built["tracks"]).iter().enumerate() {
        if index != 1 {
            assert!(!array(&track["artifacts"]).is_empty());
        }
        let attempt = format!("parallel-fixture_{}.json", TRACKS[index]);
        read_json(fixture.output.join(".otohane/attempts").join(attempt));
    }
}
