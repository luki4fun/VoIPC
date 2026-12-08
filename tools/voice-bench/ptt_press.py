#!/usr/bin/env python3
"""Push-to-talk per press (ptt_press.sh): the per-press numbers and the
paired cold -> warm table.

    ptt_press.py press RUN_DIR          # writes JSON to stdout (needs the WAVs)
    ptt_press.py table OUT_PREFIX [--offsets 0,100,200]

`press`: for echo scenes, what went on the air while the far end played
alone (echo-only 20 ms frames: echo over -55 dBFS, the near talker under
-70 dBFS, and the sender's encoder input not zero): its level and the
reduction from the microphone (ERLE on the air). Plus the first phrase's
onset loss (the first press of the session).

`table`: per scene and metric, cold and warm medians over the seed sets,
the three paired differences (warm - cold) and "++"/"--" only when all
three move the same way beyond the bench's floors (README).
"""
import json
import os
import statistics
import sys

import numpy as np

FS = 48000


def load(path):
    import soundfile as sf

    x, fs = sf.read(path, dtype="float64")
    assert fs == FS, path
    return x if x.ndim == 1 else x[:, 0]


def press(run):
    p = lambda n: os.path.join(run, n)
    res = {}
    s = json.load(open(p("scores.json")))
    ol = s.get("onset_list") or []
    res["first_onset_ms"] = ol[0][1] if ol else None
    if all(os.path.exists(p(n)) for n in ("mic.wav", "echo.wav", "sent.wav", "ref.wav")):
        mic, echo, sent, ref = (load(p(n)) for n in ("mic.wav", "echo.wav", "sent.wav", "ref.wav"))
        n = min(len(mic), len(echo), len(sent), len(ref))
        F = FS // 50
        m = n // F
        e = lambda x: np.sum(x[: m * F].reshape(m, F) ** 2, axis=1)
        em, ee, es, er = e(mic), e(echo), e(sent), e(ref)
        lv = lambda x: 10 * np.log10(np.maximum(x / F, 1e-12))
        on = (lv(ee) > -55) & (lv(er) < -70) & (es > 0)
        res["echo_on_air_frames"] = int(on.sum())
        if on.sum():
            res["echo_on_air_dbfs"] = float(10 * np.log10(max(es[on].sum() / (on.sum() * F), 1e-14)))
            res["erle_on_air_db"] = float(
                min(100.0, 10 * np.log10(max(em[on].sum(), 1e-14) / max(es[on].sum(), 1e-14)))
            )
    return res


# (label, key, decimals, better: +1 higher / -1 lower, floor)
METRICS = [
    ("PESQ-WB", "pesq_wb", 3, +1, 0.0),
    ("STOI", "stoi", 4, +1, 1e-4),
    ("ESTOI", "estoi", 4, +1, 1e-3),
    ("BAK", "dnsmos.BAK", 3, +1, 0.0),
    ("OVRL", "dnsmos.OVRL", 3, +1, 0.0),
    ("onset mean ms", "onset_loss_ms_mean", 1, -1, 5.0),
    ("onset max ms", "onset_loss_ms_max", 0, -1, 5.0),
    ("first onset ms", "press.first_onset_ms", 0, -1, 5.0),
    ("dropouts", "dropouts", 0, -1, 1),
    ("dropout ms", "dropout_ms", 0, -1, 5),
    ("clicks", "clicks", 0, -1, 1),
    ("clicks loud", "clicks_loud", 0, -1, 1),
    ("echo on air dBFS", "press.echo_on_air_dbfs", 1, -1, 1.0),
    ("ERLE on air dB", "press.erle_on_air_db", 1, +1, 1.0),
    ("echo frames on air", "press.echo_on_air_frames", 0, 0, 0),
    ("lat ms", "latency_ms", 1, -1, 1.0),
]


def get(d, path):
    for k in path.split("."):
        if not isinstance(d, dict) or d.get(k) is None:
            return None
        d = d[k]
    return d


def run_scores(d):
    s = json.load(open(os.path.join(d, "scores.json")))
    pj = os.path.join(d, "press.json")
    s["press"] = json.load(open(pj)) if os.path.exists(pj) and os.path.getsize(pj) else {}
    return s


def table(prefix, offsets):
    scenes = None
    data = {}
    for off in offsets:
        out = f"{prefix}-s{off}"
        names = sorted(
            n for n in os.listdir(out) if "-" in n and not n.startswith(".") and os.path.isdir(os.path.join(out, n))
        )
        for n in names:
            scene, mode = n.rsplit("-", 1)
            if os.path.exists(os.path.join(out, n, "scores.json")):
                data[(scene, mode, off)] = run_scores(os.path.join(out, n))
        sc = sorted({n.rsplit("-", 1)[0] for n in names})
        scenes = sc if scenes is None else [s for s in scenes if s in sc]
    print(f"# ptt per press: cold -> warm, paired on seed sets {offsets}\n")
    print("| scene | metric | cold | warm | warm - cold per set | verdict |")
    print("|---|---|---|---|---|---|")
    for scene in scenes:
        for label, key, nd, better, floor in METRICS:
            c = [get(data.get((scene, "cold", o), {}), key) for o in offsets]
            w = [get(data.get((scene, "warm", o), {}), key) for o in offsets]
            if all(x is None for x in c + w):
                continue
            pairs = [None if a is None or b is None else b - a for a, b in zip(c, w)]
            med = lambda v: None if any(x is None for x in v) else statistics.median(v)
            f = lambda x: "-" if x is None else f"{x:.{nd}f}"
            verdict = ""
            if better and all(p is not None for p in pairs):
                if all(p * better > floor for p in pairs):
                    verdict = "++"
                elif all(p * better < -floor for p in pairs):
                    verdict = "--"
            print(
                f"| {scene} | {label} | {f(med(c))} | {f(med(w))} | "
                f"{' / '.join(('-' if p is None else f'{p:+.{nd}f}') for p in pairs)} | {verdict} |"
            )


def main():
    if len(sys.argv) >= 3 and sys.argv[1] == "press":
        json.dump(press(sys.argv[2]), sys.stdout)
    elif len(sys.argv) >= 3 and sys.argv[1] == "table":
        offs = [0, 100, 200]
        if "--offsets" in sys.argv:
            offs = [int(x) for x in sys.argv[sys.argv.index("--offsets") + 1].split(",")]
        table(sys.argv[2], offs)
    else:
        print(__doc__)
        sys.exit(2)


if __name__ == "__main__":
    main()
