# CLI Workflows

## 1. Initialize and Validate a Work Directory

Place `otohane.yaml`, the UTF-8 script, and the recordings in a work directory:

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

Then initialize and validate:

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
```

For multi-speaker tracks, define `voices:` in `otohane.yaml` (`otohane.edit.v4`); single-source `audio:` uses `otohane.edit.v3`.

In a `voice.script.v1` timeline, use a bed to keep one speaker audible across other speakers' lines.

```yaml
timeline:
  - {id: b0001, kind: bed_start, speaker: b, text: "鼻歌", duration_hint_sec: 8}
  - {id: b0002, kind: utterance, speaker: a, text: "聞こえる？"}
  - {id: b0003, kind: utterance, speaker: a, text: "あの歌だよ。"}
  - {id: b0004, kind: bed_stop, speaker: b}
```

Allocate the recording to `b0001`. The bed starts at the current cursor without advancing it and ends at the earlier of the recording end and the matching stop. The last clip fades out over up to 350 ms. The optional positive integer `duration_hint_sec` is a recording hint. Keep that speaker's other lines outside the bed. Set optional `overlay_gain_db` (at work or per-track level in `otohane.yaml`, `<= 0` dB, e.g. `-8`) to attenuate `overlay` role clips (including beds) beneath foreground dialogue. Ear checks include the overlap in each affected block.

## 2. Analyze, Generate Boundary Map, and Propose Coalesced Edit

The first command below uses cloud ASR. For offline analysis instead, follow [Agent ASR](agent-asr.md) to prepare a pack and supply `--asr-transcript PATH`. Continue with the same map and propose commands.

```sh
otohane analyze . --out analysis --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json
```

- `analyze --intake` computes recording coverage without registering analysis state.
- `map` produces `map.json`, an audition WAV, `edit.draft.json`, and `splice-edge-hints.json` (candidates are never auto-applied).
- `propose` selects each verified dialogue line's last complete take, marks earlier takes as `retake` drops with `replaced_by` pointing to the adopted `use` segment, coalesces adjacent identical actions into continuous runs, and keeps dialogue/CTC coordinates in `annotations`.
- `propose` reports lines it left out in `unadopted_lines` (cut-off last take, out of script order, isolated opening take). It never overwrites `--out`, so an edited ledger keeps its `se_anchors`.
- In `se_labels.yaml`, declare `target` / `site` / `object` on related continuous and one-shot labels so `check` / `build` raise `se_stream_conflict` when a one-shot cue overlaps an unstopped continuous cue on the same physical source; use per-label `gain_db` / `vocabulary_gain_db` and `repeat_gap_s` for staged intensity progression.
- For `voices:` tracks, run `map` once per `--speaker ID`. `propose` writes one `otohane.edit.v4` for all speakers (`--map SPEAKER=PATH` per lane) once every line is adopted; until then use `--lane-draft --speaker ID` for a per-speaker draft, which `check` / `build` do not accept directly.

## 3. Draft Audition vs. Publishable Build

Validate an edit plan before building:

```sh
otohane check . --analysis analysis --edit edit.json --map map_dir --json
```

Audition without publishing (disables build cache, writes under `drafts/`):

```sh
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

Publishable build:

```sh
otohane build . --analysis analysis --edit edit.json --map map_dir --json
```

- By default, build QC runs locally and `voice.cutcheck.script-match` is reported as `out_of_scope`. Set `OTOHANE_FINAL_ASR=on` only when authorized to send the rendered voice WAV to the configured ASR provider.
- Check current state anytime with `otohane status . --json`.

## 4. Deterministic Listening Packs, Independent Attestation, and Reconciliation

`otohane` never spawns external AI CLIs or Node.js. All listening workflows are offline and deterministic:

```sh
# Pack uncached drops into context-padded reels (3 s default) with timetable
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack [--cache drop-facts.json] [--mp4] --json

# Pack published mix into overlapping sections (12 min max, 30 s overlap) + script excerpts
otohane pack mix --build-report build/.../build-report.json --out mix_pack [--diff-from prev/.../build-report.json] [--mp4] --json

# Independently attest verdicts against execution logs (waveform NCC or media hash and delivery checks, 100% coverage, compaction == 0) or --owner-confirm
otohane attest --pack drop_pack --log session.jsonl [--verdicts verdicts.json] --out drop-facts.json [--merge-cache old-facts.json] --json
otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

# Compare a log without writing evidence
otohane attest --pack mix_pack --log session.jsonl --diagnose --json

# Convert an old otohane.drop-heard.v1 once (--log accepts a folder of session logs)
otohane attest migrate-v1 --manifest drop-heard.json --source edit.wav --log sessions/ --out drop-facts.json --json

# Apply facts
otohane check . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json

# Reconcile mix findings against build-report.json, se-placements.json, and timeline.json
otohane reconcile --build-report build/.../build-report.json --findings mix-attestation.json --out reconcile.json --json
```

