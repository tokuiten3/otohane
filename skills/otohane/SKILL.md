---
name: otohane
description: Operate the otohane Rust CLI for Japanese script-to-audio alignment, rough editing, deterministic audio QC, headless SoundCraft mixing, and local CTC forced alignment for subtitle generation.
---

# otohane

Use this skill when driving `otohane` to analyze Japanese voice recordings, build and verify rough edits, mix through SoundCraft, or generate line and sentence timestamps for translated subtitles.

## Before you start

- Review the [privacy checklist](references/configuration-and-privacy.md) before sending audio off the machine.
- Follow [Agent ASR](references/agent-asr.md) for offline transcription workflows.
- Obtain permission separately before sharing a listening or ASR pack.
- Never edit generated receipts or overwrite published builds.

## Workflows

Choose the reference that matches your task:

1. **Subtitle timing and translation.** See [subtitle-alignment.md](references/subtitle-alignment.md).
   - Run `otohane align --audio FILE --script FILE --out DIR --vtt --json` to force-align a Japanese script to finished audio using only local Beatrice v4 ONNX CTC and embedded `jpreprocess` (no cloud ASR and no `otohane.yaml` required).
   - Translate the aligned Japanese units into the target language and emit target-language WebVTT or SRT using the verified timestamps.
2. **Recording analysis, rough editing, verification, and mixing.** See [cli-workflows.md](references/cli-workflows.md).
   - Covers `config init`, `config validate`, `check`, `analyze`, `map`, `propose`, `pack`, `attest`, `reconcile`, `build` (`--draft` and published), `verify`, `mix`, `excerpt`, `probe`, `audition-se`, and `transcript`.
3. **Configuration, machine setup, and privacy.** See [configuration-and-privacy.md](references/configuration-and-privacy.md).
   - Covers `otohane.yaml`, `otohane.profile.toml`, `OTOHANE_HOME` files, ASR provider setup, and cache cleanup.
