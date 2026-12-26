---
name: otohane-release-hygiene
description: Run pre-commit and pre-release public OSS hygiene, license, link, and cross-platform checks for otohane.
---

# Release hygiene checklist

Run this checklist before committing significant changes or tagging a release.

## Checklist

1. **Public hygiene scan.** Confirm 0 findings across the working tree and full Git history. The scanner rejects symlinks, local machine paths, credentials, forbidden files, and private tracker tokens:
   ```sh
   python3 scripts/check_public_hygiene.py --require-local-rules --git-history
   ```
2. **Full repository check suite.** Run the full suite with Python 3.11 or later. Add `--soundcraft` whenever `crates/dsp/`, `crates/render/`, or build and mix paths change:
   ```sh
   python3 scripts/check --all --with-tests
   ```
3. **Dependency and license audit.** Verify dependencies and update [THIRD_PARTY.md](../../../THIRD_PARTY.md) if any dependency or external model attribution changed:
   ```sh
   cargo deny check
   ```
4. **Windows x64 cross-check.** Run this check whenever the `x86_64-pc-windows-gnu` toolchain is available:
   ```sh
   cargo check --tests --locked --target x86_64-pc-windows-gnu --workspace
   ```
5. **DCO 1.1 sign-off.** Verify that every non-merge commit includes `Signed-off-by:` (`git commit -s`) matching the author identity (GitHub noreply email recommended) per [CONTRIBUTING.md](../../../.github/CONTRIBUTING.md).
6. **Release binary hygiene.** Build distributable binaries in CI or with `--remap-path-prefix`. Never distribute binaries built from a local machine path that contains a username.
