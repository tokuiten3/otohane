# Privacy checklist and caches

For `OTOHANE_HOME` layout, configuration precedence, alignment runtime installation, and ASR provider setup (`$OTOHANE_HOME/config.toml`, OpenAI/Gemini key registration, local OpenAI-compatible servers), see the [setup and configuration guide](https://github.com/tokuiten3/otohane/blob/main/docs/setup.md) (also bundled at `docs/setup.md` in the repository and release archive).

## Privacy checklist before running commands

| Command | Sends audio off the machine? |
| --- | --- |
| `audio`, `align`, `install`, `doctor`, `init`, `config`, `script`, `se`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `status`, `probe`, `mix` | No |
| `build` (default) | No |
| `build --final-asr` | Yes (to the ASR provider configured in `$OTOHANE_HOME/config.toml`) |
| `analyze`, `transcript`, `excerpt --from final` with `--asr-transcript FILE` | No (validates the supplied response locally; sharing a pack externally requires separate permission) |
| The same commands without `--asr-transcript` | Yes (to the provider registered in `$OTOHANE_HOME/config.toml`; `when_unavailable = "next"` also allows fallback to the next registered provider on transient errors) |

Never send confidential recordings to an unpaid Gemini tier. Configure OpenAI, a paid Gemini tier, a local OpenAI-compatible server, or offline Agent ASR (`pack asr` + `--asr-transcript`).

## Environment variables and caches

Formal runtime environment variables:

- `OTOHANE_HOME`: absolute path to machine home (`~/.otohane` on Unix, `%LOCALAPPDATA%\otohane` on Windows).
- `OTOHANE_TEMP_ROOT`: absolute path to override the default temporary and cache root (`$TMPDIR/otohane`, or `~/.cache/otohane` on Linux when `TMPDIR` is unset).
- `OTOHANE_BUILD_CACHE=off`: disables rendered voice and measurement caching.

Cache layout and cleanup:

- `$OTOHANE_HOME/perception-state/replay/cloud-asr-responses` caches provider responses by audio and request so updating `otohane` does not invalidate paid responses. The adjacent `derived` cache stores local alignment results that updates can recompute.
- To clear local caches safely, remove `perception-state` under `OTOHANE_HOME`, remove `build-cache` and `cache` under the temporary root, and remove work output directories. Never delete a shared temporary root itself.

The driving agent may use Sound outside the CLI. Send only authorized prompt content. A brief can include private labels and asset paths. Keep WAVs, provider state and scripts local unless sharing is authorized.
