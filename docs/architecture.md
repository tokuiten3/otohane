English | [日本語](ja/architecture.md)

# Audio editing architecture

This defensive publication describes the Rust implementation of `otohane`. Section 7 ends the description of the current implementation, and the variations that follow are alternatives.

This document discloses, in enough detail to be reproduced, how `otohane` prevents speech-recognition gaps and alignment failures from being mistaken for silence and deleted. All numbers are implementation defaults, not limits of the method.

## Terms

| Term | Meaning |
| --- | --- |
| Source recording | Unedited audio identified by SHA-256, sample rate, and total frame count `N`. |
| Edit ledger | A gapless, non-overlapping partition of `[0, N)` in `otohane.edit.v3` or in one speaker lane of `otohane.edit.v4`. |
| Input ledger | The current ledger before applying judgments. |
| `use`, `drop`, `unreviewed` | Segment states. |
| Boundary ID | An identifier that binds source, origin, and frame position. |
| Judgment request | A source excerpt, instructions, and identifying metadata. |
| Request token | An identifier derived from the request contents. |
| Valid judgment | A matching result whose classification permits the proposed drop. |
| Mandatory review segment | A segment that blocks finalization until a valid judgment exists. |
| Verification manifest | The required checks for one edit version. |

All time ranges use integer frames that include the start and exclude the end (half-open frame ranges).

## Overview

```mermaid
flowchart TD
    A[source recording] --> B[full-coverage windows + verbatim ASR]
    A --> C[acoustic activity]
    A --> D[phoneme CTC emissions]
    B --> E[independent alignment + validation]
    D --> E
    M[recording markers] --> F[onset recovery]
    E --> F
    D --> F
    E --> G[gapless edit ledger]
    F --> G
    C --> G
    G -->|select from unreviewed| H[pack drop and pack mix]
    H --> I[external listener or human]
    I --> J{attest}
    J -->|mismatch or unverified| G
    J -->|log_verified or owner_confirmed| K{finalization gate}
    K -->|missing or protected| L[incomplete]
    K -->|satisfied| N[render]
    N --> O[gain-aware verification]
    N --> P[reconcile]
```

A transcript can miss breaths, laughter, movement, and quiet speech. The edit ledger separates recognition gaps, failed alignment, and measured silence. Dropping audible material requires a judgment based on the sound itself.

### Design principles

- **Separation of intelligence and deterministic execution.** `otohane` never spawns external AI CLIs or embeds an agent orchestration loop. Frontier AI agents or human editors perform listening and editorial judgment outside the tool; `otohane` handles deterministic audio packing, delivery/waveform attestation, gapless ledger verification, mechanical QC, and headless rendering.
- **Model-agnostic resilience via CTC and listening proofs.** Rather than relying on a domain-specific ASR model, `otohane` pairs full-coverage verbatim windows (from any cloud API, local server, or external agent) with independent local Japanese phoneme CTC alignment, acoustic activity detection, and verified listening receipts. Improvements in external models translate directly into better coverage without loosening safety invariants.
- **Separation of engine and project policy.** Vocabulary, editing defaults, SE libraries, and per-work overrides (`otohane.profile.toml`) stay outside the binary and feed into configuration hashes, keeping the core engine domain-neutral while preventing stale artifact reuse.

### Runtime and configuration

The Rust CLI calls transcription APIs, short-lived CPU ONNX Runtime workers, FFmpeg, and SoundCraft during rendering. Audio commands need no Python, PyTorch, Node.js, resident inference service, or external AI agent. Rust handles WAV and FLAC directly without `libsndfile`. Text, acoustic observations, and verification state stay separate so external recognition cannot substitute for local alignment.

`otohane install` creates `machine.json` and two default files under `config/` inside `OTOHANE_HOME` (default `~/.otohane` on Unix and `%LOCALAPPDATA%\otohane` on Windows). Exclusive creation preserves existing edits, and validation runs even when reusing an installed runtime generation. `otohane install --verify` parses all three files directly, checks installed files against the runtime receipt, and never substitutes development files.

