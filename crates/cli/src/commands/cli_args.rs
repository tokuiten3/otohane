use crate::util::{invalid, InvalidResultExt};
use std::{io, path::PathBuf};

pub fn extract_json_flag(args: &[String]) -> io::Result<(bool, Vec<String>)> {
    let mut json = false;
    let mut rest = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            if json {
                return Err(invalid("引数が重複しています --json"));
            }
            json = true;
        } else if arg.starts_with("--json=") {
            return Err(invalid("未対応の引数 --json"));
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((json, rest))
}

pub(crate) fn validate_identifier(value: &str) -> io::Result<()> {
    let mut bytes = value.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(invalid(format!("invalid identifier: {value:?}")));
    }
    Ok(())
}

pub(crate) fn parse_step_offsets(value: Option<&str>) -> io::Result<Vec<f64>> {
    let mut offsets = Vec::new();
    for part in value.unwrap_or_default().split(',') {
        let offset = part
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|offset| offset.is_finite())
            .ok_or_else(|| invalid("--steps には有限の dB 差をカンマ区切りで指定してください"))?
            + 0.0;
        if offsets.contains(&offset) {
            return Err(invalid(format!(
                "--steps の dB 差が重複しています: {offset}"
            )));
        }
        offsets.push(offset);
    }
    Ok(offsets)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitArgs {
    pub dir: PathBuf,
    pub work_id: Option<String>,
    pub preset: String,
    pub example: bool,
}

