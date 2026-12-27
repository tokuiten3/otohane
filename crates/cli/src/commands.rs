use std::{
    env,
    io::{self, Write},
};

use crate::pass::{self, VoicePassError};

mod align;
mod arguments;
mod audio;
mod audition_se;
pub mod cli_args;
mod config;
pub mod doctor;
pub(crate) mod excerpt;
mod file_set;
pub mod init;
mod lifecycle;
pub(crate) mod map;
mod mix;
mod observation;
pub(crate) mod probe;
pub(crate) mod propose;
mod recording;
mod report;
pub mod script;
pub mod se;
mod se_divergence;
mod state;
mod transcript;
pub(crate) mod util;
pub(crate) mod wav;
mod work;
use arguments::{
    command_usage, Arguments, Command, ANALYZE_HELP, BUILD_HELP, CHECK_HELP, EXCERPT_HELP,
    EXIT_STATUS_HELP, HELP, INPUT_HELP, JOBS_HELP, MAP_HELP, OUTPUT_HELP, PROBE_HELP, RUNTIME_HELP,
    STATUS_HELP, TRANSCRIPT_HELP,
};
use report::Report;

pub fn main() -> i32 {
    otohane_foundation::product_code::register(pass::PRODUCT_CODE);
    let mut raw = env::args_os().skip(1);
    let command = raw.next();
    if command.as_deref() == Some(std::ffi::OsStr::new("--internal-infer-ctc")) {
        return match otohane_perception::ctc::run(raw) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("CTC: {error}");
                1
            }
        };
    }
    let args: Vec<_> = env::args().skip(1).collect();
    if args.as_slice() == ["--build-provenance"] {
        return match pass::prepare_resources().and_then(|()| pass::ExecutableIdentity::current()) {
            Ok(identity) => {
                write_stdout(
                    &serde_json::to_string(&identity).expect("serialize build provenance"),
                );
                0
            }
            Err(error) => {
                eprintln!("{error}");
                4
            }
        };
    }
    let (json, stripped) = match cli_args::extract_json_flag(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            let json_out = args.iter().any(|arg| arg == "--json");
            let build_command = args
                .iter()
                .find(|arg| arg.as_str() != "--json")
                .is_some_and(|arg| arg == "build");
            return Report::command_error(error.into(), build_command).print(json_out);
        }
    };
    if let Some(version) = version_text(&stripped, json) {
        write_stdout(&version);
        return 0;
    }
    if let Some(help) = help_text(&stripped) {
        write_stdout(&help);
        return 0;
    }
    if stripped.first().map(String::as_str) == Some("install") {
        let install_args = prepend_json_flag(&stripped, json);
        if let Some(code) = lifecycle::dispatch(&install_args) {
            return code;
        }
    }

    let build_command = stripped.first().is_some_and(|arg| arg == "build");
    dispatch(&stripped, json)
        .unwrap_or_else(|error| Report::command_error(error, build_command).print(json))
}

fn version_text(args: &[String], json: bool) -> Option<String> {
    match args {
        [flag] if flag == "--version" || flag == "-V" => {
            let version = env!("CARGO_PKG_VERSION");
            if json {
                Some(
                    serde_json::json!({
                        "schema": "otohane.version.v1",
                        "name": "otohane",
                        "version": version,
                    })
                    .to_string(),
                )
            } else {
                Some(format!("otohane {version}"))
            }
        }
        _ => None,
    }
}

fn is_help_flag(arg: &str) -> bool {
    arg == "--help" || arg == "-h"
}

