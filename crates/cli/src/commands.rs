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
mod propose;
mod recording;
mod report;
pub mod script;
pub mod se;
mod se_divergence;
mod state;
mod transcript;
pub(crate) mod util;
mod verify;
mod voice_draft;
pub(crate) mod wav;
mod work;
use arguments::{
    Arguments, Command, ANALYZE_HELP, AUDITION_SE_HELP, HELP, INPUT_HELP, MAP_HELP, OUTPUT_HELP,
    PROBE_HELP, RUNTIME_HELP, TRANSCRIPT_HELP,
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
    match args.as_slice() {
        [flag] if flag == "--version" || flag == "-V" => {
            write_stdout(&format!("otohane {}", env!("CARGO_PKG_VERSION")));
            return 0;
        }
        [flag] if flag == "--help" || flag == "-h" => {
            write_stdout(&format!("{HELP}\n\n{INPUT_HELP}\n\n{ANALYZE_HELP}\n\n{OUTPUT_HELP}\n\n{}\n\n{PROBE_HELP}\n\n{TRANSCRIPT_HELP}\n\n{}\n\n{MAP_HELP}\n\n{}\n\n{}\n\n{AUDITION_SE_HELP}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{RUNTIME_HELP}", mix::HELP, align::HELP, propose::HELP, verify::HELP, pass::pack::HELP, pass::attest::HELP, pass::reconcile::HELP, lifecycle::HELP));
            return 0;
        }
        [command, flag] if flag == "--help" || flag == "-h" => {
            let details = match command.as_str() {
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
                "verify" => Some((verify::HELP, true)),
                "audition-se" => Some((AUDITION_SE_HELP, true)),
                _ => None,
            };
            if let Some((details, include_work_input)) = details {
                if include_work_input {
                    write_stdout(&format!("{details}\n\n{INPUT_HELP}"));
                } else {
                    write_stdout(details);
                }
                return 0;
            }
        }
        _ => {}
    }
    if let Some(code) = lifecycle::dispatch(&args) {
        return code;
    }

    let json = args.iter().any(|arg| arg == "--json");
    let build_command = args.first().is_some_and(|arg| arg == "build");
    dispatch(&args, json)
        .unwrap_or_else(|error| Report::command_error(error, build_command).print(json))
}

fn dispatch(args: &[String], json: bool) -> Result<i32, VoicePassError> {
    match args.first().map(String::as_str) {
        Some("align") => {
            print_artifacts(align::run(&args[1..])?, json);
            return Ok(0);
        }
        Some("config") => return Ok(config::run(&args[1..])?),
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
        Some("verify") => {
            pass::prepare_resources()?;
            return Ok(verify::print(&verify::run(&args[1..])?, json));
        }
        _ => (),
    }
    let input = Arguments::parse(args)?;
    if input.draft {
        otohane_render::build_cache::BuildCache::disable_for_process();
    }
    pass::prepare_resources()?;
    let config = config::load(&input.work, input.profile.clone())?;
    let command = match input.command {
        Command::Probe => {
            print_artifacts(probe::run(input)?, json);
            return Ok(0);
        }
        Command::AuditionSe => {
            print_artifacts(audition_se::run(input)?, json);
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
