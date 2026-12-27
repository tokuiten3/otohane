# CLI workflows

## 1. Work initialization, configuration, scripts, and SE libraries

Bootstrap a new work or runnable sample with `otohane init` (never overwrites an existing `otohane.yaml` or touches `decisions/`):

```sh
# Self-contained synthetic example with Level 1 SE
otohane init demo --example --json

# Auto-detect script/*.txt and recording/*.wav in an existing directory
otohane init my_work --work-id my_work --preset narration --json
```

Minimal `otohane.yaml` (`schema: otohane.work.v1`):

```yaml
schema: otohane.work.v1
work_id: demo
output: build
preset: default # default | narration | dialogue | asmr
script: script/Tr1.txt
tracks:
  - id: Tr1
    audio:
      edit: recording/Tr1.wav
```

- **Four-layer configuration:** `$OTOHANE_HOME/config.toml` (`otohane.machine.v1`) → `WORK/otohane.yaml` (`otohane.work.v1`) + optional single-level `extends:` (`otohane.profile.v1`) → `WORK/se_labels.yaml` (`otohane.se-labels.v1`) → `WORK/decisions/<track>.json` (`otohane.decisions.v1`).
- **Inspect schemas and provenance:**
  - `otohane config schema --kind work|profile|machine|se-library|se-labels --json`
  - `otohane config show . --json`
  - `otohane config explain . [KEY] --json`
  - `otohane config validate . --json`
- **Single-speaker vs multi-speaker:** `audio:` tracks normalize internally to `voices: { solo: ... }` and use `otohane.edit.v3`. Multi-speaker `voices:` tracks use `otohane.edit.v4`. Define 2+ speakers in `cast:` to enable multi-speaker (`u2m`) `.txt` parsing (`otohane` never guesses speaker IDs from colons).
- **Script inspection:** run `otohane script inspect script/Tr1.txt [--work . | --cast JSON] --json` to validate `.txt` (`u2`/`u2m`, `【位置・距離(・発声)(・重複可)】`, parallel/overlay/bed/unison/simultaneous, ruby, `[SE: ...]{id=xxx}` anchors vs `#stream` continuous streams) or `otohane.script.v1` JSON/YAML.
- **Sustained voice beds:** in `.txt`, use `＋(裏・以降)話者[尺=N秒]：...` (`bed_start`), `＋(裏・切替)話者：...`, and `＋(裏・停止)話者：` (`bed_stop`, fades out over up to 350 ms). In `otohane.script.v1`, emit `bed_start` and `bed_stop` timeline blocks. Set `editing.voice.overlay_gain_db` (or `tracks[].overlay_gain_db`, `<= 0` dB) to attenuate `overlay` / bed tracks beneath foreground dialogue.
- **Progressive SE (Level 0 → Level 1 → Level 2):**
  - Level 0: omit `se:` completely when the script has no SE.
  - Level 1: map labels to direct WAV files via `path:` in `se_labels.yaml` (`schema: otohane.se-labels.v1`; WAV is required for SE library and label assets including `se index`, `se check`, and Level 1 `path:`).
  - Level 2: manage reusable SHA-256 verified libraries (`schema: otohane.se-library.v1`). Note that `se index` only builds `assets.yaml`; automatic cue resolution via `se resolve` requires `sounds:` entries in `sounds.yaml` / `library.yaml`. Write `se resolve --out` to a separate draft file (for example `se_labels.resolved.yaml`), inspect `unresolved` and `warnings`, diff against any existing `se_labels.yaml`, and adopt intentionally (`--out` refuses to overwrite existing files without `--force`):
    ```sh
    otohane se index ./se_packs --out ./se_lib/library.yaml --json
    otohane se check ./se_lib/library.yaml --json
    otohane se resolve . --out se_labels.resolved.yaml --json
    otohane se audition . --out audition_out --steps -6,0,6 [--build-report FILE] [--cache FILE] [--record-verdict JSON] --json
    ```
  - Declare `object` (and optional `target` / `site`) on related continuous and one-shot cues so `check` and `build` catch `se_stream_conflict`. `gain_reference_lufs` resolves in order: `se_labels` → `sounds` → `library.loudness_reference_lufs` → none. Library sounds with `review_state: unheard` produce warnings in `otohane se check` and appear in `otohane se resolve`'s `unheard` report list until marked `heard`; build-time SE audition gating is enforced via `otohane se audition` + `otohane check --require-se-audition`.
