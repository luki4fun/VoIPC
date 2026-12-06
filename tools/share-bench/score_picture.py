#!/usr/bin/env python3
"""Share bench picture scorer: what a viewer saw against the scene it was made from.

Two commands, both print one JSON object on stdout (and write per-frame files where asked):

  score_picture.py stream --ref SCENE.mkv --ref-size 1920x1080 --fps 30 --out-size 1280x720 \\
        --views decoded,native --input VIEWS.rgb [--stacked] [--frames N] [--ideal auto|on|off] \\
        [--log-dir DIR] [--threads 4] [--no-vmaf] [--look CLIP.mp4 --look-view native --look-secs 10]

      Full-rate metrics. INPUT is raw RGB24 at --out-size, one frame per source frame of the scene
      (a file or a FIFO; `-` = stdin), or any video file ffmpeg reads (then give --input-video).
      With --stacked each frame holds the views one under the other, in --views order
      (video_bench writes `decoded` over `native`). Per view:
        vmaf_app      VMAF v0.6.1 against 'as-app' (the source stretched to --out-size, bicubic, in RGB):
                      mean, p5 (5th percentile), min
        psnr_app      PSNR Y / Cb / Cr in dB (libvmaf's psnr feature), mean and min
        ssim_app      SSIM Y / U / V / All (ffmpeg ssim), mean and min
        vmaf_ideal    VMAF and PSNR Y against 'ideal' (shape kept, letterboxed into --out-size, lanczos);
                      `auto` = only where the shape differs (elsewhere ideal = as-app up to the scaler)
      --no-vmaf (an FFmpeg without libvmaf): PSNR from ffmpeg's psnr filter instead, and no VMAF.
      Everything is compared in YUV 4:4:4, BT.709, limited range, converted by ffmpeg from RGB, so the
      chroma planes carry the 4:2:0 and JPEG losses. Per-frame files in --log-dir:
      <view>.app.vmaf.json, <view>.app.ssim.log, <view>.ideal.vmaf.json, <view>.perframe.csv.

  score_picture.py frames --truth truth.json --ref SCENE.mkv --out-size 1280x720 \\
        --frame decoded:87=dir/decoded-00087.ppm --frame native:87=dir/native-00087.ppm ... \\
        [--ref-cache DIR] [--shape stretch|fit]

      Still-frame metrics on a few shown frames (PPM or PNG at --out-size, source frame index given):
        ocr           tesseract (eng) on the scene's text regions: character error rate (Levenshtein /
                      reference length) against the OCR of the as-app reference frame at the same size
                      (cer_ref) and against truth.json (cer_truth). Text scenes and colour-chart only.
        de2000        CIEDE2000 of the colour-chart patches (mean RGB of the inner half of each patch)
                      against truth.json's sRGB: mean and max over the 24 patches.
        circle        aspect (width / height, from second moments) of the colour chart's filled circle
                      as shown: 1.0 = round on a square-pixel screen.
      The reference frames are scored too (view `ref`), so a scene's own floor is visible. A view
      named `<view>_moving` (frames taken while the text moves) gets its reference as `ref_moving`.
      --shape fit: the scene sits in the picture with its shape kept (letterboxed or pillarboxed,
      centred) instead of stretched over it; regions, patches and the circle are looked for in that
      box (a viewer that keeps the shape would otherwise be scored on the wrong pixels).

Shared by the offline bench (B1, video_bench) and the live lanes (B2). Needs ffmpeg with libvmaf and
tesseract; Python with NumPy and Pillow (see requirements.txt). Run with the share-q venv's python -I.
"""

import argparse
import json
import math
import os
import re
import subprocess
import sys
import tempfile

import numpy as np
from PIL import Image

TESS_ENV = dict(os.environ, OMP_THREAD_LIMIT="1")


def size(s):
    w, h = s.lower().split("x")
    return int(w), int(h)


def pct(vals, q):
    v = sorted(x for x in vals if x is not None and math.isfinite(x))
    if not v:
        return None
    k = min(len(v) - 1, max(0, math.ceil(len(v) * q) - 1))
    return v[k]


