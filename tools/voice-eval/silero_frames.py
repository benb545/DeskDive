"""Frame-level VAD comparison for tools/voice-eval.

Reads <out>/frames.json (written by `voice-eval frames`: labels and Earshot
scores per 16 ms frame), runs Silero VAD (ONNX) over the same scenes and
prints, per detector, the AUROC, the speech recall at a 5% false-alarm rate,
and at the detector's default threshold the recall on speech frames and the
share of non-speech sound frames (coughs, claps, taps, alerts) called voice.

    python3 tools/voice-eval/silero_frames.py target/voice-eval ~/models/vad/silero_vad.onnx

Needs numpy and onnxruntime (for example: uv run --with numpy --with onnxruntime).
"""
import json
import sys
import wave

import numpy as np
import onnxruntime as ort


def silero(path, model):
    session = ort.InferenceSession(model, providers=["CPUExecutionProvider"])
    audio = np.frombuffer(wave.open(path).readframes(10**9), dtype=np.int16).astype(np.float32) / 32768
    state = np.zeros((2, 1, 128), dtype=np.float32)
    context = np.zeros(64, dtype=np.float32)
    out = []
    for i in range(0, len(audio) - 511, 512):
        chunk = np.concatenate([context, audio[i : i + 512]])
        context = audio[i + 448 : i + 512]
        p, state = session.run(None, {"input": chunk[None, :], "state": state, "sr": np.array(16000, dtype=np.int64)})
        out += [float(p[0][0])] * 2  # one 32 ms Silero frame = two 16 ms frames
    return np.array(out)


def auroc(scores, labels):
    order = np.argsort(scores)
    ranks = np.empty(len(scores))
    ranks[order] = np.arange(1, len(scores) + 1)
    pos = labels.sum()
    neg = len(labels) - pos
    return (ranks[labels].sum() - pos * (pos + 1) / 2) / (pos * neg)


def main(out, model):
    frames = json.load(open(f"{out}/frames.json"))
    pooled = {}
    for scene, data in frames.items():
        labels = np.array(data["labels"])
        scores = dict(data["scores"])
        scores["silero v6"] = silero(f"{out}/{data['file']}", model)
        for name, s in scores.items():
            s = np.array(s)[: len(labels)]
            n = min(len(s), len(labels))
            entry = pooled.setdefault((name, scene.split("@")[1]), ([], []))
            entry[0].append(s[:n])
            entry[1].append(labels[:n])
    print("| detector | gain | AUROC speech vs rest | recall @5% FA | recall @0.5 | sounds called voice @0.5 | silence called voice @0.5 |")
    print("|---|---|---|---|---|---|---|")
    for (name, condition), (s, l) in sorted(pooled.items()):
        s = np.concatenate(s)
        l = np.concatenate(l)
        speech = l == 1
        sound = l == 2
        quiet = l == 0
        threshold = np.quantile(s[~speech], 0.95)
        print(
            f"| {name} | {condition} | {auroc(s, speech):.3f} | {(s[speech] >= threshold).mean():.1%} | "
            f"{(s[speech] >= 0.5).mean():.1%} | {(s[sound] >= 0.5).mean():.1%} | {(s[quiet] >= 0.5).mean():.1%} |"
        )


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