- **N=1 independent track publication:** set `editing.voice.target_lufs` (for example `-23.0`) to publish tracks one at a time. The first published track freezes `<output>/.otohane/gain-reference.json`; subsequent tracks stop with `gain_reference_unreachable` if reaching `output_lufs` would exceed `-1.0 dBFS`.
- **Four-stage hashes and `decisions/<track>.json`:** `ledger` (`edit_hash`), `se_overrides` (`build_hash`), `script_bindings` (`analysis_hash` / `edit_hash`), and `accepted_findings` / `heard_lines` (excluded from `build_hash` so accepting review findings never invalidates a build).

## 2. Analyze, map boundaries, and propose an edit ledger

Standard per-track workspace paths resolve automatically under `<output>/tracks/<track>/{analysis,map,edit.proposed.json,drops,draft,builds,mix,qc}` when optional flags are omitted; explicit `--out` / `--analysis` / `--map` paths are also supported.

For offline transcription, prepare a pack per [agent-asr.md](agent-asr.md) and pass `--asr-transcript PATH` to `analyze`. Omit `--asr-transcript` only when an ASR provider in `$OTOHANE_HOME/config.toml` is authorized.

```sh
otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir --out edit.proposed.json --json
```

- `analyze` reports recording coverage, verbatim transcription alignment, and marker-adjacent onset recovery.
- `map` writes `map.json`, an audition WAV, `edit.draft.json`, and `splice-edge-hints.json` (candidates are never auto-applied). For `voices:` tracks, run `map` per `--speaker ID` (or target `<map_dir>/<speaker>`).
- `propose` selects each verified dialogue line's last complete take, marks earlier takes as `retake` drops with `replaced_by` pointing to the adopted `use` segment, merges adjacent identical actions, and retains dialogue and CTC coordinates in `annotations`. Skipped lines appear in `unadopted_lines` with reasons. `propose` never overwrites `--out`.
- For `voices:` tracks, pass a directory containing `<speaker>/map.json` via `--map DIR` (or `--map SPEAKER=PATH` per lane); `propose` auto-discovers all speakers and emits a single unified `otohane.edit.v4`, leaving any unadopted lines as `unreviewed`.

## 3. Listening packs, attestation, and reconciliation

`pack`, `attest`, and `reconcile` run deterministically offline on local files and session logs.

`attest` supports two independent proof paths:
- **Human / owner review:** pass `--verdicts verdicts.json --owner-confirm` (only on explicit owner instruction).
- **External AI agent session logs:** pass `--log <session-log>` for Astra JSONL (waveform NCC) or Antigravity/Gemini `transcript_full.jsonl` (media hash and delivery checks).

```sh
# Pack uncached drops into context-padded reels (3 s default) with a timetable
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack [--cache drop-facts.json] [--mp4] --json

# Pack a finished mix (or a published build via --build-report) into overlapping sections (12 min max, 30 s overlap) with script excerpts
otohane pack mix --mix-report mix_out/mix-report.json --out mix_pack [--diff-from prev/.../build-report.json] [--mp4] --json

# Attest drop or mix verdicts against execution logs or owner confirmation
otohane attest --pack drop_pack --log session.jsonl [--verdicts verdicts.json] --out drop-facts.json [--merge-cache old-facts.json] --json
otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json
otohane attest --pack mix_pack --log mix-session.jsonl --out mix-attestation.json --json

# Run read-only log diagnostics
otohane attest --pack mix_pack --log mix-session.jsonl --diagnose --json

# Reconcile mix findings (and optional post-mix ASR coverage) against mix-report.json (or --build-report for a build pack), se-placements.json, and timeline.json
otohane reconcile --mix-report mix_out/mix-report.json --pack mix_pack --findings mix-attestation.json [--post-mix-asr final-asr.json] --out reconcile.json --json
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
- Keep `<stem>.receipts/` beside the facts or attestation file (for example, `drop-facts.json` -> `drop-facts.receipts/`); `check`, `build`, and `reconcile` re-derive every `log_verified` or `owner_confirmed` fact from it. Never commit `.receipts/` to a public repository.
- `--cache` on `pack drop` and `propose` reuses only facts that re-derive cleanly from receipts. Handwritten `authority` or `heard` fields are rejected as `unverified_heard`. Map `short-*` clips only locate audio.
- Setting `--waveform-ncc-min` below `0.99` returns diagnostics only and cannot be combined with `--out`. A waveform match proves content was heard, not stereo imaging or channel balance.
- Self-reported verdicts without `--log` or `--owner-confirm` receive `authority: attested` and never clear publication gates. Even self-reported `performance` or `unknown` blocks a quiet drop.
- Heard `performance` can be dropped only as a replaced `retake` (`replaced_by` covering every tagged line; untagged performance still requires `owner_confirmed`) or an owner-confirmed `director_cut` (non-empty `note`, no `replaced_by`). Otherwise `check` blocks with `unique_performance`.
- In `reconcile`, only receipt-proven reviews vote in `subjective_consensus`; `attested`, generic JSON, and text findings appear as non-voting `reference_inputs`. Text findings for `part2+` require `--pack` or `--part-offset N=SEC`. When `--post-mix-asr FILE` is passed (`otohane.asr-response.v1` or `{mix_sha256, coverage, segments}`), `reconcile` checks full-frame coverage of `mix.wav` and lists gaps in `post_mix_asr.uncovered_ranges`. `complete` is `true` only when proven reviews cover every section with no unknown, unmapped, or out-of-range items, SE evidence was readable (`se_reconciliation_error` absent), and any `--post-mix-asr` has no uncovered ranges. An incomplete reconciliation exits with code `2`.

## 4. Check, build, and mix

Inspect `edit.proposed.json`, resolve any `unadopted_lines` or splice adjustments, and save as `edit.json`:

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir [--drop-heard drop-facts.json] --json

# Draft audition under drafts/ (disables build cache; cannot promote to published)
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json

# Publishable build (add --final-asr only when authorized to send rendered voice WAV to ASR)
otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json [--final-asr] --json

# Re-verify a published build report
otohane check . --build-report build/.../build-report.json [--edit edit.json] --json
```