| Resource | Embedded default | Machine override |
| --- | --- | --- |
| Vocabulary | `crates/foundation/resources/vocabulary.toml` | `$OTOHANE_HOME/config/vocabulary.toml` |
| Editing defaults | `crates/foundation/resources/editing-profile.v1.json` | `$OTOHANE_HOME/config/editing-profile.v1.json` |

Configuration resolution and identity follow these rules:

- A missing machine override falls back to the embedded default, while an invalid file fails rather than falling back.
- Vocabulary cache hits require matching paths and contents, and each work configuration retains the vocabulary it loaded.
- The configuration hash includes edited defaults and vocabulary. Custom vocabulary also changes analysis and build identities to prevent stale reuse.
- `otohane config init` writes per-work overrides to `otohane.profile.toml`.

## 1. Gapless ledger and finalization gate

### 1.1 Independent alignment

1. Transcribe the source recording.
2. Match each text fragment against phoneme CTC probabilities computed independently from the audio, and assign start and end frames.
3. Mark a span `verified` only if its aligned phonemes have mean probability `>= 0.20` and speech rate `0 <= morae per second <= 14`.
4. Return unverified spans to review even when the text matches the script.

### 1.2 Acoustic activity

- Measure the maximum level across channels every 20 ms with a lower bound of `-200 dBFS`.
- Take the 10th percentile of window levels as the noise floor.
- Mark windows audible when `level > -200 dBFS` and `level >= min(noise floor + 6 dB, source maximum)`, then merge consecutive audible windows.

Capping the threshold at the source maximum preserves activity in quiet recordings.

### 1.3 Coverage invariant

Reject a ledger if any of these conditions occurs:

- The first segment does not start at `0`, or the last segment does not end at `N`.
- Segments overlap or leave a gap.
- Segment IDs repeat, a boundary ID is unknown, or the boundary list belongs to a different source.

Every frame belongs to a segment even where ASR returned no text.

#### Speaker lanes and program time

Legacy `audio` uses `otohane.edit.v3`. Multi-speaker and single-speaker `voices` use `otohane.edit.v4`. For speaker `s` with `Nₛ` source frames and segments `[aᵢ, bᵢ)`, check each lane independently:

```text
a₀ = 0,  aᵢ < bᵢ,  bᵢ = aᵢ₊₁,  b_last = Nₛ
```

- Source clocks never order utterances across different speakers.
- `allocations` maps retained segments to utterance IDs, and program slots are checked whenever another speaker or a standalone gap intervenes.
- Simultaneous utterances on different lanes may share one program slot.
- Sound effects on the source side reference a speaker, segment, and boundary, while sound effects on the program side reference a block.
- On Windows only, speaker directories escape `:` as `%3A`.

### 1.4 Unreviewed retention

Let `T` contain all frames, `V` the union of verified spans bound to script lines, and `A` the union of audible spans. At minimum:

```text
Unreviewed ⊇ (T − V) ∩ A
```

Preserve even partial intersections. Also hold unverified readings, unbound ASR text, performance directions, marker neighborhoods, and quiet spans that overlap acoustic activity.

Automatically drop a `wait` only when it is quiet, inaudible under the activity test, and outside every held range. Flag all remaining spans for listening against the script.

```mermaid
flowchart TD
    S[segment] --> Q1{verified and bound?}
    Q1 -->|yes| U[use candidate]
    Q1 -->|no| Q2{overlaps audible?}
    Q2 -->|yes| R[unreviewed]
    Q2 -->|no| Q3{quiet and unclaimed?}
    Q3 -->|yes| W[auto drop: wait]
    Q3 -->|no| R
```

### 1.5 Judging held ranges

1. Select held ranges either before or after proposing drops.
2. Extract every source frame in each range for a model that can classify sounds absent from text.
3. Classify each range as `silence`, recording `noise`, `staff` speech or cues, non-performed `breath`, or `performance`. Prefer `performance` for mixed sounds, and return `unknown` when uncertain.
4. Check the source, target range, surrounding context, and exact excerpt against the result (Section 2).
5. Validate against the input ledger, then apply passing results to a copy (the evaluation ledger) so recording evidence cannot invalidate itself.

