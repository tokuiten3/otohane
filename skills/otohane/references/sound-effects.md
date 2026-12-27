# Effects and ambience

Describe the physical source, material, action, event count, spacing, distance, tail and environment. For example, request a close dry metal latch releasing once, a brief spring recoil and a quiet tail, without room wash, music or speech. Separate layers when their timing or gain must be adjustable. Set exact placement and movement in the mix. Generated stereo does not guarantee the requested direction.

```sh
otohane audio inspect reference.wav --json
otohane audio compare --reference reference.wav --candidate take.wav --json
otohane audio loop-check bed.wav --json
```

Listen to the reference locally. Convert observations into a text description. An arbitrary WAV cannot serve as signed Sound continuation state. If the candidate has too much high-frequency energy, describe the desired texture and soften the transient in the next brief. For a rhythmic bed specify pulse spacing and check the join over multiple repeats.

Compare reports candidate minus reference. Band levels are summed channel power relative to 300–1000 Hz, measured at native rates using 2048-point periodic Hann windows, 1024-frame hops, zero-padded edges, no DC bin and half-open bands. Null means unavailable, including partial bands, silence and short gated loudness. Check rate and channel differences before interpreting LUFS, stereo correlation or right-minus-left level. No metric proves a match. Loop findings and suggested ranges come from the build detector. Inspect clean and findings even on command success. Very short clips cannot be checked.