impl InitArgs {
    pub fn parse(args: &[String]) -> io::Result<Self> {
        let (_, rest) = extract_json_flag(args)?;
        let mut cursor = ArgCursor::new(&rest);
        let mut dir: Option<PathBuf> = None;
        let mut work_id: Option<String> = None;
        let mut preset: Option<String> = None;
        let mut example = false;

        while let Some(word) = cursor.next() {
            let bare = !cursor.has_inline_value();
            match word {
                "--example" if bare => {
                    if example {
                        return Err(invalid("引数が重複しています --example"));
                    }
                    example = true;
                }
                "--work-id" => {
                    if work_id.is_some() {
                        return Err(invalid("引数が重複しています --work-id"));
                    }
                    let value = cursor
                        .value()
                        .ok_or_else(|| invalid("--work-id に値が必要です"))?;
                    validate_identifier(value)?;
                    work_id = Some(value.to_owned());
                }
                "--preset" => {
                    if preset.is_some() {
                        return Err(invalid("引数が重複しています --preset"));
                    }
                    let value = cursor
                        .value()
                        .ok_or_else(|| invalid("--preset に値が必要です"))?;
                    otohane_foundation::config::Preset::parse(value).or_invalid()?;
                    preset = Some(value.to_owned());
                }
                flag if flag.starts_with('-') => {
                    return Err(invalid(format!("未対応の引数 {flag}")));
                }
                positional => {
                    if dir.is_some() {
                        return Err(invalid(format!("余分な位置引数 {positional}")));
                    }
                    dir = Some(PathBuf::from(positional));
                }
            }
        }

        Ok(Self {
            dir: dir.unwrap_or_else(|| PathBuf::from(".")),
            work_id,
            preset: preset.unwrap_or_else(|| "default".to_owned()),
            example,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorArgs {
    pub machine_home: Option<PathBuf>,
}

impl DoctorArgs {
    pub fn parse(args: &[String]) -> io::Result<Self> {
        let (_, rest) = extract_json_flag(args)?;
        let mut cursor = ArgCursor::new(&rest);
        let mut machine_home: Option<PathBuf> = None;

        while let Some(word) = cursor.next() {
            match word {
                "--machine-home" => {
                    if machine_home.is_some() {
                        return Err(invalid("引数が重複しています --machine-home"));
                    }
                    let value = cursor
                        .value()
                        .ok_or_else(|| invalid("--machine-home に値が必要です"))?;
                    machine_home = Some(PathBuf::from(value));
                }
                other => return Err(invalid(format!("未対応の引数 {other}"))),
            }
        }

        Ok(Self { machine_home })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptInspectArgs {
    pub script: PathBuf,
    pub work: Option<PathBuf>,
    pub cast_json: Option<String>,
}

impl ScriptInspectArgs {
    pub fn parse(args: &[String]) -> io::Result<Self> {
        let (_, rest) = extract_json_flag(args)?;
        let mut cursor = ArgCursor::new(&rest);
        match cursor.next() {
            Some("inspect") if !cursor.has_inline_value() => {}
            _ => return Err(invalid(super::script::HELP)),
        }

        let mut script: Option<PathBuf> = None;
        let mut work: Option<PathBuf> = None;
        let mut cast_json: Option<String> = None;

        while let Some(word) = cursor.next() {
            match word {
                "--work" => {
                    if work.is_some() {
                        return Err(invalid("引数が重複しています --work"));
                    }
                    let value = cursor
                        .value()
                        .ok_or_else(|| invalid("--work に値が必要です"))?;
                    work = Some(PathBuf::from(value));
                }
                "--cast" => {
                    if cast_json.is_some() {
                        return Err(invalid("引数が重複しています --cast"));
                    }
                    let value = cursor
                        .value()
                        .ok_or_else(|| invalid("--cast に値が必要です"))?;
                    cast_json = Some(value.to_owned());
                }
                flag if flag.starts_with('-') => {
                    return Err(invalid(format!("未対応の引数 {flag}")));
                }
                positional => {
                    if script.is_some() {
                        return Err(invalid(format!("余分な位置引数 {positional}")));
                    }
                    script = Some(PathBuf::from(positional));
                }
            }
        }

        if work.is_some() && cast_json.is_some() {
            return Err(invalid("--work と --cast は同時に指定できません"));
        }
        let script = script.ok_or_else(|| invalid(super::script::HELP))?;
        Ok(Self {
            script,
            work,
            cast_json,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SeCommand {
    Index {
        dir: PathBuf,
        out: PathBuf,
    },
    Check {
        library: PathBuf,
    },
    Resolve {
        work: PathBuf,
        out: Option<PathBuf>,
        machine_home: Option<PathBuf>,
        force: bool,
    },
    Audition {
        work: PathBuf,
        out: PathBuf,
        build_report: Option<PathBuf>,
        steps: Vec<f64>,
        cache: Option<PathBuf>,
        record_verdict: Option<PathBuf>,
    },
}

impl SeCommand {
    pub fn parse(args: &[String]) -> io::Result<Self> {
        let (_, rest) = extract_json_flag(args)?;
        let mut cursor = ArgCursor::new(&rest);
        let sub = cursor.next().ok_or_else(|| invalid(super::se::HELP))?;
        if cursor.has_inline_value() {
            return Err(invalid(super::se::HELP));
        }

        match sub {
            "index" => {
                let mut dir: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                while let Some(word) = cursor.next() {
                    match word {
                        "--out" => {
                            if out.is_some() {
                                return Err(invalid("引数が重複しています --out"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--out に値が必要です"))?;
                            out = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(invalid(format!("未対応の引数 {flag}")));
                        }
                        positional => {
                            if dir.is_some() {
                                return Err(invalid(format!("余分な位置引数 {positional}")));
                            }
                            dir = Some(PathBuf::from(positional));
                        }
                    }
                }
                let dir = dir.ok_or_else(|| invalid(super::se::HELP))?;
                let out = out.ok_or_else(|| invalid("--out が必要です"))?;
                Ok(Self::Index { dir, out })
            }
            "check" => {
                let mut library: Option<PathBuf> = None;
                while let Some(word) = cursor.next() {
                    if word.starts_with('-') {
                        return Err(invalid(format!("未対応の引数 {word}")));
                    }
                    if library.is_some() {
                        return Err(invalid(format!("余分な位置引数 {word}")));
                    }
                    library = Some(PathBuf::from(word));
                }
                let library = library.ok_or_else(|| invalid(super::se::HELP))?;
                Ok(Self::Check { library })
            }
            "resolve" => {
                let mut work: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                let mut machine_home: Option<PathBuf> = None;
                let mut force = false;
                while let Some(word) = cursor.next() {
                    let bare = !cursor.has_inline_value();
                    match word {
                        "--force" if bare => {
                            if force {
                                return Err(invalid("引数が重複しています --force"));
                            }
                            force = true;
                        }
                        "--out" => {
                            if out.is_some() {
                                return Err(invalid("引数が重複しています --out"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--out に値が必要です"))?;
                            out = Some(PathBuf::from(value));
                        }
                        "--machine-home" => {
                            if machine_home.is_some() {
                                return Err(invalid("引数が重複しています --machine-home"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--machine-home に値が必要です"))?;
                            machine_home = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(invalid(format!("未対応の引数 {flag}")));
                        }
                        positional => {
                            if work.is_some() {
                                return Err(invalid(format!("余分な位置引数 {positional}")));
                            }
                            work = Some(PathBuf::from(positional));
                        }
                    }
                }
                let work = work.ok_or_else(|| invalid(super::se::HELP))?;
                Ok(Self::Resolve {
                    work,
                    out,
                    machine_home,
                    force,
                })
            }
            "audition" => {
                let mut work: Option<PathBuf> = None;
                let mut out: Option<PathBuf> = None;
                let mut build_report: Option<PathBuf> = None;
                let mut steps: Option<Vec<f64>> = None;
                let mut cache: Option<PathBuf> = None;
                let mut record_verdict: Option<PathBuf> = None;

                while let Some(word) = cursor.next() {
                    match word {
                        "--out" => {
                            if out.is_some() {
                                return Err(invalid("引数が重複しています --out"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--out に値が必要です"))?;
                            out = Some(PathBuf::from(value));
                        }
                        "--build-report" => {
                            if build_report.is_some() {
                                return Err(invalid("引数が重複しています --build-report"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--build-report に値が必要です"))?;
                            build_report = Some(PathBuf::from(value));
                        }
                        "--steps" => {
                            if steps.is_some() {
                                return Err(invalid("引数が重複しています --steps"));
                            }
                            steps = Some(parse_step_offsets(cursor.next())?);
                        }
                        "--cache" => {
                            if cache.is_some() {
                                return Err(invalid("引数が重複しています --cache"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--cache に値が必要です"))?;
                            cache = Some(PathBuf::from(value));
                        }
                        "--record-verdict" => {
                            if record_verdict.is_some() {
                                return Err(invalid("引数が重複しています --record-verdict"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--record-verdict に値が必要です"))?;
                            record_verdict = Some(PathBuf::from(value));
                        }
                        flag if flag.starts_with('-') => {
                            return Err(invalid(format!("未対応の引数 {flag}")));
                        }
                        positional => {
                            if work.is_some() {
                                return Err(invalid(format!("余分な位置引数 {positional}")));
                            }
                            work = Some(PathBuf::from(positional));
                        }
                    }
                }
                let work = work.ok_or_else(|| invalid(super::se::HELP))?;
                let out = out.ok_or_else(|| invalid("--out が必要です"))?;
                if record_verdict.is_some() && cache.is_none() {
                    return Err(invalid("--record-verdict には --cache が必要です"));
                }
                Ok(Self::Audition {
                    work,
                    out,
                    build_report,
                    steps: steps.unwrap_or_default(),
                    cache,
                    record_verdict,
                })
            }
            _ => Err(invalid(super::se::HELP)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaKind {
    Work,
    Profile,
    Machine,
    SeLibrary,
    SeLabels,
}

impl SchemaKind {
    pub fn parse(raw: &str) -> io::Result<Self> {
        match raw {
            "work" => Ok(Self::Work),
            "profile" => Ok(Self::Profile),
            "machine" => Ok(Self::Machine),
            "se-library" => Ok(Self::SeLibrary),
            "se-labels" => Ok(Self::SeLabels),
            _ => Err(invalid(format!(
                "unknown schema kind {raw:?}; expected one of: work, profile, machine, se-library, se-labels"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigCommand {
    Schema {
        kind: Option<SchemaKind>,
        json: bool,
    },
    Show {
        work: PathBuf,
        json: bool,
    },
    Explain {
        work: PathBuf,
        key: Option<String>,
        json: bool,
    },
    Validate {
        work: PathBuf,
        json: bool,
        expect_hash: Option<String>,
    },
}

impl ConfigCommand {
    pub fn parse(args: &[String]) -> io::Result<Self> {
        let (json, rest) = extract_json_flag(args)?;
        let mut cursor = ArgCursor::new(&rest);
        let sub = cursor.next().ok_or_else(|| invalid(super::config::HELP))?;
        if cursor.has_inline_value() {
            return Err(invalid(super::config::HELP));
        }

        match sub {
            "schema" => {
                let mut kind: Option<SchemaKind> = None;
                while let Some(word) = cursor.next() {
                    match word {
                        "--kind" => {
                            if kind.is_some() {
                                return Err(invalid("引数が重複しています --kind"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--kind に値が必要です"))?;
                            kind = Some(SchemaKind::parse(value)?);
                        }
                        other => return Err(invalid(format!("未対応の引数 {other}"))),
                    }
                }
                Ok(Self::Schema { kind, json })
            }
            "show" => {
                let mut work: Option<PathBuf> = None;
                while let Some(word) = cursor.next() {
                    if word.starts_with('-') {
                        return Err(invalid(format!("未対応の引数 {word}")));
                    }
                    if work.is_some() {
                        return Err(invalid(format!("余分な位置引数 {word}")));
                    }
                    work = Some(PathBuf::from(word));
                }
                let work = work.ok_or_else(|| invalid(super::config::HELP))?;
                Ok(Self::Show { work, json })
            }
            "explain" => {
                let mut work: Option<PathBuf> = None;
                let mut key: Option<String> = None;
                while let Some(word) = cursor.next() {
                    if word.starts_with('-') {
                        return Err(invalid(format!("未対応の引数 {word}")));
                    }
                    if work.is_none() {
                        work = Some(PathBuf::from(word));
                    } else if key.is_none() {
                        key = Some(word.to_owned());
                    } else {
                        return Err(invalid(format!("余分な位置引数 {word}")));
                    }
                }
                let work = work.ok_or_else(|| invalid(super::config::HELP))?;
                Ok(Self::Explain { work, key, json })
            }
            "validate" => {
                let mut work: Option<PathBuf> = None;
                let mut expect_hash: Option<String> = None;
                while let Some(word) = cursor.next() {
                    match word {
                        "--expect-hash" => {
                            if expect_hash.is_some() {
                                return Err(invalid("引数が重複しています --expect-hash"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--expect-hash に値が必要です"))?;
                            expect_hash = Some(value.to_owned());
                        }
                        flag if flag.starts_with('-') => {
                            return Err(invalid(format!("未対応の引数 {flag}")));
                        }
                        positional => {
                            if work.is_some() {
                                return Err(invalid(format!("余分な位置引数 {positional}")));
                            }
                            work = Some(PathBuf::from(positional));
                        }
                    }
                }
                let work = work.ok_or_else(|| invalid(super::config::HELP))?;
                if !json {
                    return Err(invalid(super::config::HELP));
                }
                Ok(Self::Validate {
                    work,
                    json,
                    expect_hash,
                })
            }
            _ => Err(invalid(super::config::HELP)),
        }
    }
}

pub(crate) mod yaml {
    fn looks_like_number(text: &str) -> bool {
        let s = text.strip_prefix(['+', '-']).unwrap_or(text);
        if s.is_empty() {
            return false;
        }
        let mut chars = s.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !first.is_ascii_digit() && first != '.' {
            return false;
        }
        s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    }

    pub(crate) fn quote_yaml_scalar(text: &str) -> String {
        let needs_quote = text.is_empty()
            || text.trim() != text
            || matches!(
                text,
                "null"
                    | "Null"
                    | "NULL"
                    | "~"
                    | "true"
                    | "True"
                    | "TRUE"
                    | "false"
                    | "False"
                    | "FALSE"
                    | "y"
                    | "Y"
                    | "n"
                    | "N"
                    | "yes"
                    | "Yes"
                    | "YES"
                    | "no"
                    | "No"
                    | "NO"
                    | "on"
                    | "On"
                    | "ON"
                    | "off"
                    | "Off"
                    | "OFF"
            )
            || looks_like_number(text)
            || text.starts_with([
                '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"',
                '%', '@', '`',
            ])
            || text.contains(": ")
            || text.contains(" #")
            || text.chars().any(|c| {
                c.is_control() || matches!(c, '\n' | '\r' | '\t' | '{' | '}' | '[' | ']' | ',')
            });
        if needs_quote {
            serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
        } else {
            text.to_owned()
        }
    }
}

pub(crate) enum FlagError<'a> {
    Unknown(&'a str),
    Duplicate(&'a str),
    MissingValue(&'a str),
}

fn is_negative_number_token(token: &str) -> bool {
    matches!(
        token.as_bytes(),
        [b'-', b'0'..=b'9', ..] | [b'-', b'.', b'0'..=b'9', ..]
    )
}

pub(crate) struct ArgCursor<'a> {
    words: &'a [String],
    pending_value: Option<&'a str>,
}
impl<'a> ArgCursor<'a> {
    pub(crate) fn new(words: &'a [String]) -> Self {
        Self {
            words,
            pending_value: None,
        }
    }
    pub(crate) fn peek(&self) -> Option<&'a str> {
        self.pending_value
            .or_else(|| self.words.first().map(String::as_str))
    }
    pub(crate) fn next(&mut self) -> Option<&'a str> {
        if let Some(value) = self.pending_value.take() {
            return Some(value);
        }
        let (word, tail) = self.words.split_first()?;
        self.words = tail;
        if word.starts_with("--") {
            if let Some((flag, value)) = word.split_once('=') {
                self.pending_value = Some(value);
                return Some(flag);
            }
        }
        Some(word)
    }
    pub(crate) fn has_inline_value(&self) -> bool {
        self.pending_value.is_some()
    }
    pub(crate) fn options(
        mut self,
        allowed: &[&str],
    ) -> Result<std::collections::BTreeMap<&'a str, &'a str>, FlagError<'a>> {
        let mut options = std::collections::BTreeMap::new();
        let mut json = false;
        while let Some(flag) = self.next() {
            if flag == "--json" && !self.has_inline_value() && !json {
                json = true;
                continue;
            }
            if !allowed.contains(&flag) {
                return Err(FlagError::Unknown(flag));
            }
            if options.contains_key(flag) {
                return Err(FlagError::Duplicate(flag));
            }
            options.insert(flag, self.value().ok_or(FlagError::MissingValue(flag))?);
        }
        Ok(options)
    }
    pub(crate) fn value(&mut self) -> Option<&'a str> {
        if let Some(value) = self.pending_value.take() {
            return (!value.is_empty()).then_some(value);
        }
        self.peek()
            .filter(|s| !s.starts_with('-') || is_negative_number_token(s))?;
        let (word, tail) = self.words.split_first()?;
        self.words = tail;
        Some(word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn json_flag_extraction_works_in_any_position_and_rejects_inline_value() {
        let (json, rest) =
            extract_json_flag(&words(&["--json", "work", "--out", "dir"])).expect("leading json");
        assert!(json);
        assert_eq!(rest, words(&["work", "--out", "dir"]));

        let (json, rest) =
            extract_json_flag(&words(&["work", "--json", "--out", "dir"])).expect("middle json");
        assert!(json);
        assert_eq!(rest, words(&["work", "--out", "dir"]));

        let (json, rest) = extract_json_flag(&words(&["work", "--out", "dir"])).expect("no json");
        assert!(!json);
        assert_eq!(rest, words(&["work", "--out", "dir"]));

        assert!(extract_json_flag(&words(&["--json=true"])).is_err());
        assert!(extract_json_flag(&words(&["--json", "--json"])).is_err());
    }

    #[test]
    fn doctor_and_init_args_parse_flags_and_reject_invalid_inputs() {
        let doc = DoctorArgs::parse(&words(&["--json", "--machine-home=/abs/home"]))
            .expect("doctor parse");
        assert_eq!(doc.machine_home, Some(PathBuf::from("/abs/home")));
        assert!(DoctorArgs::parse(&words(&["--unknown"])).is_err());
        assert!(DoctorArgs::parse(&words(&["--machine-home"])).is_err());

        let init = InitArgs::parse(&words(&[
            "--json",
            "my_work",
            "--work-id",
            "demo_01",
            "--preset=asmr",
            "--example",
        ]))
        .expect("init parse");
        assert_eq!(
            init,
            InitArgs {
                dir: PathBuf::from("my_work"),
                work_id: Some("demo_01".to_owned()),
                preset: "asmr".to_owned(),
                example: true,
            }
        );
        let default_init = InitArgs::parse(&[]).expect("default init");
        assert_eq!(default_init.dir, PathBuf::from("."));
        assert_eq!(default_init.preset, "default");
        assert!(!default_init.example);
        assert!(InitArgs::parse(&words(&["--preset", "unknown"])).is_err());
        assert!(InitArgs::parse(&words(&["a", "b"])).is_err());
    }

    #[test]
    fn script_se_and_config_args_parse_and_validate() {
        let script = ScriptInspectArgs::parse(&words(&[
            "inspect",
            "--json",
            "script.txt",
            "--work",
            "work_dir",
        ]))
        .expect("script inspect");
        assert_eq!(script.script, PathBuf::from("script.txt"));
        assert_eq!(script.work, Some(PathBuf::from("work_dir")));
        assert!(ScriptInspectArgs::parse(&words(&[
            "inspect",
            "script.txt",
            "--work",
            "w",
            "--cast",
            "{}"
        ]))
        .is_err());

        let idx = SeCommand::parse(&words(&["index", "audio", "--out", "lib.yaml", "--json"]))
            .expect("se index");
        assert_eq!(
            idx,
            SeCommand::Index {
                dir: PathBuf::from("audio"),
                out: PathBuf::from("lib.yaml"),
            }
        );
        let res = SeCommand::parse(&words(&[
            "resolve",
            "work",
            "--out",
            "se_labels.resolved.yaml",
            "--force",
            "--json",
        ]))
        .expect("se resolve with force");
        assert_eq!(
            res,
            SeCommand::Resolve {
                work: PathBuf::from("work"),
                out: Some(PathBuf::from("se_labels.resolved.yaml")),
                machine_home: None,
                force: true,
            }
        );
        assert!(SeCommand::parse(&words(&["resolve", "work", "--force", "--force"])).is_err());
        assert!(SeCommand::parse(&words(&["resolve", "work", "--force=true"])).is_err());
        let aud = SeCommand::parse(&words(&[
            "audition",
            "work",
            "--out",
            "out",
            "--build-report",
            "rep.json",
            "--steps",
            "-6,0,6",
            "--json",
        ]))
        .expect("se audition");
        assert!(matches!(
            aud,
            SeCommand::Audition {
                build_report: Some(_),
                ..
            }
        ));
        assert!(SeCommand::parse(&words(&[
            "audition",
            "work",
            "--out",
            "out",
            "--record-verdict",
            "v.json"
        ]))
        .is_err());

        assert_eq!(
            ConfigCommand::parse(&words(&["schema"])).expect("config schema zero-flag"),
            ConfigCommand::Schema {
                kind: None,
                json: false,
            }
        );
        assert_eq!(
            ConfigCommand::parse(&words(&["schema", "--kind", "work", "--json"]))
                .expect("config schema"),
            ConfigCommand::Schema {
                kind: Some(SchemaKind::Work),
                json: true,
            }
        );
        assert_eq!(
            ConfigCommand::parse(&words(&[
                "explain",
                "--json",
                "work",
                "editing.fade.cut_in_ms"
            ]))
            .expect("config explain"),
            ConfigCommand::Explain {
                work: PathBuf::from("work"),
                key: Some("editing.fade.cut_in_ms".to_owned()),
                json: true,
            }
        );
    }

    #[test]
    fn quote_yaml_scalar_quotes_ambiguous_values() {
        assert_eq!(yaml::quote_yaml_scalar("demo"), "demo");
        assert_eq!(yaml::quote_yaml_scalar("yes"), "\"yes\"");
        assert_eq!(yaml::quote_yaml_scalar("123"), "\"123\"");
        assert_eq!(
            yaml::quote_yaml_scalar("script/{track}.txt"),
            "\"script/{track}.txt\""
        );
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::{ArgCursor, FlagError};

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn options_accept_negative_numbers_and_inline_values() {
        let args = words(&[
            "--max-true-peak",
            "-1.0",
            "--max-lufs",
            "-14.0",
            "--tail=-.5",
            "--out=/tmp/out",
            "--json",
        ]);
        let parsed = ArgCursor::new(&args)
            .options(&["--max-true-peak", "--max-lufs", "--tail", "--out"])
            .ok()
            .unwrap();
        assert_eq!(parsed["--max-true-peak"], "-1.0");
        assert_eq!(parsed["--max-lufs"], "-14.0");
        assert_eq!(parsed["--tail"], "-.5");
        assert_eq!(parsed["--out"], "/tmp/out");
    }

    #[test]
    fn options_reject_missing_values_and_non_numeric_flags() {
        let missing_flag = words(&["--max-true-peak", "--max-lufs", "-14.0"]);
        assert!(matches!(
            ArgCursor::new(&missing_flag).options(&["--max-true-peak", "--max-lufs"]),
            Err(FlagError::MissingValue("--max-true-peak"))
        ));

        let empty_inline = words(&["--max-true-peak="]);
        assert!(matches!(
            ArgCursor::new(&empty_inline).options(&["--max-true-peak"]),
            Err(FlagError::MissingValue("--max-true-peak"))
        ));

        for option in ["-h", "-", "-.", "-.x"] {
            let args = words(&["--out", option]);
            assert!(matches!(
                ArgCursor::new(&args).options(&["--out"]),
                Err(FlagError::MissingValue("--out"))
            ));
        }

        let bad_json = words(&["--json=true"]);
        assert!(matches!(
            ArgCursor::new(&bad_json).options(&["--out"]),
            Err(FlagError::Unknown("--json"))
        ));
    }
}