### 1.6 When a drop is permitted

| Drop reason | Required evidence | Blocking conditions |
| --- | --- | --- |
| `wait` or `noise` | Independent proof of `silence`, `noise`, `staff`, or `breath` | Missing result, self-report alone (`attested`), `unknown`, `performance`, or a `silence` claim contradicted by measurement |
| `retake` | Independent coverage and, when performance is present, a valid `replaced_by` pointing to retained performance | Missing or incomplete proof, or performance or dialogue whose replacement lacks any entry in `lines` or `performance_lines` (`unique_performance`) |
| `director_cut` | `owner_confirmed`, non-empty `note`, no `replaced_by`, and `omitted_lines` for omitted whole lines | Anything short of owner confirmation (including `log_verified` alone), a `replaced_by` link (`unique_performance`), or an empty `note` (`missing_director_cut_note`) |
| `staff` or `cue` | Independent proof of non-performance | Missing evidence or `content`, self-report alone (`attested`), `unknown`, or `performance` (`unique_performance`). Only a replaced `retake` or an owner-confirmed `director_cut` may discard performance. |

#### Evidence rules

- Count `lines` only where dialogue positions overlap the dropped segment.
- Unbound performance requires `owner_confirmed` to accept a replacement because the system cannot verify which take replaces it.
- A `heard` value such as `drop-NNN` or `short-*` only locates audio. Without a receipt, it blocks finalization as `unverified_heard`.
- Even a self-reported `performance` or `unknown` blocks a measured quiet drop.
- Mandatory review requires independent listening to a `pack drop` reel. Short map excerpts and long chapter or take clips cannot substitute even when they cover the segment.
- Never downgrade a segment already marked `performance` in the input ledger.

#### Take selection (`propose`)

- `propose` selects the last complete take of each line, links earlier retakes with `replaced_by`, and merges adjacent identical actions while preserving dialogue and CTC coordinates in `annotations`.
- Hold the line with a reason if the final reading misses even one initial or final character, breaks script order, or stands isolated at the start before unmatched speech.
- Never merge across recorded listening boundaries.

### 1.7 Finalization gate

At every finalization request, recompute mandatory review segments from the current input ledger and acoustic activity. Include a drop if it meets any of these conditions:

- It overlaps acoustic activity.
- It maps to a script line with performance.
- It borders a retained non-lexical performance such as a breath or laugh.
- It borders a sound effect position on the line.
- It overlaps a listening clip.

Issue a finalized ledger only when all conditions hold. Otherwise return `incomplete` together with the missing segments.

```text
finalizable =
    every mandatory segment has a valid judgment
    AND no blocking finding remains
    AND no unreviewed segment remains
```

Reapply judgments on each request. Reuse facts only for an identical source, endpoints, context range, and waveform (Section 2.1). Moving a boundary requires a new judgment, whereas editing another segment, a note, or a sound effect position does not.

```mermaid
stateDiagram-v2
    [*] --> Unreviewed: unreviewed
    Unreviewed --> Requested: request
    Requested --> Checking: response
    Checking --> Unreviewed: rejected
    Checking --> DropConfirmed: permitted
    Checking --> Use: performance
    DropConfirmed --> Unreviewed: range changed
    Unreviewed --> Blocked: finalize requested
    Blocked --> Requested: retry
```

### 1.8 Draft isolation

`build --draft` renders auditions under `drafts/` even when judgments are missing. It disables caching and lists skipped checks in `draft.not_enforced`. Multi-speaker builds also write `voice-draft.json` and `timeline.json`. Drafts can never be promoted to published builds. A normal build reevaluates the finalization gate before updating published output and status.

## 2. Pack, attest, and range-keyed facts

The Rust commands `pack`, `attest`, and `reconcile` run deterministically offline. They neither launch an external listener nor send audio.

### 2.1 Range-keyed facts

