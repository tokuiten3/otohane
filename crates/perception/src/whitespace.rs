pub fn is_python_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

pub fn trim_python_whitespace(s: &str) -> &str {
    s.trim_matches(is_python_whitespace)
}
