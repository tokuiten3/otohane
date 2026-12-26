---
name: otohane
description: Operate the otohane CLI for Japanese voice production: recording analysis, single- and multi-speaker editing, SE synchronization, offline listening attestation, SoundCraft mixing, and local subtitle timing.
---

# otohane

Use this skill when driving `otohane` to analyze Japanese voice recordings, build and verify edits, mix through SoundCraft, or generate line and sentence timestamps for subtitles.

## Preflight

1. Run `otohane install --verify --json`. If `otohane` is missing or verification returns `not_run`, follow the [installation guide](https://github.com/tokuiten3/otohane#install) before processing audio.
2. Confirm FFmpeg on `PATH` or `OTOHANE_FFMPEG` (plus `ffprobe` for `--mp4`), and `soundcraft-cli` on `PATH` or `OTOHANE_SOUNDCRAFT_BINARY` when running `build` or `mix`.

## Exit codes

| Code | Status | Action |
| --- | --- | --- |
| `0` | `complete` | Proceed to the next stage. |
| `2` | `incomplete` | Review gates or mandatory items remain; inspect the JSON report and resolve before publishing. |
| `3` | `waiting_for_user` | Stop and ask the owner for an explicit decision. |
| `4` | `not_run` | Invalid input, missing dependency, or rejected proof; fix the reported error first. |

## Hard rules

- Never pass `--owner-confirm` without explicit owner instruction.
- Never upload audio to a cloud ASR provider or share a listening/ASR pack externally without permission (check [configuration-and-privacy.md](references/configuration-and-privacy.md)).
- Never hand-edit `.receipts/` directories, falsify verdicts, or overwrite existing `--out` directories or published builds.

## Workflows

Choose the reference matching the task:

1. **Offline transcription via driving agent (`pack asr`).** See [agent-asr.md](references/agent-asr.md).
2. **Recording analysis, editing, listening attestation, QC, and SoundCraft mixing.** See [cli-workflows.md](references/cli-workflows.md).
3. **Local subtitle timing and translation (`align`).** See [subtitle-alignment.md](references/subtitle-alignment.md).
4. **Privacy checklist and cache cleanup.** See [configuration-and-privacy.md](references/configuration-and-privacy.md).
