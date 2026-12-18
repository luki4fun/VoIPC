#!/usr/bin/env python3
"""Share bench (B3): the run-to-run spread, from repeated runs of unchanged code.

    spread.py picture B1-RUN B1-RUN [...]        rows.jsonl of each; per encoder and metric: the largest
                                                 max-min over the rows, and how many rows encoded the same bytes
    spread.py live B2-DIR[:prefix] ... --rows clean-code,capped-code,...
                                                 timing.json / sound.json of each row in each run dir:
                                                 min..max per row and metric

Run names are folders under target/share-q/out/. Prints Markdown. The floors in bench-B3.md and
controls.py come from these tables: a change is real only when it beats the spread on every run.
"""

import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import controls  # noqa: E402
import paired_picture as pp  # noqa: E402

SQ = controls.SQ
PIC = ["vmaf_dec", "vmaf_nat", "vmaf_nat_fresh", "vmaf_nat_p5", "psnr_y_nat", "psnr_cb_nat", "psnr_cr_nat",
       "ssim_u_nat", "cer_ref_nat", "cer_truth_nat", "de2000_nat", "circle_dec", "kbps", "key_kb_max", "over_cap",
       "enc_ms_p50"]
LIVE = ["lat_p50", "lat_p95", "ttff", "fps_drawn", "freeze_count", "freeze_longest", "cadence_sd", "jit_step_sd",
        "jit_spread", "src_jit_step_sd", "audio_lat", "av_view", "av_src", "av_added", "dropouts", "dropout_ms",
        "clicks"]


def picture(runs):
    data = [pp.load(os.path.join(SQ, "out", r)) for r in runs]
    ids = [i for i in data[0] if all(i in d and "error" not in d[i] for d in data)]
    by_enc = {}
    for i in ids:
        enc = data[0][i]["encoder"]
        e = by_enc.setdefault(enc, {"rows": 0, "same": 0, "m": {k: (0.0, None) for k in PIC}})
        e["rows"] += 1
        hs = {pp.get(d[i], ("bench", "bitstream_fnv64")) for d in data}
        e["same"] += len(hs) == 1 and None not in hs
        for k in PIC:
            vals = [pp.get(d[i], pp.METRICS[k][0]) for d in data] if k in pp.METRICS else []
            vals = [v for v in vals if v is not None]
            if len(vals) == len(data):
                sp = max(vals) - min(vals)
                if sp > e["m"][k][0]:
                    e["m"][k] = (sp, i)
    print(f"Runs: {', '.join(runs)} ({len(ids)} rows in all of them)\n")
    print("| metric | " + " | ".join(f"{e} max spread (row)" for e in sorted(by_enc)) + " |")
    print("|---|" + "---|" * len(by_enc))
    for k in PIC:
        if k not in pp.METRICS:
            continue
        cells = []
        for enc in sorted(by_enc):
            sp, row = by_enc[enc]["m"][k]
            cells.append(f"{sp:.4g}" + (f" ({row.split('.')[0].rsplit('-', 2)[0]} {row.split('.')[1]} {row.split('.')[2]})"
                                        if row and sp > 0 else ""))
        print(f"| {k} | " + " | ".join(cells) + " |")
    print()
    for enc in sorted(by_enc):
        e = by_enc[enc]
        print(f"- {enc}: {e['same']}/{e['rows']} rows encoded the same bytes in every run")


def live(dirs, rows):
    print(f"Runs: {', '.join(dirs)}\n")
    print("| row | metric | values | min..max | spread |")
    print("|---|---|---|---|---|")
    for row in rows:
        ms = [controls.live_metrics(os.path.join(SQ, "out", d, row)) for d in dirs
              if os.path.exists(os.path.join(SQ, "out", d, row, "timing.json"))]
        for k in LIVE:
            vals = [m.get(k) for m in ms if m.get(k) is not None]
            if not vals:
                continue
            print(f"| {row} | {k} | {', '.join(f'{v:.4g}' for v in vals)} | {min(vals):.4g}..{max(vals):.4g} | "
                  f"{max(vals) - min(vals):.4g} |")


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    if sys.argv[1] == "picture":
        picture(sys.argv[2:])
    else:
        args = sys.argv[2:]
        rows = ["clean-code", "capped-code", "clean-motion", "capped-motion"]
        if "--rows" in args:
            k = args.index("--rows")
            rows = args[k + 1].split(",")
            args = args[:k] + args[k + 2:]
        live(args, rows)


if __name__ == "__main__":
    main()
