use super::edit::voice_plan;
use otohane_cli::pass::VoicePassOptions;
use otohane_plan::time::{Clock, Source};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn voice_pass_options<'a>(
    work_root: &'a Path,
    soundcraft_binary: &'a Path,
    output: &'a Path,
    clock: Clock<Source>,
) -> VoicePassOptions<'a> {
    VoicePassOptions {
        work_root,
        soundcraft_binary,
        output,
        program_clock: voice_plan(clock).program_clock,
        work_gain_tracks: &[],
        referrals: vec![],
        script_match: None,
    }
}

pub(crate) fn cli_json(command: &mut std::process::Command, args: &[&str]) -> (bool, Value) {
    let output = command.args(args).arg("--json").output().unwrap();
    let report = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
    (output.status.success(), report)
}

pub(crate) fn binary() -> PathBuf {
    PathBuf::from(
        std::env::var_os("SOUNDCRAFT_TEST_BINARY")
            .expect("set SOUNDCRAFT_TEST_BINARY to the real SoundCraft CLI"),
    )
}

pub(crate) fn public_cli(
    mut command: std::process::Command,
    home: &Path,
    work: &Path,
    verb: &str,
    args: &[&std::ffi::OsStr],
) -> std::process::Output {
    command
        .arg(verb)
        .arg(work)
        .args(args)
        .arg("--json")
        .env("HOME", home)
        .env("TMPDIR", std::env::temp_dir())
        .env("OTOHANE_HOME", home.join(".otohane"))
        .output()
        .unwrap()
}

pub(crate) fn recorded_cli(
    home: &Path,
    work: &Path,
    verb: &str,
    args: &[&std::ffi::OsStr],
    expected: i32,
) -> serde_json::Value {
    let command = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), work);
    cli_report(command, home, work, verb, args, expected)
}

pub(crate) fn public_report(
    output: std::process::Output,
    verb: &str,
    expected: i32,
) -> serde_json::Value {
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{verb}: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

macro_rules! os_args {
    ($($arg:expr),* $(,)?) => { [$(::std::ffi::OsStr::new(&$arg)),*] };
}
pub(crate) use os_args;

pub(crate) fn analyze_and_map(
    cli: &impl Fn(&str, &[&std::ffi::OsStr], i32) -> serde_json::Value,
    analysis_root: &Path,
    map_dir: &Path,
) -> serde_json::Value {
    cli("analyze", &os_args!["--out", analysis_root], 0);
    cli(
        "map",
        &os_args![
            "--track",
            "Tr1",
            "--analysis",
            analysis_root,
            "--out",
            map_dir
        ],
        0,
    )
}

pub(crate) fn recording_command(executable: &Path, work: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(executable);
    command.env("OTOHANE_RECORDING", work.join("recording.json"));
    command
}

pub(crate) fn cli_command() -> std::process::Command {
    std::process::Command::new(env!("CARGO_BIN_EXE_otohane"))
}

pub(crate) fn unrecorded_command() -> std::process::Command {
    let mut command = cli_command();
    command
        .env_remove("OTOHANE_RECORDING")
        .env_remove("OTOHANE_MACHINE");
    command
}

pub(crate) fn se_audition_report(
    home: &Path,
    work: &Path,
    args: &[&std::ffi::OsStr],
    expected: i32,
) -> Value {
    let output = unrecorded_command()
        .args(["se", "audition"])
        .arg(work)
        .args(args)
        .arg("--json")
        .env("HOME", home)
        .env("TMPDIR", std::env::temp_dir())
        .env("OTOHANE_HOME", home.join(".otohane"))
        .output()
        .unwrap();
    public_report(output, "se audition", expected)
}

pub(crate) fn recording_env_command(
    recording: impl AsRef<std::ffi::OsStr>,
) -> std::process::Command {
    let mut command = cli_command();
    command.env("OTOHANE_RECORDING", recording);
    command
}

pub(crate) fn cli_report(
    command: std::process::Command,
    home: &Path,
    work: &Path,
    verb: &str,
    args: &[&std::ffi::OsStr],
    expected: i32,
) -> Value {
    public_report(public_cli(command, home, work, verb, args), verb, expected)
}

pub(crate) fn recording_report(
    root: &Path,
    work: &Path,
    verb: &str,
    args: &[&std::ffi::OsStr],
    expected: i32,
) -> Value {
    cli_report(
        recording_env_command(root.join("recording.json")),
        root,
        work,
        verb,
        args,
        expected,
    )
}
