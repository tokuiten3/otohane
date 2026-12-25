pub(crate) fn python_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}
pub(crate) fn python_trim(s: &str) -> &str {
    s.trim_matches(python_whitespace)
}
