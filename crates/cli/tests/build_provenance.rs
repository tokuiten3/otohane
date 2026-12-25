#![cfg(test)]
#![cfg(unix)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const INPUT_SHA: &str = "OTOHANE_BUILD_INPUT_SHA256";
const SOURCE_ADDITIONS: [&str; 2] = [
    "crates/foundation/resources/new.txt",
    "crates/cli/src/new/source.txt",
];

fn write(root: &Path, name: &str, content: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn checked(output: Output) -> Output {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

struct Build {
    root: PathBuf,
    target: PathBuf,
}

impl Build {
    fn fixture(base: &Path, external_target: bool) -> Self {
        let root = base.join("checkout");
        for (name, content) in [
            (
                "Cargo.toml",
                "[workspace]\nresolver = \"2\"\nmembers = [\"crates/cli\", \"crates/provenance\"]\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\nlicense = \"MIT OR Apache-2.0\"\nrepository = \"https://example.invalid/fixture\"\nauthors = []\nkeywords = []\ncategories = []\n[workspace.lints]\n",
            ),
            (
                "crates/cli/Cargo.toml",
                r#"[package]
name = "otohane-cli"
version = "0.1.0"
edition = "2021"
build = "build_candidate.rs"
[build-dependencies]
otohane-provenance = { path = "../provenance" }
serde_json = { version = "1" }
"#,
            ),
            (
                "crates/cli/src/bin/otohane.rs",
                r#"fn main() {
    println!("{}", env!("OTOHANE_PRODUCT_CODE_SHA256"));
    println!("{}", include_str!(concat!(env!("OUT_DIR"), "/checkout-attestation.json")));
}"#,
            ),
            ("crates/foundation/resources/vocabulary.toml", "word = 'voice'\n"),
        ] {
            write(&root, name, content);
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for file in [
            "crates/cli/build_candidate.rs",
            "crates/foundation/Cargo.toml",
            "crates/foundation/src/lib.rs",
            "crates/provenance/Cargo.toml",
            "crates/provenance/src/lib.rs",
            "crates/provenance/src/checkout.rs",
            "crates/provenance/src/attestation.rs",
            "crates/provenance/src/main.rs",
        ] {
            let destination = root.join(file);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            otohane_foundation::clone_copy::clone_copy2(source.join(file), destination, true)
                .unwrap();
        }
        let target = if external_target {
            base.join("external-target")
        } else {
            root.join("target")
        };
        let fixture = Self { root, target };
        checked(
            fixture
                .cargo()
                .args(["generate-lockfile", "--offline"])
                .output()
                .unwrap(),
        );
        fixture
    }

    fn configure(&self, mut command: Command) -> Command {
        command
            .env_remove(INPUT_SHA)
            .env_remove("OTOHANE_ATTEST_COMMIT")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_TARGET_DIR");
        if self.target != self.root.join("target") {
            command.env("CARGO_TARGET_DIR", &self.target);
        }
        command
    }

    fn cargo(&self) -> Command {
        let mut command = Command::new(env!("CARGO"));
        command.current_dir(&self.root);
        self.configure(command)
    }

    fn cargo_build(&self) -> Command {
        let mut command = self.cargo();
        command.args(["build", "--locked", "-p", "otohane-cli", "--bin", "otohane"]);
        command
    }

    fn stdout(&self, fresh: bool) -> String {
        let output = checked(
            self.cargo_build()
                .args(["--release", "--offline", "--color=never", "-v"])
                .output()
                .unwrap(),
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        let was_fresh = stderr
            .lines()
            .any(|line| line.trim_start().starts_with("Fresh otohane-cli v"));
        assert_eq!(was_fresh, fresh, "{stderr}");
        self.binary_stdout()
    }

    fn binary_stdout(&self) -> String {
        let binary = checked(
            Command::new(self.target.join("release/otohane"))
                .output()
                .unwrap(),
        );
        String::from_utf8(binary.stdout).unwrap()
    }

    fn build(&self, fresh: bool) -> String {
        self.stdout(fresh).lines().next().unwrap().to_owned()
    }
}

#[test]
fn product_digest_tracks_sources_without_watching_cargo_outputs() {
    let fixture = tempfile::tempdir().unwrap();
    let mut all_digests = Vec::new();
    for (name, external) in [("direct", false), ("external", true)] {
        let build = Build::fixture(&fixture.path().join(name), external);
        let baseline = build.build(false);
        assert_eq!(baseline, build.build(true));
        let mut digests = vec![baseline.clone()];
        for path in SOURCE_ADDITIONS {
            write(&build.root, path, "added");
            let added = build.build(false);
            assert_ne!(added, baseline, "{path}");
            write(&build.root, path, "edited");
            let edited = build.build(false);
            assert_ne!(edited, added, "{path}");
            fs::remove_file(build.root.join(path)).unwrap();
            assert_eq!(baseline, build.build(false), "{path}");
            digests.extend([added, edited]);
        }
        write(&build.root, "crates/cli/src/.cache/data", "cache");
        assert_eq!(baseline, build.build(false));
        assert_eq!(baseline, build.build(true));
        all_digests.push(digests);
    }
    assert_eq!(all_digests[0], all_digests[1]);
}

#[test]
fn rejects_the_previous_product_digest_after_adding_sources() {
    let fixture = tempfile::tempdir().unwrap();
    let build = Build::fixture(fixture.path(), true);
    let mut sha = build.build(false);
    for path in SOURCE_ADDITIONS {
        write(&build.root, path, "added after scan");
        let output = build
            .cargo_build()
            .args(["--release", "--offline", "--color=never", "-v"])
            .env(INPUT_SHA, &sha)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{path}\n{stderr}");
        assert!(
            stderr.contains("product sources changed during build preparation"),
            "{path}\n{stderr}"
        );
        let updated = build.build(false);
        assert_ne!(updated, sha, "{path}");
        sha = updated;
    }
}

fn clean_commit(root: &Path) -> String {
    let git = |args: &[&str]| otohane_provenance::checkout::git(root, args).unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    let author = [
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@example.invalid",
    ];
    git(&[&author[..], &["commit", "--quiet", "-m", "clean"]].concat());
    String::from_utf8(git(&["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .into()
}

#[test]
fn attestation_follows_explicit_build_mode_and_rejects_dirty_sources() {
    let fixture = tempfile::tempdir().unwrap();
    let build = Build::fixture(&fixture.path().join("attested"), true);
    let commit = clean_commit(&build.root);
    let proof = |stdout: String| {
        serde_json::from_str::<serde_json::Value>(stdout.lines().nth(1).unwrap()).unwrap()
    };
    assert_eq!(proof(build.stdout(false))["kind"], "unverified");

    checked(
        build
            .cargo_build()
            .args(["--release", "--offline", "--color=never"])
            .env("OTOHANE_ATTEST_COMMIT", &commit)
            .output()
            .unwrap(),
    );
    let attested = proof(build.binary_stdout());
    assert_eq!(attested["kind"], "checkout");
    assert_eq!(attested["commit"], commit);

    fs::write(
        build
            .root
            .join("crates/foundation/resources/vocabulary.toml"),
        "dirty",
    )
    .unwrap();
    let output = build
        .cargo_build()
        .args(["--release", "--offline", "--color=never"])
        .env("OTOHANE_ATTEST_COMMIT", &commit)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("verify candidate checkout"));
}