- Antigravity (Gemini): in a fresh session, use `read_file` on the pack WAV with `AudioOptions.StartTime` and `EndTime` in milliseconds. Read one window per turn, waiting for each result. Include the tail in a longer window. Parallel windows, windows under one second and insufficient token growth do not count. Use a client reporting total duration and all token counts. Avoid checkpoints. Return the JSON as the terminal response or send it to the initial sender via `send_message` (if both, use identical text).
- Run `otohane attest --log transcript_full.jsonl --pack drop_pack --out drop-facts.json --json` (not the compact transcript). For mix review substitute the mix pack and attestation output. `media_sha256_prefix128` checks the logged media filename against the first 32 hex digits of the pack WAV SHA-256, without opening logged paths. Token growth estimates delivery; neither it nor the unsigned log authenticates a session.
- The listener's final answer must be only the response JSON, including `pack_sha256`. `attest --log` reads the verdicts and model name from that answer; a separately written `--verdicts` must match it, and any `model` it states must be the single model the log recorded.
- Listening facts are keyed by `(source_sha256, source_range, context_range, clip_wav_sha256)` — unrelated edits or `se_anchors` changes never invalidate them, but another `--context-sec` does. Migrated v1 facts have no context, so reuse them with `--context-sec 0`. `unknown` stays unresolved and is packed again.
- Keep `<out>.receipts/` next to the facts or attestation file. `check`, `build`, and `reconcile` re-derive every `log_verified` / `owner_confirmed` fact from it. It contains audio and logs, so never commit it to a public repository.
- `--cache` (for `pack drop` and `propose`) reuses only facts that re-derive from their receipts; anything else is a miss.
- A handwritten `authority` or `heard` is not evidence (`unverified_heard`), including the map's `short-*` clips: they only locate audio. Every audible or flagged drop needs a receipt and a `content` classification, `staff` and `cue` included.
- `--owner-confirm` is a local declaration by the owner, and session logs are unsigned. Never add `--owner-confirm` without the owner's instruction.
- `--waveform-ncc-min` below 0.99 only diagnoses. A match proves the content was heard, not stereo image or channel balance.
- Self-reported verdicts without `--log` or `--owner-confirm` receive `authority: attested` and do not clear publishable build gates; a self-reported `performance` or `unknown` blocks even a quiet drop.
- Heard performance can be dropped only as a `retake` whose `replaced_by` names an adopted `use` segment or line holding every tagged line, or as a `director_cut` backed by `--owner-confirm` (`owner_confirmed`) with a non-empty `note` and no `replaced_by`; otherwise `check` blocks with `unique_performance`. A line tag counts only where that line was read inside the drop; untagged performance also needs `--owner-confirm`.
- `reconcile` rejects records of another build or pack, and text lines it cannot parse. Only receipt-proven reviews vote for a consensus; `attested`, generic JSON, and text findings are `reference_inputs`. `complete` requires proven coverage of every section with nothing unknown, unmapped, or out of range. In text findings, `part2` and later need `--pack` or `--part-offset N=SEC`.

## 5. Verification, Mixing, and Inspection Helpers

- **Verify published build**: `otohane verify . --track Tr1 --build-report FILE [--edit FILE] [--post-mix-asr FILE] [--answers FILE] --out verify_dir --json`
- **Mix via SoundCraft**: `otohane mix --build-report FILE --config mix.json --out mix_dir --json`
  - Inspect available plugins: `otohane mix --plugins builtin|au|clap|vst3 --json` and `otohane mix --describe PLUGIN_ID --json`.
- **Excerpt clips by script line numbers**: `otohane excerpt . --track Tr1 --from build --lines 1-10 --out clips --json`
- **Probe audio ranges / mint quiet boundaries**: `otohane probe . --track Tr1 --from source --analysis analysis --range 0:48000 --out probe_dir --json`
- **Audition SE placements**: `otohane audition-se . --out se_out --steps -6,0,6 --json`
- **Offline finished audio**: use [Agent ASR](agent-asr.md) to fill `final-response.json` outside the pack between the first and second commands. Optional `--mp4` also works on lane packs.

```sh
otohane pack asr --audio finished.wav --out final-asr --mp4 --json
otohane transcript . --track Tr1 --audio finished.wav --asr-transcript final-response.json --out transcript_dir --json
otohane excerpt . --track Tr1 --from final --audio finished.wav --asr-transcript final-response.json --lines 1-3 --out clips --json
```

- **Finished-audio ASR transcript (cloud)**: `otohane transcript . --track Tr1 --audio finished.wav --out transcript_dir --json`
- **Local CTC forced alignment (subtitles)**: `otohane align --audio finished.wav --script script.txt --out align_dir --vtt --json`
