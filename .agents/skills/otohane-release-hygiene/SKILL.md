---
name: otohane-release-hygiene
description: Run pre-commit and pre-release public OSS hygiene, license, link, and cross-platform checks for otohane.
---

# otohane Public Release Hygiene

Run this checklist before committing significant changes or preparing a release tag.

## Checklist

1. **Public hygiene scan** (0 findings required across worktree and full Git history; rejects symlinks, local machine paths, credentials, forbidden files, and private tracker tokens):
   ```sh
   python3 scripts/check_public_hygiene.py --require-local-rules --git-history
   ```
2. **Full repository check suite** (requires Python 3.11+):
   ```sh
   python3 scripts/check --all --with-tests
   ```
   (Add `--soundcraft` whenever `crates/dsp/`, `crates/render/`, or build/mix paths are touched.)
3. **Dependency & license audit**:
   ```sh
   cargo deny check
   ```
   If any dependency or external model attribution changed, update [THIRD_PARTY.md](../../../THIRD_PARTY.md).
4. **Windows x64 cross-check** (when `x86_64-pc-windows-gnu` toolchain is available):
   ```sh
   cargo check --tests --locked --target x86_64-pc-windows-gnu --workspace
   ```
5. **DCO 1.1 sign-off**:
   Ensure every non-merge commit includes `Signed-off-by:` (`git commit -s`) matching the author identity (GitHub noreply email recommended) per [CONTRIBUTING.md](../../../.github/CONTRIBUTING.md).
6. **Release binary hygiene**:
   Build distributable binaries in CI (or with `--remap-path-prefix`), never from a local machine path containing usernames.
