use crate::{filesystem::open_source, invalid};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io::Read, path::Path};

pub const SCHEMA: &str = "otohane.excerpt-selection.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    FileEdge,
    Line(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    pub id: String,
    pub from: Endpoint,
    pub to: Endpoint,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub sha256: Option<String>,
    pub script_sha256: Option<String>,
    pub clips: Vec<Clip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSelection {
    schema: String,
    script_sha256: String,
    clips: Vec<RawClip>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClip {
    id: String,
    from: serde_yaml::Value,
    to: serde_yaml::Value,
    #[serde(default)]
    note: Option<String>,
}

fn endpoint(value: &serde_yaml::Value, edge: &str) -> std::io::Result<Endpoint> {
    match value {
        serde_yaml::Value::String(s) if s == edge => Ok(Endpoint::FileEdge),
        serde_yaml::Value::Number(n) => n
            .as_u64()
            .filter(|&n| n > 0)
            .and_then(|n| usize::try_from(n).ok())
            .map(Endpoint::Line)
            .ok_or_else(|| invalid("excerpt line must be a positive line number")),
        _ => Err(invalid(format!(
            "excerpt endpoint must be a line number or {edge}"
        ))),
    }
}

fn clip_id(id: &str) -> std::io::Result<()> {
    let mut bytes = id.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(invalid(format!("invalid excerpt clip id: {id}")));
    }
    Ok(())
}

fn checked(clips: Vec<Clip>) -> std::io::Result<Vec<Clip>> {
    if clips.is_empty() {
        return Err(invalid("excerpt selection has no clips"));
    }
    let mut ids = BTreeSet::new();
    for clip in &clips {
        clip_id(&clip.id)?;
        if !ids.insert(clip.id.to_ascii_lowercase()) {
            return Err(invalid(format!("duplicate excerpt clip id: {}", clip.id)));
        }
        if let (Endpoint::Line(from), Endpoint::Line(to)) = (clip.from, clip.to) {
            if from > to {
                return Err(invalid(format!(
                    "excerpt clip {} ends before it starts",
                    clip.id
                )));
            }
        }
    }
    Ok(clips)
}

impl Selection {
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let mut bytes = Vec::new();
        open_source(path)?.read_to_end(&mut bytes)?;
        let text = std::str::from_utf8(&bytes).map_err(invalid)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let raw: RawSelection = serde_yaml::from_str(text).map_err(invalid)?;
        if raw.schema != SCHEMA {
            return Err(invalid(format!(
                "excerpt selection schema must be {SCHEMA}"
            )));
        }
        if raw.script_sha256.len() != 64
            || !raw
                .script_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("script_sha256 must be a lowercase SHA-256"));
        }
        let clips = raw
            .clips
            .into_iter()
            .map(|clip| {
                Ok(Clip {
                    from: endpoint(&clip.from, "start")?,
                    to: endpoint(&clip.to, "end")?,
                    id: clip.id,
                    note: clip.note,
                })
            })
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(Self {
            sha256: Some(format!("{:x}", Sha256::digest(&bytes))),
            script_sha256: Some(raw.script_sha256),
            clips: checked(clips)?,
        })
    }

    pub fn lines(text: &str) -> std::io::Result<Self> {
        let (from, to) = text
            .split_once('-')
            .ok_or_else(|| invalid("--lines must be <from>-<to>"))?;
        let parse = |s: &str, edge: &str| -> std::io::Result<Endpoint> {
            if s == edge {
                return Ok(Endpoint::FileEdge);
            }
            s.parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .map(Endpoint::Line)
                .ok_or_else(|| invalid("--lines must be <from>-<to>"))
        };
        Ok(Self {
            sha256: None,
            script_sha256: None,
            clips: checked(vec![Clip {
                id: format!("L{from}-{to}"),
                from: parse(from, "start")?,
                to: parse(to, "end")?,
                note: None,
            }])?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str) -> std::io::Result<Selection> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("selection.yaml");
        std::fs::write(&path, text)?;
        Selection::load(&path)
    }

    const SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn reads_lines_and_edges() {
        let s = load(&format!(
            "schema: {SCHEMA}\nscript_sha256: {SHA}\nclips:\n  - {{id: a, from: 3, to: 9, note: x}}\n  - {{id: b, from: start, to: end}}\n"
        ))
        .unwrap();
        assert_eq!(s.clips[0].from, Endpoint::Line(3));
        assert_eq!(s.clips[1].to, Endpoint::FileEdge);
        assert_eq!(Selection::lines("4-end").unwrap().clips[0].id, "L4-end");
    }

    #[test]
    fn rejects_bad_input() {
        let base = format!("schema: {SCHEMA}\nscript_sha256: {SHA}\nclips:\n");
        for clips in [
            "  - {id: a, from: 9, to: 3}",
            "  - {id: a, from: end, to: 3}",
            "  - {id: a, from: 1, to: 3, extra: 1}",
            "  - {id: a, from: 1, to: 3}\n  - {id: A, from: 4, to: 5}",
            "  - {id: ../a, from: 1, to: 3}",
            "  - {id: a, from: 0, to: 3}",
        ] {
            assert!(load(&format!("{base}{clips}\n")).is_err(), "{clips}");
        }
        assert!(load(&format!(
            "schema: {SCHEMA}\nschema: {SCHEMA}\nscript_sha256: {SHA}\nclips: []\n"
        ))
        .is_err());
        assert!(Selection::lines("5").is_err());
    }
}
