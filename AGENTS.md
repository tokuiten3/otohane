# Develop otohane

Follow the [development skill](.agents/skills/otohane-dev/SKILL.md) for workspace rules and verification commands. Update the matching model under `formal/` whenever you change a modeled protocol. Before publication, run through the [release checklist](.agents/skills/otohane-dev/SKILL.md#release-checklist).

```sh
cargo build --locked --bin otohane
export PATH="$PWD/target/debug:$PATH"
otohane --help
otohane doctor --json
otohane config schema --kind work --json
```

Schema inspection and `script inspect` require no alignment model. For offline transcription tests, export a pack with `pack asr` and pass the response through `--asr-transcript` to `analyze`, `transcript`, or `excerpt --from final`. Without `--asr-transcript`, these commands can send audio to an ASR provider configured in `$OTOHANE_HOME/config.toml`. See the [user skill](skills/otohane/SKILL.md) for full CLI workflows.

Keep the English and Japanese versions of the [README](README.md), [setup guide](docs/setup.md), [script syntax guide](docs/script-syntax.md), and [architecture document](docs/architecture.md) in sync. Write developer and agent instructions in English and CLI help in Japanese.
