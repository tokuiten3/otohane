---
name: otohane
description: Operate the otohane Rust CLI for Japanese script-to-audio alignment, rough editing, deterministic audio QC, headless SoundCraft mixing, and local CTC forced alignment for subtitle generation.
---

# otohane

Use this skill when driving `otohane` as the deterministic audio-production engine behind an AI agent workflow: Japanese script-to-audio alignment, single- and multi-speaker rough editing, script-synchronized SE placement and QC, offline listening attestation, headless SoundCraft DAW mixing, and local subtitle timing. Listening and editorial judgment live in the agent or human; `otohane` enforces timelines, proofs, and audio output offline.

## First-time setup

1. Download the archive for your OS and CPU and `SHA256SUMS.txt` from [Releases](https://github.com/tokuiten3/otohane/releases/latest). Verify the archive checksum before extracting it. Put the executable on `PATH`.
2. Follow the [installation guide](https://github.com/tokuiten3/otohane#install) to configure FFmpeg, Beatrice v4, and ONNX Runtime (the archive bundles `scripts/export_beatrice_onnx.py`, not the model weights or runtime libraries).
3. Run `otohane install --verify` to confirm machine settings, Beatrice v4 ONNX, and ONNX Runtime integrity (and verify FFmpeg on `PATH` or `OTOHANE_FFMPEG`; `otohane install` checks FFmpeg during initial setup). Resolve missing dependencies before processing audio.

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
