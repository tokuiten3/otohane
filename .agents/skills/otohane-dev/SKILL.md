---
name: otohane-dev
description: Develop, test, and verify changes to the otohane Rust workspace, Python check harness, formal models, and cross-platform builds, and run the pre-release checklist.
---

# Develop otohane

Use this skill when modifying `otohane` source code, tests, CLI commands, or documentation.

## Workspace layout

- `crates/` contains the Rust workspace members (`cli`, `dsp`, `audio`, `foundation`, `io`, `perception`, `persistence`, `plan`, `provenance`, `render`). Audio commands run purely in Rust with cloud ASR, short-lived CPU ONNX Runtime workers for Beatrice v4 FP32 CTC, embedded `jpreprocess` `naist-jdic`, and embedded default configs under `crates/foundation/resources/`.
- `scripts/` contains developer checks (`scripts/check`, Python 3.11+ stdlib only), the public hygiene scanner (`scripts/check_public_hygiene.py`), the formal checker (`scripts/formal-check`), the model exporter (`scripts/export_beatrice_onnx.py`), and the SoundCraft test runner (`scripts/run_case.sh`).
- `formal/` holds TLA+ formal specifications checked by `scripts/formal-check`.
- `skills/otohane/` contains the user-facing skill for operating `otohane`.
- `.agents/skills/` contains repository-local developer skills (this directory).

## Build and verification commands

Run these commands from the repository root:

```sh
# Fast Rust unit tests for a specific crate or module
cargo test --locked -p otohane-cli

# Format (checked by scripts/check)
cargo fmt --all

# Clippy (strict: warnings denied)
cargo clippy --locked --all-targets -- -D warnings

# Full repository verification suite (Rust tests, stdlib unittest, formal-check, markdown links, hygiene)
python3 scripts/check --all --with-tests

# Include SoundCraft integration tests when DSP, render, or build paths change
python3 scripts/check --all --with-tests --soundcraft

# License and dependency audit
cargo deny check

# Public OSS hygiene check (must report 0 findings)
python3 scripts/check_public_hygiene.py --require-local-rules --git-history
```

## Coding and compatibility rules

1. **Synthetic inputs only.** Never commit real recordings, private work IDs, or non-public assets in tests.
2. **Identity stability.** Never hash source files into an identity. Use the product code hash (`otohane_foundation::product_code`) only in keys of on-disk caches that are recomputed locally. Key paid ASR responses by the audio and the request alone. Name methods with `VersionedContent::contract(name, version)` so observations, findings, and approvals stay stable when only source text changes.
3. **No symlinks.** `check_public_hygiene.py` rejects symlinks in tracked files.
4. **DCO 1.1 required.** Sign every commit with `git commit -s` (see [CONTRIBUTING.md](../../../.github/CONTRIBUTING.md)).
5. **Comments.** Keep only legal notices and attribution, immutable external constraints, `SAFETY:` justifications and scoped lint reasons, public API contracts, or issue and RFC links. Write all comments in English.

## Release checklist

Before tagging a release or publishing a significant change, run the full verification suite, the license audit, and the hygiene check above. The hygiene scanner rejects symlinks, local machine paths, credentials, forbidden files, and private tracker tokens. Then cover what those commands do not:

1. Update [THIRD_PARTY.md](../../../THIRD_PARTY.md) if any dependency or external model attribution changed.
2. Cross-check Windows x64 whenever the `x86_64-pc-windows-gnu` toolchain is available:
   ```sh
   cargo check --tests --locked --target x86_64-pc-windows-gnu --workspace
   ```
3. Build distributable binaries in CI or with `--remap-path-prefix`. Never distribute binaries built from a local machine path that contains a username.

## Optional engineering plugins

Third-party engineering skill packs such as `pstack` (`cursor/plugins`) are intentionally not vendored into this repository to keep licensing and upstream updates clean. Install them in your agent environment if desired:

- **Claude Code.** Run `/plugin marketplace add cursor/plugins`, then `/plugin install pstack@cursor-plugins`.
- **Cursor.** Run `/add-plugin pstack`.
