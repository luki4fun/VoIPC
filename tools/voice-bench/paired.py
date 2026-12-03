#!/usr/bin/env python3
"""Paired comparison of two quick matrices made on the same three seed
sets (run.sh with SEED_OFFSET=0/100/200).

    paired.py BASE_PREFIX NEW_PREFIX [--offsets 0,100,200] [--side PREFIX]

BASE_PREFIX and NEW_PREFIX are output directories without the seed suffix,
e.g. out/b1-quick-vendored-s and out/b1-quick-after-s. Per scenario and
metric: the median over the seed sets of base and new, the three paired
differences, and a verdict: "++"/"--" only when all three seed sets move the
same way beyond the bench-B3 floor (higher is better for PESQ/STOI/ESTOI/
DNSMOS, lower for dropouts/clicks/latency). --side adds the medians of a
third matrix family for reference (no pairing), e.g. the system's 1.6.1.
"""
import json
import os
import statistics
import sys

# (label, path in scores.json, decimals, better: +1 higher / -1 lower, floor)
METRICS = [
    ("PESQ-WB", "pesq_wb", 3, +1, 0.0),
    ("STOI", "stoi", 4, +1, 1e-4),
    ("ESTOI", "estoi", 4, +1, 1e-3),
    ("OVRL", "dnsmos.OVRL", 3, +1, 0.0),
    ("BAK", "dnsmos.BAK", 3, +1, 0.0),
    ("dropouts", "dropouts", 0, -1, 1),
    ("dropout ms", "dropout_ms", 0, -1, 5),
    ("clicks loud", "clicks_loud", 0, -1, 1),
    ("lat ms", "latency_ms", 1, -1, 1.0),
    ("FEC", "counters.fec", 0, 0, 0),
    ("PLC", "counters.plc", 0, 0, 0),
    ("stall", "counters.stall_plc", 0, 0, 0),
    ("ERLE", "echo.erle_aec_db", 1, +1, 0.5),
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
    side = None
    if "--offsets" in args:
        i = args.index("--offsets")
        offsets = args[i + 1].split(",")
        del args[i : i + 2]
    if "--side" in args:
        i = args.index("--side")
        side = args[i + 1]
        del args[i : i + 2]
    base_p, new_p = args
    base = [load(base_p + k) for k in offsets]
    new = [load(new_p + k) for k in offsets]
    sides = [load(side + k) for k in offsets] if side else None
    scen = sorted(set.intersection(*[set(b) for b in base], *[set(n) for n in new]))
    print(f"base {base_p}{{{','.join(offsets)}}}  new {new_p}{{{','.join(offsets)}}}"
          + (f"  side {side}{{...}}" if side else ""))
    print(f"{len(scen)} scenarios in all {2 * len(offsets)} matrices\n")
    head = "| scenario | metric | base (med) | new (med) |" + (" side (med) |" if side else "") + " paired deltas | verdict |"
    print(head)
    print("|" + "---|" * (head.count("|") - 1))
    summary = {}
    for s in scen:
        for label, path, nd, better, floor in METRICS:
            b = [get(m[s], path) for m in base]
            n = [get(m[s], path) for m in new]
            if any(v is None for v in b + n):
                continue
            d = [y - x for x, y in zip(b, n)]
            verdict = ""
            if better and all(x * better > floor for x in d):
                verdict = "++"
            elif better and all(x * better < -floor for x in d):
                verdict = "--"
            if all(abs(x) < 1e-12 for x in d) and label not in ("PESQ-WB", "STOI"):
                continue
            sv = ""
            if side:
                vs = [get(m.get(s, {}), path) for m in sides]
                vs = [v for v in vs if v is not None]
                sv = f" {fmt(statistics.median(vs), nd) if vs else '-'} |"
            print(f"| {s} | {label} | {fmt(statistics.median(b), nd)} | {fmt(statistics.median(n), nd)} |{sv} "
                  f"{' / '.join(('+' if x > 0 else '') + fmt(x, max(nd, 3) if nd else 0) for x in d)} | {verdict} |")
            if verdict:
                summary.setdefault((label, verdict), []).append(s)
    print("\nAll three seed sets the same way:")
    for (label, v), ss in sorted(summary.items()):
        print(f"- {label} {v}: {len(ss)} scenarios: {', '.join(ss)}")


if __name__ == "__main__":
    main()