fn command_help(command: &str) -> Option<String> {
    let usage = command_usage(command)?;
    let (details, include_jobs, include_exit_status, include_work_input) = match command {
        "align" => (align::HELP, false, false, false),
        "config" => (config::HELP, false, false, false),
        "doctor" => (doctor::HELP, false, false, false),
        "init" => (init::HELP, false, false, false),
        "install" => (lifecycle::HELP, false, false, false),
        "mix" => (mix::HELP, false, false, false),
        "script" => (script::HELP, false, false, false),
        "audio" => (audio::HELP, false, false, false),
        "se" => (se::HELP, false, false, false),
        "pack" => (pass::pack::HELP, false, false, false),
        "attest" => (pass::attest::HELP, false, false, false),
        "reconcile" => (pass::reconcile::HELP, false, false, false),
        "analyze" => (ANALYZE_HELP, true, true, true),
        "propose" => (propose::HELP, false, false, true),
        "build" => (BUILD_HELP, true, true, true),
        "check" => (CHECK_HELP, true, true, true),
        "status" => (STATUS_HELP, true, true, true),
        "excerpt" => (EXCERPT_HELP, false, true, true),
        "probe" => (PROBE_HELP, false, false, true),
        "transcript" => (TRANSCRIPT_HELP, false, true, true),
        "map" => (MAP_HELP, false, false, true),
        _ => return None,
    };
    let mut sections = Vec::new();
    let usage_prefix = format!("otohane {command}");
    if !details.contains(&usage_prefix) {
        sections.push(usage);
    }
    sections.push(details);
    if include_jobs {
        sections.push(JOBS_HELP);
    }
    if include_exit_status {
        sections.push(EXIT_STATUS_HELP);
    }
    if include_work_input {
        sections.push(INPUT_HELP);
    }
    Some(sections.join("\n\n"))
}

fn subcommand_help(command: &str, sub: &str) -> Option<&'static str> {
    match (command, sub) {
        ("pack", "asr" | "drop" | "mix") => Some(pass::pack::HELP),
        ("config", "schema" | "show" | "explain" | "validate") => Some(config::HELP),
        ("audio", "inspect" | "compare" | "trim" | "loop-check") => Some(audio::HELP),
        ("se", "brief" | "import" | "index" | "check" | "resolve" | "audition") => Some(se::HELP),
        ("script", "inspect") => Some(script::HELP),
        _ => None,
    }
}

fn help_text(args: &[String]) -> Option<String> {
    match args {
        [flag] if is_help_flag(flag) => Some(format!(
            "{HELP}\n\n{INPUT_HELP}\n\n{ANALYZE_HELP}\n\n{OUTPUT_HELP}\n\n{}\n\n{PROBE_HELP}\n\n{TRANSCRIPT_HELP}\n\n{}\n\n{MAP_HELP}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{RUNTIME_HELP}",
            mix::HELP,
            align::HELP,
            propose::HELP,
            pass::pack::HELP,
            pass::attest::HELP,
            pass::reconcile::HELP,
            lifecycle::HELP
        )),
        [command, flag] if is_help_flag(flag) => command_help(command),
        [command, sub, flag] if is_help_flag(flag) => {
            subcommand_help(command, sub).map(str::to_owned)
        }
        _ => None,
    }
}

fn prepend_json_flag(args: &[String], json: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + usize::from(json));
    if json {
        out.push("--json".to_owned());
    }
    out.extend(args.iter().cloned());
    out
}

fn append_json_flag(args: &[String], json: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + usize::from(json));
    out.extend(args.iter().cloned());
    if json {
        out.push("--json".to_owned());
    }
    out
}

