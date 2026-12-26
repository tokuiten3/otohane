# CLI workflows

## 1. Initialize and validate a work directory

Place `otohane.yaml`, the UTF-8 script, and the recordings in a work directory:

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

Then initialize `otohane.profile.toml` (presets: `default` = 3.0 s min gap / 0.75 s margins, `narration` = 2.5 s min gap, `podcast` = 2.0 s min gap / 0.35 s margins, `vocal` = 4.0 s min gap / 1.0 s margins; inspect all keys with `otohane config schema --json`) and validate the directory:

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
```

For multi-speaker tracks, define `voices:` in `otohane.yaml` (`otohane.edit.v4`). Single-source `audio:` uses `otohane.edit.v3`.

### Sustained voice beds (`voice.script.v1`)

In a `voice.script.v1` timeline, use `bed_start` and `bed_stop` to keep one speaker audible across other speakers' lines:

```yaml
timeline:
  - {id: b0001, kind: bed_start, speaker: b, text: "Humming", duration_hint_sec: 8}
  - {id: b0002, kind: utterance, speaker: a, text: "Can you hear it?"}
  - {id: b0003, kind: utterance, speaker: a, text: "It's that song."}
  - {id: b0004, kind: bed_stop, speaker: b}
```

- Allocate the bed recording to `b0001`.
- The bed starts at the current cursor without advancing it and stops at the earlier of the recording end or the matching `bed_stop`. The final clip fades out over up to 350 ms.
- `duration_hint_sec` is an optional positive integer hint for recording length. Keep that speaker's other lines outside the bed.
- Set optional `overlay_gain_db` at the work or per-track level in `otohane.yaml` (`<= 0` dB, for example `-8`) to attenuate `overlay` clips, including beds, beneath foreground dialogue.
- Ear checks include the overlap in each affected block.

## 2. Analyze, generate a boundary map, and propose a coalesced edit

The first command below uses cloud ASR. For offline analysis instead, follow [Agent ASR](agent-asr.md) to prepare a pack and pass `--asr-transcript PATH`, then continue with `map` and `propose`.

```sh
otohane analyze . --out analysis --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json
```

- `analyze --intake` measures recording coverage without writing analysis state.
- `map` writes `map.json`, an audition WAV, `edit.draft.json`, and `splice-edge-hints.json` (candidates are never auto-applied).
- `propose` picks each verified dialogue line's last complete take, marks earlier takes as `retake` drops with `replaced_by` pointing to the adopted `use` segment, merges adjacent identical actions into continuous runs, and keeps dialogue and CTC coordinates in `annotations`.
- `propose` lists skipped lines in `unadopted_lines` (cut-off last take, out-of-order take, or isolated opening take). It never overwrites `--out`, so an edited ledger preserves its `se_anchors`.
- In `se_labels.yaml`, declare `target`, `site`, and `object` on related continuous and one-shot labels so `check` and `build` raise `se_stream_conflict` when a one-shot cue overlaps an unstopped continuous cue on the same physical source. Use per-label `gain_db` or `vocabulary_gain_db` and `repeat_gap_s` for staged intensity progression.
- For `voices:` tracks, run `map` once per `--speaker ID`. Once every line is adopted, `propose` writes a single `otohane.edit.v4` for all speakers using `--map SPEAKER=PATH` per lane. Until then, use `--lane-draft --speaker ID` for a per-speaker draft (`check` and `build` do not accept lane drafts directly).

## 3. Draft auditions and publishable builds

Review `edit.proposed.json` (resolving any `unadopted_lines` or splice adjustments as needed) and save your confirmed edit ledger as `edit.json`:

```sh
cp edit.proposed.json edit.json
```

Validate the edit plan before building:

```sh
otohane check . --analysis analysis --edit edit.json --map map_dir --json
```

Render an audition without publishing (disables the build cache and writes under `drafts/`):

```sh
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

Render a publishable build:

```sh
otohane build . --analysis analysis --edit edit.json --map map_dir --json
```

