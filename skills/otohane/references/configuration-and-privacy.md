# Privacy checklist and caches

For `OTOHANE_HOME` layout, configuration precedence, alignment runtime installation, and ASR provider setup (`perception.json`, OpenAI key registration, local OpenAI-compatible servers), see the [setup and transcription guide](https://github.com/tokuiten3/otohane/blob/main/docs/setup.md) (also bundled at `docs/setup.md` in the repository and release archive).

## Privacy checklist before running commands

| Command | Sends audio off the machine? |
| --- | --- |
| `align`, `install`, `config`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `status`, `probe`, `audition-se`, `verify`, `mix` | No |
| `build` (default) | No |
| `build` with `OTOHANE_FINAL_ASR=on` | Yes (to the configured ASR provider) |
| `analyze`, `transcript`, `excerpt --from final` with `--asr-transcript FILE` | No (validates the supplied response locally; sharing a pack externally requires separate permission) |
| The same commands without `--asr-transcript` | Yes (to the provider registered in `~/.otohane/perception.json`; `"when_unavailable": "next"` also allows the next registered provider) |

Never send confidential recordings to an unpaid Gemini tier. Configure OpenAI, a paid Gemini tier, a local OpenAI-compatible server, or offline Agent ASR (`pack asr` + `--asr-transcript`).

## Temporary files and caches

- Set `OTOHANE_TEMP_ROOT` to an absolute path to override the default temporary and cache root (`$TMPDIR/otohane`, or `~/.cache/otohane` on Linux when `TMPDIR` is unset).
- Set `OTOHANE_BUILD_CACHE=off` to disable rendered voice and measurement caching.
- `$OTOHANE_HOME/perception-state/replay/cloud-asr-responses` caches provider responses by audio and request so updating `otohane` does not invalidate paid responses. The adjacent `derived` cache stores local alignment results that updates can recompute.
- To clear local caches safely, remove `perception-state` under `OTOHANE_HOME`, remove `build-cache` and `cache` under the temporary root, and remove work output directories. Never delete a shared temporary root itself.
