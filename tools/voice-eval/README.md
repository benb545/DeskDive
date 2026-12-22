# voice-eval

An offline harness for tuning DeskDive's speech pipeline without a microphone
or speakers. It synthesizes Hebrew, English and mixed commands with macOS
`say -o` (written to files, never played), mixes them into scenes at a quiet
MacBook microphone's measured levels, runs them through the daemon's real
capture → detector → recognizer path against a local whisper server, and
scores what the dialogue would have acted on.

## Setup

```sh
export PATH="$HOME/.cargo/bin:$PATH" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
cargo build --example voice-eval
alias ve=./target/debug/examples/voice-eval

# A whisper server for evaluation, on its own port (not the daemon's 8178).
whisper-server -m ~/models/whisper/ggml-large-v3-turbo.bin --host 127.0.0.1 --port 8181 \
  --inference-path /v1/audio/transcriptions -l he --suppress-nst \
  --vad -vm ~/models/vad/ggml-silero-v6.2.0.bin -vp 200
```

Silero for whisper's `--vad`: `curl -L -o ~/models/vad/ggml-silero-v6.2.0.bin --create-dirs https://huggingface.co/ggml-org/whisper-vad/resolve/main/ggml-silero-v6.2.0.bin` (885 KB).

## Commands

Everything goes to `target/voice-eval/` (`--out` changes it).

| Command | What it does |
|---|---|
| `ve corpus` | Synthesizes `corpus.toml` (cached in `tts/`) and builds 54 scenes, 609 s in all: 25 commands plus a scene of noises and one of triple claps, each at `quiet` (speech 350-650 RMS while talking over a 160-200 floor, the levels measured at input volume 27) and `loud` (3x, about input volume 85). Commands have mid-sentence pauses of 0.4-1.2 s. The noises are coughs, a throat clear, desk taps, claps, typing, a breath and seven macOS alert sounds. |
| `ve gate --mode neural --silence 1000 --early 300 --server http://127.0.0.1:8181/v1 --prompt "…" --label NAME` | Plays every scene through `speech::open_controlled` with the user's wake words, at `--speed` (1 = real time; 3 is fine for detection, but interim transcripts then arrive too late to steer the pause). `--language` and `--prompt` are added to each upload by a recording proxy. `--interim N` sets `[control.early_start] interim_ms` and adds an early-start line to the summary (when interims, the first addressed one and two agreeing ones arrived, prefix stability, recognizer load, and how long the final waited). Writes `reports/NAME.md` (per scene) and `.json`. |
| `ve rescore NAME` | Scores a saved `gate` run again after changing the scoring or the wake matcher. |
| `ve asr --server … --name NAME --language he --prompt "…" [--condition loud]` | Transcribes each command cut exactly (±300 ms) and each noise alone, which isolates the recognizer from the detector. Prints per-language tables and the median request time. |
| `ve interim --server … --prompt "…"` | Interim transcripts: request time for 2, 4 and 8 s of speech (5 runs each), and how many words of one interim transcript survive in the next, for every pause of 300 ms or more. |
| `ve frames` | Per-frame Earshot scores at gain x1, x4 and x0.33, written to `frames.json` with speech/sound/silence labels. |
| `python -I tools/voice-eval/silero_frames.py target/voice-eval ~/models/vad/silero_vad.onnx` | The same frame scores for Silero (ONNX, needs `onnxruntime` and `numpy`), plus AUROC and recall for both detectors. |

`VOICE_EVAL_LOG=1` echoes the pipeline's speech log lines while a `gate` run plays.

## What the scores mean

- **missed**: less than half of the command's speech was inside any utterance.
- **first word clipped**: the utterance started more than 10 ms after the speech did.
- **cut mid-sentence**: the command was split at a pause shorter than 1.5 s, or its end was lost.
- **wake hit before/now**: the dialogue would act on the command, with the old wake matcher and with `src/control/wake.rs`.
- **executed ok**: the command the dialogue would run has a word error rate of 20% or less.
- **WER** in `gate` is measured on the command the dialogue would run, so a missed wake word counts every word as wrong. In `asr` it is measured on the transcript after the wake word, so it measures recognition alone.
- **names**: product names (Chrome, Gmail, ke-la.com, …) found intact, with Hebrew spellings accepted (`[aliases]`).
- **median end**: from the end of speech to the end of the utterance.
- **non-speech triggers**: noises that opened an utterance. **phantom transcripts**: text that reached the dialogue from them.

