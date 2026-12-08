#!/usr/bin/env python3
"""Share bench (B2): the picture of a live picture run (lane_browser.sh with PIC_EVERY=N).

    score_live_picture.py RUN_DIR

The run kept every Nth frame whole: alice/pics/source-*-n<N>.png (what entered her capture
track: the source path's ceiling, before any encoder) and bob/pics/viewer-*-n<N>.png (what bob's
canvas showed). Each is scored against the scene's frame N, stretched to the PNG's size as the
app does (score_picture.py's as-app reference, bicubic), with:
- PSNR of Y, Cb, Cr (BT.709, full range, from RGB) per frame: mean and min per side;
- score_picture.py `frames` (B1): OCR character error on the text scenes, colour error of the
  chart's patches, the circle's aspect.
Writes RUN_DIR/picture.json. Reference frames go to a scratch folder under $TMPDIR, deleted after.
"""
import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import score_picture  # noqa: E402  (B1's scorer, beside this file)


def ycc(rgb):
    x = rgb.astype(np.float64)
    y = 0.2126 * x[..., 0] + 0.7152 * x[..., 1] + 0.0722 * x[..., 2]
    return y, (x[..., 2] - y) / 1.8556 + 128, (x[..., 0] - y) / 1.5748 + 128


def psnr(a, b):
    mse = np.mean((a - b) ** 2)
    return 99.0 if mse <= 1e-10 else float(10 * np.log10(255.0 ** 2 / mse))


def main():
    run = sys.argv[1]
    meta = json.load(open(os.path.join(run, "run.json")))
    sq = os.environ.get("SHARE_Q_DIR") or os.path.abspath(os.path.join(HERE, "..", "..", "target", "share-q"))
    scene_dir = os.path.join(sq, "assets", "scenes", meta["scene"])
    ref = os.path.join(scene_dir, "video.mkv")
    truth = os.path.join(scene_dir, "truth.json")
    pics = []
    for side, sub in (("source", "alice"), ("viewer", "bob")):
        for p in sorted(glob.glob(os.path.join(run, sub, "pics", f"{side}-*-n*.png"))):
            m = re.search(r"-n(-?\d+)\.png$", p)
            n = int(m.group(1))
            if n >= 0:
                pics.append((side, n, p))
    out = {"run": os.path.basename(os.path.normpath(run)), "frames": len(pics)}
    if not pics:
        out["error"] = "no pictures"
        json.dump(out, open(os.path.join(run, "picture.json"), "w"), indent=1)
        print(f"picture {out['run']}: no pictures")
        return 1
    nframes = json.load(open(truth))["frames"]
    cache = tempfile.mkdtemp(prefix="b2-refs-", dir=os.environ.get("TMPDIR"))
    try:
        sizes = {}
        for side, n, p in pics:
            w, h = Image.open(p).size
            sizes.setdefault((w, h), []).append((side, n % nframes, p))
        per = {}
        frame_args = {}
        for (w, h), items in sizes.items():
            refs = score_picture.reference_frames(ref, w, h, [n for _, n, _ in items], cache)
            for side, n, p in items:
                a = ycc(np.asarray(Image.open(p).convert("RGB")))
                b = ycc(np.asarray(Image.open(refs[n]).convert("RGB")))
                per.setdefault(side, []).append([n] + [psnr(x, y) for x, y in zip(a, b)])
                frame_args.setdefault((w, h), []).append(f"{side}:{n}={p}")
        res = {}
        for side, rows in per.items():
            r = np.array(rows)
            res[side] = {"frames": len(rows), "size": None,
                         "psnr_y": {"mean": round(float(r[:, 1].mean()), 2), "min": round(float(r[:, 1].min()), 2)},
                         "psnr_cb": {"mean": round(float(r[:, 2].mean()), 2), "min": round(float(r[:, 2].min()), 2)},
                         "psnr_cr": {"mean": round(float(r[:, 3].mean()), 2), "min": round(float(r[:, 3].min()), 2)},
                         "per_frame": [[int(x[0])] + [round(float(v), 2) for v in x[1:]] for x in rows]}
        # B1's still-frame metrics (OCR, colour, circle), per size
        b1 = {}
        for (w, h), args in frame_args.items():
            cmd = [sys.executable, "-I", os.path.join(HERE, "score_picture.py"), "frames", "--truth", truth, "--ref", ref,
                   "--out-size", f"{w}x{h}", "--ref-cache", cache]
            for a in args:
                cmd += ["--frame", a]
            r = subprocess.run(cmd, capture_output=True, text=True)
            if r.returncode == 0 and r.stdout.strip():
                b1[f"{w}x{h}"] = json.loads(r.stdout)["summary"]
            else:
                b1[f"{w}x{h}"] = {"error": r.stderr[-500:]}
        for (w, h), items in sizes.items():
            for side in {s for s, _, _ in items}:
                res[side]["size"] = f"{w}x{h}"
        out["sides"] = res
        out["b1_frames"] = b1
    finally:
        shutil.rmtree(cache, ignore_errors=True)
    json.dump(out, open(os.path.join(run, "picture.json"), "w"), indent=1)
    brief = {s: {k: v for k, v in d.items() if k != "per_frame"} for s, d in out["sides"].items()}
    print(f"picture {out['run']}: {json.dumps(brief)} b1 {json.dumps(out['b1_frames'])}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
