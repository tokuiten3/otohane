---
name: otohane
description: Operate the otohane Rust CLI for Japanese script-to-audio alignment, rough editing, deterministic audio QC, headless SoundCraft mixing, and local CTC forced alignment for subtitle generation.
---

# otohane

Use this skill when driving `otohane` to analyze Japanese voice recordings, build/verify rough edits, mix through SoundCraft, or generate per-line/per-sentence timestamps for translated subtitles.

## Core Principles

- **No API key**: install and verify local alignment, use [Agent ASR](references/agent-asr.md) for analysis and final transcription, then follow [CLI workflows](references/cli-workflows.md) through build and reconciliation. For Antigravity (Gemini) listening evidence, read one pack WAV window per turn and use `attest --log transcript_full.jsonl` (hash basis: `media_sha256_prefix128`).
- **Local vs. cloud boundary**: `otohane align`, `install`, `config`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `status`, `probe`, and local build QC run 100% locally without sending audio to cloud services or spawning external AI CLIs. For external transcription, follow [Agent ASR](references/agent-asr.md): `pack asr` and `analyze --asr-transcript` are offline; check authorization separately before sharing audio with any listener. Cloud ASR (`analyze` without that option, `transcript`, `excerpt --from final`, and opt-in `OTOHANE_FINAL_ASR=on`) sends audio to the configured ASR provider.
- **Deterministic artifacts**: Do not hand-edit generated receipts or overwrite published builds. Pass explicit `--out` directories; re-running with identical inputs is idempotent, while differing bytes are rejected.
- **Standalone operation**: After `otohane install`, the standalone binary resolves `$OTOHANE_HOME` (`~/.otohane` or `%LOCALAPPDATA%\otohane`) and does not require a source checkout.

## Workflows

Choose the reference matching the task:

1. **Subtitle timing & translation (local CTC forced alignment)**: See [subtitle-alignment.md](references/subtitle-alignment.md).
   - Use `otohane align --audio FILE --script FILE --out DIR --vtt --json` to force-align a Japanese script to finished audio using only local Beatrice v4 ONNX CTC + embedded jpreprocess (no cloud ASR, no `otohane.yaml` required).
   - Then translate the aligned Japanese units into the target language and emit target-language VTT/SRT using the verified timestamps.
2. **Recording analysis, rough editing, verification & mixing**: See [cli-workflows.md](references/cli-workflows.md).
   - Covers `config init/validate`, `check`, `analyze`, `map`, `propose`, `pack`, `attest`, `reconcile`, `build` (`--draft` and published), `verify`, `mix`, `excerpt`, `probe`, `audition-se`, and `transcript`.
3. **Configuration, machine setup & privacy**: See [configuration-and-privacy.md](references/configuration-and-privacy.md).
   - Covers `otohane.yaml`, `otohane.profile.toml`, `OTOHANE_HOME` files, ASR provider setup, and cache cleanup.
