# CLI workflows

## 1. Work input and profile contracts

Place `otohane.yaml`, the UTF-8 script, and recordings in a work directory:

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

- Single-source `audio:` tracks use `otohane.edit.v3`. Multi-speaker (or single-speaker) `voices:` tracks use `otohane.edit.v4`.
- Initialize per-work overrides with `otohane config init --preset default|narration|podcast|vocal`, inspect all editable keys with `otohane config schema --json`, and validate with `otohane config validate . --json` and `otohane check . --json`.
- In `se_labels.yaml`, declare `target`, `site`, and `object` on related continuous and one-shot labels so `check` and `build` raise `se_stream_conflict` when a one-shot cue overlaps an unstopped continuous cue on the same physical source. Use per-label `gain_db` or `vocabulary_gain_db` and `repeat_gap_s` for staged intensity progression.

### Sustained voice beds (`voice.script.v1`)

In a `voice.script.v1` timeline, use `bed_start` and `bed_stop` to keep one speaker audible across other speakers' lines:

```yaml
timeline:
  - {id: b0001, kind: bed_start, speaker: b, text: "Humming", duration_hint_sec: 8}
  - {id: b0002, kind: utterance, speaker: a, text: "Can you hear it?"}
  - {id: b0003, kind: utterance, speaker: a, text: "It's that song."}
  - {id: b0004, kind: bed_stop, speaker: b}
```

- Allocate the bed recording to `b0001`. The bed starts at the current cursor without advancing it and stops at the earlier of the recording end or the matching `bed_stop` (fading out over up to 350 ms).
- `duration_hint_sec` is an optional positive integer hint for recording length. Keep that speaker's other lines outside the bed.
- Set optional `overlay_gain_db` at the work or per-track level in `otohane.yaml` (`<= 0` dB, for example `-8`) to attenuate `overlay` clips, including beds, beneath foreground dialogue. Ear checks include the overlap in each affected block.

## 2. Analyze, map boundaries, and propose an edit ledger

For offline transcription, prepare a pack per [agent-asr.md](agent-asr.md) and pass `--asr-transcript PATH` to `analyze`. Omit `--asr-transcript` only when cloud or local-server ASR is authorized.

```sh
otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json
```

- `analyze --intake` measures recording coverage without writing analysis state.
- `map` writes `map.json`, an audition WAV, `edit.draft.json`, and `splice-edge-hints.json` (candidates are never auto-applied).
- `propose` selects each verified dialogue line's last complete take, marks earlier takes as `retake` drops with `replaced_by` pointing to the adopted `use` segment, merges adjacent identical actions, and retains dialogue and CTC coordinates in `annotations`. Skipped lines appear in `unadopted_lines` with reasons. `propose` never overwrites `--out`.
- For `voices:` tracks, run `map` once per `--speaker ID`. Once every line is adopted, `propose` writes a single `otohane.edit.v4` using `--map SPEAKER=PATH` per lane. Until then, use `--lane-draft --speaker ID` for a per-speaker draft (`check` and `build` do not accept lane drafts directly).

## 3. Listening packs, attestation, and reconciliation

`pack`, `attest`, and `reconcile` run deterministically offline on local files and session logs.

`attest` supports two independent proof paths:
- **Human / owner review:** pass `--verdicts verdicts.json --owner-confirm` (only on explicit owner instruction).
- **External AI agent session logs:** pass `--log <session-log>` for Astra JSONL (waveform NCC) or Antigravity/Gemini `transcript_full.jsonl` (media hash and delivery checks).

```sh
# Pack uncached drops into context-padded reels (3 s default) with a timetable
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack [--cache drop-facts.json] [--mp4] --json

# Pack a published build or finished mix into overlapping sections (12 min max, 30 s overlap) with script excerpts
otohane pack mix (--build-report build/.../build-report.json | --mix-report mix_out/mix-report.json) --out mix_pack [--diff-from prev/.../build-report.json] [--mp4] --json

# Attest verdicts against execution logs or owner confirmation
otohane attest --pack drop_pack --log session.jsonl [--verdicts verdicts.json] --out drop-facts.json [--merge-cache old-facts.json] --json
otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

# Run read-only log diagnostics
otohane attest --pack mix_pack --log session.jsonl --diagnose --json

# Reconcile mix findings against build-report.json, se-placements.json, and timeline.json
otohane reconcile --build-report build/.../build-report.json --findings mix-attestation.json --out reconcile.json --json
```

### Antigravity (Gemini) listening protocol

- Start a fresh session and call `read_file` on the pack WAV with `AudioOptions.StartTime` and `EndTime` in milliseconds.
- Read one window per turn and wait for each result before starting the next. Include the tail in a longer window.
- Parallel windows, windows shorter than 1 second, and insufficient token growth do not count toward coverage. Avoid checkpoints.
- Return the response JSON as the terminal answer or send it to the initial sender with `send_message` (identical text if both).
- Pass `transcript_full.jsonl` to `otohane attest --log transcript_full.jsonl --pack <pack_dir> --out <out.json> --json` (compact `transcript.jsonl` omits required fields).

