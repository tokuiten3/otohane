# Configuration, machine setup, and privacy

## Machine home (`OTOHANE_HOME`)

`OTOHANE_HOME` defaults to `~/.otohane` on Unix and `%LOCALAPPDATA%\otohane` on Windows. When set, it must be an absolute path.

`otohane install` creates and verifies these paths under `OTOHANE_HOME`:

- `machine.json` stores machine-level settings, including `work.se_catalog` for the sound effect library path.
- `config/vocabulary.toml` stores vocabulary and reading rules.
- `config/editing-profile.v1.json` stores the default editing profile.
- `secrets/` holds private ASR API keys, for example `openai.key`.
- `runtime/` holds the SHA-256 verified Beatrice v4 FP32 ONNX model and CPU ONNX Runtime shared library.

Re-running `otohane install` fills missing files without overwriting valid edits. `otohane install --verify` performs a read-only check of all settings files and runtime integrity.

### Configuration resolution order

1. `$OTOHANE_HOME/config/` (initialized by `otohane install` and customizable per machine)
2. Embedded defaults compiled into the `otohane` binary (`crates/foundation/resources/`)

## Cloud ASR configuration

Follow the [transcription and local alignment guide](https://github.com/tokuiten3/otohane/blob/main/docs/perception-cloud.md) (also bundled at `docs/perception-cloud.md` in the repository and release archive) to configure providers or restrict destinations.

## Temporary files and caches

- Set `OTOHANE_TEMP_ROOT` to an absolute path to override the default temporary and cache root (`$TMPDIR/otohane`, or `~/.cache/otohane` on Linux when `TMPDIR` is unset).
- Set `OTOHANE_BUILD_CACHE=off` to disable rendered voice and measurement caching.
- `$OTOHANE_HOME/perception-state/replay/cloud-asr-responses` caches provider responses by audio and request so updating `otohane` does not invalidate paid responses. The adjacent `derived` cache stores local alignment results that updates can recompute.
- To clear local data, remove `perception-state` under `OTOHANE_HOME`, remove `build-cache` and `cache` under the temporary root, and remove work output directories. Never remove a shared temporary root itself.

## Privacy checklist before running commands

| Command | Sends audio off the machine? |
| --- | --- |
| `align`, `install`, `config`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `status`, `probe`, `audition-se`, `verify`, `mix` | No |
| `build` (default) | No |
| `build` with `OTOHANE_FINAL_ASR=on` | Yes (to the configured ASR provider) |
| `analyze`, `transcript`, `excerpt --from final` with `--asr-transcript FILE` | No. These commands validate the supplied response locally. Sharing a pack separately requires permission. |
| The same commands without `--asr-transcript` | May send audio to the configured ASR provider |