`drop-facts.json` keys listening facts by `(source_sha256, source_range, context_range, clip_wav_sha256)`, not by the ledger hash `ledger_sha256`. This tuple identifies the half-open source range, surrounding context range, and unamplified excerpt waveform. Unrelated edits, notes, and `se_anchors` leave facts valid, while changing `--context-sec` creates a new key. `unknown` results are stored but keep the drop blocked and remain in the next `pack drop`.

Only `owner_confirmed` can override conflicting evidence of `performance`. `--merge-cache` preserves provenance (log, pack, and receipt hashes) and appends superseded evidence to `history` without duplicates.

The index file alone cannot authorize a drop. Each `log_verified` or `owner_confirmed` fact requires copies of the pack, verdicts, and applicable logs under `<name>.receipts/<id>/`. Both `check` and `build` re-derive facts from receipts and source audio on every run. Both `pack drop --cache` and `propose --cache` treat failed revalidation as a miss. Because receipts contain audio, keep them out of public repositories.

Each build binds every verified proof type to the build ID through `drop_proofs` in `build-report.json`. `verify` trusts only that recorded proof type and never promotes unrecorded proof. Rebuild older reports lacking `drop_proofs` with receipts, or drops carrying `heard` will fail as `unverified_heard`.

### 2.2 Listening packs

- `otohane pack drop` writes context-padded WAV reels (3 seconds by default), optional `--mp4` video, `timetable.json`, `pack.json`, and a response schema. With `--cache`, it emits only misses and `unknown` entries. Explicit `--segment` selections bypass the cache. `--mp4` fixes the clip duration and records the measured movie length in `pack.json`.
- `otohane pack mix` splits published audio into overlapping sections (up to 12 minutes with 30 seconds of overlap by default) paired with matching script excerpts. `--diff-from <prev-build-report>` selects PCM changes and neighborhoods around new seams created by removals.

### 2.3 Attestation and reconciliation

#### Attestation (`otohane attest`)

`otohane attest` checks the original pack SHA-256, response coverage, and matching hashes before assigning authority. Human review uses `--verdicts` with `--owner-confirm`; automated delivery attestation currently supports two external AI agent session-log formats (Astra JSONL and Antigravity/Gemini `transcript_full.jsonl`):

- **Media and model checks.** Read sample rate, channel count, and frame count directly from each WAV, reject mismatches against `pack.json`, and use actual duration as the coverage denominator. Reject empty packs as `no_media`. Any response or verdict `model` must match the single model recorded in the log.
- **Astra logs (`--log JSONL`).** Pair tool calls, time windows, and truncated audio endpoints with complete delivered WAVs by order, count, length, and both ends. Search lag at full rate for each chunk, and require normalized cross-correlation (NCC) with pack audio of at least `0.99`, 100% coverage, and `compaction == 0`. Match the same log's final `pack_sha256`, verdicts, and model to `--verdicts` so a different session cannot validate handwritten answers. Count rate-limited calls that returned no audio, but exclude them from coverage.
- **Antigravity (Gemini) logs (`--log transcript_full.jsonl`).** Detect the format automatically and pair requests and results in order for single-window WAV reads (one window per turn). Verify duration within 1 ms and the first 128 bits of WAV SHA-256 (`media_sha256_prefix128`) without opening logged paths. Subtract previous output and compensate for previous audio at 32 tokens per second, then exclude increments below 30 tokens per second, windows shorter than 1 second, parallel reads, and missing counts. This estimates delivery without comparing waveforms. Require a single model, full coverage, and no `CHECKPOINT`, stopping at the terminal answer or a successful reply to the initial sender. Matching session UUIDs or first events do not count as independent votes.
- **Authority levels and diagnostics.** Setting `--waveform-ncc-min` below `0.99` or passing `--diagnose` returns diagnostics without writing evidence. Astra compares mono waveforms, so a match proves content was heard but not stereo imaging or channel differences. Passing `--owner-confirm` assigns `authority: owner_confirmed` (mutually exclusive with `--log`). Omitting both assigns only `authority: attested`, which does not clear publication gates.