- By default, build QC runs locally and reports `voice.cutcheck.script-match` as `out_of_scope`. Set `OTOHANE_FINAL_ASR=on` only when you are authorized to send the rendered voice WAV to the configured ASR provider.
- Inspect current state at any time with `otohane status . --json`.

## 4. Deterministic listening packs, attestation, and reconciliation

`otohane` never spawns external AI CLIs or Node.js. All listening workflows run offline and deterministically.

`otohane attest` supports two verification paths:
- **Human / owner review (works with any audio player, no specific AI tool required):** pass `--verdicts verdicts.json --owner-confirm` after reviewing the pack.
- **External AI agent session logs:** pass `--log <session-log>` for one of the supported agent log formats (currently Astra JSONL waveform-verified logs or Antigravity/Gemini `transcript_full.jsonl` logs).

### Commands

```sh
# Pack uncached drops into context-padded reels (3 s default) with a timetable
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack [--cache drop-facts.json] [--mp4] --json

# Pack a published build or finished mix into overlapping sections (12 min max, 30 s overlap) with script excerpts
otohane pack mix (--build-report build/.../build-report.json | --mix-report mix_out/mix-report.json) --out mix_pack [--diff-from prev/.../build-report.json] [--mp4] --json

# Independently attest verdicts against execution logs (waveform NCC or media hash and delivery checks, 100% coverage, compaction == 0) or --owner-confirm
otohane attest --pack drop_pack --log session.jsonl [--verdicts verdicts.json] --out drop-facts.json [--merge-cache old-facts.json] --json
otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

# Diagnose a log without writing evidence
otohane attest --pack mix_pack --log session.jsonl --diagnose --json

# Convert an old otohane.drop-heard.v1 file once (--log accepts a folder of session logs)
otohane attest migrate-v1 --manifest drop-heard.json --source edit.wav --log sessions/ --out drop-facts.json --json

# Apply verified drop facts
otohane check . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json

# Reconcile mix findings against build-report.json, se-placements.json, and timeline.json
otohane reconcile --build-report build/.../build-report.json --findings mix-attestation.json --out reconcile.json --json
```

### Antigravity (Gemini) listening protocol

- Start a fresh session and call `read_file` on the pack WAV with `AudioOptions.StartTime` and `EndTime` in milliseconds.
- Read one window per turn and wait for each result before starting the next. Include the tail in a longer window.
- Parallel windows, windows shorter than 1 second, and insufficient token growth do not count toward coverage. Use a client that reports total duration and all token counts, and avoid checkpoints.
- Return the response JSON as the terminal answer or send it to the initial sender with `send_message`. If you do both, send identical text.
- Run `otohane attest --log transcript_full.jsonl --pack drop_pack --out drop-facts.json --json` using the full transcript (not the compact transcript). For mix review, substitute the mix pack and attestation output path.
- `media_sha256_prefix128` checks the logged media filename against the first 32 hex digits of the pack WAV SHA-256 without opening logged paths. Token growth estimates delivery, and neither it nor an unsigned log authenticates a session.

### Attestation and drop-fact rules