- Build QC runs locally by default (`voice.cutcheck.script-match` is `out_of_scope`). Pass `build --final-asr` only when authorized to upload the rendered voice WAV to the configured ASR provider.
- **Mix with SoundCraft:** `otohane mix --build-report FILE --config mix.json --out mix_dir [--range START:END] [--max-true-peak DBTP] [--max-lufs LUFS] --json`
  - Outputs `mix.wav` (voice + SE), `voice.wav` (voice only through the same master chain), `mix.scraft`, and `mix-report.json`.
  - List plugins with `otohane mix --plugins builtin|au|clap|vst3 --json` and inspect parameters with `otohane mix --describe PLUGIN_ID --json`.
  - In `mix.json`, configure `voice`, `se`, and `master` strips (`gain_db`, `inserts`, `sends`, `output`), auxiliary `buses` (for example `["room"]`), and additional `tracks` (`source` WAV or bus `input`, plus `"se": true` to exclude a track from `voice.wav`). Each insert accepts `plugin`, `params`, optional `bypass`, base64 `state`, and external `sidechain` (`{"track_source": "voice", "tap": "post"}` or `{"bus": "room"}`).

## 5. Inspection helpers

- **Machine readiness per capability:** `otohane doctor --json`
- **Work status and cross-track SE divergence:** `otohane status . --json`
- **Inspect scripts (`u2` / `u2m`):** `otohane script inspect script/Tr1.txt [--work .] --json`
- **SE library management and audition:** `otohane se {index, check, resolve, audition}`
- **Probe audio ranges and mint quiet boundaries:** `otohane probe . --track Tr1 --from source --analysis analysis --range 0:48000 [--mint] --out probe_dir --json`
- **Excerpt clips by script lines:** `otohane excerpt . --track Tr1 --from build --lines 1-10 --out clips --json`
- **Inspect finished audio offline:** follow [agent-asr.md](agent-asr.md) to populate `final-response.json` outside the pack between commands (`--mp4` also works on lane packs):

```sh
otohane pack asr --audio finished.wav --out final-asr --mp4 --json
otohane transcript . --track Tr1 --audio finished.wav --asr-transcript final-response.json --out transcript_dir --json
otohane excerpt . --track Tr1 --from final --audio finished.wav --asr-transcript final-response.json --lines 1-3 --out clips --json
```

- **Transcribe finished audio with configured ASR:** `otohane transcript . --track Tr1 --audio finished.wav --out transcript_dir --json`
- **Align subtitles locally:** `otohane align --audio finished.wav --script script.txt --out align_dir --vtt --json`

## Missing effects and audition

Run `otohane se brief . --json` before requesting generation. For candidate comparison, staging, adoption and the strict audition gate follow [audio-generation.md](audio-generation.md).