#### Reconciliation (`otohane reconcile`)

`otohane reconcile` aligns findings against `build-report.json`, `se-placements.json`, and `timeline.json`. It reports duplicate machine checks, measured effects, timeline positions, and agreement across runs:

- Only receipt-backed listening votes toward `subjective_consensus`. Self-reports (`attested`), generic JSON, and text findings appear as non-voting `reference_inputs`.
- Count unique evidence rather than files. Shared logs, identical sessions, or answers that match after normalization count once regardless of file copies or line endings.
- Reject records from another build or pack, simultaneous `pass` and findings, and unparseable lines, reporting reasons and line numbers.
- Set `complete` to `true` only when verified listening covers every section and `incomplete_sections` (`unknown`), `unmapped_findings`, and `out_of_range_findings` are all empty. List any gaps in `uncovered_ranges`.

#### V1 migration (`otohane attest migrate-v1`)

`otohane attest migrate-v1` converts `otohane.drop-heard.v1` once. Matching logs undergo waveform verification for `log_verified`, while missing logs yield `attested`. Invalid logs affect only their dependent segments: `otohane` records the reason, keeps `attested`, and lists the logs in `rejected_logs`. Because old clips had no surrounding context, reuse migrated facts with `pack drop --context-sec 0`.

#### Trust limits

These checks catch missed audio, mismatches, and unsupported self-reports. They cannot stop forgery by someone who has local write access.

- Unsigned rollout and transcript JSONL logs verify internal consistency with pack audio and answers, not who generated the log.
- `--owner-confirm` is a local declaration. It authenticates neither identity nor listening, so agents and automation must never set it without owner instructions.
- Receipt, fact, and report SHA-256 digests detect corruption and mix-ups. They are not cryptographic signatures.

## 3. Gain-aware verification

Applying gain can expose sounds that were barely audible in the source. After rendering, reevaluate every `wait` or `noise` drop at the applied gain `G` in dB:

```text
post_gain_peak = max(source_peak_dbfs + G, -200)
floor_excess   = max_200ms_level − noise_floor

mandatory when post_gain_peak > -38 dBFS
            OR floor_excess   > 12 dB
```

- The absolute peak test catches isolated sounds exposed by gain `G`.
- Excess above the noise floor catches sustained quiet sounds. Because `G` shifts both terms equally, it normally cancels out.
- Slide the 200 ms window one frame at a time and square left and right channels separately so opposite polarities cannot cancel.

Mark every matching segment as mandatory review, and record its excerpt identity and recommended playback gain `G` in the verification manifest. Completion requires a passing judgment for every mandatory segment.

Before rendering, you can run a preliminary check with the floor-excess test alone, then reevaluate with the peak test once `G` is known.

## 4. Version-bound manifest

Extract each mandatory segment in full as unamplified 24-bit PCM. Apply `G` during playback instead of storing amplified audio.

Compute the manifest ID as the SHA-256 of these fields serialized in fixed order:

```text
schema, work, track, build_id,
mix_sha256, timeline_sha256,
sample_rate, program_frames,
required_clips[] (clip ID, range, WAV SHA-256, recommended gain, ...),
sections[]
```

```mermaid
flowchart TD
    A[load manifest] --> B{digests reproduce?}
    B -->|no| X[reject]
    B -->|yes| C{answers match build?}
    C -->|no| X
    C -->|yes| D{all pass?}
    D -->|no| I[incomplete]
    D -->|yes| K[complete]
```

Any missing answer, `fail`, or `review` leaves verification incomplete. Even with identical excerpts, changing the build or gain changes the manifest ID and invalidates prior passes.

## 5. Full-coverage windowing and CTC realignment

### 5.1 Windowing

1. Convert the source recording to 16 kHz mono by averaging stereo channels, and record the PCM SHA-256.
2. Compute RMS in dB every 20 ms and smooth over 10 windows (200 ms) to form an acoustic envelope.
3. Split at the envelope minimum at least 12 seconds and less than 24 seconds after the previous split.
4. Repeat until at most 24 seconds remain, covering the tail without gaps.

