# Contributing to otohane

Please submit feature requests as pull requests with a test that demonstrates the behavior. For bugs, provide a minimal synthetic reproduction, the command, expected and observed results, and tool versions. Keep recordings of real people, private project data and credentials out of reports and fixtures. Speech fixtures must be generated from newly written text and record their model, license, generation settings (including seed when fixed), and ground truth, as in [retake-cue](../crates/cli/tests/data/retake-cue/truth.json).

Besides the [README install requirements](../README.md#install), the developer check runner requires Python 3.11+ (standard library only; macOS's `/usr/bin/python3` 3.9 does not include `tomllib`) and a JDK for the formal TLA+ models (`OTOHANE_JAVA` selects one), which `--all` always runs and `--with-tests` adds to `--staged` or `--changed`. Run all checks with:

```sh
python3 scripts/check --all
```

In the PR, identify AI-generated portions, tools used, reference sources and their licenses. State explicitly when there are none. Review generated material and verify your right to contribute it.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as [MIT](../LICENSE-MIT) OR [Apache-2.0](../LICENSE-APACHE), without any additional terms or conditions.

By adding a `Signed-off-by: Name <email>` trailer to every non-merge commit, you certify the [Developer Certificate of Origin 1.1](https://developercertificate.org/). Use `git commit -s` with your author identity (GitHub noreply email recommended). No CLA is required.