fn dispatch(args: &[String], json: bool) -> Result<i32, VoicePassError> {
    match args.first().map(String::as_str) {
        Some("align") => {
            print_artifacts(align::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("config") => {
            let config_args = append_json_flag(&args[1..], json);
            return Ok(config::run(&config_args)?);
        }
        Some("init") => {
            print_artifacts(init::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("doctor") => {
            print_artifacts(doctor::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("audio") => {
            print_artifacts(audio::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("se") => {
            print_artifacts(se::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("script") => {
            print_artifacts(script::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("pack") => {
            print_artifacts(pass::pack::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("attest") => {
            print_artifacts(pass::attest::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("reconcile") => {
            let result = pass::reconcile::run(&args[1..])?;
            let complete = result["complete"].as_bool() == Some(true);
            print_artifacts(result, json);
            return Ok(if complete { 0 } else { 2 });
        }
        Some("propose") => {
            pass::prepare_resources()?;
            print_artifacts(propose::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("mix") => {
            pass::prepare_resources()?;
            print_artifacts(mix::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("map") => {
            let input = arguments::MapArguments::parse(&args[1..])?;
            pass::prepare_resources()?;
            print_artifacts(map::run(input)?, json);
            return Ok(0);
        }
        _ => (),
    }
    let input = Arguments::parse(args)?;
    if input.draft {
        otohane_render::build_cache::BuildCache::disable_for_process();
    }
    pass::prepare_resources()?;
    let config = config::load(&input.work)?;
    let command = match input.command {
        Command::Probe => {
            print_artifacts(probe::run(input)?, json);
            return Ok(0);
        }
        Command::Analyze => work::TrackCommand::Analyze,
        Command::Build => work::TrackCommand::Build,
        Command::Check => work::TrackCommand::Check,
        Command::Status => work::TrackCommand::Status,
        Command::Excerpt => work::TrackCommand::Excerpt,
        Command::Transcript => work::TrackCommand::Transcript,
    };
    otohane_foundation::config::load_vocabulary().map_err(invalid)?;
    let _stage = (input.command == Command::Build).then(|| {
        otohane_render::build_timing::start(otohane_render::build_timing::TimingStage::Build)
    });
    Ok(work::run(input, command, &config)?.print(json))
}

pub(crate) fn write_stdout(text: &str) {
    let mut out = io::stdout().lock();
    if let Err(error) = writeln!(out, "{text}") {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("stdout write error: {error}");
        }
    }
}

fn print_artifacts(report: serde_json::Value, json: bool) {
    if json {
        write_stdout(&report.to_string());
    } else {
        write_stdout(&format!("{report:#}"));
    }
}

pub(crate) fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn help_text_covers_one_two_and_three_token_subcommands() {
        for valid in [
            &["--help"][..],
            &["-h"],
            &["doctor", "--help"],
            &["doctor", "-h"],
            &["pack", "asr", "--help"],
            &["pack", "asr", "-h"],
            &["pack", "drop", "--help"],
            &["pack", "mix", "--help"],
            &["config", "schema", "--help"],
            &["config", "show", "--help"],
            &["config", "explain", "--help"],
            &["config", "validate", "--help"],
            &["audio", "inspect", "--help"],
            &["audio", "compare", "--help"],
            &["audio", "trim", "--help"],
            &["audio", "loop-check", "--help"],
            &["se", "brief", "--help"],
            &["se", "import", "--help"],
            &["se", "index", "--help"],
            &["se", "check", "--help"],
            &["se", "resolve", "--help"],
            &["se", "audition", "--help"],
            &["script", "inspect", "--help"],
        ] {
            let rendered = help_text(&words(valid));
            assert!(rendered.is_some(), "expected help for {valid:?}");
        }

        // With --json extracted upfront, doctor --json --help and pack --json asr --help resolve cleanly.
        for with_json in [
            &["doctor", "--json", "--help"][..],
            &["--json", "doctor", "--help"],
            &["pack", "--json", "asr", "--help"],
            &["pack", "asr", "--json", "--help"],
        ] {
            let (json, stripped) =
                cli_args::extract_json_flag(&words(with_json)).expect("extract --json");
            assert!(json);
            assert!(
                help_text(&stripped).is_some(),
                "expected help for {with_json:?}"
            );
        }

        // Unknown subcommands must not match help.
        assert!(help_text(&words(&["pack", "bogus", "--help"])).is_none());
        assert!(help_text(&words(&["config", "bogus", "--help"])).is_none());
        assert!(help_text(&words(&["bogus", "--help"])).is_none());
    }

    #[test]
    fn per_command_help_includes_usage_line_and_required_flags() {
        let cases: &[(&str, &[&str])] = &[
            ("init", &["otohane init", "--preset", "--example"]),
            ("config", &["otohane config", "validate", "--expect-hash"]),
            (
                "se",
                &["otohane se", "resolve", "--force", "--machine-home"],
            ),
            ("script", &["otohane script inspect", "--work", "--cast"]),
            ("install", &["otohane install", "--offline", "--onnx-dir"]),
            ("doctor", &["otohane doctor", "--machine-home"]),
            ("analyze", &["otohane analyze", "--out DIR", "--jobs N"]),
            (
                "build",
                &["otohane build", "--edit PATH", "--map PATH", "--jobs N"],
            ),
            (
                "check",
                &["otohane check", "--build-report FILE", "--jobs N"],
            ),
            ("status", &["otohane status", "--jobs N"]),
            ("excerpt", &["otohane excerpt", "--track ID", "--out DIR"]),
            (
                "transcript",
                &[
                    "otohane transcript",
                    "--track ID",
                    "--audio WAV",
                    "--out DIR",
                ],
            ),
            (
                "align",
                &[
                    "otohane align",
                    "--audio FILE",
                    "--script FILE",
                    "--out DIR",
                ],
            ),
            (
                "probe",
                &["otohane probe", "--track ID", "--range START:END"],
            ),
            ("map", &["otohane map", "--track ID"]),
            ("propose", &["otohane propose", "--track ID"]),
            (
                "pack",
                &["otohane pack asr", "otohane pack drop", "otohane pack mix"],
            ),
            ("attest", &["otohane attest", "--pack DIR"]),
            (
                "reconcile",
                &["otohane reconcile", "--mix-report FILE", "--findings FILE"],
            ),
            (
                "mix",
                &[
                    "otohane mix",
                    "--build-report FILE",
                    "--config FILE",
                    "--out DIR",
                ],
            ),
        ];

        for (command, required_needles) in cases {
            let rendered = help_text(&words(&[command, "-h"]))
                .unwrap_or_else(|| panic!("missing help for {command}"));
            let long_rendered = help_text(&words(&[command, "--help"]))
                .unwrap_or_else(|| panic!("missing --help for {command}"));
            assert_eq!(rendered, long_rendered);
            for needle in *required_needles {
                assert!(
                    rendered.contains(needle),
                    "{command} -h missing {needle:?}:\n{rendered}"
                );
            }
        }

        let check_help = help_text(&words(&["check", "-h"])).expect("check -h");
        assert!(check_help.starts_with("otohane check "), "{check_help}");
        assert!(!check_help.starts_with("build:"), "{check_help}");

        let excerpt_help = help_text(&words(&["excerpt", "-h"])).expect("excerpt -h");
        assert!(
            excerpt_help.starts_with("otohane excerpt "),
            "{excerpt_help}"
        );
        assert!(!excerpt_help.starts_with("build:"), "{excerpt_help}");
    }

    #[test]
    fn version_flag_supports_plain_and_json_modes_in_any_order() {
        let expected_plain = format!("otohane {}", env!("CARGO_PKG_VERSION"));
        for plain_args in [&["-V"][..], &["--version"]] {
            let (json, stripped) =
                cli_args::extract_json_flag(&words(plain_args)).expect("extract plain version");
            assert!(!json);
            assert_eq!(
                version_text(&stripped, json).as_deref(),
                Some(expected_plain.as_str())
            );
        }

        for json_args in [
            &["--json", "-V"][..],
            &["-V", "--json"],
            &["--json", "--version"],
            &["--version", "--json"],
        ] {
            let (json, stripped) =
                cli_args::extract_json_flag(&words(json_args)).expect("extract json version");
            assert!(json);
            let rendered = version_text(&stripped, json).expect("json version output");
            let parsed: serde_json::Value =
                serde_json::from_str(&rendered).expect("valid version JSON");
            assert_eq!(parsed["schema"], "otohane.version.v1");
            assert_eq!(parsed["name"], "otohane");
            assert_eq!(parsed["version"], env!("CARGO_PKG_VERSION"));
        }

        assert!(version_text(&words(&["-V", "extra"]), false).is_none());
        assert!(version_text(&words(&["doctor"]), true).is_none());
    }

    #[test]
    fn global_json_extraction_supports_leading_middle_and_trailing_positions() {
        let (json, stripped) =
            cli_args::extract_json_flag(&words(&["--json", "config", "schema"])).expect("leading");
        assert!(json);
        assert_eq!(stripped, words(&["config", "schema"]));
        assert_eq!(
            dispatch(&stripped, json).expect("dispatch config schema"),
            0
        );

        // Zero-flag config schema also succeeds cleanly.
        assert_eq!(
            dispatch(&words(&["config", "schema"]), false).expect("zero-flag schema"),
            0
        );

        let (json, stripped) =
            cli_args::extract_json_flag(&words(&["install", "--badflag", "--json"]))
                .expect("install trailing json");
        assert!(json);
        assert_eq!(
            prepend_json_flag(&stripped, json),
            words(&["--json", "install", "--badflag"])
        );
    }
}
