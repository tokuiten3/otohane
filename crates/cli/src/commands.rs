use std::{
    env,
    io::{self, Write},
};

use crate::pass::{self, VoicePassError};

mod align;
mod arguments;
mod audio;
mod audition_se;
mod cli_args;
mod config;
mod doctor;
pub(crate) mod excerpt;
mod file_set;
mod init;
mod lifecycle;
pub(crate) mod map;
mod mix;
mod observation;
pub(crate) mod probe;
pub(crate) mod propose;
mod recording;
mod report;
mod script;
mod se;
mod se_divergence;
mod state;
mod transcript;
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
        return match pass::ExecutableIdentity::current() {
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
    let build_command = args
        .iter()
        .find(|arg| arg.as_str() != "--json")
        .is_some_and(|arg| arg == "build");
    let (json, stripped) = match cli_args::extract_json_flag(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            let json_out = args.iter().any(|arg| arg == "--json");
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
    let (details, shared): (&str, &[&str]) = match command {
        "align" => (align::HELP, &[]),
        "config" => (config::HELP, &[]),
        "doctor" => (doctor::HELP, &[]),
        "init" => (init::HELP, &[]),
        "install" => (lifecycle::HELP, &[]),
        "mix" => (mix::HELP, &[]),
        "script" => (script::HELP, &[]),
        "audio" => (audio::HELP, &[]),
        "se" => (se::HELP, &[]),
        "pack" => (pass::pack::HELP, &[]),
        "attest" => (pass::attest::HELP, &[]),
        "reconcile" => (pass::reconcile::HELP, &[]),
        "analyze" => (ANALYZE_HELP, &[JOBS_HELP, EXIT_STATUS_HELP, INPUT_HELP]),
        "propose" => (propose::HELP, &[INPUT_HELP]),
        "build" => (BUILD_HELP, &[JOBS_HELP, EXIT_STATUS_HELP, INPUT_HELP]),
        "check" => (CHECK_HELP, &[JOBS_HELP, EXIT_STATUS_HELP, INPUT_HELP]),
        "status" => (STATUS_HELP, &[JOBS_HELP, EXIT_STATUS_HELP, INPUT_HELP]),
        "excerpt" => (EXCERPT_HELP, &[EXIT_STATUS_HELP, INPUT_HELP]),
        "probe" => (PROBE_HELP, &[INPUT_HELP]),
        "transcript" => (TRANSCRIPT_HELP, &[EXIT_STATUS_HELP, INPUT_HELP]),
        "map" => (MAP_HELP, &[INPUT_HELP]),
        _ => return None,
    };
    let mut sections = Vec::new();
    let usage_prefix = format!("otohane {command}");
    if !details.contains(&usage_prefix) {
        sections.push(usage);
    }
    sections.push(details);
    sections.extend(shared);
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

fn dispatch(args: &[String], json: bool) -> Result<i32, VoicePassError> {
    let Some((command, rest)) = args.split_first() else {
        return run_work_command(args, json);
    };
    let report = match command.as_str() {
        "install" => return Ok(lifecycle::run(rest, json)),
        "align" => align::run(rest)?,
        "config" => config::run(rest, json)?,
        "init" => init::run(rest)?,
        "doctor" => doctor::run(rest)?,
        "audio" => audio::run(rest)?,
        "se" => se::run(rest)?,
        "script" => script::run(rest)?,
        "pack" => pass::pack::run(rest)?,
        "attest" => pass::attest::run(rest)?,
        "reconcile" => {
            let report = pass::reconcile::run(rest)?;
            let complete = report["complete"].as_bool() == Some(true);
            print_artifacts(&report, json);
            return Ok(if complete { 0 } else { 2 });
        }
        "propose" => propose::run(rest)?,
        "mix" => mix::run(rest)?,
        "probe" => {
            let request = probe::Request::parse(rest)?;
            config::load(&request.work)?;
            request.run()?
        }
        "map" => {
            let input = arguments::MapArguments::parse(rest)?;
            map::run(input)?
        }
        _ => return run_work_command(args, json),
    };
    print_artifacts(&report, json);
    Ok(0)
}

fn run_work_command(args: &[String], json: bool) -> Result<i32, VoicePassError> {
    let input = Arguments::parse(args)?;

    if input.draft {
        otohane_render::build_cache::BuildCache::disable_for_process();
    }
    let config = config::load(&input.work)?;
    let _stage = (input.command == Command::Build).then(|| {
        otohane_render::build_timing::start(otohane_render::build_timing::TimingStage::Build)
    });
    Ok(work::run(input, &config)?.print(json))
}

pub(crate) fn write_stdout(text: &str) {
    let mut out = io::stdout().lock();
    if let Err(error) = writeln!(out, "{text}") {
        if error.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("stdout write error: {error}");
        }
    }
}

fn print_artifacts(report: &serde_json::Value, json: bool) {
    if json {
        write_stdout(&report.to_string());
    } else {
        write_stdout(&format!("{report:#}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::util::args::words;

    #[test]
    fn flag_errors_preserve_command_dialects() {
        let error = |command: &str| {
            let args = command
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>();
            dispatch(&args, true).unwrap_err().to_string()
        };
        for (command, flag, value) in [
            ("init", "--work-id", "W"),
            ("doctor", "--machine-home", "home"),
            ("script inspect S", "--work", "W"),
            ("se index D", "--out", "O"),
            ("se resolve W", "--out", "O"),
            ("se audition W", "--out", "O"),
            ("config schema", "--kind", "work"),
            ("align", "--audio", "A"),
        ] {
            let duplicate = if command == "align" {
                "重複した引数"
            } else {
                "引数が重複しています"
            };
            assert_eq!(
                error(&format!("{command} {flag}={value} {flag}")),
                format!("{duplicate} {flag}")
            );
            for suffix in ["", "="] {
                assert_eq!(
                    error(&format!("{command} {flag}{suffix}")),
                    format!("{flag} に値が必要です")
                );
            }
            assert_eq!(
                error(&format!("{command} {flag}={value} --other")),
                "未対応の引数 --other"
            );
        }
        assert_eq!(error("se check"), se::HELP);
        assert_eq!(error("se check L L"), "余分な位置引数 L");
        assert_eq!(error("se check L --other=x"), "未対応の引数 --other");
        for (command, help) in [
            ("pack drop W", pass::pack::HELP),
            ("pack mix", pass::pack::HELP),
            ("reconcile", pass::reconcile::HELP),
        ] {
            assert_eq!(
                error(&format!("{command} --out=O --out")),
                "duplicate --out"
            );
            for suffix in ["", "="] {
                assert_eq!(error(&format!("{command} --out{suffix}")), help);
            }
            assert_eq!(
                error(&format!("{command} --out=O --other")),
                format!("unsupported argument --other\n{help}")
            );
        }
    }

    #[test]
    fn help_texts_stay_in_sync_with_v02_flags_and_decisions_layout() {
        let help = help_text(&words(&["--help"])).unwrap();
        for needle in [
            "config validate <WORK> --json [--expect-hash SHA256]",
            "se resolve <WORK> [--out <FILE>] [--force] [--machine-home DIR] [--json]",
            "[--drop-heard PATH] [--final-asr]",
            "(--build-report FILE | --mix-report FILE)",
            "[--post-mix-asr FILE]",
            "otohane map <work> --track ID [--speaker ID] [--analysis DIR] [--out DIR]",
            "otohane propose <work> --track ID [--analysis DIR]",
            "decisions/<track>.json",
            "se_overrides",
            "accepted_findings",
            "heard_lines",
        ] {
            assert!(help.contains(needle), "HELP missing {needle}");
        }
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

        assert_eq!(
            dispatch(&words(&["config", "schema"]), false).expect("zero-flag schema"),
            0
        );
    }
}
