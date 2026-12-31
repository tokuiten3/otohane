use std::collections::BTreeMap;

pub(crate) fn switch<'a>(flag: &'a str, slot: &mut bool) -> Result<(), FlagError<'a>> {
    if *slot {
        return Err(FlagError::Duplicate(flag));
    }
    *slot = true;
    Ok(())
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
    pub(crate) fn single<T>(
        &mut self,
        flag: &'a str,
        slot: &Option<T>,
    ) -> Result<&'a str, FlagError<'a>> {
        if slot.is_some() {
            return Err(FlagError::Duplicate(flag));
        }
        self.value().ok_or(FlagError::MissingValue(flag))
    }
    pub(crate) fn options(
        mut self,
        allowed: &[&str],
    ) -> Result<BTreeMap<&'a str, &'a str>, FlagError<'a>> {
        let mut options = BTreeMap::new();
        while let Some(flag) = self.next() {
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
pub(crate) fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod cursor_tests {
    use super::{ArgCursor, FlagError};

    use super::words;

    #[test]
    fn options_accept_negative_numbers_and_inline_values() {
        let args = words(&[
            "--max-true-peak",
            "-1.0",
            "--max-lufs",
            "-14.0",
            "--tail=-.5",
            "--out=/tmp/out",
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

        let unknown = words(&["--other=true"]);
        assert!(matches!(
            ArgCursor::new(&unknown).options(&["--out"]),
            Err(FlagError::Unknown("--other"))
        ));
    }
}
