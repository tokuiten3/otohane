use serde_json::Value;
use std::{fs, process::Command};

#[test]
fn final_response_aligns_without_cloud_credentials() {
    let Ok(model) = otohane_perception::setup::model_root(None) else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/dialogue-duet");
    let script = fs::read_to_string(data.join("script_a.txt")).unwrap();
    fs::write(root.join("script.txt"), &script).unwrap();
    fs::write(root.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: final.wav}\n").unwrap();
    assert!(
        Command::new(otohane_perception::setup::local_ffmpeg().unwrap())
            .args(["-v", "error", "-i"])
            .arg(data.join("speaker_a.flac"))
            .arg(root.join("final.wav"))
            .status()
            .unwrap()
            .success()
    );
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .current_dir(root)
            .env("OTOHANE_HOME", root.join("home"))
            .env("OTOHANE_CTC_ONNX_DIR", &model)
            .env("OTOHANE_PERCEPTION_CACHE_DIR", root.join("cache"))
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .env_remove("GOOGLE_API_KEY")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    };
    run(&[
        "pack",
        "asr",
        "--audio",
        "final.wav",
        "--out",
        "pack",
        "--mp4",
    ]);
    let mut response: Value =
        serde_json::from_slice(&fs::read(root.join("pack/response.template.json")).unwrap())
            .unwrap();
    response["windows"][0]["text"] = script.lines().collect::<String>().into();
    fs::write(
        root.join("final-response.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    run(&[
        "transcript",
        ".",
        "--track",
        "Tr1",
        "--audio",
        "final.wav",
        "--asr-transcript",
        "final-response.json",
        "--out",
        "text",
    ]);
    run(&[
        "excerpt",
        ".",
        "--track",
        "Tr1",
        "--from",
        "final",
        "--audio",
        "final.wav",
        "--asr-transcript",
        "final-response.json",
        "--lines",
        "1-3",
        "--out",
        "clips",
    ]);
    assert!(root.join("clips/excerpt-report.json").is_file());
}