Avoiding voice activity detection keeps whispers and breaths inside the input.

### 5.2 Verbatim ASR

Transcribe each window verbatim, keeping repetitions and self-corrections. Ignore provider timestamps. OpenAI, Gemini, and OpenAI-compatible APIs share this interface.

`otohane pack asr` applies Section 5.1 to a work speaker lane or standalone `--audio WAV` and writes the audio, window list, and answer template. Optional `--mp4` rounds the video duration up to whole seconds without shifting sample boundaries, and excludes movie path, digest, and duration from `pack_sha256`. With `--asr-transcript`, `analyze`, `transcript`, and `excerpt --from final` validate the response against source, preparation, and windows before aligning locally without an ASR API.

`otohane align` skips recognition altogether. It aligns a Japanese script directly to finished audio with Beatrice v4 and embedded `jpreprocess`, writing line and sentence timings to `alignment.json` and optional WebVTT with `--vtt`.

### 5.3 Provisional placement and search

1. Split window text at sentence punctuation.
2. Allocate provisional durations in proportion to character counts.
3. Convert readings to phonemes with the embedded `jpreprocess` dictionary. A short-lived CPU worker runs Beatrice v4 FP32 ONNX at a stride of 320 samples on 16 kHz input.
4. Search around each provisional span and force-align phonemes against independently computed frame probabilities with CTC.
5. Assign unmatched sounds to a wildcard with default log probability `-0.50` so missing breaths and noise do not attach to neighboring phonemes.
6. Pad by 0.1 seconds before and 0.2 seconds after, then convert back to source frames.

```mermaid
flowchart LR
    W[window] --> T[verbatim text]
    T --> P[proportional placement]
    P --> S[local search]
    E[CTC emissions] --> S
    S --> V{score and speech rate}
    V -->|pass| OK[verified]
    V -->|fail| NG[unverified → unreviewed]
```

Apply the validation rules in Section 1.1. Exclude small kana such as those in contracted sounds when counting morae.

## 6. Onset recovery near recording markers

When recording markers separate script lines, search the source audio for onsets missed by ASR:

1. Search from 5 seconds before to 8 seconds after the marker.
2. Locate script lines that have a recognized suffix but a missing onset. Handle wholly missing lines on a separate branch.
3. Align script phonemes against stored CTC probabilities.
4. Accept recovery only when every applicable test passes:

| Test | Default |
| --- | --- |
| Mean probability | Onset `>= 0.35`, whole line `>= 0.40` |
| Fraction of supported phonemes | `>= 75%` |
| Audible fraction | `>= 50%` |
| Duration | `<= kana count / 1.9 + 1.0` seconds |
| Missing onset alone | Same probability, support, and activity tests, with length `>= 150 ms` |
| Offset from observed suffix | `<= 200 ms` |
| Overlapping candidates | Best mean probability exceeds runner-up by `>= 0.15`, otherwise accept neither |

### Boundary handling

| Origin | Inside recovered onset | Recovery failed |
| --- | --- | --- |
| ASR onset | **Remove** | Keep |
| ASR end | Keep | Keep |
| Marker | Keep | Keep |
| Quiet valley | Keep | Keep |

Remove only the displaced ASR onset so the edit does not cut mid-word. Whole-line recovery displaces no boundary. Failed recovery leaves candidates `unreviewed` and never justifies a drop.

```mermaid
flowchart TD
    M[marker] --> W[search window]
    W --> C{suffix present, onset missing?}
    C -->|yes| A[align script phonemes]
    A --> G{recovery criteria}
    G -->|pass| S[suppress displaced ASR onset only]
    G -->|fail| U[keep unreviewed]
    S --> K[keep all other boundaries]
```

## 7. Waveform and output QC

### 7.1 Bounded overlap-save NCC

For a length-`m` probe `w` and source window `x` starting at `k`, define mean-subtracted vectors `W` and `Xₖ`:

