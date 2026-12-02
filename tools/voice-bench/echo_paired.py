#!/usr/bin/env python3
"""Paired echo-canceller table of two matrices made on the same seed sets
(paired.py's companion for the echo rows: it reads the echo metrics paired.py
leaves out).

    echo_paired.py BASE_PREFIX NEW_PREFIX [--offsets 0,100,200] [--only echo]

Measurement trap 4 (README): echo rows reward a dead canceller, so the echo
metrics come first: ERLE (all echo-only frames, and after 5 s), the echo-only
frames' level at the listener, then the near end in double talk, then
PESQ/STOI/dropouts. A verdict ("++"/"--") only when all seed sets move the
same way beyond the floor (higher is better except echo at the listener and
dropouts).
"""
import json
import os
import statistics
import sys

# (label, path, decimals, better, floor)
METRICS = [
    ("ERLE", "echo.erle_aec_db", 1, +1, 0.5),
    ("ERLE>5s", "echo.erle_aec_db_after5s", 1, +1, 0.5),
    ("echo@listener dBFS", "echo.out_level_echo_only_dbfs", 1, -1, 0.5),
    ("echo gate open %", "echo.echo_gate_open_pct", 1, -1, 0.5),
    ("double-talk near dB", "echo.doubletalk_near_change_db", 1, +1, 0.3),
    ("PESQ-WB", "pesq_wb", 3, +1, 0.0),
    ("STOI", "stoi", 4, +1, 1e-4),
    ("ESTOI", "estoi", 4, +1, 1e-3),
    ("BAK", "dnsmos.BAK", 3, +1, 0.0),
    ("dropouts", "dropouts", 0, -1, 1),
]


def get(d, path):
    for k in path.split("."):
        if not isinstance(d, dict) or d.get(k) is None:
            return None
        d = d[k]
    return d


def load(out):
    res = {}
    if not os.path.isdir(out):
        return res
    for name in sorted(os.listdir(out)):
        p = os.path.join(out, name, "scores.json")
        if os.path.exists(p):
            res[name] = json.load(open(p))
    return res


def fmt(x, nd):
    return "-" if x is None else f"{x:.{nd}f}"


def main():
    args = sys.argv[1:]
    offsets = ["0", "100", "200"]
    only = None
    if "--offsets" in args:
        i = args.index("--offsets")
        offsets = args[i + 1].split(",")
        del args[i:i + 2]
    if "--only" in args:
        i = args.index("--only")
        only = args[i + 1]
        del args[i:i + 2]
    base_p, new_p = args
    base = [load(base_p + k) for k in offsets]
    new = [load(new_p + k) for k in offsets]
    scen = sorted(set.intersection(*[set(b) for b in base], *[set(n) for n in new]))
    if only:
        scen = [s for s in scen if only in s]
    print(f"base {base_p}{{{','.join(offsets)}}}  new {new_p}{{{','.join(offsets)}}}")
    print("| scenario | metric | base (med) | new (med) | paired deltas | verdict |")
    print("|---|---|---|---|---|---|")
    for s in scen:
        for label, path, nd, better, floor in METRICS:
            b = [get(m[s], path) for m in base]
            n = [get(m[s], path) for m in new]
            if any(v is None for v in b + n):
                continue
            d = [y - x for x, y in zip(b, n)]
            verdict = ""
            if all(x * better > floor for x in d):
                verdict = "++"
            elif all(x * better < -floor for x in d):
                verdict = "--"
            print(f"| {s} | {label} | {fmt(statistics.median(b), nd)} | {fmt(statistics.median(n), nd)} | "
                  f"{' / '.join(('+' if x > 0 else '') + fmt(x, max(nd, 1) if nd else 0) for x in d)} | {verdict} |")


if __name__ == "__main__":
    main()
