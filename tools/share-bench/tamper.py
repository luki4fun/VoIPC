#!/usr/bin/env python3
"""Share bench (B3): the known defects the negative controls inject into a viewer's picture.

    tamper.py stream KIND W H IN OUT [--views 2]   raw RGB24 frames (W x H, --views stacked) from IN to OUT
    tamper.py ppm KIND FILE...                      the same defect on still frames, in place

KIND:
  null          RGB -> YCbCr -> RGB with nothing changed (what the round trip itself costs)
  chroma-shift  Cb and Cr moved 2 px to the right (a misplaced chroma siting), luma kept
  chroma-blur   Cb and Cr blurred by a 5 x 5 box (chroma halved once more), luma kept
  matrix        a BT.601 picture read as BT.709 (RGB -> YCbCr by 601, back by 709)
  unstretch     the picture squeezed back to its source shape and letterboxed (a viewer that kept
                the shape): --src WxH gives the source's shape (default 1920x1200)

picture_matrix.py runs it between video_bench and the scorer when a row carries `tamper`
(controls.py's picture controls). Pointwise or local per view, so the stacked views never mix.
"""

import argparse
import os
import sys

import numpy as np
from PIL import Image

KR, KB = 0.2126, 0.0722  # BT.709
KR6, KB6 = 0.299, 0.114  # BT.601


def to_ycc(rgb, kr=KR, kb=KB):
    f = rgb.astype(np.float32)
    y = kr * f[..., 0] + (1 - kr - kb) * f[..., 1] + kb * f[..., 2]
    return y, (f[..., 2] - y) / (2 * (1 - kb)), (f[..., 0] - y) / (2 * (1 - kr))


def to_rgb(y, cb, cr, kr=KR, kb=KB):
    r = y + 2 * (1 - kr) * cr
    b = y + 2 * (1 - kb) * cb
    g = (y - kr * r - kb * b) / (1 - kr - kb)
    return np.clip(np.rint(np.stack([r, g, b], -1)), 0, 255).astype(np.uint8)


def shift_right(p, n=2):
    return np.concatenate([np.repeat(p[:, :1], n, 1), p[:, :-n]], 1)


def box(p, k=5):
    """k x k box blur, edges replicated (separable, cumulative sums)."""
    r = k // 2
    q = np.pad(p, r, mode="edge")
    c = np.cumsum(np.pad(q, ((0, 0), (1, 0))), 1)
    q = (c[:, k:] - c[:, :-k]) / k
    c = np.cumsum(np.pad(q, ((1, 0), (0, 0))), 0)
    return (c[k:] - c[:-k]) / k


def one_view(rgb, kind, src_shape):
    if kind == "null":
        return to_rgb(*to_ycc(rgb))
    if kind == "chroma-shift":
        y, cb, cr = to_ycc(rgb)
        return to_rgb(y, shift_right(cb), shift_right(cr))
    if kind == "chroma-blur":
        y, cb, cr = to_ycc(rgb)
        return to_rgb(y, box(cb), box(cr))
    if kind == "matrix":
        return to_rgb(*to_ycc(rgb, KR6, KB6), KR, KB)
    if kind == "unstretch":
        h, w = rgb.shape[:2]
        sw, sh = src_shape
        cw, ch = min(w, round(h * sw / sh)), min(h, round(w * sh / sw))
        img = Image.fromarray(rgb).resize((cw, ch), Image.LANCZOS)
        out = np.zeros_like(rgb)
        ox, oy = (w - cw) // 2, (h - ch) // 2
        out[oy:oy + ch, ox:ox + cw] = np.asarray(img)
        return out
    sys.exit(f"tamper: unknown kind {kind}")


def apply(frame, kind, views, src_shape):
    h = frame.shape[0] // views
    return np.concatenate([one_view(frame[k * h:(k + 1) * h], kind, src_shape) for k in range(views)], 0)


def read_full(f, buf):
    mv = memoryview(buf)
    got = 0
    while got < len(buf):
        n = f.readinto(mv[got:])
        if not n:
            return got
        got += n
    return got


def cmd_stream(a):
    w, h, views = a.w, a.h, a.views
    size = w * h * 3 * views
    buf = bytearray(size)
    n = 0
    with open(a.inp, "rb", buffering=0) as fi, open(a.out, "wb", buffering=0) as fo:
        while True:
            got = read_full(fi, buf)
            if got < size:
                break
            frame = np.frombuffer(buf, np.uint8).reshape(h * views, w, 3)
            fo.write(apply(frame, a.kind, views, a.src_shape).tobytes())
            n += 1
    print(f"tamper {a.kind}: {n} frames", file=sys.stderr)


def cmd_ppm(a):
    for p in a.files:
        rgb = np.asarray(Image.open(p).convert("RGB"))
        Image.fromarray(apply(rgb, a.kind, 1, a.src_shape)).save(p, format="PPM")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = ap.add_subparsers(dest="cmd", required=True)
    s = sp.add_parser("stream")
    s.add_argument("kind")
    s.add_argument("w", type=int)
    s.add_argument("h", type=int)
    s.add_argument("inp")
    s.add_argument("out")
    s.add_argument("--views", type=int, default=2)
    s.add_argument("--src", default="1920x1200")
    p = sp.add_parser("ppm")
    p.add_argument("kind")
    p.add_argument("files", nargs="+")
    p.add_argument("--src", default="1920x1200")
    a = ap.parse_args()
    a.src_shape = tuple(int(x) for x in a.src.split("x"))
    {"stream": cmd_stream, "ppm": cmd_ppm}[a.cmd](a)


if __name__ == "__main__":
    os.environ.setdefault("OMP_NUM_THREADS", "2")
    main()
