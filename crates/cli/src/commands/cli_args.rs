use super::{
    invalid,
    util::{ArgCursor, InvalidResultExt},
};
use serde_json::{Map, Number, Value};
use std::{io, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalFlags {
    pub json: bool,
}

pub fn strip_json_flag(args: &[String]) -> (bool, Vec<String>) {
    let mut json = false;
    let mut rest = Vec::with_capacity(args.len());
    for arg in args {
        if arg == "--json" {
            json = true;
        } else {
            rest.push(arg.clone());
        }
    }
    (json, rest)
}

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
    Init {
        preset: String,
    },
    ProjectProfile {
        work: PathBuf,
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
                if kind.is_none() && !json {
                    return Err(invalid(super::config::HELP));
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
            "init" => {
                if json {
                    return Err(invalid(super::config::HELP));
                }
                let mut preset: Option<String> = None;
                while let Some(word) = cursor.next() {
                    match word {
                        "--preset" => {
                            if preset.is_some() {
                                return Err(invalid("引数が重複しています --preset"));
                            }
                            let value = cursor
                                .value()
                                .ok_or_else(|| invalid("--preset に値が必要です"))?;
                            preset = Some(value.to_owned());
                        }
                        other => return Err(invalid(format!("未対応の引数 {other}"))),
                    }
                }
                let preset = preset.ok_or_else(|| invalid(super::config::HELP))?;
                Ok(Self::Init { preset })
            }
            "project-profile" => {
                if json {
                    return Err(invalid(super::config::HELP));
                }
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
                Ok(Self::ProjectProfile { work })
            }
            _ => Err(invalid(super::config::HELP)),
        }
    }
}

pub(crate) mod yaml {
    use super::*;

    #[derive(Clone, Debug)]
    struct Line {
        number: usize,
        indent: usize,
        content: String,
    }

