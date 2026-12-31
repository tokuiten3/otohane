# Agent-assisted audio production implementation plan

Keep generation in the driving agent. The CLI performs offline measurement, extraction and SE preparation. No model runtime, provider credentials, Codex invocation or automatic uploads. Existing work, library, receipt and approval contracts remain compatible.

## First vertical slice

1. Link three English references from the user skill. Cover direct Sound use by Codex, delegation through an existing authorized Codex route by other agents, and a portable brief when unavailable. Keep provider state private. Describe reference-guided foley, separate dry takes, spatial mixing and Japanese guide speech. Treat repeat-and-trim and sampling adjustments as experiments, with listening required.
2. Add standalone Japanese CLI help and versioned JSON for audio inspect WAV and audio compare --reference WAV --candidate WAV. Reuse local WAV decoding and Rust FFT. Sum per-channel power before computing ratios relative to 300–1000 Hz, with bands below 300, 1000–3000, 3000–6000, 6000–12000 and 12000–20000 Hz. Report duration, rate, channels, peak, RMS, crest, stereo correlation and balance. Return null for unavailable measurements, including silent references and incomplete bands. Compare signed candidate-minus-reference values without a pass score.
3. Add audio trim WAV --start SEC --end SEC --out WAV with optional fades, explicit frame rounding, preservation of rate and channels, no overwrite and no mutation of the original. Check one synthetic stereo take through inspect, trim and compare. Verify invalid ranges, silence, mono, phase cancellation, low sample rates and output collisions.

## Work integration

4. Exercise one synthetic trimmed WAV through direct assignment, audition, recorded decision and strict check. Check that changed content invalidates the audition.
5. Use Script::se_cues excluding stops for se brief. Retain every track and line, null unknown timing and pan, no dialogue. Prefer validated direct bindings, then distinguish unadopted library candidates, unheard candidates and unresolved labels. Surface machine path errors.
6. Publish se import atomically into a fresh directory with a WAV, hash in JSON and standalone Level 1 path draft. Never edit active labels or shared libraries. Verify draft reload, collisions and unchanged existing check results. Adoption is separate and invalidates prior builds. Require actual audition with cache, owner verdict and strict check in the workflow. Unheard alone cannot enforce this.
7. Expose loop_seam::inspect_samples with its existing findings and proposal. Insufficient duration returns an input error. Defer pulse, decay and batch features until needed.

## Measurement and delivery contract

Use 2048-point periodic Hann windows, 50% overlap with half-window padding at boundaries, ignore DC bin, assign bins to half-open bands. Compare native rates only across available bands, report geometry and channel differences. Include integrated LUFS and 8x true peak. Trim half-open ranges via seconds_to_frame, reject overlapping or single-frame linear fades and out-of-range samples. Publish a fresh PCM24 file via publish_file.

Require authorization for transferring source material, keep guide takes separate from recordings, cover conversion and unavailable routes. Update usage, help tests, bilingual guides, privacy and changelog. Keep this plan outside release docs. Run targeted synthetic tests, formatting, Clippy, SoundCraft suite, dependency, Windows and hygiene checks.
