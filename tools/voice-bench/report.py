#!/usr/bin/env python3
"""Aggregate voice-bench runs into markdown tables (scenario x metric).

    report.py MATRIX_DIR [--out report.md]

MATRIX_DIR holds one directory per run, each with scores.json (score.py)
and counters.json (voice_bench). Runs that differ only in --seed form one
scenario; with several seeds a cell reads "mean (min..max)".
"""
import argparse
import json
import os
import sys

import numpy as np


def scenario_key(args):
    a = dict(args or {})
    a.pop("seed", None)
    parts = [
        a.get("input", "?") + ("+echo" if a.get("echo") else ""),
        a.get("speaker", ""),
        a.get("net", ""),
        a.get("device", ""),
        a.get("mode", ""),
        "ns" if a.get("ns") else "no-ns",
    ]
    if a.get("echo"):
        if a.get("echo_delay_ms") is not None:
            parts.append(f"echo{a['echo_delay_ms']:g}ms")
        if a.get("echo_gain_db") is not None:
            parts.append(f"{a['echo_gain_db']:g}dB")
        if a.get("echo_dev_ppm"):
            parts.append(f"spk{a['echo_dev_ppm']:+g}ppm")
    if a.get("send_ppm") or a.get("recv_ppm"):
        parts.append(f"ppm s{a.get('send_ppm'):+g}/r{a.get('recv_ppm'):+g}")
    if a.get("seconds") and a.get("seconds") != 60:
        parts.append(f"{a['seconds']:g}s")
    if a.get("gain", 1.0) != 1.0:
        parts.append(f"gain{a['gain']:g}")
    d = a.get("diag") or {}
    for k, v in d.items():
        if v:
            parts.append("DIAG-" + k)
    if a.get("inject"):
        parts.append("INJ-" + "+".join(a["inject"]))
    return " ".join(p for p in parts if p)


def get(d, path):
    for k in path.split("."):
        if not isinstance(d, dict) or k not in d:
            return None
        d = d[k]
    return d


QUALITY = [
    ("PESQ-WB", "pesq_wb", 2),
    ("STOI", "stoi", 3),
    ("ESTOI", "estoi", 3),
    ("OVRL", "dnsmos.OVRL", 2),
    ("SIG", "dnsmos.SIG", 2),
    ("BAK", "dnsmos.BAK", 2),
    ("P808", "dnsmos.P808", 2),
    ("onset ms", "onset_loss_ms_mean", 1),
    ("onset p90", "onset_loss_ms_p90", 0),
    ("drop", "dropouts", 1),
    ("clicks/min", "clicks_per_min", 2),
    ("loud clicks", "clicks_loud", 1),
    ("clip", "clipped_samples", 0),
]
TRANSPORT = [
    ("lat ms", "latency_ms", 0),
    ("lat span", "_lat_span", 0),
    ("loss %", "counters.loss_pct", 1),
    ("FEC", "counters.fec", 0),
    ("PLC", "counters.plc", 0),
    ("stall", "counters.stall_plc", 0),
    ("rebuf", "counters.rebuffers", 0),
    ("sheds", "counters.sheds", 0),
    ("evict", "counters.overflow_evictions", 0),
    ("late", "counters.late_discards", 0),
    ("jit avg", "counters.jitter_target_avg", 2),
    ("jit max", "counters.jitter_target_max", 0),
    ("cushion ms", "counters.cushion_ms_avg", 0),
    ("underrun p/e", "_underruns", None),
    ("audible", "counters.underrun_audible", 0),
]
ECHO = [
    ("ERLE aec", "echo.erle_aec_db", 1),
    ("ERLE aec >5s", "echo.erle_aec_db_after5s", 1),
    ("ERLE sent", "echo.erle_sent_db", 1),
    ("gate open %", "echo.echo_gate_open_pct", 1),
    ("out lvl echo-only", "echo.out_level_echo_only_dbfs", 1),
    ("double-talk Δ dB", "echo.doubletalk_near_change_db", 1),
]


def derived(s):
    lp = s.get("latency_phrase_ms") or {}
    if lp:
        s["_lat_span"] = (lp.get("max", 0) or 0) - (lp.get("min", 0) or 0)
    c = s.get("counters") or {}
    if c:
        s["_underruns"] = f"{c.get('underrun_partial')}/{c.get('underrun_empty')}"
    return s


def cell(values, nd):
    vals = [v for v in values if v is not None]
    if not vals:
        return "–"
    if nd is None or isinstance(vals[0], str):
        return " ".join(sorted(set(str(v) for v in vals)))
    fmt = f"{{:.{nd}f}}"
    if len(vals) == 1:
        return fmt.format(vals[0])
    m = float(np.mean(vals))
    return f"{fmt.format(m)} ({fmt.format(min(vals))}..{fmt.format(max(vals))})"


def table(groups, cols, title):
    rows = []
    for key, runs in groups:
        if not any(get(r, cols[0][1]) is not None or any(get(r, c[1]) is not None for c in cols) for r in runs):
            continue
        n = len(runs)
        rows.append(
            "| " + key + (f" ×{n}" if n > 1 else "") + " | "
            + " | ".join(cell([get(r, c[1]) for r in runs], c[2]) for c in cols)
            + " |"
        )
    if not rows:
        return ""
    head = "| scenario | " + " | ".join(c[0] for c in cols) + " |"
    sep = "|---|" + "|".join("---:" for _ in cols) + "|"
    return f"### {title}\n\n{head}\n{sep}\n" + "\n".join(rows) + "\n"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("matrix")
    ap.add_argument("--out", default=None)
    a = ap.parse_args()
    runs = []
    for d in sorted(os.listdir(a.matrix)):
        p = os.path.join(a.matrix, d, "scores.json")
        if os.path.exists(p):
            s = json.load(open(p))
            runs.append(derived(s))
    groups = {}
    for s in runs:
        groups.setdefault(scenario_key(s.get("args")), []).append(s)
    ordered = sorted(groups.items())
    md = [f"## Voice bench: {os.path.basename(os.path.normpath(a.matrix))} ({len(runs)} runs)\n"]
    md.append(table(ordered, QUALITY, "Quality"))
    md.append(table(ordered, TRANSPORT, "Transport and playout"))
    echo = [(k, v) for k, v in ordered if any(get(r, "echo") for r in v)]
    if echo:
        md.append(table(echo, ECHO, "Echo"))
    text = "\n".join(x for x in md if x)
    if a.out:
        open(a.out, "w").write(text)
    sys.stdout.write(text)


if __name__ == "__main__":
    main()