```text
NCC(k) = Σᵢ Wᵢ Xₖᵢ / sqrt(Σᵢ Wᵢ² × Σᵢ Xₖᵢ²)
Σᵢ Xₖᵢ² = Σᵢ xₖ₊ᵢ² − (Σᵢ xₖ₊ᵢ)² / m
```

- Skip normalization when variance is negligible to avoid unstable peaks.
- Choose FFT block length `B` for the probe, overlap adjacent blocks by `m−1` samples, discard invalid circular-convolution samples, and evaluate up to `B−m+1` start positions in order.
- Compute window sums and sums of squares from differences of block prefix sums so working memory depends on `B` rather than total search length.
- Select the earliest position within `10⁻¹²` relative difference of the maximum so ties across block boundaries never drift later.

### 7.2 Independent checks

- **`voice.cutcheck.source-ctc-boundary`.** Checks source coverage by merging consecutive frames whose winning phoneme has probability `0.5` or higher, excluding blank, `*`, `pau`, and `sil`. A cut inside peak `[a, b)` satisfies `a < cut < b`. Missing observations require reanalysis and never establish silence.
- **`voice.cutcheck.script-match`.** Defaults to `out_of_scope`, which is not a pass. Only builds run with `OTOHANE_FINAL_ASR=on` send the rendered voice WAV to the configured provider and save both the response and audio identities. When enabled, this check gates completion and flags mismatches for review. Subsequent acceptance checks reuse the saved response without uploading again. Recognition window edges are not word boundaries.

### 7.3 Mix readback

`mix` streams written PCM to update channel products and loudness without holding the full waveform in memory. It extracts 3-second short-term energies `E`, drops windows below `−70 LUFS`, and then drops windows below 1% of the remaining mean. Letting `Q` denote quantiles of the surviving energies:

```text
lra_lu             = 10 log₁₀(Q₀.₉₅(E) / Q₀.₁₀(E))
stereo_correlation = Σ LR / sqrt(Σ L² × Σ R²)
```

- `lra_lu` is undefined when no valid windows remain.
- `stereo_correlation` is undefined when either channel has zero energy. Unlike NCC, stereo correlation does not subtract the mean.
- Audition `meter_range` may include up to 1 second of preroll and is reported separately from full-program measurement.

## Variations

The alternatives below preserve the same input and output relationships. They are not requirements of the current implementation.

- **Alignment.** Use character or subword probabilities, hidden Markov models, or dynamic programming over audio and text embedding similarity. Seed search with ASR times while deciding final spans independently, and measure speech rate in syllables, phonemes, or characters.
- **Sampling and activity.** Align at 24 kHz or 48 kHz, and replace RMS with power, amplitude envelopes, or band energies.
- **Ledger.** Define every frame uniquely by assigning a default state such as `unreviewed` to the complement of explicit ranges.
- **Judgment.** Use an acoustic classifier, an event detector paired with a language model, majority voting across models, or a human listener, mapping low confidence to `unknown`.
- **Order.** Judge held spans before proposing drops and apply the same correspondence checks at finalization.
- **Identity.** Issue single-use random request tokens, verify boundary ID pairs alongside the ledger hash, or use alternate content identifiers, digital signatures, or message authentication codes.
- **Gain.** Multiply absolute samples by `10^(G/20)` and compare amplitudes, apply only one of the two tests, or store amplified excerpts and apply only the residual gain during playback.
- **Output.** Write a ledger, start rendering, return an exit code, display status, or notify another device while reporting missing items or requesting new judgments when blocked.
- **Deployment.** Run everything on one machine or distribute stages across clients, servers, and cloud services.

## Formal specifications

Four PlusCal/TLA+ models under `formal/` check critical state-machine and concurrency invariants with TLC (`scripts/formal-check`), paired with negative `.cfg` variants that confirm each broken behavior violates its invariant:

