use std::{
    env,
    io::{self, Write},
};

use crate::pass::{self, VoicePassError};

mod align;
mod arguments;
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
    Arguments, Command, ANALYZE_HELP, HELP, INPUT_HELP, MAP_HELP, OUTPUT_HELP, PROBE_HELP,
    RUNTIME_HELP, TRANSCRIPT_HELP,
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
    if let [flag] = args.as_slice() {
        if flag == "--version" || flag == "-V" {
            write_stdout(&format!("otohane {}", env!("CARGO_PKG_VERSION")));
            return 0;
        }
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

fn is_help_flag(arg: &str) -> bool {
    arg == "--help" || arg == "-h"
}

fn command_help(command: &str) -> Option<(&'static str, bool)> {
    match command {
        "align" => Some((align::HELP, false)),
        "config" => Some((config::HELP, false)),
        "doctor" => Some((doctor::HELP, false)),
        "init" => Some((init::HELP, false)),
        "install" => Some((lifecycle::HELP, false)),
        "mix" => Some((mix::HELP, false)),
        "script" => Some((script::HELP, false)),
        "se" => Some((se::HELP, false)),
        "pack" => Some((pass::pack::HELP, false)),
        "attest" => Some((pass::attest::HELP, false)),
        "reconcile" => Some((pass::reconcile::HELP, false)),
        "analyze" => Some((ANALYZE_HELP, true)),
        "propose" => Some((propose::HELP, true)),
        "build" | "check" | "status" | "excerpt" => Some((OUTPUT_HELP, true)),
        "probe" => Some((PROBE_HELP, true)),
        "transcript" => Some((TRANSCRIPT_HELP, true)),
        "map" => Some((MAP_HELP, true)),
        _ => None,
    }
}

fn subcommand_help(command: &str, sub: &str) -> Option<&'static str> {
    match (command, sub) {
        ("pack", "asr" | "drop" | "mix") => Some(pass::pack::HELP),
        ("config", "schema" | "show" | "explain" | "validate") => Some(config::HELP),
        ("se", "index" | "check" | "resolve" | "audition") => Some(se::HELP),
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
        [command, flag] if is_help_flag(flag) => {
            let (details, include_work_input) = command_help(command)?;
            Some(if include_work_input {
                format!("{details}\n\n{INPUT_HELP}")
            } else {
                details.to_owned()
            })
        }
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
