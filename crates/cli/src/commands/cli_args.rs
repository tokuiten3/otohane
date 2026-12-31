use crate::util::{
    args::{ArgCursor, FlagError},
    invalid,
};
use std::{collections::BTreeMap, io, path::PathBuf};

pub(super) fn options<'a>(
    args: &'a [String],
    allowed: &[&str],
) -> io::Result<BTreeMap<&'a str, &'a str>> {
    ArgCursor::new(args)
        .options(allowed)
        .map_err(|err| match err {
            FlagError::Unknown(k) => invalid(format!("未対応の引数 {k}")),
            FlagError::Duplicate(k) => invalid(format!("引数の重複 {k}")),
            FlagError::MissingValue(k) => invalid(format!("値が必要です {k}")),
        })
}
pub(super) fn required<'a>(opts: &BTreeMap<&str, &'a str>, key: &str) -> io::Result<&'a str> {
    opts.get(key)
        .copied()
        .ok_or_else(|| invalid(format!("{key} が必要です")))
}

pub(super) fn extract_json_flag(args: &[String]) -> io::Result<(bool, Vec<String>)> {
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
    if !otohane_io::work::is_identifier(value) {
        return Err(invalid(format!("invalid identifier: {value:?}")));
    }
    Ok(())
}

pub(super) fn positional_path(path: &mut Option<PathBuf>, word: &str) -> io::Result<()> {
    if path.is_some() {
        return Err(invalid(format!("余分な位置引数 {word}")));
    }
    *path = Some(word.into());
    Ok(())
}

pub(super) fn flag_error(error: FlagError<'_>) -> io::Error {
    match error {
        FlagError::Unknown(flag) => invalid(format!("未対応の引数 {flag}")),
        FlagError::Duplicate(flag) => invalid(format!("引数が重複しています {flag}")),
        FlagError::MissingValue(flag) => invalid(format!("{flag} に値が必要です")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::util::args::words;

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
}
