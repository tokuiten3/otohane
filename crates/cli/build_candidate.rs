use std::{env, path::Path};

use otohane_provenance::{attestation::EmbeddedAttestation, checkout, Sources};

const REQUEST: &str = "OTOHANE_ATTEST_COMMIT";
const INPUT_SHA: &str = "OTOHANE_BUILD_INPUT_SHA256";

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    checkout::git(root, args).expect("run Git to verify the clean build source")
}

fn watch(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
}

fn main() {
    println!("cargo:rerun-if-env-changed={REQUEST}");
    println!("cargo:rerun-if-env-changed={INPUT_SHA}");
    let manifest = env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR");
    let manifest = Path::new(&manifest);
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .expect("repo/crates/cli");
    let sources = Sources::collect(root).expect("list product sources");
    let sha = sources.sha256().expect("hash product sources");
    if let Some(expected) = env::var_os(INPUT_SHA) {
        assert_eq!(
            expected,
            sha.as_str(),
            "product sources changed during build preparation"
        );
    }
    for dir in sources.roots() {
        watch(dir);
    }
    for file in sources.files() {
        watch(file);
    }
    println!("cargo:rustc-env=OTOHANE_PRODUCT_CODE_SHA256={sha}");

    let requested = env::var(REQUEST).unwrap_or_default();
    let attestation = if requested.is_empty() {
        EmbeddedAttestation::Unverified
    } else {
        checkout::require_clean(root, &requested).expect("verify candidate checkout");
        for name in git(root, &["ls-files", "-z"])
            .split(|&byte| byte == 0)
            .filter(|name| !name.is_empty())
        {
            let name = std::str::from_utf8(name).expect("repo paths are UTF-8");
            watch(&root.join(name));
        }
        for state in ["HEAD", "index", "config"] {
            let path = git(
                root,
                &["rev-parse", "--path-format=absolute", "--git-path", state],
            );
            watch(Path::new(String::from_utf8_lossy(&path).trim()));
        }
        EmbeddedAttestation::Checkout { commit: requested }
    };

    let out = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    let encoded = serde_json::to_vec(&attestation).expect("serialize build attestation");
    std::fs::write(Path::new(&out).join("checkout-attestation.json"), encoded)
        .expect("write build attestation");
}
