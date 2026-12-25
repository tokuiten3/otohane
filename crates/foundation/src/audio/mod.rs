#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioAdapterError {
    pub operation: String,
    pub detail: String,
}
impl std::fmt::Display for AudioAdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.operation, self.detail)
    }
}
impl std::error::Error for AudioAdapterError {}
