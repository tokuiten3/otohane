pub fn is_python_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn trim_python_whitespace(s: &str) -> &str {
    s.trim_matches(is_python_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_ascii_unicode_and_control_separators() {
        for ws in [
            ' ', '\t', '\n', '\r', '\x0b', '\x0c', '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}',
            '\u{00a0}', '\u{3000}',
        ] {
            assert!(is_python_whitespace(ws));
        }
        for non_ws in ['a', '0', 'あ', '。', '\u{1b}', '\u{200b}'] {
            assert!(!is_python_whitespace(non_ws));
        }
        assert_eq!(trim_python_whitespace("\u{1c}\u{3000}声\u{1f}\t"), "声");
    }
}
