# Japanese guide takes

Keep provisional audio outside recording directories. Preserve the script and recorded lines. Cast each speaker separately with Sound's current voice instructions, reusing an established voice ID when available. Get permission before saving a voice. Use dry speech with language Japanese. Describe delivery in English, for example “Conversational, close mic, soft falling cadence.” Put the words in the transcript. Retain simple kanji, open ambiguous readings into kana and place punctuation at real breaths. Avoid romaji and excessive commas.

For a timed speech-only take of D seconds up to 15, try the Sound short-speech method when appropriate. Skip it for continuations, mixes, unedited requests and specified procedures. Generate 30 seconds with floor(30/D) complete copies, shifting timed rows by i times D and preserving pauses. Keep the original. For D = 7:

```sh
otohane audio trim full.wav --start 0 --end 7 --out guide.wav --json
```

Listen for exact words, pitch accent, sentence endings, pacing, breath and clipped tails. If needed compare one change at a time with the same voice and text. One experimental combination used 48 steps, transcript conditioning on steps 28–42 only, audio guidance 0.01 / 1.7 / 0.01 through steps 3 / 46 / 48 and s_churn 40. Check current sampling support first. The combination also used repetition, so no individual setting is proven to improve prosody.
