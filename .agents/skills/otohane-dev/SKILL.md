---
name: otohane-dev
description: Develop, test, and verify changes to the otohane Rust workspace, Python check harness, formal models, and cross-platform builds.
---

# otohane Development Skill

Use this skill when modifying `otohane` source code, tests, CLI commands, or documentation.

## Architecture & Layout

- `crates/`: Rust workspace members (`cli`, `dsp`, `audio`, `foundation`, `io`, `perception`, `persistence`, `plan`, `provenance`, `render`). Audio commands run purely in Rust (cloud ASR, short-lived CPU ONNX Runtime workers for Beatrice v4 FP32 CTC, embedded `jpreprocess` `naist-jdic`, and embedded default configs in `crates/foundation/resources/`).
- `scripts/`: Developer checks (`scripts/check`, Python 3.11+ stdlib only), public hygiene scanner (`scripts/check_public_hygiene.py`), formal checker (`scripts/formal-check`), model export (`scripts/export_beatrice_onnx.py`), SoundCraft test runner (`scripts/run_case.sh`).
- `formal/`: TLA+ / TLC formal specifications checked by `scripts/formal-check`.
- `skills/otohane/`: User-facing skill for operating `otohane`.
- `.agents/skills/`: Repository-local developer skills (this directory).

## Build & Verification Commands

Run from repository root:

```sh
# Fast Rust unit tests for a specific crate/module
cargo test --locked -p otohane-cli

# Format (checked by scripts/check)
cargo fmt --all

# Clippy (strict: warnings denied)
cargo clippy --locked --all-targets -- -D warnings

# Full repository verification suite (Rust tests, stdlib unittest, formal-check, markdown links, hygiene, etc.)
python3 scripts/check --all --with-tests

# Include SoundCraft integration tests when DSP/render/build paths change
python3 scripts/check --all --with-tests --soundcraft

# License and dependency audit
cargo deny check

# Public OSS hygiene check (must report 0 findings)
python3 scripts/check_public_hygiene.py --require-local-rules --git-history
```

## Coding & Compatibility Rules

1. **Synthetic inputs only**: Never commit real recordings, private work IDs, or non-public assets in tests.
2. **Identity stability**: Never hash source files into an identity. The product code hash (`otohane_foundation::product_code`) belongs only in keys of on-disk caches that are recomputed locally. Paid ASR responses are keyed by the audio and the request alone. Name methods with `VersionedContent::contract(name, version)`; observations, findings and approvals must not change when only source text changes.
3. **No symlinks**: `check_public_hygiene.py` rejects symlinks in tracked files.
4. **DCO 1.1 required**: Sign every commit with `git commit -s` (see [CONTRIBUTING.md](../../../.github/CONTRIBUTING.md)).
5. **Minimal comments**: Keep code self-explanatory; only comment non-obvious invariants or numerical/compatibility constraints.

## Optional External Engineering Skill Packs (e.g., `pstack`)

Third-party engineering skill packs such as `pstack` (`cursor/plugins`) are intentionally **not** vendored into this repository to keep licensing and upstream updates clean. Install them in your agent environment if desired:

- **Claude Code**: `/plugin marketplace add cursor/plugins` then `/plugin install pstack@cursor-plugins`
- **Cursor**: `/add-plugin pstack`
