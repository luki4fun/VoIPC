#!/usr/bin/env python3
"""B3: run-to-run spread of the voice-bench metrics across matrix runs made
with different seeds (run.sh quick NAME with SEED_OFFSET=0/100/200...).

    venv/bin/python -I tools/voice-bench/spread.py OUT_A OUT_B [OUT_C ...] [--same OUT_X OUT_Y]

Per metric: the range (max - min) of each scenario across the runs, then the
median and the worst range over all scenarios. A change smaller than the
scenario's range is not a change unless it is measured paired (same seeds,
before/after: the bench is deterministic per seed). `--same X Y` instead
lists every metric that differs between two matrices of the SAME seeds
(expected: none, except where a scorer fix changed a metric).
`--per-scenario` prints min..max per scenario for the key metrics instead.
"""
import json
import os
import sys

import numpy as np


def get(d, path):
    for k in path.split("."):
        if not isinstance(d, dict) or k not in d or d[k] is None:
            return None
        d = d[k]
    return d


METRICS = [
    ("PESQ-WB", "pesq_wb", 3),
    ("STOI", "stoi", 4),
    ("ESTOI", "estoi", 4),
    ("DNSMOS OVRL", "dnsmos.OVRL", 3),
    ("DNSMOS SIG", "dnsmos.SIG", 3),
    ("DNSMOS BAK", "dnsmos.BAK", 3),
    ("DNSMOS P808", "dnsmos.P808", 3),
    ("latency ms", "latency_ms", 1),
    ("latency max ms (per phrase)", "latency_phrase_ms.max", 1),
    ("onset loss ms (mean)", "onset_loss_ms_mean", 1),
    ("dropouts", "dropouts", 0),
    ("dropout ms", "dropout_ms", 0),
    ("clicks", "clicks", 0),
    ("clicks loud", "clicks_loud", 0),
    ("FEC frames", "counters.fec", 0),
    ("PLC frames", "counters.plc", 0),
    ("stall-PLC frames", "counters.stall_plc", 0),
    ("overflow evictions", "counters.overflow_evictions", 0),
    ("underruns (partial)", "counters.underrun_partial", 0),
    ("jitter target avg", "counters.jitter_target_avg", 2),
    ("ERLE dB", "echo.erle_aec_db", 1),
    ("ERLE dB after 5 s", "echo.erle_aec_db_after5s", 1),
    ("double-talk dB", "echo.doubletalk_near_change_db", 1),
]


def load(out):
    res = {}
    for name in sorted(os.listdir(out)):
        p = os.path.join(out, name, "scores.json")
        if os.path.exists(p):
            res[name] = json.load(open(p))
    return res


def main():
    args = sys.argv[1:]
    if args and args[0] == "--same":
        a, b = load(args[1]), load(args[2])
        diffs = 0
        for run in sorted(set(a) & set(b)):
            for label, path, nd in METRICS:
                x, y = get(a[run], path), get(b[run], path)
                if x != y and not (isinstance(x, float) and isinstance(y, float) and abs(x - y) < 1e-9):
                    print(f"{run}: {label} {x} -> {y}")
                    diffs += 1
        print(f"{diffs} differences over {len(set(a) & set(b))} runs")
        return
    per = "--per-scenario" in args
    args = [a for a in args if a != "--per-scenario"]
    mats = [load(o) for o in args]
    if per:
        keys = [("PESQ-WB", "pesq_wb", 2), ("STOI", "stoi", 3), ("OVRL", "dnsmos.OVRL", 2), ("BAK", "dnsmos.BAK", 2),
                ("onset ms", "onset_loss_ms_mean", 0), ("dropouts", "dropouts", 0), ("clicks", "clicks", 0),
                ("lat ms", "latency_ms", 0), ("FEC", "counters.fec", 0), ("PLC", "counters.plc", 0),
                ("stall", "counters.stall_plc", 0), ("evict", "counters.overflow_evictions", 0)]
        runs = sorted(set.intersection(*[set(m) for m in mats]))
        print("| scenario | " + " | ".join(k for k, _, _ in keys) + " |")
        print("|---|" + "---|" * len(keys))
        for r in runs:
            cells = []
            for _, path, nd in keys:
                v = [get(m[r], path) for m in mats]
                cells.append("-" if any(x is None for x in v) else f"{min(v):.{nd}f}..{max(v):.{nd}f}")
            print(f"| {r} | " + " | ".join(cells) + " |")
        return
    runs = sorted(set.intersection(*[set(m) for m in mats]))
    print(f"{len(runs)} scenarios x {len(mats)} seed sets\n")
    print("| metric | median range | worst range (scenario) | clean-net VAD p232 (min..max) |")
    print("|---|---:|---|---|")
    for label, path, nd in METRICS:
        rng = []
        for r in runs:
            v = [get(m[r], path) for m in mats]
            if any(x is None for x in v):
                continue
            rng.append((max(v) - min(v), r, v))
        if not rng:
            continue
        rs = np.array([x[0] for x in rng])
        w = max(rng, key=lambda x: x[0])
        cv = [get(m.get("clean-clean-vad", {}), path) for m in mats]
        cvs = f"{min(cv):.{nd}f}..{max(cv):.{nd}f}" if all(x is not None for x in cv) else "-"
        print(
            f"| {label} | {np.median(rs):.{nd}f} | {w[0]:.{nd}f} ({w[1]}: {', '.join(f'{x:.{nd}f}' for x in w[2])}) | {cvs} |"
        )


if __name__ == "__main__":
    main()
