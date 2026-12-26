pub(crate) fn python_whitespace(c: char) -> bool {
    crate::whitespace::is_python_whitespace(c)
}

pub(crate) fn python_trim(s: &str) -> &str {
    crate::whitespace::trim_python_whitespace(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whitespace::{is_python_whitespace, trim_python_whitespace};

    #[test]
    fn wrapper_matches_whitespace_module_across_ascii_separators_and_unicode() {
        for code in 0_u32..=0x00ff {
            if let Some(ch) = char::from_u32(code) {
                assert_eq!(python_whitespace(ch), is_python_whitespace(ch));
            }
        }
        for ch in [
            '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}', '\u{1b}', '\u{00a0}', '\u{2003}', '\u{200b}',
            '\u{3000}', 'あ', '。', '♪',
        ] {
            assert_eq!(python_whitespace(ch), is_python_whitespace(ch));
        }

        let samples = [
            "",
            "   \t\r\n\u{1c}\u{1d}\u{1e}\u{1f}\u{3000}",
            "\u{1c}  /opt/homebrew/bin/ffmpeg\u{1f}\n",
            "\u{3000}おはよう\u{1e} ",
            "a\u{1d}b\u{3000}c",
        ];
        for sample in samples {
            assert_eq!(python_trim(sample), trim_python_whitespace(sample));
        }
        assert!(python_trim("\u{1c} \t\u{3000}\u{1f}").is_empty());
        assert_eq!(
            python_trim("\u{1c}  /opt/homebrew/bin/ffmpeg\u{1f}\n"),
            "/opt/homebrew/bin/ffmpeg"
        );
        assert_eq!(python_trim("\u{3000}おはよう\u{1e} "), "おはよう");

        let tokens: Vec<_> = "あ\u{1c}い\u{3000}う、え"
            .split(|c: char| python_whitespace(c) || "、。".contains(c))
            .collect();
        let delegated_tokens: Vec<_> = "あ\u{1c}い\u{3000}う、え"
            .split(|c: char| is_python_whitespace(c) || "、。".contains(c))
            .collect();
        assert_eq!(tokens, delegated_tokens);
        assert_eq!(tokens, vec!["あ", "い", "う", "え"]);
    }
}