## Results (2026-12-22, M4 Pro, whisper.cpp 1.9.5, large-v3-turbo)

### Detector, through the whole pipeline

42 commands (21 quiet, 21 loud) and 34 noises. The energy modes use the user's
`min_silence_ms = 1600`; neural uses 1000 with `early_asr_ms = 300`. Speed 3.

| Mode, recognizer | missed | clipped | cut | wake ok | executed ok | names | noise triggers | phantoms | median end |
|---|---|---|---|---|---|---|---|---|---|
| standard, turbo auto + "Glossary" prompt | 28 (11 + 17 loud) | 2 | 0 | 6 | 3 | 3/32 | 7 | 7 | 1.5 s |
| high, same | 21 (all loud) | 1 | 0 | 11 | 5 | 4/32 | 10 | 10 | 1.5 s |
| high, turbo he + names + nst + vad | 21 (all loud) | 1 | 0 | 13 | 7 | 7/32 | 10 | 1 | 1.5 s |
| neural, turbo auto + "Glossary" | 0 | 0 | 0 | 24 | 13 | 5/32 | 11 | 9 | 1.4 s |
| neural, turbo he + names + nst + vad | 0 | 0 | 0 | 26 | 16 | 11/32 | 4 | 0 | 1.4 s |
| **the same, final settings, real time** | **0** | **0** | **0** | **27** | **17** | **11/32** | **4** | **0** | **1.4 s** |
| neural with SUSTAIN 0.5 (rejected) | 0 | 1 | 4 | 28 | 16 | 12/32 | 2 | 0 | 1.2 s |

In the final run one sentence that was not a command, "לוד זאת עיר במרכז הארץ"
(Lod is a city), was taken as addressed at loud gain: the price of accepting
"לוד" as a clipped "קלוד". The four noise triggers were coughs and alert
sounds that whisper's own voice check then emptied.

`high` misses every loud command because its gate opens on a 550 RMS floor at
start-up and, with the floor frozen during speech, never sees quiet again: the
utterance only rolls over at 30 s and is never committed.

Frame level (`frames` + `silero_frames.py`): Earshot AUROC 0.978 quiet and
0.983 loud, unchanged from x0.33 to x4 gain, so no gain control is needed.
Silero v6 scores the same AUROC (0.978 and 0.982) with fewer sounds called
speech but lower recall at 0.5 (88% against 94%). Earshot needs no runtime
library and no model file.

### Recognizer alone (`asr`, quiet, 21 commands + 17 noises)

Prompts: G = "Glossary: Claude, Chrome, Gmail, Slack." (the old default);
N = "קלוד, Claude. Chrome, Gmail, Slack, GitHub, Google, KELA, ke-la.com, VS Code.";
S = a Hebrew sentence with the names ("היי קלוד, תיכנס ל-Gmail …").

| Model, language, prompt, flags | WER en / he / mixed / all | wake | names | noises transcribed | median request |
|---|---|---|---|---|---|
| turbo auto G (old setup) | 24 / 24 / 70 / 44% | 11 | 6/16 | 17/17 | 1.14 s |
| turbo he G | 22 / 24 / 66 / 42% | 11 | 5/16 | 17/17 | 0.59 s |
| turbo en G | 24 / 79 / 102 / 73% | 13 | 5/16 | 17/17 | 0.64 s |
| turbo auto N | 19 / 15 / 48 / 31% | 13 | 7/16 | 17/17 | 2.15 s |
| turbo he N | 19 / 15 / 50 / 32% | 13 | 6/16 | 17/17 | 1.47 s |
| turbo he S | 95 / 21 / 39 / 51% | 19 | 3/16 | 17/17 | 1.13 s |
| **turbo he N + --suppress-nst + --vad** | **14 / 12 / 46 / 28%** | **15** | **8/16** | **1/17** | **0.59 s** |
| turbo auto N + --suppress-nst + --vad | 14 / 12 / 46 / 28% | 15 | 8/16 | 1/17 | 1.17 s |
| turbo he G + --suppress-nst + --vad | 22 / 18 / 55 / 36% | 12 | 5/16 | 1/17 | 0.61 s |
| ivrit.ai large-v3-turbo q8_0, he N | 84 / 18 / 36 / 45% | 7 (11 now) | 4/16 | 0/17 | 1.15 s |

