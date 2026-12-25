use crate::{
    filesystem::{open_source, resolve_input},
    invalid,
};
use std::{
    io,
    path::{Path, PathBuf},
};

pub fn expand_track_path(text: &str, track: &str) -> io::Result<String> {
    use unicode_general_category::{get_general_category, GeneralCategory};
    let prefix =
        track.trim_end_matches(|c| get_general_category(c) == GeneralCategory::DecimalNumber);
    let digits = track.strip_prefix(prefix).unwrap_or_default();
    let ascii: String = digits
        .chars()
        .map(|c| {
            let mut first = c as u32;
            let mut offset = 0;
            while first > 0
                && char::from_u32(first - 1)
                    .is_some_and(|p| get_general_category(p) == GeneralCategory::DecimalNumber)
            {
                first -= 1;
                offset += 1;
            }
            char::from(b'0' + (offset % 10) as u8)
        })
        .collect();
    let stripped = ascii.trim_start_matches('0');
    let number = if stripped.is_empty() { "0" } else { stripped };
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        let (prefix, suffix) = rest
            .split_at_checked(at)
            .ok_or_else(|| invalid("invalid path placeholder"))?;
        out.push_str(prefix);
        rest = suffix;
        if let Some(r) = rest.strip_prefix("{track}") {
            out.push_str(track);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{nn}") {
            if digits.is_empty() {
                return Err(invalid("number placeholder requires a track number"));
            }
            if number.len() == 1 {
                out.push('0');
            }
            out.push_str(number);
            rest = r;
        } else if let Some(r) = rest.strip_prefix("{n}") {
            if digits.is_empty() {
                return Err(invalid("number placeholder requires a track number"));
            }
            out.push_str(number);
            rest = r;
        } else {
            return Err(invalid("unknown path placeholder"));
        }
    }
    out.push_str(rest);
    Ok(out)
}
pub(super) fn input(root: &Path, text: &str, track: Option<&str>) -> io::Result<PathBuf> {
    let text = match track {
        Some(t) => expand_track_path(text, t)?,
        None if text.contains(['{', '}']) => {
            return Err(invalid("placeholder not allowed in common path"))
        }
        None => text.to_owned(),
    };
    if text.is_empty() {
        return Err(invalid("empty input path"));
    }
    let path = root.join(text);
    let resolved = resolve_input(&path)?;
    open_source(&resolved)?;
    Ok(resolved)
}
pub(super) fn output(root: &Path, text: &str) -> io::Result<PathBuf> {
    if text.is_empty() || text.contains(['{', '}']) {
        return Err(invalid("invalid output path"));
    }
    let path = root.join(text);
    let mut current = path.as_path();
    let mut missing = Vec::new();
    loop {
        match resolve_input(current) {
            Ok(mut found) => {
                if !found.is_dir() {
                    return Err(invalid("output ancestor is not a directory"));
                }
                for part in missing.iter().rev() {
                    found.push(part);
                }
                return Ok(found);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing.push(
                    current
                        .file_name()
                        .ok_or_else(|| invalid("invalid output path"))?
                        .to_owned(),
                );
                current = current
                    .parent()
                    .ok_or_else(|| invalid("missing output ancestor"))?;
            }
            Err(e) => return Err(e),
        }
    }
}
