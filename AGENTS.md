# Develop otohane

Follow the [development skill](.agents/skills/otohane-dev/SKILL.md) for workspace rules and verification commands. Update the matching model under `formal/` whenever you change a modeled protocol. Before publication, run through the [release checklist](.agents/skills/otohane-release-hygiene/SKILL.md).

```sh
cargo build --locked --bin otohane
export PATH="$PWD/target/debug:$PATH"
otohane --help
otohane config schema --json
```

Schema inspection requires no alignment model. For offline transcription tests, export a pack with `pack asr` and pass the response through `--asr-transcript` to `analyze`, `transcript`, or `excerpt --from final`. Without `--asr-transcript`, these commands can send audio to an ASR provider. See the [user skill](skills/otohane/SKILL.md) for full CLI workflows.

Keep the English and Japanese versions of the [README](README.md), [transcription setup guide](docs/perception-cloud.md), and [architecture document](docs/architecture.md) in sync. Write developer and agent instructions in English and CLI help in Japanese.
