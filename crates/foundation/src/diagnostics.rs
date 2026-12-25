pub fn quoted(s: &str) -> String {
    format!("{s:?}")
}

pub(crate) fn decode_utf8(bytes: Vec<u8>) -> crate::Result<String> {
    String::from_utf8(bytes).map_err(|error| crate::Error::value(error.to_string()))
}