def stat(vals):
    v = [x for x in vals if x is not None and math.isfinite(x)]
    if not v:
        return None
    return {"mean": round(sum(v) / len(v), 4), "p5": round(pct(v, 0.05), 4), "min": round(min(v), 4),
            "n": len(v)}


# ---------------------------------------------------------------------------------------------------------------
# Full-rate metrics through ffmpeg

def ref_chain(src_w, src_h, out_w, out_h, fps, frames, ideal):
    """Filter chain from the scene's decode to the comparison format. `ideal`: letterbox with lanczos."""
    head = f"trim=end_frame={frames}," if frames else ""
    head += f"setpts=PTS-STARTPTS,format=bgra,settb=1/{fps},setpts=N,"
    fl = "full_chroma_int+full_chroma_inp+accurate_rnd"
    if ideal:
        geo = (f"scale=w={out_w}:h={out_h}:force_original_aspect_ratio=decrease:flags=lanczos+{fl},"
               f"pad={out_w}:{out_h}:(ow-iw)/2:(oh-ih)/2:color=black,")
    else:
        geo = f"scale={out_w}:{out_h}:flags=bicubic+{fl},"
    return head + geo + f"format=gbrp,{to_cmp()}"


def to_cmp():
    return "scale=out_color_matrix=bt709:out_range=tv:flags=accurate_rnd+full_chroma_int,format=yuv444p"


def parse_vmaf(path):
    with open(path) as f:
        j = json.load(f)
    out = []
    for fr in j.get("frames", []):
        m = fr["metrics"]
        out.append({"vmaf": m.get("vmaf"), "psnr_y": m.get("psnr_y"), "psnr_cb": m.get("psnr_cb"),
                    "psnr_cr": m.get("psnr_cr")})
    return out


def parse_psnr(path):
    """ffmpeg's psnr filter log, in parse_vmaf's shape (no VMAF): the scorer without libvmaf (--no-vmaf)."""
    out = []
    pat = re.compile(r"(\w+):([0-9.]+|inf)")
    with open(path) as f:
        for line in f:
            d = {k: (float(v) if v != "inf" else float("inf")) for k, v in pat.findall(line)}
            out.append({"vmaf": None, "psnr_y": d.get("psnr_y"), "psnr_cb": d.get("psnr_u"),
                        "psnr_cr": d.get("psnr_v")})
    return out


def parse_ssim(path):
    out = []
    pat = re.compile(r"(\w+):([0-9.]+|inf)")
    with open(path) as f:
        for line in f:
            d = {k: (float(v) if v != "inf" else float("inf")) for k, v in pat.findall(line)}
            out.append({"ssim_y": d.get("Y"), "ssim_u": d.get("U"), "ssim_v": d.get("V"), "ssim_all": d.get("All")})
    return out


