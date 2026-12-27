---
name: otohane
description: Operate the otohane CLI for Japanese voice production: recording analysis, single- and multi-speaker editing, script inspection, agent-assisted Sound generation, WAV comparison and trimming, missing SE briefs, progressive SE libraries, offline listening attestation, SoundCraft mixing, and local subtitle timing.
---

# otohane

Use this skill when driving `otohane` to initialize and configure works, inspect Japanese `.txt` scripts, manage SE libraries, analyze voice recordings, build and attest edits, mix through SoundCraft, or generate line and sentence timestamps for subtitles.

## Preflight

Standalone audio commands and SE briefs or draft imports run locally without ASR, ONNX, SoundCraft or provider credentials. Skip the production preflight for those operations.

1. Run `otohane doctor --json` to verify capability readiness (`align`, `edit`, `render`). If `onnx_runtime` is missing, run `otohane install` (or `otohane install --offline --onnx-dir DIR --ort-lib FILE`) per the [installation guide](https://github.com/tokuiten3/otohane#install) before processing audio.
2. Confirm FFmpeg (plus `ffprobe` for `--mp4`) and `soundcraft-cli` (required for `build` and `mix`) are resolved via `OTOHANE_FFMPEG` / `OTOHANE_SOUNDCRAFT_BINARY`, `$OTOHANE_HOME/config.toml` (`[paths].*`), or `PATH` (in that precedence order).

## Exit codes

| Code | Status | Action |
| --- | --- | --- |
| `0` | `complete` | Proceed to the next stage. |
| `2` | `incomplete` | Review gates or mandatory items remain; inspect the JSON report and resolve before publishing. |
| `3` | `waiting_for_user` | Stop and ask the owner for an explicit decision. |
| `4` | `not_run` | Invalid input, missing dependency, or rejected proof; fix the reported error first. |

## Hard rules

- Only send scripts, recordings, reference material or private metadata to a generator or delegate within existing authorization. Keep local analysis local by default.

- Never pass `--owner-confirm` without explicit owner instruction.
- Never pass `build --final-asr`, upload audio to a cloud ASR provider, or share a listening/ASR pack externally without permission (check [configuration-and-privacy.md](references/configuration-and-privacy.md)).
- Never hand-edit `.receipts/` directories, falsify verdicts, overwrite existing `--out` directories or published builds, or alter recorded dialogue lines after recording.

## Workflows

Choose the reference matching the task:

1. **Offline transcription via driving agent (`pack asr`).** See [agent-asr.md](references/agent-asr.md).
2. **Work setup, scripts, SE libraries, editing, attestation, build, mix, and reconciliation.** See [cli-workflows.md](references/cli-workflows.md).
3. **Local subtitle timing and translation (`align`).** See [subtitle-alignment.md](references/subtitle-alignment.md).
4. **Privacy checklist and cache cleanup.** See [configuration-and-privacy.md](references/configuration-and-privacy.md).
5. **Generate or compare effects, ambience and Japanese guide takes.** See [audio-generation.md](references/audio-generation.md).