- The listener's final answer must contain only the response JSON, including `pack_sha256`. `attest --log` reads verdicts and the model name from that answer. Any separately passed `--verdicts` file must match it, and any declared `model` must match the single model recorded in the log.
- Listening facts are keyed by `(source_sha256, source_range, context_range, clip_wav_sha256)`. Unrelated edits or `se_anchors` changes never invalidate them, while changing `--context-sec` creates a new key. Migrated v1 facts have no context, so reuse them with `--context-sec 0`. `unknown` remains unresolved and is included in the next pack.
- Keep `<out>.receipts/` beside the facts or attestation file. `check`, `build`, and `reconcile` re-derive every `log_verified` or `owner_confirmed` fact from it. Because receipts contain audio and logs, never commit them to a public repository.
- `--cache` on `pack drop` and `propose` reuses only facts that re-derive cleanly from their receipts. All other entries count as cache misses.
- A handwritten `authority` or `heard` field is not evidence (`unverified_heard`). Map `short-*` clips only locate audio. Every audible or flagged drop requires a receipt and a `content` classification, including `staff` and `cue`.
- `--owner-confirm` is a local declaration by the owner, and session logs are unsigned. Never pass `--owner-confirm` without the owner's instruction.
- Setting `--waveform-ncc-min` below `0.99` returns diagnostics only. A waveform match proves that the content was heard, not stereo imaging or channel balance.
- Self-reported verdicts without `--log` or `--owner-confirm` receive `authority: attested` and do not clear publishable build gates. Even a self-reported `performance` or `unknown` blocks a quiet drop.
- Heard `performance` can be dropped only in two cases. As a `retake`, `replaced_by` must point to an adopted `use` segment or line covering every tagged line. As a `director_cut`, it requires `--owner-confirm` (`owner_confirmed`), a non-empty `note`, and no `replaced_by`. Otherwise `check` blocks with `unique_performance`. A line tag counts only where that line was read inside the drop, and untagged performance also requires `--owner-confirm`.

### Reconciliation rules

- `reconcile` rejects records from another build or pack and rejects unparseable text lines.
- Only receipt-proven reviews vote in `subjective_consensus`. `attested`, generic JSON, and text findings appear as non-voting `reference_inputs`.
- `complete` is `true` only when proven reviews cover every section with no unknown, unmapped, or out-of-range items.
- In text findings, `part2` and later sections require `--pack` or `--part-offset N=SEC`.

## 5. Verification, mixing, and inspection helpers

- **Verify a published build.** `otohane verify . --track Tr1 --build-report FILE [--edit FILE] [--post-mix-asr FILE] [--answers FILE] --out verify_dir --json`
- **Mix with SoundCraft.** `otohane mix --build-report FILE --config mix.json --out mix_dir [--range START:END] [--max-true-peak DBTP] [--max-lufs LUFS] --json`
  - Outputs `mix.wav` (voice + SE), `voice.wav` (voice only through the same master chain), `mix.scraft`, and `mix-report.json`.
  - Inspect available plugins with `otohane mix --plugins builtin|au|clap|vst3 --json` and `otohane mix --describe PLUGIN_ID --json`.
  - In `mix.json`, configure `voice`, `se`, and `master` strips (`gain_db`, `inserts`, `sends`, `output`), auxiliary `buses` (for example `["room"]`), and additional `tracks` (`source` WAV or bus `input`, plus `"se": true` to exclude a track from `voice.wav`). Each insert accepts `plugin`, `params`, optional `bypass`, base64 `state`, and external `sidechain` (for example `{"track_source": "voice", "tap": "post"}` or `{"bus": "room"}`).
- **Excerpt clips by script line numbers.** `otohane excerpt . --track Tr1 --from build --lines 1-10 --out clips --json`
- **Probe audio ranges and mint quiet boundaries.** `otohane probe . --track Tr1 --from source --analysis analysis --range 0:48000 --out probe_dir --json`
- **Audition SE placements.** `otohane audition-se . --out se_out --steps -6,0,6 --json`
- **Inspect finished audio offline.** Follow [Agent ASR](agent-asr.md) to populate `final-response.json` outside the pack between the first and second commands (`--mp4` also works on lane packs):

```sh
otohane pack asr --audio finished.wav --out final-asr --mp4 --json
otohane transcript . --track Tr1 --audio finished.wav --asr-transcript final-response.json --out transcript_dir --json
otohane excerpt . --track Tr1 --from final --audio finished.wav --asr-transcript final-response.json --lines 1-3 --out clips --json
```

- **Transcribe finished audio with cloud ASR.** `otohane transcript . --track Tr1 --audio finished.wav --out transcript_dir --json`
- **Align subtitles locally with CTC.** `otohane align --audio finished.wav --script script.txt --out align_dir --vtt --json`