def cmd_stream(a):
    src_w, src_h = size(a.ref_size)
    out_w, out_h = size(a.out_size)
    views = a.views.split(",")
    n = len(views)
    log_dir = a.log_dir or tempfile.mkdtemp(prefix="score-", dir=os.environ.get("TMPDIR"))
    os.makedirs(log_dir, exist_ok=True)
    ideal = {"on": True, "off": False}.get(a.ideal, abs(src_w / src_h - out_w / out_h) > 1e-3)
    thr = a.threads
    cmd = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-filter_threads", str(thr),
           "-threads", str(thr), "-i", a.ref]
    if a.input_video:
        cmd += ["-i", a.input]
    else:
        ih = out_h * n if a.stacked else out_h
        cmd += ["-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{out_w}x{ih}", "-r", str(a.fps), "-i", a.input]
    g = []
    n_app = 2 * n + (1 if a.look else 0)
    g.append(f"[0:v]{ref_chain(src_w, src_h, out_w, out_h, a.fps, a.frames, False)},split={n_app}"
             + "".join(f"[ra{k}]" for k in range(n_app)))
    if ideal:
        g.append(f"[0:v]{ref_chain(src_w, src_h, out_w, out_h, a.fps, a.frames, True)},split={n}"
                 + "".join(f"[ri{k}]" for k in range(n)))
    head = f"trim=end_frame={a.frames}," if a.frames else ""
    head += f"setpts=PTS-STARTPTS,settb=1/{a.fps},setpts=N"
    look_k = views.index(a.look_view) if a.look else None
    if a.stacked and n > 1:
        g.append(f"[1:v]{head},split={n}" + "".join(f"[s{k}]" for k in range(n)))
        for k in range(n):
            g.append(f"[s{k}]crop={out_w}:{out_h}:0:{k * out_h}[v{k}rgb]")
    else:
        g.append(f"[1:v]{head}[v0rgb]")
    outs = []
    for k, v in enumerate(views):
        src = f"[v{k}rgb]"
        if look_k == k:
            g.append(f"{src}split=2[v{k}rgbm][v{k}look]")
            src = f"[v{k}rgbm]"
        g.append(f"{src}{to_cmp()}[v{k}]")
        p = os.path.join(log_dir, v)
        g.append(f"[v{k}][ra{2 * k}]ssim=stats_file={p}.app.ssim.log[v{k}a]")
        vm = f"libvmaf=feature=name=psnr:log_fmt=json:n_threads={thr}:n_subsample={a.vmaf_subsample}"
        if a.no_vmaf:
            # An FFmpeg built without libvmaf: PSNR from its own filter, no VMAF
            g.append(f"[v{k}a][ra{2 * k + 1}]psnr=stats_file={p}.app.psnr.log[v{k}b]")
        else:
            g.append(f"[v{k}a][ra{2 * k + 1}]{vm}:log_path={p}.app.vmaf.json[v{k}b]")
        last = f"[v{k}b]"
        if ideal:
            if a.no_vmaf:
                g.append(f"{last}[ri{k}]psnr=stats_file={p}.ideal.psnr.log[v{k}c]")
            else:
                g.append(f"{last}[ri{k}]{vm}:log_path={p}.ideal.vmaf.json[v{k}c]")
            last = f"[v{k}c]"
        outs.append(last)
    if a.look:
        # Side by side for the owner: as-app reference | the chosen view, 4:4:4
        g.append(f"[ra{2 * n}]scale=out_color_matrix=bt709:out_range=tv,format=yuv444p[lr]")
        g.append(f"[v{look_k}look]scale=out_color_matrix=bt709:out_range=tv,format=yuv444p[lv]")
        g.append("[lr][lv]hstack=inputs=2[look]")
    cmd += ["-filter_complex", ";".join(g)]
    for o in outs:
        cmd += ["-map", o, "-f", "null", "-"]
    if a.look:
        cmd += ["-map", "[look]", "-frames:v", str(int(a.look_secs * a.fps)), "-c:v", "libx264", "-preset", "medium",
                "-crf", "12", "-pix_fmt", "yuv444p", "-colorspace", "bt709", "-color_primaries", "bt709",
                "-color_trc", "bt709", "-color_range", "tv", a.look]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        sys.exit(f"score_picture: ffmpeg failed ({r.returncode}): {r.stderr[-3000:]}\n{' '.join(cmd)}")
    result = {"views": {}, "ideal": ideal, "log_dir": log_dir, "vmaf_subsample": a.vmaf_subsample}
    for v in views:
        p = os.path.join(log_dir, v)
        if a.no_vmaf:
            app = parse_psnr(p + ".app.psnr.log")
            idl = parse_psnr(p + ".ideal.psnr.log") if ideal else []
        else:
            app = parse_vmaf(p + ".app.vmaf.json")
            idl = parse_vmaf(p + ".ideal.vmaf.json") if ideal else []
        ss = parse_ssim(p + ".app.ssim.log")
        rows = []
        for i in range(max(len(ss), len(app))):
            row = {"frame": i}
            if i < len(ss):
                row.update(ss[i])
            if a.vmaf_subsample == 1 and i < len(app):
                row.update({f"{k}": app[i][k] for k in ("vmaf", "psnr_y", "psnr_cb", "psnr_cr")})
                if idl:
                    row.update({"vmaf_ideal": idl[i]["vmaf"], "psnr_y_ideal": idl[i]["psnr_y"]})
            rows.append(row)
        with open(p + ".perframe.csv", "w") as f:
            keys = ["frame", "vmaf", "psnr_y", "psnr_cb", "psnr_cr", "ssim_y", "ssim_u", "ssim_v", "ssim_all",
                    "vmaf_ideal", "psnr_y_ideal"]
            f.write(",".join(keys) + "\n")
            for row in rows:
                f.write(",".join("" if row.get(k) is None else f"{row[k]:.4f}" if isinstance(row.get(k), float)
                                 else str(row.get(k)) for k in keys) + "\n")
        res = {
            "frames": len(ss),
            "vmaf_app": stat([x["vmaf"] for x in app]),
            "psnr_app": {c: stat([x[f"psnr_{c}"] for x in app]) for c in ("y", "cb", "cr")},
            "ssim_app": {c: stat([x[f"ssim_{c}"] for x in ss]) for c in ("y", "u", "v", "all")},
        }
        if ideal:
            res["vmaf_ideal"] = stat([x["vmaf"] for x in idl])
            res["psnr_y_ideal"] = stat([x["psnr_y"] for x in idl])
        result["views"][v] = res
    print(json.dumps(result))


