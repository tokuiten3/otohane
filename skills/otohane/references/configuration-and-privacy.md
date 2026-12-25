# Configuration, Machine Setup, and Privacy

## Machine Home (`OTOHANE_HOME`)

`OTOHANE_HOME` defaults to `~/.otohane` (or `%LOCALAPPDATA%\otohane` on Windows) and must be an absolute path when set.

`otohane install` populates and verifies:
- `machine.json`: machine-level settings (including `work.se_catalog` for the SE library path)
- `config/vocabulary.toml`: vocabulary rules
- `config/editing-profile.v1.json`: default editing profile
- `secrets/`: private directory for ASR API keys (e.g., `openai.key`)
- `runtime/`: SHA-256 verified Beatrice v4 FP32 ONNX model and CPU ONNX Runtime shared library

Re-running `otohane install` fills missing files without overwriting valid edits. `otohane install --verify` checks all files and runtime integrity read-only.

### Resolution Order

1. `$OTOHANE_HOME/config/` (populated by `otohane install`, customizable per machine)
2. Embedded defaults compiled into the `otohane` binary (`crates/foundation/resources/`)

## Cloud ASR Configuration

Configure providers in `$OTOHANE_HOME/perception.json` (see [docs/perception-cloud.md](../../../docs/perception-cloud.md)).

- Default order: OpenAI (`secrets/openai.key`), then Gemini.
- OpenAI-compatible local or remote servers are also supported via `perception.json`.
- To restrict audio to a single provider, set `OTOHANE_PERCEPTION_SERVER` or configure `order` and `when_unavailable: "fail"` in `perception.json`.

## Temporary Files and Caches

- `OTOHANE_TEMP_ROOT` (absolute path) overrides the default temp/cache root (`$TMPDIR/otohane`, or `~/.cache/otohane` on Linux when `TMPDIR` is unset).
- Set `OTOHANE_BUILD_CACHE=off` to disable rendered voice/measurement caching.
- Replay cache: `$OTOHANE_HOME/perception-state/replay`

## Privacy Checklist Before Running Commands

| Command | Sends Audio Off-Machine? |
| --- | --- |
| `align`, `install`, `config`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `status`, `probe`, `audition-se`, `verify`, `mix` | No |
| `build` (default) | No |
| `build` with `OTOHANE_FINAL_ASR=on` | Yes (to configured ASR provider) |
| `analyze`, `transcript`, `excerpt --from final` | Yes (to configured ASR provider) |
