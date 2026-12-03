#!/usr/bin/env python3
"""The echo canceller over time, for long echo runs (score.py gives one number
per run; a canceller that collapses after 17 minutes needs a curve).

    echo_windows.py RUN_DIR [--win 60] [--json OUT]

RUN_DIR is a voice_bench --echo run kept with its WAVs (KEEP_WAVS=1, or a run by
hand). Uses score.py's frame rules: 20 ms frames; echo-only frames are those
where the echo alone is over -55 dBFS and the near-end talker under -70 dBFS.
Per window of WIN seconds: ERLE of the canceller (mic over aec.wav energy on
the echo-only frames) and the echo-only frames' level in what was sent
(sent.wav). Prints one line per window, then the worst window after the first
minute. Needs only numpy (the bench venv).
"""
import json
import os
import sys

import numpy as np

FS = 48_000
F = FS // 50


def load(path):
    # float32 WAV as voice_bench writes it (util::write_wav): find the data chunk
    raw = open(path, "rb").read()
    i = 12
    while i + 8 <= len(raw):
        cid = raw[i:i + 4]
        size = int.from_bytes(raw[i + 4:i + 8], "little")
        if cid == b"data":
            return np.frombuffer(raw[i + 8:i + 8 + size], dtype="<f4").astype(np.float64)
        i += 8 + size + (size & 1)
    raise SystemExit(f"{path}: no data chunk")


def main():
    args = sys.argv[1:]
    win = 60.0
    out_json = None
    if "--win" in args:
        i = args.index("--win")
        win = float(args[i + 1])
        del args[i:i + 2]
    if "--json" in args:
        i = args.index("--json")
        out_json = args[i + 1]
        del args[i:i + 2]
    (run,) = args
    p = lambda n: os.path.join(run, n)
    mic, echo, aec, sent, ref = (load(p(n)) for n in ("mic.wav", "echo.wav", "aec.wav", "sent.wav", "ref.wav"))
    n = min(map(len, (mic, echo, aec, sent, ref)))
    m = n // F
    fr = lambda x: np.sum(x[: m * F].reshape(m, F) ** 2, axis=1)
    em, ee, ea, es, er = map(fr, (mic, echo, aec, sent, ref))
    lv = lambda e: 10 * np.log10(np.maximum(e / F, 1e-12))
    echo_only = (lv(ee) > -55) & (lv(er) < -70)
    per = int(win * 50)
    rows = []
    for k in range(0, m, per):
        mask = np.zeros(m, bool)
        mask[k:k + per] = True
        mask &= echo_only
        if mask.sum() < 25:
            continue
        erle = 10 * np.log10(max(em[mask].sum(), 1e-12) / max(ea[mask].sum(), 1e-12))
        sent_db = 10 * np.log10(max(es[mask].sum() / (mask.sum() * F), 1e-12))
        rows.append({"t0_s": k / 50, "frames": int(mask.sum()), "erle_db": round(min(erle, 80.0), 1),
                     "sent_echo_dbfs": round(sent_db, 1)})
        print(f"{k / 50:7.0f} s  echo-only frames {int(mask.sum()):5d}  ERLE {min(erle, 80.0):5.1f} dB"
              f"  echo sent {sent_db:6.1f} dBFS")
    late = [r for r in rows if r["t0_s"] >= 60]
    if late:
        w = min(late, key=lambda r: r["erle_db"])
        print(f"worst window after 60 s: {w['t0_s']:.0f} s, ERLE {w['erle_db']} dB")
    if out_json:
        json.dump({"run": run, "win_s": win, "windows": rows}, open(out_json, "w"), indent=1)


if __name__ == "__main__":
    main()
