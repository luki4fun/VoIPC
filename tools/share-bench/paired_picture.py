#!/usr/bin/env python3
"""Share bench, offline picture runs: compare two runs row by row (before/after a change, or a run against its
own re-run to see what is deterministic).

    paired_picture.py OUT_A OUT_B [--metrics vmaf_nat,vmaf_dec,...] [--floor vmaf_nat=1.0 ...] [--only SUBSTR]

OUT_A / OUT_B: two target/share-q/out/B1-<name> folders (their rows.jsonl). For each row in both it prints
B - A per metric, whether the two runs encoded the same bytes (bitstream_fnv64), and flags a delta larger than
its floor (B3 sets the floors from the run-to-run spread; the defaults below are placeholders). Exit 1 when a
flagged delta is a regression (the metric got worse by more than its floor).
"""

import argparse
import json
import os
import sys

# name: (path in a row record, higher is better, default floor)
METRICS = {
    "vmaf_dec": (("stream", "views", "decoded", "vmaf_app", "mean"), True, 1.0),
    "vmaf_nat": (("stream", "views", "native", "vmaf_app", "mean"), True, 1.0),
    "vmaf_nat_fresh": (("fresh", "native_vmaf_fresh"), True, 1.0),
    "vmaf_nat_p5": (("stream", "views", "native", "vmaf_app", "p5"), True, 2.0),
    "psnr_y_nat": (("stream", "views", "native", "psnr_app", "y", "mean"), True, 0.3),
    "psnr_cb_nat": (("stream", "views", "native", "psnr_app", "cb", "mean"), True, 0.3),
    "psnr_cr_nat": (("stream", "views", "native", "psnr_app", "cr", "mean"), True, 0.3),
    "ssim_u_nat": (("stream", "views", "native", "ssim_app", "u", "mean"), True, 0.002),
    "cer_ref_nat": (("stills", "native", "cer_ref"), False, 0.01),
    "cer_truth_nat": (("stills", "native", "cer_truth"), False, 0.01),
    "de2000_nat": (("stills", "native", "de2000_mean"), False, 0.3),
    "circle_dec": (("stills", "decoded", "circle_aspect"), None, 0.01),
    "kbps": (("bench", "actual_kbps"), None, 5.0),
    "key_kb_max": (("bench", "key_bytes", "max"), False, 2000.0),
    "over_cap": (("bench", "over_cap"), False, 0.0),
    "enc_ms_p50": (("bench", "enc_ms", "p50"), False, 0.5),
}


def load(out):
    recs = {}
    with open(os.path.join(out, "rows.jsonl")) as f:
        for line in f:
            r = json.loads(line)
            recs[r["id"]] = r
    return recs


def get(d, path):
    for p in path:
        if not isinstance(d, dict) or d.get(p) is None:
            return None
        d = d[p]
    return d


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("a")
    ap.add_argument("b")
    ap.add_argument("--metrics", default="vmaf_dec,vmaf_nat,vmaf_nat_p5,psnr_y_nat,psnr_cb_nat,cer_ref_nat,"
                                          "de2000_nat,kbps,over_cap,enc_ms_p50")
    ap.add_argument("--floor", action="append", default=[], help="metric=value")
    ap.add_argument("--only", default="")
    a = ap.parse_args()
    A, B = load(a.a), load(a.b)
    names = a.metrics.split(",")
    floors = {k: METRICS[k][2] for k in names}
    for f in a.floor:
        k, v = f.split("=")
        floors[k] = float(v)
    ids = [i for i in A if i in B and a.only in i and "error" not in A[i] and "error" not in B[i]]
    print("| row | same bytes | " + " | ".join(names) + " |")
    print("|---|---|" + "---|" * len(names))
    worse = 0
    same_by_enc = {}
    for i in ids:
        ha, hb = get(A[i], ("bench", "bitstream_fnv64")), get(B[i], ("bench", "bitstream_fnv64"))
        same = ha is not None and ha == hb
        enc = A[i].get("encoder")
        same_by_enc.setdefault(enc, []).append(same)
        cells = []
        for k in names:
            path, up, _ = METRICS[k]
            va, vb = get(A[i], path), get(B[i], path)
            if va is None or vb is None:
                cells.append("")
                continue
            d = vb - va
            flag = ""
            if abs(d) > floors[k]:
                bad = up is not None and ((d < 0) if up else (d > 0))
                flag = " !" if bad else " *"
                worse += bad
            cells.append(f"{d:+.3f}{flag}")
        print(f"| {i} | {'yes' if same else 'no'} | " + " | ".join(cells) + " |")
    print()
    for enc, v in sorted(same_by_enc.items()):
        print(f"{enc}: {sum(v)}/{len(v)} rows encoded the same bytes in both runs")
    print(f"{worse} deltas worse than their floor ('!'; '*' = beyond the floor, better or neutral)")
    sys.exit(1 if worse else 0)


if __name__ == "__main__":
    main()