| Model | Verified invariants |
| --- | --- |
| [`ListeningAttestation.tla`](../formal/listening_attestation/ListeningAttestation.tla) | Publication requires independent receipt-backed proof (`log_verified` or `owner_confirmed`), full coverage with `compaction == 0` and answer binding, no unreplaced unique performance drop, no non-owner overwrite of `performance`, and `unknown` never clears a drop. |
| [`ObservationJobs.tla`](../formal/observation_jobs/ObservationJobs.tla) | At most one worker per attempt, input remains held until worker exit, no orphan workers on timeout, and only validated outputs publish. |
| [`TrackExecution.tla`](../formal/track_execution/TrackExecution.tla) | Bounded parallel track execution computes each track at most once, preserves conflict ordering, stops cleanly on commit panic, and never drops the final commit. |
| [`VerifiedAudio.tla`](../formal/verified_audio/VerifiedAudio.tla) | Content-verified audio cache and single-flight preparers never serve stale, unverified, or recaptured file stamps across concurrent updates. |

## Source map

| Operation | Implementation |
| --- | --- |
| Machine settings | [`setup_machine.rs`](../crates/perception/src/setup_machine.rs), [`resources.rs`](../crates/foundation/src/config/resources.rs) |
| Speaker ledgers | [`edit_v4.rs`](../crates/plan/src/edit_v4.rs) |
| Waveforms, boundaries, and mixing | [`ncc.rs`](../crates/dsp/src/ncc.rs), [`ctc_boundary.rs`](../crates/render/src/cutcheck/ctc_boundary.rs), [`meters.rs`](../crates/render/src/soundcraft/native/render/mix/meters.rs) |
| Ledger coverage | [`edit_v3/ledger.rs`](../crates/plan/src/edit_v3/ledger.rs), [`edit_v3.rs`](../crates/plan/src/edit_v3.rs) |
| Held ranges | [`map/planning.rs`](../crates/cli/src/commands/map/planning.rs), [`map/audio.rs`](../crates/cli/src/commands/map/audio.rs) |
| Review and finalization | [`edit_v3/checks.rs`](../crates/plan/src/edit_v3/checks.rs), [`edit_v3/non_lexical.rs`](../crates/plan/src/edit_v3/non_lexical.rs), [`edit_v3/voice.rs`](../crates/plan/src/edit_v3/voice.rs) |
| Listening and reconciliation | [`pack.rs`](../crates/cli/src/pass/listening/pack.rs), [`attest.rs`](../crates/cli/src/pass/listening/attest.rs), [`rollout.rs`](../crates/cli/src/pass/listening/rollout.rs), [`log_check.rs`](../crates/cli/src/pass/listening/log_check.rs), [`waveform.rs`](../crates/cli/src/pass/listening/waveform.rs), [`receipt.rs`](../crates/cli/src/pass/listening/receipt.rs), [`migration.rs`](../crates/cli/src/pass/listening/migration.rs), [`facts.rs`](../crates/cli/src/pass/listening/facts.rs), [`reconcile.rs`](../crates/cli/src/pass/listening/reconcile.rs) |
| Take selection and merging | [`propose.rs`](../crates/cli/src/commands/propose.rs), [`map/planning.rs`](../crates/cli/src/commands/map/planning.rs) |
| Gain and manifest | [`drop_levels.rs`](../crates/cli/src/pass/drop_levels.rs), [`verify_pack.rs`](../crates/cli/src/pass/verify_pack.rs) |
| Windows and alignment | [`observation_windows.rs`](../crates/perception/src/observation_windows.rs), [`asr_alignment.rs`](../crates/perception/src/asr_alignment.rs) |
| Onset recovery | [`marker_recovery.rs`](../crates/perception/src/observation/dialogue/marker_recovery.rs) |
| Transcription packs | [`pass/listening/pack/asr.rs`](../crates/cli/src/pass/listening/pack/asr.rs) |
| Antigravity delivery | [`pass/listening/rollout/antigravity.rs`](../crates/cli/src/pass/listening/rollout/antigravity.rs) |
| Astra logs | [`pass/listening/rollout/astra.rs`](../crates/cli/src/pass/listening/rollout/astra.rs) |
| Subtitle alignment | [`commands/align.rs`](../crates/cli/src/commands/align.rs) |