### Attestation and reconciliation rules

- The listener's final answer must contain only the response JSON, including `pack_sha256`. Any separately passed `--verdicts` must match it, and any declared `model` must match the single model in the log.
- Listening facts are keyed by `(source_sha256, source_range, context_range, clip_wav_sha256)`. Unrelated edits or `se_anchors` changes leave facts valid; changing `--context-sec` creates a new key. `unknown` stays blocked and reappears in the next `pack drop`.
- `attest --out` and `reconcile --out` accept a new path or a file that already holds identical bytes. To extend existing facts, pass them as `--merge-cache` and write to a new `--out` file.
- Keep `<out>.receipts/` beside the facts or attestation file; `check`, `build`, and `reconcile` re-derive every `log_verified` or `owner_confirmed` fact from it. Never commit `.receipts/` to a public repository.
- `--cache` on `pack drop` and `propose` reuses only facts that re-derive cleanly from receipts. Handwritten `authority` or `heard` fields are rejected as `unverified_heard`. Map `short-*` clips only locate audio.
- Setting `--waveform-ncc-min` below `0.99` returns diagnostics only and cannot be combined with `--out`. A waveform match proves content was heard, not stereo imaging or channel balance.
- Self-reported verdicts without `--log` or `--owner-confirm` receive `authority: attested` and never clear publication gates. Even self-reported `performance` or `unknown` blocks a quiet drop.
- Heard `performance` can be dropped only as a replaced `retake` (`replaced_by` covering every tagged line; untagged performance still requires `owner_confirmed`) or an owner-confirmed `director_cut` (non-empty `note`, no `replaced_by`). Otherwise `check` blocks with `unique_performance`.
- In `reconcile`, only receipt-proven reviews vote in `subjective_consensus`; `attested`, generic JSON, and text findings appear as non-voting `reference_inputs`. Text findings for `part2+` require `--pack` or `--part-offset N=SEC`. `complete` is `true` only when proven reviews cover every section with no unknown, unmapped, or out-of-range items and the SE evidence was readable (otherwise `se_reconciliation_error` explains why). An incomplete reconciliation exits with code `2`.

## 4. Check, build, mix, and verify

Inspect `edit.proposed.json`, resolve any `unadopted_lines` or splice adjustments, and save as `edit.json`:

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir [--drop-heard drop-facts.json] --json

# Draft audition under drafts/ (disables build cache; cannot promote to published)
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json

# Publishable build
otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json

# Verify published build under applied gain
otohane verify . --track Tr1 --build-report build/.../build-report.json [--edit edit.json] [--post-mix-asr FILE] [--answers FILE] --out verify_dir --json
```

- Build QC runs locally by default (`voice.cutcheck.script-match` is `out_of_scope`). Set `OTOHANE_FINAL_ASR=on` only when authorized to upload the rendered voice WAV.
- **Mix with SoundCraft:** `otohane mix --build-report FILE --config mix.json --out mix_dir [--range START:END] [--max-true-peak DBTP] [--max-lufs LUFS] --json`
  - Outputs `mix.wav` (voice + SE), `voice.wav` (voice only through the same master chain), `mix.scraft`, and `mix-report.json`.
  - List plugins with `otohane mix --plugins builtin|au|clap|vst3 --json` and inspect parameters with `otohane mix --describe PLUGIN_ID --json`.
  - In `mix.json`, configure `voice`, `se`, and `master` strips (`gain_db`, `inserts`, `sends`, `output`), auxiliary `buses` (for example `["room"]`), and additional `tracks` (`source` WAV or bus `input`, plus `"se": true` to exclude a track from `voice.wav`). Each insert accepts `plugin`, `params`, optional `bypass`, base64 `state`, and external `sidechain` (`{"track_source": "voice", "tap": "post"}` or `{"bus": "room"}`).

## 5. Inspection helpers

- **Work status and cross-track SE divergence:** `otohane status . --json`
- **Audition SE placements and record verdicts:** `otohane audition-se . --out se_out --steps -6,0,6 [--cache FILE] [--record-verdict JSON] --json`
- **Probe audio ranges and mint quiet boundaries:** `otohane probe . --track Tr1 --from source --analysis analysis --range 0:48000 [--mint] --out probe_dir --json`
- **Excerpt clips by script lines:** `otohane excerpt . --track Tr1 --from build --lines 1-10 --out clips --json`
- **Inspect finished audio offline:** follow [agent-asr.md](agent-asr.md) to populate `final-response.json` outside the pack between commands (`--mp4` also works on lane packs):

```sh
otohane pack asr --audio finished.wav --out final-asr --mp4 --json
otohane transcript . --track Tr1 --audio finished.wav --asr-transcript final-response.json --out transcript_dir --json
otohane excerpt . --track Tr1 --from final --audio finished.wav --asr-transcript final-response.json --lines 1-3 --out clips --json
```

- **Transcribe finished audio with cloud ASR:** `otohane transcript . --track Tr1 --audio finished.wav --out transcript_dir --json`
- **Align subtitles locally:** `otohane align --audio finished.wav --script script.txt --out align_dir --vtt --json`
