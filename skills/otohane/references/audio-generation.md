# Agent-assisted audio

The CLI never starts Codex or contacts a generator. For a generation request:

1. If you are Codex with working Sound tools, use them directly following the installed Sound skill. Check actual capabilities. A Codex installation alone is insufficient.
2. Otherwise, if an authorized route to Codex exists, use it to request one take with Sound. Give only permitted information, including source, performance, timing, perspective and output format. Do not recursively delegate the request.
3. Without a working route, provide a portable text brief and expected WAV specifications. Do not silently change providers. Respect blocks and recover uncertain jobs through the original provider.

For [effects and ambience](sound-effects.md), use Sound's generate_audio. For [Japanese guide speech](japanese-speech.md), use extend_audio with a voice ID. For a continuation use matching signed state instead. Keep the original WAV and matching .dat together privately. Never pair an edited WAV with state as if it described the edit. For another format, preserve the original and convert locally with `ffmpeg -n -i input.flac -c:a pcm_f32le take.wav`. Listen before adoption.

## Staging one effect

Run from the work root. Use a fresh direct child directory for each draft.

```sh
otohane se brief . --json
otohane se import take.wav --label door --out door-take --json
```

A brief lists each non-stop cue. Bound labels already have a mapping. Library candidates still require adoption. Check the source and suitability of unheard candidates. Only unresolved cues normally need new material. A missing configured labels file is an error. No dialogue is included. Edited times are unknown before rendering.

The draft is relative to its own directory. To adopt, merge just the reviewed label into the configured labels file, changing its path to be relative to the work root (here `door-take/take.wav`). Preserve unrelated bindings. Never replace the whole file or reindex the shared library. Adoption changes build inputs. Rebuild and recheck affected work.

```sh
otohane se audition . --out preview --cache audition.json --json
otohane se audition . --out preview --cache audition.json --record-verdict owner.json --json
otohane check . --audition-cache audition.json --require-se-audition --json
```

Between the first two commands, listen to the variants and obtain the owner's actual decision for each current cache key. Only record supplied decisions using otohane.se-audition-verdicts.v1. The second command updates the same audition session. Never invent a verdict. A build alone or an unheard warning cannot establish approval. Repeat after changes and listen in context.