Request times on runs made side by side are inflated (turbo auto N, he N).
Forcing English translates Hebrew speech into English. A Hebrew sentence as
the prompt makes forced-Hebrew whisper translate English speech into Hebrew. ivrit.ai is the best on Hebrew alone but writes English in
Hebrew letters. Apple's DictationTranscriber lists he-IL but its asset is not
installed here; SpeechTranscriber has no Hebrew, so it was not compared.

### Interim transcripts (`interim`, turbo he N + nst + vad)

| Speech so far | 2 s | 4 s | 8 s |
|---|---|---|---|
| Request time (median of 5, two sessions) | 0.57-0.67 s | 0.62-0.69 s | 0.71-0.77 s |

Through the pipeline in real time (`gate --speed 1`, 27 quiet scenes), a
cumulative interim transcript reached the dialogue before the final one in 8
scenes with `early_asr_ms = 300` and in 12 with `100`, with no change in
missed, clipped or cut commands or the 1.4 s median end. The pause rule that
waits longer for an unfinished phrase never fired here: whisper ends nearly
every phrase of this corpus with a full stop.

Between consecutive interim transcripts of the same command (15 pairs, 56
earlier words), 38% of the earlier words came back as an unchanged prefix,
64% came back in order, and 3 pairs kept the whole earlier transcript. Most
changes are the first word (the wake word heard as "Callode", "そう") and
Hebrew spellings ("תפתוב" → "תכתוב").

### Early start (`gate --speed 1 --interim N`, neural, silence 1000, early 300)

The same 42 commands in real time with `[control.early_start] interim_ms` at
0, 500 and 700, after `8e313b6` stopped taking interims once the voice has
faded. One run each, on a loaded machine (load average 11 to 15), so the
timings are noisy; the counts are not. Times are from the end of speech,
medians.

| | 0 | 500 | 700 |
|---|---|---|---|
| first interim | +1215 ms (42) | -2237 ms (42) | -2366 ms (41) |
| first addressed interim (`prepare`) | +1271 ms (28) | -2138 ms (32) | -2047 ms (33) |
| two command words agreed twice (`speculate` starts) | +1215 ms (5) | +179 ms (24) | +597 ms (23) |
| final transcript | +1381 ms | +1378 ms | +1397 ms |
| final minus speculation start | +66 ms | +1217 ms | +995 ms |
| command words kept by the next interim | 52% | 57% | 58% |
| agreed words the final kept | 100% | 89% | 88% |
| requests per command | 1.4 | 6.2 | 4.9 |
| recognizer busy while speaking | 7% | 72% | 60% |
| commands whose final waited behind an interim | 0 | 12, worst 233 ms | 4, worst 1607 ms |

Missed, clipped, cut, wake hits, executed ok and WER were identical in all
three. Before `8e313b6`, interims taken in the detector's tail after the last
word made the final wait in 36 of 42 commands at 700 (median 456 ms, worst
1.9 s) and in all 42 at 500, and the median final moved from +1376 ms to
+2196 ms and +1648 ms.

## Limits

The voices are `say` voices: Carmit reads "Claude" as "Colode" or "תלוד", which
the recognizer then misses about a third of the time, and a real voice will
differ. The noises are synthetic. The triple-clap scenes never triggered the
clap detector, so its behavior with real claps is untested here.