# ---------------------------------------------------------------------------------------------------------------
# Still-frame metrics: OCR, colour, geometry

def barcode_band(h):
    """scenes.py barcode_geometry: the title band's height for a picture h high."""
    b = max(8, round(h / 40))
    return round(b * 1.5)


def text_regions(truth, idx):
    """[(x0, y0, x1, y1, truth_text, label)] in scene pixels, for frame `idx`. Copied from scenes.py's layouts."""
    w, h, kind, scene = truth["width"], truth["height"], truth["kind"], truth["scene"]
    s = h / 1080
    band = barcode_band(h)
    out = []
    if scene == "code-scroll":
        lh, vt, vh = truth["line_height"], truth["view_top"], truth["view_height"]
        top = truth["top_px"][idx]
        k0 = -(-top // lh)  # first line fully in view
        n = min(20, (vh - (k0 * lh - top)) // lh)
        lines = truth["lines"][k0:k0 + n]
        maxlen = max(len(x) for x in lines) if lines else 0
        x1 = min(w, round(56 * s) + round(10 * s) + round(maxlen * 9.1 * s) + round(20 * s))
        y0 = vt + k0 * lh - top
        out.append((0, y0, x1, y0 + n * lh, " ".join(f"{k0 + j + 1} {t}" for j, t in enumerate(lines)), "code"))
    elif scene == "slides":
        k = (idx // truth["slide_every_frames"]) % len(truth["slides"])
        sl = truth["slides"][k]
        out.append((round(60 * s), band + round(30 * s), w - round(60 * s), band + round(470 * s),
                    " ".join([sl["title"]] + sl["bullets"]), "slide"))
    elif scene == "doc-typing":
        n = truth["typed"][idx]
        m, lh = round(60 * s), round(26 * s)
        x0, x1 = round(w * 0.22), round(w * 0.78)
        y0 = band + round(20 * s) + m
        out.append((x0 + m - round(10 * s), y0 - round(8 * s), x1 - m + round(10 * s), y0 + 8 * lh,
                    truth["text"][:n], "doc"))
    elif scene == "colour-chart":
        pw = round(min(w * 0.45, h * 0.8) / 6)
        y0 = band + round(30 * s)
        ry = y0 + 4 * pw + round(30 * s)
        rh = round(60 * s)
        by = ry + 2 * rh + round(20 * s)
        ty = by + rh + round(20 * s)
        for k, label in enumerate(["red-on-blue", "blue-on-red", "black-on-white", "white-on-black"]):
            x = round(40 * s) + k * round(w * 0.23)
            out.append((x, ty, x + round(w * 0.21), ty + round(46 * s), "Sharp text 0123 ilI1 |O0o", label))
    return out


def font_px(truth):
    s = truth["height"] / 1080
    return {"code-scroll": 15, "slides": 30, "doc-typing": 17, "colour-chart": 14}.get(truth["scene"], 15) * s


def norm_text(t):
    return " ".join(t.split())


def levenshtein(a, b):
    """Edit distance, one NumPy pass per row (the insertion chain as a running minimum)."""
    if not a:
        return len(b)
    if not b:
        return len(a)
    bb = np.frombuffer(b.encode("utf-32-le"), dtype=np.uint32)
    prev = np.arange(len(b) + 1, dtype=np.int32)
    idx = np.arange(len(b) + 1, dtype=np.int32)
    for i, ch in enumerate(np.frombuffer(a.encode("utf-32-le"), dtype=np.uint32)):
        cost = (bb != ch).astype(np.int32)
        cur = np.empty_like(prev)
        cur[0] = i + 1
        cur[1:] = np.minimum(prev[1:] + 1, prev[:-1] + cost)
        cur = np.minimum.accumulate(cur - idx) + idx
        prev = cur
    return int(prev[-1])


def cer(got, ref):
    g, r = norm_text(got), norm_text(ref)
    return levenshtein(g, r) / max(1, len(r))


def ocr_crop(rgb, box, sx, sy, fpx, channel):
    x0, y0, x1, y1 = box
    X0, Y0 = max(0, int(round(x0 * sx))), max(0, int(round(y0 * sy)))
    X1, Y1 = min(rgb.shape[1], int(round(x1 * sx))), min(rgb.shape[0], int(round(y1 * sy)))
    crop = rgb[Y0:Y1, X0:X1].astype(np.float32)
    if channel == "luma":
        g = crop[..., 0] * 0.299 + crop[..., 1] * 0.587 + crop[..., 2] * 0.114
    else:
        g = crop[..., "rgb".index(channel)]
    if g.mean() < 128:
        g = 255 - g
    img = Image.fromarray(np.clip(g, 0, 255).astype(np.uint8))
    f = min(4, max(1, round(28 / max(1.0, fpx * sy))))
    if f > 1:
        img = img.resize((img.width * f, img.height * f), Image.LANCZOS)
    with tempfile.NamedTemporaryFile(suffix=".png", dir=os.environ.get("TMPDIR")) as t:
        img.save(t.name)
        r = subprocess.run(["tesseract", t.name, "stdout", "--psm", "6", "-l", "eng"], capture_output=True,
                           text=True, env=TESS_ENV)
    return r.stdout


def pick_channel(rgb, box, sx, sy):
    """The channel with the most contrast in the reference crop (red-on-blue text reads in R, not luma)."""
    x0, y0, x1, y1 = box
    crop = rgb[int(y0 * sy):int(y1 * sy), int(x0 * sx):int(x1 * sx)].astype(np.float32)
    cands = {"luma": crop[..., 0] * 0.299 + crop[..., 1] * 0.587 + crop[..., 2] * 0.114,
             "r": crop[..., 0], "g": crop[..., 1], "b": crop[..., 2]}
    spread = {k: float(np.percentile(v, 95) - np.percentile(v, 5)) for k, v in cands.items()}
    best = max(spread, key=spread.get)
    return "luma" if spread["luma"] >= 0.8 * spread[best] else best


def srgb_to_lab(rgb):
    c = np.asarray(rgb, np.float64) / 255.0
    c = np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)
    m = np.array([[0.4124564, 0.3575761, 0.1804375], [0.2126729, 0.7151522, 0.0721750],
                  [0.0193339, 0.1191920, 0.9503041]])
    xyz = c @ m.T / np.array([0.95047, 1.0, 1.08883])
    f = np.where(xyz > (6 / 29) ** 3, np.cbrt(xyz), xyz / (3 * (6 / 29) ** 2) + 4 / 29)
    return np.stack([116 * f[..., 1] - 16, 500 * (f[..., 0] - f[..., 1]), 200 * (f[..., 1] - f[..., 2])], -1)


def ciede2000(lab1, lab2):
    L1, a1, b1 = lab1[..., 0], lab1[..., 1], lab1[..., 2]
    L2, a2, b2 = lab2[..., 0], lab2[..., 1], lab2[..., 2]
    C1, C2 = np.hypot(a1, b1), np.hypot(a2, b2)
    Cm = (C1 + C2) / 2
    G = 0.5 * (1 - np.sqrt(Cm ** 7 / (Cm ** 7 + 25 ** 7)))
    a1p, a2p = (1 + G) * a1, (1 + G) * a2
    C1p, C2p = np.hypot(a1p, b1), np.hypot(a2p, b2)
    h1p = np.degrees(np.arctan2(b1, a1p)) % 360
    h2p = np.degrees(np.arctan2(b2, a2p)) % 360
    dLp, dCp = L2 - L1, C2p - C1p
    dh = h2p - h1p
    dh = np.where(C1p * C2p == 0, 0, np.where(dh > 180, dh - 360, np.where(dh < -180, dh + 360, dh)))
    dHp = 2 * np.sqrt(C1p * C2p) * np.sin(np.radians(dh / 2))
    Lpm, Cpm = (L1 + L2) / 2, (C1p + C2p) / 2
    hs = h1p + h2p
    hpm = np.where(C1p * C2p == 0, hs, np.where(np.abs(h1p - h2p) <= 180, hs / 2,
                                                  np.where(hs < 360, (hs + 360) / 2, (hs - 360) / 2)))
    T = (1 - 0.17 * np.cos(np.radians(hpm - 30)) + 0.24 * np.cos(np.radians(2 * hpm))
         + 0.32 * np.cos(np.radians(3 * hpm + 6)) - 0.20 * np.cos(np.radians(4 * hpm - 63)))
    dtheta = 30 * np.exp(-(((hpm - 275) / 25) ** 2))
    Rc = 2 * np.sqrt(Cpm ** 7 / (Cpm ** 7 + 25 ** 7))
    Sl = 1 + 0.015 * (Lpm - 50) ** 2 / np.sqrt(20 + (Lpm - 50) ** 2)
    Sc, Sh = 1 + 0.045 * Cpm, 1 + 0.015 * Cpm * T
    Rt = -np.sin(np.radians(2 * dtheta)) * Rc
    return np.sqrt((dLp / Sl) ** 2 + (dCp / Sc) ** 2 + (dHp / Sh) ** 2 + Rt * (dCp / Sc) * (dHp / Sh))


def colour_error(rgb, truth, sx, sy):
    got, want = [], []
    for p in truth["patches"]:
        x0, y0, x1, y1 = p["rect"]
        crop = rgb[int(round(y0 * sy)) + 1:int(round(y1 * sy)) - 1, int(round(x0 * sx)) + 1:int(round(x1 * sx)) - 1]
        got.append(crop.reshape(-1, 3).mean(0))
        want.append(p["rgb"])
    de = ciede2000(srgb_to_lab(np.array(want)), srgb_to_lab(np.array(got)))
    return {"mean": round(float(de.mean()), 3), "max": round(float(de.max()), 3)}


def circle_aspect(rgb, truth, sx, sy):
    c = truth["filled_circle"]
    cx, cy, r = c["center"][0] * sx, c["center"][1] * sy, c["r"]
    rx, ry = r * sx, r * sy
    m = 1.3 * max(rx, ry)
    X0, X1 = max(0, int(cx - m)), min(rgb.shape[1], int(cx + m) + 1)
    Y0, Y1 = max(0, int(cy - m)), min(rgb.shape[0], int(cy + m) + 1)
    lum = rgb[Y0:Y1, X0:X1].astype(np.float32) @ np.array([0.299, 0.587, 0.114], np.float32)
    mask = lum > (250 + 128) / 2
    # Only the blob around the centre (the chart's ramp and gratings are bright too): in each row the run of
    # bright pixels through the centre column, over the rows that run is unbroken from the centre row (convex)
    c0, r0 = int(round(cx)) - X0, int(round(cy)) - Y0
    if not (0 <= r0 < mask.shape[0] and 0 <= c0 < mask.shape[1]) or not mask[r0, c0]:
        return None
    xs_l, ys_l = [], []
    for step in (-1, 1):
        r = r0 if step == 1 else r0 - 1
        while 0 <= r < mask.shape[0] and mask[r, c0]:
            row = mask[r]
            a = c0 - (np.argmin(row[c0::-1]) if not row[c0::-1].all() else c0 + 1)
            b = c0 + (np.argmin(row[c0:]) if not row[c0:].all() else len(row) - c0)
            xs_l.append(np.arange(a + 1, b))
            ys_l.append(np.full(b - a - 1, r))
            r += step
    xs, ys = np.concatenate(xs_l), np.concatenate(ys_l)
    if len(xs) < 10:
        return None
    vx, vy = xs.var(), ys.var()
    return {"aspect": round(float(math.sqrt(vx / vy)), 4), "w_px": round(float(4 * math.sqrt(vx)), 2),
            "h_px": round(float(4 * math.sqrt(vy)), 2)}


def load_rgb(path):
    return np.asarray(Image.open(path).convert("RGB"))


def reference_frames(ref, out_w, out_h, idxs, cache):
    """The as-app reference (source stretched to out size, bicubic, RGB) at the given source indices, as PNG
    paths in `cache` (made once per scene, size and index)."""
    os.makedirs(cache, exist_ok=True)
    want = sorted(set(idxs))
    path = {i: os.path.join(cache, f"ref-{out_w}x{out_h}-{i:05d}.png") for i in want}
    todo = [i for i in want if not os.path.exists(path[i])]
    if todo:
        sel = "+".join(f"eq(n\\,{i})" for i in todo)
        tmp = tempfile.mkdtemp(prefix="refs-", dir=cache)
        fl = "bicubic+full_chroma_int+full_chroma_inp+accurate_rnd"
        r = subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-i", ref, "-vf",
                            f"select='{sel}',format=bgra,scale={out_w}:{out_h}:flags={fl},format=rgb24",
                            "-fps_mode", "passthrough", os.path.join(tmp, "%05d.png")], capture_output=True, text=True)
        if r.returncode != 0:
            sys.exit(f"score_picture: reference frames: {r.stderr[-2000:]}")
        got = sorted(os.listdir(tmp))
        if len(got) != len(todo):
            sys.exit(f"score_picture: wanted {len(todo)} reference frames, got {len(got)}")
        for i, name in zip(todo, got):
            os.replace(os.path.join(tmp, name), path[i])
        os.rmdir(tmp)
    return path


