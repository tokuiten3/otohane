use super::cli_args::{flag_error, positional_path};
use super::config::{extract_work_cast, parse_cast_value};
use crate::util::args::{ArgCursor, FlagError};
use crate::util::{invalid, InvalidResultExt};
use otohane_foundation::config::CastMember;
use otohane_io::script::Script;
use serde_json::Value;
use std::{collections::BTreeMap, io, path::PathBuf};

pub(super) const HELP: &str = "script: 台本ファイルを解析し、話者・定位・発話・SE構造を JSON で出力します。\n  otohane script inspect <FILE> [--work WORK | --cast JSON] [--json]";

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScriptInspectArgs {
    script: PathBuf,
    cast: CastSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CastSource {
    None,
    Work(PathBuf),
    Json(String),
}
impl ScriptInspectArgs {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        match cursor.next() {
            Some("inspect") if !cursor.has_inline_value() => {}
            _ => return Err(invalid(HELP)),
        }

        let mut script: Option<PathBuf> = None;
        let mut work: Option<PathBuf> = None;
        let mut cast_json: Option<String> = None;

        while let Some(word) = cursor.next() {
            match word {
                "--work" => {
                    let value = cursor.single(word, &work).map_err(flag_error)?;
                    work = Some(PathBuf::from(value));
                }
                "--cast" => {
                    let value = cursor.single(word, &cast_json).map_err(flag_error)?;
                    cast_json = Some(value.to_owned());
                }
                flag if flag.starts_with('-') => return Err(flag_error(FlagError::Unknown(flag))),
                positional => {
                    positional_path(&mut script, positional)?;
                }
            }
        }

        let cast = match (work, cast_json) {
            (Some(_), Some(_)) => return Err(invalid("--work と --cast は同時に指定できません")),
            (Some(path), None) => CastSource::Work(path),
            (None, Some(json)) => CastSource::Json(json),
            _ => CastSource::None,
        };
        Ok(Self {
            script: script.ok_or_else(|| invalid(HELP))?,
            cast,
        })
    }
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let parsed = ScriptInspectArgs::parse(args)?;
    let cast: Option<BTreeMap<String, CastMember>> = match &parsed.cast {
        CastSource::Work(work_dir) => extract_work_cast(work_dir)?,
        CastSource::Json(raw_json) => {
            let value: Value = serde_json::from_str(raw_json)
                .map_err(|err| invalid(format!("invalid --cast JSON: {err}")))?;
            let map = parse_cast_value(&value)?;
            (!map.is_empty()).then_some(map)
        }
        CastSource::None => None,
    };
    Script::inspect_json(&parsed.script, cast.as_ref()).or_invalid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::script::inspect::SCRIPT_INSPECT_SCHEMA_VERSION;
    #[test]
    fn parse_script_inspection() {
        let script =
            ScriptInspectArgs::parse(&words(&["inspect", "script.txt", "--work", "work_dir"]))
                .expect("script inspect");
        assert_eq!(script.script, PathBuf::from("script.txt"));
        assert_eq!(script.cast, CastSource::Work(PathBuf::from("work_dir")));
        assert!(ScriptInspectArgs::parse(&words(&[
            "inspect",
            "script.txt",
            "--work",
            "w",
            "--cast",
            "{}"
        ]))
        .is_err());
    }

    use std::fs;

    use crate::util::args::words;

    #[test]
    fn script_inspect_handles_u2_and_u2m_with_work_cast_or_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        let u2_path = root.join("u2.txt");
        fs::write(
            &u2_path,
            "トラック1：案内\n【右・密着・有声音囁き】\nこんにちは。\n[SE: クリック]\n",
        )
        .expect("write u2");
        let u2_str = u2_path.to_string_lossy().into_owned();
        let u2 = run(&words(&["inspect", &u2_str])).expect("inspect u2");
        assert_eq!(u2["schema"], SCRIPT_INSPECT_SCHEMA_VERSION);
        assert_eq!(u2["mode"], "u2");
        assert_eq!(u2["track"], "Tr1");
        assert_eq!(u2["title"], "案内");
        assert_eq!(u2["cast"]["solo"]["display_name"], "solo");
        assert_eq!(u2["cast"].as_object().expect("cast object").len(), 1);

        let u2m_path = root.join("u2m.txt");
        fs::write(
            &u2m_path,
            "\
トラック1：駅前
葵：おはようございます。
凛：おはよう！
",
        )
        .expect("write u2m");
        let u2m_str = u2m_path.to_string_lossy().into_owned();

        let without_cast = run(&words(&["inspect", &u2m_str])).expect("inspect without cast");
        assert_eq!(without_cast["mode"], "u2");
        assert_eq!(without_cast["cast"]["solo"]["display_name"], "solo");
        assert!(without_cast["cast"].get("a").is_none());
        assert!(without_cast["cast"].get("b").is_none());

        let cast_json = r#"{"a":{"name":"葵","acting":"落ち着いた声"},"b":{"name":"凛"}}"#;
        let with_cast =
            run(&words(&["inspect", &u2m_str, "--cast", cast_json])).expect("inspect with --cast");
        assert_eq!(with_cast["mode"], "u2m");
        assert_eq!(with_cast["cast"]["a"]["display_name"], "葵");
        assert_eq!(with_cast["cast"]["a"]["acting"], "落ち着いた声");
        assert_eq!(with_cast["cast"]["b"]["display_name"], "凛");

        let work = root.join("work");
        fs::create_dir_all(&work).expect("mkdir work");
        fs::write(
            work.join("otohane.yaml"),
            r#"
schema: otohane.work.v1
work_id: duet
cast:
  a: { name: "葵", acting: "落ち着いた声" }
  b: { name: "凛" }
tracks:
  - id: Tr1
    script: script.txt
    audio:
      edit: recording/Tr1.wav
"#,
        )
        .expect("write work yaml");
        let work_str = work.to_string_lossy().into_owned();
        let with_work =
            run(&words(&["inspect", &u2m_str, "--work", &work_str])).expect("inspect with --work");
        assert_eq!(with_work["mode"], "u2m");
        assert_eq!(with_work["cast"], with_cast["cast"]);
        assert_eq!(with_work["timeline"], with_cast["timeline"]);

        assert!(run(&words(&[
            "inspect", &u2m_str, "--work", &work_str, "--cast", cast_json
        ]))
        .is_err());

        let compiled_upper = root.join("COMPILED.YAML");
        fs::write(
            &compiled_upper,
            "schema: otohane.script.v1\nvariant: recording\ncast: {a: {name: 葵}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: おはよう}\n  - {id: b0002, kind: utterance, speaker: a, text: おはよう}\n",
        )
        .expect("write uppercase compiled yaml");
        let compiled_str = compiled_upper.to_string_lossy().into_owned();
        let compiled_out =
            run(&words(&["inspect", &compiled_str])).expect("inspect uppercase compiled yaml");
        assert_eq!(compiled_out["cast"]["a"]["display_name"], "葵");
        assert_eq!(compiled_out["timeline"][0]["display_no"], 1);
        assert_eq!(compiled_out["timeline"][1]["display_no"], 2);
    }
}
