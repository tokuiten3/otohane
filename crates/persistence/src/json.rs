use crate::{Error, Result};
use serde_json::{Map, Value};
use std::path::Path;

const MAX_DEPTH: usize = 127;

struct Document<'a> {
    input: &'a [u8],
    offset: usize,
}

impl Document<'_> {
    fn peek(&mut self) -> Option<u8> {
        while matches!(
            self.input.get(self.offset),
            Some(b' ' | b'\n' | b'\r' | b'\t')
        ) {
            self.offset += 1;
        }
        self.input.get(self.offset).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        if self.peek() == Some(byte) {
            self.offset += 1;
            true
        } else {
            false
        }
    }

    fn invalid(&self, expected: &str) -> Error {
        Error::json(format!("expected {expected} at byte {}", self.offset))
    }

    fn string(&mut self) -> Result<String> {
        self.peek();
        let start = self.offset;
        if !self.take(b'"') {
            return Err(self.invalid("a JSON string"));
        }
        while let Some(byte) = self.input.get(self.offset) {
            self.offset += 1;
            match byte {
                b'\\' => self.offset += 1,
                b'"' => return parse(&self.input[start..self.offset]),
                _ => {}
            }
        }
        Err(self.invalid("the end of a JSON string"))
    }

    fn list(&mut self, end: u8, mut item: impl FnMut(&mut Self) -> Result<()>) -> Result<()> {
        self.offset += 1;
        if self.take(end) {
            return Ok(());
        }
        loop {
            item(self)?;
            if self.take(end) {
                return Ok(());
            }
            if !self.take(b',') {
                return Err(self.invalid("a JSON separator"));
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        match self.peek() {
            Some(b'{' | b'[') if depth >= MAX_DEPTH => Err(self.invalid("shallower JSON nesting")),
            Some(b'{') => {
                let mut entries = Map::new();
                self.list(b'}', |doc| {
                    let key = doc.string()?;
                    if entries.contains_key(&key) {
                        return Err(Error::json(format!("duplicate JSON object key: {key}")));
                    }
                    if !doc.take(b':') {
                        return Err(doc.invalid("':'"));
                    }
                    entries.insert(key, doc.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Object(entries))
            }
            Some(b'[') => {
                let mut entries = Vec::new();
                self.list(b']', |doc| {
                    entries.push(doc.value(depth + 1)?);
                    Ok(())
                })?;
                Ok(Value::Array(entries))
            }
            Some(b'"') => self.string().map(Value::String),
            Some(b'-' | b'0'..=b'9' | b't' | b'f' | b'n') => {
                let start = self.offset;
                while self.input.get(self.offset).is_some_and(|byte| {
                    !matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b',' | b']' | b'}')
                }) {
                    self.offset += 1;
                }
                let scalar = &self.input[start..self.offset];
                if matches!(scalar[0], b'-' | b'0'..=b'9')
                    && scalar.iter().any(|b| matches!(b, b'.' | b'e' | b'E'))
                    && !std::str::from_utf8(scalar)
                        .ok()
                        .and_then(|text| text.parse::<f64>().ok())
                        .is_some_and(f64::is_finite)
                {
                    return Err(Error::json("invalid or non-finite JSON number"));
                }
                parse(scalar)
            }
            _ => Err(self.invalid("a JSON value")),
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(|e| Error::json(e.to_string()))
}

fn finite_numbers(value: &Value) -> Result<()> {
    match value {
        Value::Number(n) => {
            let text = n.to_string();
            if text.contains(['.', 'e', 'E']) && !text.parse::<f64>().is_ok_and(f64::is_finite) {
                return Err(Error::json("non-finite JSON number"));
            }
        }
        Value::Array(items) => return items.iter().try_for_each(finite_numbers),
        Value::Object(items) => return items.values().try_for_each(finite_numbers),
        _ => {}
    }
    Ok(())
}

pub fn strict_json_loads(data: impl AsRef<[u8]>) -> Result<Value> {
    let mut document = Document {
        input: data.as_ref(),
        offset: 0,
    };
    let value = document.value(0)?;
    if document.peek().is_some() {
        return Err(document.invalid("the end of the JSON document"));
    }
    Ok(value)
}

pub fn strict_json_dumps(value: &Value) -> Result<Vec<u8>> {
    finite_numbers(value)?;
    serde_json::to_vec(value).map_err(|e| Error::json(e.to_string()))
}

pub fn read_json(path: impl AsRef<Path>) -> Result<Value> {
    let path = path.as_ref();
    crate::filesystem::validate_path(path, "embedded null byte")?;
    strict_json_loads(std::fs::read(path)?)
}

pub fn atomic_write_json(
    path: impl AsRef<Path>,
    document: &Value,
    options: crate::FilePublicationOptions<'_>,
) -> Result<std::path::PathBuf> {
    crate::atomic_write_bytes(path, &strict_json_dumps(document)?, options)
}
pub fn create_immutable_json(
    path: impl AsRef<Path>,
    document: &Value,
    options: crate::FilePublicationOptions<'_>,
) -> Result<std::path::PathBuf> {
    crate::create_immutable_bytes(path, &strict_json_dumps(document)?, options)
}
