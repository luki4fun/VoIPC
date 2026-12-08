#!/usr/bin/env python3
"""The browser live lane's talker input: a conversation track built from clean speech clips.

Turns of one to three phrases, alternating a male (p232) and a female (p257) speaker, with
short pauses inside a turn and longer ones between turns, 1 s of silence before and after.
Each phrase is trimmed to its speech (-50 dBFS gate, 40 ms margin) and set to the same active
level (-26 dBFS RMS over its 20 ms frames above the gate), so the pauses are the track's own.
Deterministic for a seed: every run of the lane plays the same file.

Writes <out>/ref.wav (48 kHz mono PCM_16: Chromium's fake capture device reads it) and
<out>/track.json (the clips, their places and gains, the speech segments, the file's sha256).

Dev-only: the clips are VCTK/DEMAND test-set files under target/voice-bench/assets (never
committed); CI uses generated signals only.

  live-browser-track.py --clips <clean_testset_wav dir> --out <dir> [--seconds 45] [--seed 1]
"""

import argparse
import hashlib
import json
import os
import random

import numpy as np
import soundfile as sf

SR = 48000
FRAME = 960  # 20 ms
GATE_DB = -50.0
MARGIN = int(0.04 * SR)
TARGET_DB = -26.0
PEAK_MAX = 10 ** (-1.0 / 20)  # -1 dBFS


def frames_db(x):
    n = len(x) // FRAME
    f = x[: n * FRAME].reshape(n, FRAME)
    return 10 * np.log10(np.mean(f * f, axis=1) + 1e-12)


def trim(x):
    db = frames_db(x)
    on = np.nonzero(db > GATE_DB)[0]
    if len(on) == 0:
        return None
    a = max(0, on[0] * FRAME - MARGIN)
    b = min(len(x), (on[-1] + 1) * FRAME + MARGIN)
    return x[a:b]


def level(x, gain_db):
    db = frames_db(x)
    active = db > GATE_DB
    if not active.any():
        return x, 0.0
    rms_db = 10 * np.log10(np.mean(10 ** (db[active] / 10)))
    g_db = gain_db - rms_db
    g = 10 ** (g_db / 20)
    peak = np.max(np.abs(x)) * g
    if peak > PEAK_MAX:
        g *= PEAK_MAX / peak
        g_db = 20 * np.log10(g)
    return x * g, g_db


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--clips", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--seconds", type=float, default=45.0)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()

    rng = random.Random(a.seed)
    names = sorted(f for f in os.listdir(a.clips) if f.endswith(".wav"))
    by_speaker = {s: [n for n in names if n.startswith(s + "_")] for s in ("p232", "p257")}
    for s in by_speaker:
        rng.shuffle(by_speaker[s])

    out = [np.zeros(SR, dtype=np.float64)]  # 1 s lead
    t = SR
    clips, segments = [], []
    speaker = "p232"
    speech_end = a.seconds - 1.0
    while t / SR < speech_end:
        for _ in range(rng.choice([1, 2, 2, 3])):
            while True:
                name = by_speaker[speaker].pop()
                x, sr = sf.read(os.path.join(a.clips, name), dtype="float64")
                assert sr == SR and x.ndim == 1, name
                x = trim(x)
                if x is not None and 1.0 <= len(x) / SR <= 4.5:
                    break
            x, g_db = level(x, TARGET_DB)
            if (t + len(x)) / SR > speech_end and clips:
                break
            out.append(x)
            clips.append({"file": name, "speaker": speaker, "start_s": round(t / SR, 4),
                          "dur_s": round(len(x) / SR, 4), "gain_db": round(g_db, 2)})
            segments.append([round(t / SR, 4), round((t + len(x)) / SR, 4)])
            t += len(x)
            pause = int(rng.uniform(0.25, 0.6) * SR)
            out.append(np.zeros(pause))
            t += pause
        else:
            # between turns: a longer pause, the other speaker
            extra = int(rng.uniform(0.5, 1.0) * SR)
            out.append(np.zeros(extra))
            t += extra
            speaker = "p257" if speaker == "p232" else "p232"
            continue
        break
    out.append(np.zeros(SR))  # 1 s tail
    y = np.concatenate(out)

    os.makedirs(a.out, exist_ok=True)
    wav = os.path.join(a.out, "ref.wav")
    sf.write(wav, y, SR, subtype="PCM_16")
    sha = hashlib.sha256(open(wav, "rb").read()).hexdigest()
    meta = {
        "what": "browser live lane talker input: conversation track from VCTK clean test-set clips",
        "sample_rate": SR, "seconds": round(len(y) / SR, 4), "seed": a.seed,
        "lead_s": 1.0, "tail_s": 1.0, "level_dbfs_active": TARGET_DB, "gate_dbfs": GATE_DB,
        "speech_s": round(sum(c["dur_s"] for c in clips), 3),
        "clips": clips, "segments": segments, "sha256": sha,
    }
    json.dump(meta, open(os.path.join(a.out, "track.json"), "w"), indent=1)
    print(f"track: {len(clips)} phrases, {meta['speech_s']} s speech in {meta['seconds']} s -> {wav}")


if __name__ == "__main__":
    main()