    pub(crate) fn parse_yaml_to_json(source: &str) -> io::Result<Value> {
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let mut lines = Vec::new();
        for (idx, raw) in source.lines().enumerate() {
            let number = idx + 1;
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            let mut indent = 0usize;
            for ch in raw.chars() {
                match ch {
                    ' ' => indent += 1,
                    '\t' => {
                        return Err(invalid(format!(
                            "line {number}: tabs are not allowed for YAML indentation"
                        )))
                    }
                    _ => break,
                }
            }
            let body: String = raw.chars().skip(indent).collect();
            let stripped = strip_inline_comment(&body);
            let trimmed = stripped.trim_end();
            if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
                continue;
            }
            lines.push(Line {
                number,
                indent,
                content: trimmed.to_owned(),
            });
        }
        if lines.is_empty() {
            return Ok(Value::Null);
        }
        let mut pos = 0usize;
        let value = parse_block(&lines, &mut pos, lines[0].indent)?;
        if pos < lines.len() {
            return Err(invalid(format!(
                "line {}: unexpected trailing YAML content",
                lines[pos].number
            )));
        }
        Ok(value)
    }

    fn strip_inline_comment(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut prev_space = true;

        for ch in text.chars() {
            if in_single {
                out.push(ch);
                if ch == '\'' {
                    in_single = false;
                }
                prev_space = false;
                continue;
            }
            if in_double {
                out.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
                prev_space = false;
                continue;
            }
            if ch == '#' && prev_space {
                break;
            }
            if ch == '\'' {
                in_single = true;
            } else if ch == '"' {
                in_double = true;
            }
            prev_space = ch.is_whitespace();
            out.push(ch);
        }
        out
    }

    fn is_sequence_item(text: &str) -> bool {
        text == "-" || text.starts_with("- ")
    }

    fn parse_block(lines: &[Line], pos: &mut usize, min_indent: usize) -> io::Result<Value> {
        let Some(first) = lines.get(*pos) else {
            return Ok(Value::Null);
        };
        if first.indent < min_indent {
            return Ok(Value::Null);
        }
        let base_indent = first.indent;
        if is_sequence_item(&first.content) {
            return parse_block_sequence(lines, pos, base_indent);
        }
        if first.content.starts_with('{') || first.content.starts_with('[') {
            let flow = collect_flow_text(lines, pos)?;
            return parse_flow(&flow, first.number);
        }
        if split_mapping_entry(&first.content)?.is_some() {
            return parse_block_mapping(lines, pos, base_indent);
        }
        *pos += 1;
        parse_scalar(&first.content, first.number)
    }

    fn parse_block_sequence(
        lines: &[Line],
        pos: &mut usize,
        base_indent: usize,
    ) -> io::Result<Value> {
        let mut items = Vec::new();
        while let Some(line) = lines.get(*pos) {
            if line.indent != base_indent || !is_sequence_item(&line.content) {
                break;
            }
            let line_no = line.number;
            let after_dash = line.content.strip_prefix('-').unwrap_or_default();
            let leading_spaces = after_dash.chars().take_while(|&c| c == ' ').count();
            let rest: String = after_dash.chars().skip(leading_spaces).collect();
            let item_col = base_indent + 1 + leading_spaces;

            if rest.is_empty() {
                *pos += 1;
                if let Some(next) = lines.get(*pos) {
                    if next.indent > base_indent {
                        items.push(parse_block(lines, pos, next.indent)?);
                    } else {
                        items.push(Value::Null);
                    }
                } else {
                    items.push(Value::Null);
                }
                continue;
            }

            if rest.starts_with('{') || rest.starts_with('[') {
                let flow = collect_flow_text_starting(&rest, lines, pos)?;
                items.push(parse_flow(&flow, line_no)?);
                continue;
            }

            if let Some((key, val_part)) = split_mapping_entry(&rest)? {
                let mut map = Map::new();
                *pos += 1;
                let value = parse_mapping_value(val_part, lines, pos, item_col, line_no)?;
                map.insert(key, value);
                parse_mapping_entries_into(&mut map, lines, pos, item_col)?;
                items.push(Value::Object(map));
                continue;
            }

            *pos += 1;
            items.push(parse_scalar(&rest, line_no)?);
        }
        Ok(Value::Array(items))
    }

    fn parse_block_mapping(
        lines: &[Line],
        pos: &mut usize,
        base_indent: usize,
    ) -> io::Result<Value> {
        let mut map = Map::new();
        parse_mapping_entries_into(&mut map, lines, pos, base_indent)?;
        Ok(Value::Object(map))
    }

    fn parse_mapping_entries_into(
        map: &mut Map<String, Value>,
        lines: &[Line],
        pos: &mut usize,
        base_indent: usize,
    ) -> io::Result<()> {
        while let Some(line) = lines.get(*pos) {
            if line.indent != base_indent || is_sequence_item(&line.content) {
                break;
            }
            let Some((key, val_part)) = split_mapping_entry(&line.content)? else {
                return Err(invalid(format!(
                    "line {}: expected YAML mapping entry",
                    line.number
                )));
            };
            if map.contains_key(&key) {
                return Err(invalid(format!(
                    "line {}: duplicate YAML key {:?}",
                    line.number, key
                )));
            }
            let line_no = line.number;
            *pos += 1;
            let value = parse_mapping_value(val_part, lines, pos, base_indent, line_no)?;
            map.insert(key, value);
        }
        Ok(())
    }

    fn parse_mapping_value(
        val_part: &str,
        lines: &[Line],
        pos: &mut usize,
        key_indent: usize,
        line_no: usize,
    ) -> io::Result<Value> {
        let val_part = val_part.trim();
        if val_part.is_empty() {
            let Some(next) = lines.get(*pos) else {
                return Ok(Value::Null);
            };
            if next.indent > key_indent {
                return parse_block(lines, pos, next.indent);
            }
            if next.indent == key_indent && is_sequence_item(&next.content) {
                return parse_block_sequence(lines, pos, next.indent);
            }
            return Ok(Value::Null);
        }
        if val_part.starts_with('{') || val_part.starts_with('[') {
            let mut combined = val_part.to_owned();
            while !flow_balanced(&combined) {
                let Some(next) = lines.get(*pos) else {
                    return Err(invalid(format!(
                        "line {line_no}: unterminated YAML flow collection"
                    )));
                };
                combined.push(' ');
                combined.push_str(&next.content);
                *pos += 1;
            }
            return parse_flow(&combined, line_no);
        }
        parse_scalar(val_part, line_no)
    }

    fn collect_flow_text(lines: &[Line], pos: &mut usize) -> io::Result<String> {
        let first = &lines[*pos];
        let start_text = first.content.clone();
        collect_flow_text_starting(&start_text, lines, pos)
    }

    fn collect_flow_text_starting(
        first_text: &str,
        lines: &[Line],
        pos: &mut usize,
    ) -> io::Result<String> {
        let start_line = lines[*pos].number;
        let mut combined = first_text.to_owned();
        *pos += 1;
        while !flow_balanced(&combined) {
            let Some(next) = lines.get(*pos) else {
                return Err(invalid(format!(
                    "line {start_line}: unterminated YAML flow collection"
                )));
            };
            combined.push(' ');
            combined.push_str(&next.content);
            *pos += 1;
        }
        Ok(combined)
    }

    fn flow_balanced(text: &str) -> bool {
        let mut depth = 0i32;
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        for ch in text.chars() {
            if in_single {
                if ch == '\'' {
                    in_single = false;
                }
                continue;
            }
            if in_double {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
                continue;
            }
            match ch {
                '\'' => in_single = true,
                '"' => in_double = true,
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                _ => {}
            }
        }
        !in_single && !in_double && depth <= 0
    }

    fn split_mapping_entry(text: &str) -> io::Result<Option<(String, &str)>> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        if chars.is_empty() {
            return Ok(None);
        }
        let first = chars[0].1;
        if first == '"' || first == '\'' {
            let mut idx = 1usize;
            let mut escaped = false;
            let mut end_byte: Option<usize> = None;
            while idx < chars.len() {
                let (byte_pos, ch) = chars[idx];
                if first == '"' {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        end_byte = Some(byte_pos + ch.len_utf8());
                        idx += 1;
                        break;
                    }
                } else if ch == '\'' {
                    if chars.get(idx + 1).is_some_and(|(_, next)| *next == '\'') {
                        idx += 2;
                        continue;
                    }
                    end_byte = Some(byte_pos + ch.len_utf8());
                    idx += 1;
                    break;
                }
                idx += 1;
            }
            let Some(key_end) = end_byte else {
                return Err(invalid("unterminated quoted YAML key"));
            };
            while idx < chars.len() && chars[idx].1 == ' ' {
                idx += 1;
            }
            let Some(&(colon_byte, ':')) = chars.get(idx) else {
                return Ok(None);
            };
            if chars.get(idx + 1).is_some_and(|(_, next)| *next != ' ') {
                return Ok(None);
            }
            let key_raw = text
                .get(..key_end)
                .ok_or_else(|| invalid("invalid YAML key boundary"))?;
            let key = unquote_string(key_raw)?;
            let rest = text
                .get(colon_byte + 1..)
                .ok_or_else(|| invalid("invalid YAML value boundary"))?;
            return Ok(Some((key, rest)));
        }

        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        for idx in 0..chars.len() {
            let (byte_pos, ch) = chars[idx];
            if in_single {
                if ch == '\'' {
                    in_single = false;
                }
                continue;
            }
            if in_double {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_double = false;
                }
                continue;
            }
            match ch {
                '\'' => in_single = true,
                '"' => in_double = true,
                ':' => {
                    let is_delimiter = chars.get(idx + 1).is_none_or(|(_, next)| *next == ' ');
                    if is_delimiter {
                        let key_raw = text
                            .get(..byte_pos)
                            .ok_or_else(|| invalid("invalid YAML key boundary"))?
                            .trim();
                        if key_raw.is_empty() {
                            return Err(invalid("empty YAML mapping key"));
                        }
                        let rest = text
                            .get(byte_pos + 1..)
                            .ok_or_else(|| invalid("invalid YAML value boundary"))?;
                        return Ok(Some((key_raw.to_owned(), rest)));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn parse_flow(text: &str, line_no: usize) -> io::Result<Value> {
        let chars: Vec<char> = text.chars().collect();
        let mut pos = 0usize;
        let value = parse_flow_value(&chars, &mut pos, line_no)?;
        skip_flow_ws(&chars, &mut pos);
        if pos < chars.len() {
            return Err(invalid(format!(
                "line {line_no}: unexpected trailing token in YAML flow collection"
            )));
        }
        Ok(value)
    }

    fn skip_flow_ws(chars: &[char], pos: &mut usize) {
        while chars.get(*pos).is_some_and(|c| c.is_whitespace()) {
            *pos += 1;
        }
    }

    fn parse_flow_value(chars: &[char], pos: &mut usize, line_no: usize) -> io::Result<Value> {
        skip_flow_ws(chars, pos);
        let Some(&ch) = chars.get(*pos) else {
            return Err(invalid(format!(
                "line {line_no}: unexpected end of YAML flow"
            )));
        };
        match ch {
            '{' => parse_flow_mapping(chars, pos, line_no),
            '[' => parse_flow_sequence(chars, pos, line_no),
            '"' | '\'' => {
                let raw = take_flow_quoted(chars, pos, line_no)?;
                Ok(Value::String(unquote_string(&raw)?))
            }
            _ => {
                let start = *pos;
                while let Some(&c) = chars.get(*pos) {
                    if matches!(c, ',' | ']' | '}') {
                        break;
                    }
                    *pos += 1;
                }
                let raw: String = chars[start..*pos].iter().collect();
                parse_scalar(raw.trim(), line_no)
            }
        }
    }

    fn parse_flow_sequence(chars: &[char], pos: &mut usize, line_no: usize) -> io::Result<Value> {
        *pos += 1;
        let mut items = Vec::new();
        loop {
            skip_flow_ws(chars, pos);
            if chars.get(*pos) == Some(&']') {
                *pos += 1;
                return Ok(Value::Array(items));
            }
            items.push(parse_flow_value(chars, pos, line_no)?);
            skip_flow_ws(chars, pos);
            match chars.get(*pos) {
                Some(&',') => {
                    *pos += 1;
                    skip_flow_ws(chars, pos);
                    if chars.get(*pos) == Some(&']') {
                        *pos += 1;
                        return Ok(Value::Array(items));
                    }
                }
                Some(&']') => {
                    *pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => {
                    return Err(invalid(format!(
                        "line {line_no}: expected ',' or ']' in YAML flow sequence"
                    )))
                }
            }
        }
    }

    fn parse_flow_mapping(chars: &[char], pos: &mut usize, line_no: usize) -> io::Result<Value> {
        *pos += 1;
        let mut map = Map::new();
        loop {
            skip_flow_ws(chars, pos);
            if chars.get(*pos) == Some(&'}') {
                *pos += 1;
                return Ok(Value::Object(map));
            }
            let key = match chars.get(*pos) {
                Some(&'"' | &'\'') => {
                    let raw = take_flow_quoted(chars, pos, line_no)?;
                    unquote_string(&raw)?
                }
                Some(_) => {
                    let start = *pos;
                    while let Some(&c) = chars.get(*pos) {
                        if matches!(c, ':' | ',' | '}') {
                            break;
                        }
                        *pos += 1;
                    }
                    let raw: String = chars[start..*pos].iter().collect();
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        return Err(invalid(format!(
                            "line {line_no}: empty key in YAML flow mapping"
                        )));
                    }
                    trimmed.to_owned()
                }
                None => {
                    return Err(invalid(format!(
                        "line {line_no}: unterminated YAML flow mapping"
                    )))
                }
            };
            skip_flow_ws(chars, pos);
            if chars.get(*pos) != Some(&':') {
                return Err(invalid(format!(
                    "line {line_no}: expected ':' after key {key:?} in YAML flow mapping"
                )));
            }
            *pos += 1;
            skip_flow_ws(chars, pos);
            let value = if matches!(chars.get(*pos), Some(&',' | &'}')) {
                Value::Null
            } else {
                parse_flow_value(chars, pos, line_no)?
            };
            if map.insert(key.clone(), value).is_some() {
                return Err(invalid(format!(
                    "line {line_no}: duplicate YAML key {key:?}"
                )));
            }
            skip_flow_ws(chars, pos);
            match chars.get(*pos) {
                Some(&',') => {
                    *pos += 1;
                    skip_flow_ws(chars, pos);
                    if chars.get(*pos) == Some(&'}') {
                        *pos += 1;
                        return Ok(Value::Object(map));
                    }
                }
                Some(&'}') => {
                    *pos += 1;
                    return Ok(Value::Object(map));
                }
                _ => {
                    return Err(invalid(format!(
                        "line {line_no}: expected ',' or '}}' in YAML flow mapping"
                    )))
                }
            }
        }
    }

    fn take_flow_quoted(chars: &[char], pos: &mut usize, line_no: usize) -> io::Result<String> {
        let quote = chars[*pos];
        let start = *pos;
        *pos += 1;
        let mut escaped = false;
        while let Some(&ch) = chars.get(*pos) {
            *pos += 1;
            if quote == '"' {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    return Ok(chars[start..*pos].iter().collect());
                }
            } else if ch == '\'' {
                if chars.get(*pos) == Some(&'\'') {
                    *pos += 1;
                    continue;
                }
                return Ok(chars[start..*pos].iter().collect());
            }
        }
        Err(invalid(format!(
            "line {line_no}: unterminated quoted YAML string"
        )))
    }

    fn parse_scalar(raw: &str, line_no: usize) -> io::Result<Value> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed == "null"
            || trimmed == "~"
            || trimmed == "Null"
            || trimmed == "NULL"
        {
            return Ok(Value::Null);
        }
        if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
        {
            return Ok(Value::String(unquote_string(trimmed)?));
        }
        if trimmed.starts_with('"') || trimmed.starts_with('\'') {
            return Err(invalid(format!(
                "line {line_no}: unterminated quoted YAML scalar"
            )));
        }
        match trimmed {
            "true" | "True" | "TRUE" => return Ok(Value::Bool(true)),
            "false" | "False" | "FALSE" => return Ok(Value::Bool(false)),
            ".nan" | ".NaN" | ".NAN" | ".inf" | "+.inf" | "-.inf" | ".Inf" | "+.Inf" | "-.Inf"
            | ".INF" | "+.INF" | "-.INF" => {
                return Err(invalid(format!(
                    "line {line_no}: non-finite YAML number {trimmed:?} is not allowed"
                )));
            }
            _ => {}
        }
        if looks_like_number(trimmed) {
            if !trimmed.contains(['.', 'e', 'E']) {
                if let Ok(int_val) = trimmed.parse::<i64>() {
                    return Ok(Value::Number(Number::from(int_val)));
                }
                if let Ok(uint_val) = trimmed.parse::<u64>() {
                    return Ok(Value::Number(Number::from(uint_val)));
                }
            }
            if let Ok(float_val) = trimmed.parse::<f64>() {
                if !float_val.is_finite() {
                    return Err(invalid(format!(
                        "line {line_no}: non-finite YAML number {trimmed:?} is not allowed"
                    )));
                }
                if let Some(num) = Number::from_f64(float_val) {
                    return Ok(Value::Number(num));
                }
            }
        }
        Ok(Value::String(trimmed.to_owned()))
    }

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

    fn unquote_string(raw: &str) -> io::Result<String> {
        if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            return Ok(inner.replace("''", "'"));
        }
        if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
            return serde_json::from_str::<String>(raw)
                .map_err(|err| invalid(format!("invalid double-quoted YAML string: {err}")));
        }
        Err(invalid("invalid quoted YAML string"))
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

    pub(crate) fn format_yaml(value: &Value) -> String {
        let mut out = String::new();
        write_yaml_value(value, 0, &mut out);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out
    }

    fn write_yaml_value(value: &Value, indent: usize, out: &mut String) {
        let pad = " ".repeat(indent);
        match value {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => out.push_str(&n.to_string()),
            Value::String(s) => out.push_str(&quote_yaml_scalar(s)),
            Value::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                if items
                    .iter()
                    .all(|v| matches!(v, Value::Number(_) | Value::Bool(_) | Value::Null))
                {
                    out.push('[');
                    for (idx, item) in items.iter().enumerate() {
                        if idx > 0 {
                            out.push_str(", ");
                        }
                        write_yaml_value(item, 0, out);
                    }
                    out.push(']');
                    return;
                }
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        out.push('\n');
                        out.push_str(&pad);
                    }
                    match item {
                        Value::Object(map) if !map.is_empty() => {
                            out.push_str("- ");
                            write_yaml_object(map, indent + 2, true, out);
                        }
                        Value::Array(nested) if !nested.is_empty() => {
                            out.push_str("-\n");
                            out.push_str(&" ".repeat(indent + 2));
                            write_yaml_value(item, indent + 2, out);
                        }
                        _ => {
                            out.push_str("- ");
                            write_yaml_value(item, indent + 2, out);
                        }
                    }
                }
            }
            Value::Object(map) => {
                if map.is_empty() {
                    out.push_str("{}");
                } else {
                    write_yaml_object(map, indent, false, out);
                }
            }
        }
    }

    fn write_yaml_object(
        map: &Map<String, Value>,
        indent: usize,
        first_inline: bool,
        out: &mut String,
    ) {
        let pad = " ".repeat(indent);
        for (idx, (key, value)) in map.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
                out.push_str(&pad);
            } else if !first_inline && indent > 0 && out.ends_with('\n') {
                out.push_str(&pad);
            }
            out.push_str(&quote_yaml_scalar(key));
            out.push(':');
            match value {
                Value::Object(child) if !child.is_empty() => {
                    out.push('\n');
                    out.push_str(&" ".repeat(indent + 2));
                    write_yaml_object(child, indent + 2, true, out);
                }
                Value::Array(items)
                    if !items.is_empty()
                        && !items.iter().all(|v| {
                            matches!(v, Value::Number(_) | Value::Bool(_) | Value::Null)
                        }) =>
                {
                    out.push('\n');
                    out.push_str(&" ".repeat(indent + 2));
                    write_yaml_value(value, indent + 2, out);
                }
                _ => {
                    out.push(' ');
                    write_yaml_value(value, indent + 2, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn yaml_parser_handles_full_v1_work_contract_and_roundtrips() {
        let doc = r#"
schema: otohane.work.v1
work_id: demo # comment
output: build
preset: narration
extends: ../../references/otohane/studio.profile.toml

cast:
  a: { name: "葵", acting: "落ち着いた声" }
  b: { name: "凛" }

script: "script/{track}.txt"
se:
  libraries: [../../references/assets/se/library.yaml]
  labels: se_labels.yaml

analysis:
  long_wait_s: 3.5
  asr_prompt: null
  retake_markers: [リテイク, テイク2]
  reading_aliases:
    "日本":
      "*": にっぽん
  nonverbal: { labels: [], cues: [], tokens: [], patterns: [] }

editing:
  pause: { min_s: 0.2, max_s: 0.8 }
  fade:
    cut_in_ms: 40.0
  voice:
    target_lufs: -23.0
    overlay_gain_db: -6.0
  se:
    continuous_onset: require_voice_overlap

qc:
  local_voice_diff_lu: 5.0
  cross_track_diff_lu: 4.0

tracks:
  - id: Tr1
    script: script/Tr1.txt
    audio:
      edit: recording/Tr1.wav
  - id: Tr2
    voices:
      a: { recording_session: s1, edit: recording/Tr2_a.wav }
      b: { recording_session: s2, edit: recording/Tr2_b.wav }

references:
  - { id: ref01, audio: recording/alt.wav, note: "別シーン", kind: other_scene }
"#;
        let parsed = yaml::parse_yaml_to_json(doc).expect("parse v1 yaml");
        assert_eq!(parsed["schema"], "otohane.work.v1");
        assert_eq!(parsed["work_id"], "demo");
        assert_eq!(parsed["cast"]["a"]["name"], "葵");
        assert_eq!(parsed["cast"]["a"]["acting"], "落ち着いた声");
        assert_eq!(
            parsed["analysis"]["reading_aliases"]["日本"]["*"],
            "にっぽん"
        );
        assert_eq!(parsed["editing"]["voice"]["target_lufs"], -23.0);
        assert_eq!(parsed["tracks"][0]["id"], "Tr1");
        assert_eq!(
            parsed["tracks"][1]["voices"]["b"]["recording_session"],
            "s2"
        );
        assert_eq!(parsed["references"][0]["kind"], "other_scene");

        let rendered = yaml::format_yaml(&parsed);
        let reparsed = yaml::parse_yaml_to_json(&rendered).expect("reparse formatted yaml");
        assert_eq!(reparsed, parsed);

        assert!(yaml::parse_yaml_to_json("a: 1\na: 2\n").is_err());
        assert!(yaml::parse_yaml_to_json("x: .nan\n").is_err());
        assert_eq!(
            yaml::parse_yaml_to_json(&yaml::format_yaml(&json!({
                "schema": "otohane.se-labels.v1",
                "labels": {
                    "ドア": { "asset": "door_01", "range_s": [0.0, 0.5], "gain_db": -6.0 }
                }
            })))
            .expect("roundtrip labels")["labels"]["ドア"]["range_s"],
            json!([0.0, 0.5])
        );
    }
}
