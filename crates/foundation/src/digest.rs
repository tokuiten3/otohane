pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::is_sha256_hex;

    #[test]
    fn accepts_only_lowercase_sha256() {
        assert!(is_sha256_hex(&"0123456789abcdef".repeat(4)));
        for invalid in [
            "A".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(64),
        ] {
            assert!(!is_sha256_hex(&invalid));
        }
    }
}
