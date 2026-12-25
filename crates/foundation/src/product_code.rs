use std::sync::OnceLock;

static PRODUCT_CODE: OnceLock<&'static str> = OnceLock::new();

/// Names the running product code in on-disk cache keys, so results computed by older code
/// are recomputed. Never record it in observations, findings or approvals: those must survive
/// source edits that do not change their contents.
pub fn register(sha256: &'static str) {
    let registered = PRODUCT_CODE.get_or_init(|| sha256);
    assert_eq!(*registered, sha256, "one process runs one product code");
}

pub fn current() -> &'static str {
    PRODUCT_CODE.get().copied().unwrap_or("unregistered")
}