def cmd_frames(a):
    with open(a.truth) as f:
        truth = json.load(f)
    out_w, out_h = size(a.out_size)
    # The scene's box in the shown picture: all of it (stretched), or its shape kept and centred
    # (--shape fit: the regions, patches and circle are found inside that box, and the reference
    # frames for cer_ref are made at the box's size)
    bw, bh, ox, oy = out_w, out_h, 0, 0
    if getattr(a, "shape", "stretch") == "fit":
        bw = min(out_w, round(out_h * truth["width"] / truth["height"]))
        bh = min(out_h, round(out_w * truth["height"] / truth["width"]))
        ox, oy = (out_w - bw) // 2, (out_h - bh) // 2
    sx, sy = bw / truth["width"], bh / truth["height"]
    frames = []
    for spec in a.frame:
        lhs, p = spec.split("=", 1)
        view, idx = lhs.split(":")
        frames.append((view, int(idx), p))
    idxs = sorted({i for _, i, _ in frames})
    cache = a.ref_cache or tempfile.mkdtemp(prefix="refcache-", dir=os.environ.get("TMPDIR"))
    refs = reference_frames(a.ref, bw, bh, idxs, cache) if a.ref else {}
    fpx = font_px(truth)
    result = {"frames": {}, "out_size": a.out_size}
    ref_ocr = {}
    for i in idxs:
        if i not in refs:
            continue
        rgb = load_rgb(refs[i])
        regions = text_regions(truth, i)
        chans = [pick_channel(rgb, r[:4], sx, sy) for r in regions]
        ref_ocr[i] = [(ocr_crop(rgb, r[:4], sx, sy, fpx, ch), ch) for r, ch in zip(regions, chans)]
        # the reference of a moving-text sample is its own view, so the at-rest floor stays apart
        moving = any(v.endswith("_moving") for v, j, _ in frames if j == i)
        frames.append(("ref_moving" if moving else "ref", i, refs[i]))
    for view, i, p in frames:
        rgb = load_rgb(p)
        if not view.startswith("ref"):
            if rgb.shape[:2] != (out_h, out_w):
                sys.exit(f"score_picture: {p} is {rgb.shape[1]}x{rgb.shape[0]}, not {a.out_size}")
            rgb = rgb[oy:oy + bh, ox:ox + bw]
        res = {}
        regions = text_regions(truth, i)
        if regions:
            items = []
            for k, r in enumerate(regions):
                ch = ref_ocr[i][k][1] if i in ref_ocr else "luma"
                txt = ref_ocr[i][k][0] if view.startswith("ref") else ocr_crop(rgb, r[:4], sx, sy, fpx, ch)
                item = {"label": r[5], "channel": ch, "cer_truth": round(cer(txt, r[4]), 4)}
                if i in ref_ocr:
                    item["cer_ref"] = round(cer(txt, ref_ocr[i][k][0]), 4)
                items.append(item)
            res["ocr"] = items
        if "patches" in truth:
            res["de2000"] = colour_error(rgb, truth, sx, sy)
        if "filled_circle" in truth:
            res["circle"] = circle_aspect(rgb, truth, sx, sy)
        result["frames"].setdefault(view, {})[str(i)] = res
    # Per view: means over the sampled frames
    summary = {}
    for view, per in result["frames"].items():
        s = {}
        ocr = [it for r in per.values() for it in r.get("ocr", [])]
        if ocr:
            s["cer_truth"] = round(sum(x["cer_truth"] for x in ocr) / len(ocr), 4)
            if all("cer_ref" in x for x in ocr):
                s["cer_ref"] = round(sum(x["cer_ref"] for x in ocr) / len(ocr), 4)
            by = {}
            for x in ocr:
                by.setdefault(x["label"], []).append(x["cer_truth"])
            if len(by) > 1:
                s["cer_truth_by"] = {k: round(sum(v) / len(v), 4) for k, v in by.items()}
        de = [r["de2000"] for r in per.values() if "de2000" in r]
        if de:
            s["de2000_mean"] = round(sum(x["mean"] for x in de) / len(de), 3)
            s["de2000_max"] = round(max(x["max"] for x in de), 3)
        ci = [r["circle"]["aspect"] for r in per.values() if r.get("circle")]
        if ci:
            s["circle_aspect"] = round(sum(ci) / len(ci), 4)
        summary[view] = s
    result["summary"] = summary
    result["sampled"] = idxs
    print(json.dumps(result))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = ap.add_subparsers(dest="cmd", required=True)
    s = sp.add_parser("stream")
    s.add_argument("--ref", required=True)
    s.add_argument("--ref-size", required=True)
    s.add_argument("--fps", type=int, required=True)
    s.add_argument("--out-size", required=True)
    s.add_argument("--views", default="decoded")
    s.add_argument("--input", required=True)
    s.add_argument("--input-video", action="store_true")
    s.add_argument("--stacked", action="store_true")
    s.add_argument("--frames", type=int, default=0)
    s.add_argument("--ideal", default="auto", choices=["auto", "on", "off"])
    s.add_argument("--log-dir")
    s.add_argument("--threads", type=int, default=4)
    s.add_argument("--vmaf-subsample", type=int, default=1)
    s.add_argument("--no-vmaf", action="store_true",
                   help="for an FFmpeg without libvmaf: PSNR from ffmpeg's psnr filter, SSIM as always, no VMAF")
    s.add_argument("--look")
    s.add_argument("--look-view", default="native")
    s.add_argument("--look-secs", type=float, default=10)
    f = sp.add_parser("frames")
    f.add_argument("--truth", required=True)
    f.add_argument("--ref")
    f.add_argument("--out-size", required=True)
    f.add_argument("--frame", action="append", default=[], help="view:index=path")
    f.add_argument("--ref-cache")
    f.add_argument("--shape", default="stretch", choices=["stretch", "fit"],
                   help="where the scene sits in the shown picture: stretched over it (the app today) or fitted "
                        "with its shape kept and letterboxed (a viewer that keeps the shape)")
    a = ap.parse_args()
    {"stream": cmd_stream, "frames": cmd_frames}[a.cmd](a)


if __name__ == "__main__":
    main()
