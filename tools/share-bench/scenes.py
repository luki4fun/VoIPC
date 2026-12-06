#!/usr/bin/env python3
"""Share bench scenes: deterministic test pictures for measuring a screen share.

Every scene is drawn from its frame number alone, so any frame can be rebuilt and each received frame maps back
to the exact picture it was made from. Each frame carries its number in a barcode inside a dark title band at the
top-left (see `barcode_draw` / `barcode_read`), sized to the picture's height so it survives scaling to 480p and
the lowest bitrate rung.

    scenes.py build OUT_DIR [--only NAME ...] [--secs S] [--size WxH@FPS]
                                                            render every scene (or the named ones); --size draws
                                                            them at that size instead of the table's (the CI
                                                            picture gate's small scenes, picture_gate.py)
    scenes.py list                                          the scene table
    scenes.py read FILE.png [--src WxH]                     read one frame's barcode (a check)

OUT_DIR/<scene>-<W>x<H>-<fps>/
    video.mkv    FFV1, bgr0, lossless: the reference the sharer is fed
    truth.json   what is in each frame (text, positions, flashes), for the scorers
OUT_DIR/audio/   48 kHz stereo 16-bit WAVs: flash-beep-<fps>.wav (beeps on the flash frames), stereo-test.wav
OUT_DIR/manifest.json   SHA-256 of every file, the Pillow/NumPy versions and the font files used

Text is drawn with the DejaVu fonts at fixed pixel sizes (scaled by H/1080), so a HiDPI scene is the same layout at
twice the pixels. Arch keeps them in /usr/share/fonts/TTF, Debian and Ubuntu in /usr/share/fonts/truetype/dejavu
(their files are built from the same sources and draw the same pixels with the pinned Pillow). Dev only: nothing
here ships. Needs Pillow, NumPy and the ffmpeg binary.
"""

import argparse
import hashlib
import json
import math
import os
import random
import subprocess
import sys
import wave

import numpy as np
from PIL import Image, ImageDraw, ImageFont

FONT_DIRS = ("/usr/share/fonts/TTF", "/usr/share/fonts/truetype/dejavu")


def font_file(name):
    """The first of FONT_DIRS that holds `name` (the first one's path if none does: the error then names it)."""
    for d in FONT_DIRS:
        if os.path.exists(os.path.join(d, name)):
            return os.path.join(d, name)
    return os.path.join(FONT_DIRS[0], name)


FONT_MONO = font_file("DejaVuSansMono.ttf")
FONT_SANS = font_file("DejaVuSans.ttf")
FONT_BOLD = font_file("DejaVuSans-Bold.ttf")
AUDIO_RATE = 48000

# ---------------------------------------------------------------------------------------------------------------
# Barcode: [white][black] markers, 16 bits (frame number, MSB first), 1 even-parity bit; 1 = white, 0 = black.


def barcode_geometry(h):
    """Block side and band height for a picture `h` pixels high."""
    b = max(8, round(h / 40))
    return b, round(b * 1.5)


BARCODE_BLOCKS = 19


def barcode_bits(n):
    bits = [(n >> (15 - k)) & 1 for k in range(16)]
    return [1, 0] + bits + [sum(bits) & 1]


def barcode_draw(img, n):
    """Draw the title band and frame number `n` (0..65535) at the top-left of `img`."""
    w, h = img.size
    b, band = barcode_geometry(h)
    d = ImageDraw.Draw(img)
    d.rectangle([0, 0, w, band - 1], fill=(48, 48, 52))
    y0 = (band - b) // 2
    for k, bit in enumerate(barcode_bits(n & 0xFFFF)):
        x0 = b // 2 + k * b
        d.rectangle([x0, y0, x0 + b - 1, y0 + b - 1], fill=(255, 255, 255) if bit else (0, 0, 0))


def barcode_read(rgb, src_w, src_h, box=None):
    """Frame number from an RGB array (H, W, 3) of a received frame, or None.

    `src_w`/`src_h`: the scene's own size. `box` = (x0, y0, x1, y1): where the scene's picture lies inside the
    received frame (default: all of it, i.e. stretched to fit). Samples the middle half of each block.
    """
    fh, fw = rgb.shape[:2]
    x0, y0, x1, y1 = box if box else (0, 0, fw, fh)
    sx, sy = (x1 - x0) / src_w, (y1 - y0) / src_h
    b, band = barcode_geometry(src_h)
    by0 = (band - b) // 2
    luma = rgb[..., 0] * 0.299 + rgb[..., 1] * 0.587 + rgb[..., 2] * 0.114
    vals = []
    for k in range(BARCODE_BLOCKS):
        bx0 = b // 2 + k * b
        cx0, cx1 = x0 + (bx0 + b * 0.25) * sx, x0 + (bx0 + b * 0.75) * sx
        cy0, cy1 = y0 + (by0 + b * 0.25) * sy, y0 + (by0 + b * 0.75) * sy
        xa, xb = int(cx0), max(int(cx0) + 1, int(cx1))
        ya, yb = int(cy0), max(int(cy0) + 1, int(cy1))
        if xb > fw or yb > fh:
            return None
        vals.append(float(luma[ya:yb, xa:xb].mean()))
    white, black = vals[0], vals[1]
    if white - black < 60:
        return None
    mid = (white + black) / 2
    bits = [1 if v > mid else 0 for v in vals[2:]]
    if sum(bits[:16]) & 1 != bits[16]:
        return None
    n = 0
    for bit in bits[:16]:
        n = (n << 1) | bit
    return n


# ---------------------------------------------------------------------------------------------------------------
# Helpers


def font(path, px):
    return ImageFont.truetype(path, max(6, round(px)))


def ease(x):
    x = min(1.0, max(0.0, x))
    return x * x * (3 - 2 * x)


WORDS = (
    "the of and to in is that for it as was with be by on not he this are or his from at which but have an they "
    "you were her she there been one all would their will we when more if out so up said what its about into than "
    "them can only other new some could time these two may then do first any my now such like our over man me even "
    "most made after also did many before must through back years where much your way well down should because "
    "each just those people how too little state good very make world still own see men work long get here between "
    "both life being under never day same another know while last might us great old year off come since against "
    "go came right used take three share screen voice relay frame picture sound clear smooth sharp latency window "
    "keyframe bitrate encoder decoder channel viewer stream colour text motion still quality measure bench"
).split()

KEYWORDS = ["fn", "let", "mut", "if", "else", "return", "match", "for", "while", "pub", "impl", "struct", "use"]
TYPES = ["u32", "usize", "String", "Vec<u8>", "Frame", "Encoder", "Option<Key>", "Result<()>", "Duration", "Arc<Mutex<Slot>>"]
IDENTS = [
    "frame", "slot", "encoder", "viewer", "level", "bitrate", "stride", "width", "height", "key", "nonce", "packet",
    "queue", "budget", "deadline", "last_idr", "fragment", "assembler", "decoder", "pts", "fps", "loss", "rtt",
    "window", "chunk", "count", "index", "stats", "ladder", "pacer",
]

C_BG, C_GUTTER, C_TEXT = (30, 30, 30), (110, 110, 110), (212, 212, 212)
C_KW, C_TYPE, C_STR, C_NUM, C_COM = (86, 156, 214), (78, 201, 176), (206, 145, 120), (181, 206, 168), (106, 153, 85)


def code_lines(rng, n):
    """`n` lines of pseudo-Rust as lists of (text, colour) tokens."""
    out, indent = [], 0
    for _ in range(n):
        r = rng.random()
        pad = [("    " * indent, C_TEXT)]
        if indent == 0 or r < 0.08:
            indent = 1
            a, b2, t = rng.choice(IDENTS), rng.choice(IDENTS), rng.choice(TYPES)
            line = [("pub ", C_KW), ("fn ", C_KW), (f"{rng.choice(IDENTS)}_{rng.choice(IDENTS)}", C_TEXT),
                    ("(", C_TEXT), (f"{a}: ", C_TEXT), (t, C_TYPE), (", ", C_TEXT), (f"{b2}: &", C_TEXT),
                    (rng.choice(TYPES), C_TYPE), (") -> ", C_TEXT), (rng.choice(TYPES), C_TYPE), (" {", C_TEXT)]
            out.append(line)
            continue
        if r < 0.30:
            line = pad + [("let ", C_KW), (f"{rng.choice(IDENTS)} = {rng.choice(IDENTS)}.{rng.choice(IDENTS)}(", C_TEXT),
                          (str(rng.randint(0, 4096)), C_NUM), (");", C_TEXT)]
        elif r < 0.45:
            words = " ".join(rng.choice(WORDS) for _ in range(rng.randint(3, 9)))
            line = pad + [(f"// {words}", C_COM)]
        elif r < 0.60:
            line = pad + [("if ", C_KW), (f"{rng.choice(IDENTS)} > ", C_TEXT), (str(rng.randint(1, 999)), C_NUM),
                          (" { ", C_TEXT), ("return ", C_KW), ("Err(", C_TEXT),
                          (f'"{rng.choice(WORDS)} {rng.choice(WORDS)} {rng.choice(WORDS)}"', C_STR), ("); }", C_TEXT)]
        elif r < 0.72:
            line = pad + [(f"{rng.choice(IDENTS)}.{rng.choice(IDENTS)} += ", C_TEXT),
                          (f"{rng.random() * 100:.3f}", C_NUM), (";", C_TEXT)]
        elif r < 0.82:
            line = pad + [("match ", C_KW), (f"{rng.choice(IDENTS)} {{ ", C_TEXT), ("Some", C_TYPE),
                          (f"(x) => x, ", C_TEXT), ("None", C_TYPE), (" => ", C_TEXT), ("return", C_KW), (" }", C_TEXT)]
        elif r < 0.90:
            line = [("    }", C_TEXT)]
            indent = 0
        else:
            line = [("", C_TEXT)]
        out.append(line)
    return out


def line_text(tokens):
    return "".join(t for t, _ in tokens)


# ---------------------------------------------------------------------------------------------------------------
# Scenes. Each `make_<scene>(w, h, fps, frames)` returns (render(i) -> PIL.Image RGB, truth dict).


def make_code_scroll(w, h, fps, frames):
    s = h / 1080
    rng = random.Random(1)
    lines = code_lines(rng, 420)
    f = font(FONT_MONO, 15 * s)
    fs = font(FONT_MONO, 12 * s)
    lh = round(20 * s)
    _, band = barcode_geometry(h)
    gutter = round(56 * s)
    status = round(24 * s)
    view_h = h - band - status
    tall = Image.new("RGB", (w, lh * len(lines) + view_h), C_BG)
    d = ImageDraw.Draw(tall)
    for k, toks in enumerate(lines):
        y = k * lh + round(2 * s)
        d.text((gutter - round(8 * s), y), str(k + 1), font=f, fill=C_GUTTER, anchor="ra")
        x = gutter + round(10 * s)
        for text, col in toks:
            d.text((x, y), text, font=f, fill=col)
            x += d.textlength(text, font=f)
    # Scroll: still for 2 s, then each second 3 lines in a 150 ms eased move.
    def top_px(i):
        t = i / fps
        if t < 2:
            return 0.0
        k, frac = divmod(t - 2, 1.0)
        return (k * 3 + 3 * ease(frac / 0.15)) * lh

    def render(i):
        top = round(top_px(i))
        img = Image.new("RGB", (w, h), C_BG)
        img.paste(tall.crop((0, top, w, top + view_h)), (0, band))
        dd = ImageDraw.Draw(img)
        dd.rectangle([0, h - status, w, h], fill=(0, 122, 204))
        dd.text((round(10 * s), h - status + round(5 * s)), f"main.rs  Ln {top // lh + 1}, Col 1  UTF-8  LF  Rust",
                font=fs, fill=(255, 255, 255))
        barcode_draw(img, i)
        return img

    truth = {
        "kind": "text", "line_height": lh, "view_top": band, "view_height": view_h, "font_px": round(15 * s),
        "lines": [line_text(t) for t in lines], "top_px": [round(top_px(i)) for i in range(frames)],
    }
    return render, truth


def make_slides(w, h, fps, frames):
    s = h / 1080
    rng = random.Random(2)
    ft, fb, fn = font(FONT_BOLD, 52 * s), font(FONT_SANS, 30 * s), font(FONT_SANS, 18 * s)
    _, band = barcode_geometry(h)
    n_slides = frames // (4 * fps) + 1
    slides = []
    for k in range(n_slides):
        title = " ".join(rng.choice(WORDS).capitalize() for _ in range(rng.randint(2, 5)))
        bullets = [" ".join(rng.choice(WORDS) for _ in range(rng.randint(4, 9))) for _ in range(5)]
        bars = [rng.randint(10, 100) for _ in range(6)]
        hue = rng.random()
        slides.append((title, bullets, bars, hue))
    cache = {}

    def draw_slide(k):
        title, bullets, bars, hue = slides[k]
        img = Image.new("RGB", (w, h), (255, 255, 255))
        d = ImageDraw.Draw(img)
        m = round(80 * s)
        d.text((m, band + round(40 * s)), title, font=ft, fill=(20, 40, 90))
        d.line([m, band + round(115 * s), w - m, band + round(115 * s)], fill=(20, 40, 90), width=max(1, round(3 * s)))
        for j, b in enumerate(bullets):
            y = band + round((160 + j * 60) * s)
            d.ellipse([m, y + round(10 * s), m + round(12 * s), y + round(22 * s)], fill=(200, 60, 40))
            d.text((m + round(30 * s), y), b, font=fb, fill=(30, 30, 30))
        # A bar chart in saturated colours and a smooth gradient picture (banding shows here).
        cx, cy, cw, ch = round(w * 0.58), band + round(480 * s), round(w * 0.34), round(380 * s)
        cols = [(230, 25, 75), (60, 180, 75), (255, 225, 25), (0, 130, 200), (245, 130, 48), (145, 30, 180)]
        bw = cw // (len(bars) * 2)
        for j, v in enumerate(bars):
            x = cx + j * bw * 2
            d.rectangle([x, cy + ch - ch * v // 100, x + bw, cy + ch], fill=cols[j])
        d.line([cx, cy + ch, cx + cw, cy + ch], fill=(0, 0, 0), width=max(1, round(2 * s)))
        gx, gy, gw, gh = m, band + round(520 * s), round(w * 0.42), round(340 * s)
        yy, xx = np.mgrid[0:gh, 0:gw]
        r = 0.5 + 0.5 * np.sin(2 * math.pi * (hue + xx / gw * 0.6))
        g = 0.5 + 0.5 * np.sin(2 * math.pi * (hue + 0.33 + yy / gh * 0.5))
        bl = 0.5 + 0.5 * np.cos(2 * math.pi * (hue + (xx + yy) / (gw + gh)))
        grad = (np.stack([r, g, bl], -1) * 255).astype(np.uint8)
        img.paste(Image.fromarray(grad), (gx, gy))
        d.text((w - m, h - round(40 * s)), f"{k + 1} / {n_slides}", font=fn, fill=(120, 120, 120), anchor="ra")
        return img

    def render(i):
        k = (i // (4 * fps)) % n_slides
        if k not in cache:
            cache.clear()
            cache[k] = draw_slide(k)
        img = cache[k].copy()
        barcode_draw(img, i)
        return img

    truth = {"kind": "text", "slide_every_frames": 4 * fps,
             "slides": [{"title": t, "bullets": b} for t, b, _, _ in slides]}
    return render, truth


def make_doc_typing(w, h, fps, frames):
    s = h / 1080
    rng = random.Random(3)
    f = font(FONT_SANS, 17 * s)
    _, band = barcode_geometry(h)
    words = []
    while sum(len(x) + 1 for x in words) < 3000:
        words.append(rng.choice(WORDS))
    text = " ".join(words)
    page_x0, page_x1 = round(w * 0.22), round(w * 0.78)
    m = round(60 * s)
    lh = round(26 * s)
    d0 = ImageDraw.Draw(Image.new("RGB", (8, 8)))
    # Wrap once: (start, end) char spans of each line.
    spans, start, x = [], 0, 0
    width = page_x1 - page_x0 - 2 * m
    pos = 0
    line_start = 0
    for word in words:
        wl = d0.textlength(word + " ", font=f)
        if x + wl > width and x > 0:
            spans.append((line_start, pos))
            line_start, x = pos, 0
        x += wl
        pos += len(word) + 1
    spans.append((line_start, len(text)))
    background = Image.new("RGB", (w, h), (230, 230, 232))
    ImageDraw.Draw(background).rectangle([page_x0, band + round(20 * s), page_x1, h], fill=(255, 255, 255))
    cps = 8  # typed characters a second, from t = 1 s

    def typed(i):
        return max(0, min(len(text), int((i / fps - 1.0) * cps)))

    def render(i):
        n = typed(i)
        img = background.copy()
        d = ImageDraw.Draw(img)
        y = band + round(20 * s) + m
        cx, cy = page_x0 + m, y
        for a, b2 in spans:
            if a >= n:
                break
            seg = text[a:min(b2, n)]
            d.text((page_x0 + m, y), seg, font=f, fill=(20, 20, 20))
            cx, cy = page_x0 + m + d.textlength(seg, font=f), y
            y += lh
            if y > h - lh:
                break
        if int(i / fps * 2) % 2 == 0:  # caret blinks at 1 Hz
            d.rectangle([cx + 1, cy, cx + max(1, round(2 * s)), cy + round(20 * s)], fill=(0, 0, 0))
        barcode_draw(img, i)
        return img

    truth = {"kind": "text", "text": text, "typed": [typed(i) for i in range(frames)], "chars_per_s": cps}
    return render, truth


def wallpaper(w, h, seed):
    rng = np.random.default_rng(seed)
    yy, xx = np.mgrid[0:h, 0:w].astype(np.float32)
    img = np.zeros((h, w, 3), np.float32)
    img[..., 0] = 40 + 60 * yy / h
    img[..., 1] = 60 + 40 * xx / w
    img[..., 2] = 110 + 60 * (1 - yy / h)
    for _ in range(9):
        cx, cy, r = rng.uniform(0, w), rng.uniform(0, h), rng.uniform(0.08, 0.3) * h
        col = rng.uniform(-60, 90, 3)
        blob = np.exp(-(((xx - cx) ** 2 + (yy - cy) ** 2) / (2 * r * r)))
        img += blob[..., None] * col
    return Image.fromarray(np.clip(img, 0, 255).astype(np.uint8))


def text_window(ww, wh, s, seed, title):
    rng = random.Random(seed)
    img = Image.new("RGB", (ww, wh), (250, 250, 250))
    d = ImageDraw.Draw(img)
    tb = round(34 * s)
    d.rectangle([0, 0, ww, tb], fill=(60, 63, 65))
    d.text((round(12 * s), round(8 * s)), title, font=font(FONT_SANS, 15 * s), fill=(230, 230, 230))
    for k, col in enumerate([(237, 106, 94), (245, 191, 79), (98, 197, 84)]):
        cx = ww - round((20 + 24 * k) * s)
        d.ellipse([cx - round(7 * s), tb // 2 - round(7 * s), cx + round(7 * s), tb // 2 + round(7 * s)], fill=col)
    f = font(FONT_SANS, 15 * s)
    y = tb + round(14 * s)
    while y < wh - round(24 * s):
        d.text((round(14 * s), y), " ".join(rng.choice(WORDS) for _ in range(rng.randint(6, 12))), font=f, fill=(25, 25, 25))
        y += round(22 * s)
    d.rectangle([0, 0, ww - 1, wh - 1], outline=(20, 20, 20))
    return img


def make_window_drag(w, h, fps, frames):
    s = h / 1080
    wall = wallpaper(w, h, 4)
    ww, wh = round(820 * s), round(520 * s)
    win = text_window(ww, wh, s, 5, "notes.txt - Editor")
    _, band = barcode_geometry(h)

    def pos(i):
        t = i / fps
        # 2 s still, a Lissajous drag whose speed swells and falls, a 2 s still in the middle.
        if t < 2 or 10 <= t < 12:
            u = 0.0 if t < 2 else 8.0
        elif t < 10:
            u = t - 2
        else:
            u = t - 4
        ph = u * (0.6 + 0.4 * math.sin(u * 0.7))
        x = (w - ww) * (0.5 + 0.45 * math.sin(ph * 1.3))
        y = band + (h - band - wh) * (0.5 + 0.45 * math.sin(ph * 0.9 + 1.0))
        return round(x), round(y)

    def render(i):
        img = wall.copy()
        img.paste(win, pos(i))
        barcode_draw(img, i)
        return img

    return render, {"kind": "motion", "window_size": [ww, wh], "pos": [pos(i) for i in range(frames)]}


def make_motion(w, h, fps, frames):
    s = h / 1080
    rng = np.random.default_rng(6)
    th, tw = h * 2, w * 2
    # Smooth noise texture: random grid upscaled bicubic, two octaves, coloured by a palette.
    def octave(cell):
        g = rng.uniform(0, 1, (th // cell + 2, tw // cell + 2)).astype(np.float32)
        return np.asarray(Image.fromarray((g * 255).astype(np.uint8)).resize((tw, th), Image.BICUBIC), np.float32) / 255
    n = 0.65 * octave(round(160 * s)) + 0.35 * octave(round(24 * s))
    pal = np.stack([40 + 160 * n, 90 + 120 * (1 - abs(n - 0.5) * 2), 30 + 100 * (1 - n)], -1)
    tex = Image.fromarray(np.clip(pal, 0, 255).astype(np.uint8))
    sprites = [(rng.uniform(0, 1), rng.uniform(0, 1), rng.uniform(0.6, 2.4), rng.uniform(0.6, 2.4),
                rng.uniform(18, 70) * s, tuple(int(c) for c in rng.integers(60, 256, 3))) for _ in range(14)]
    fh = font(FONT_BOLD, 26 * s)

    def cam(i):
        t = i / fps
        return (w * 0.5 * (1 + math.sin(t * 0.45)), h * 0.5 * (1 + math.sin(t * 0.31 + 0.5)))

    def render(i):
        t = i / fps
        cx, cy = cam(i)
        img = tex.crop((round(cx), round(cy), round(cx) + w, round(cy) + h))
        d = ImageDraw.Draw(img)
        for (ux, uy, vx, vy, r, col) in sprites:
            x = (ux * w + vx * 220 * s * t) % (w + 2 * r) - r
            y = (uy * h + vy * 160 * s * t) % (h + 2 * r) - r
            d.ellipse([x - r, y - r, x + r, y + r], fill=col, outline=(0, 0, 0), width=max(1, round(3 * s)))
        d.text((w - round(30 * s), round(70 * s)), f"SCORE {i * 37 % 100000:05d}", font=fh, fill=(255, 255, 255),
               anchor="ra", stroke_width=max(1, round(2 * s)), stroke_fill=(0, 0, 0))
        barcode_draw(img, i)
        return img

    return render, {"kind": "motion", "camera": [list(map(round, cam(i))) for i in range(frames)]}


CHECKER = [(115, 82, 68), (194, 150, 130), (98, 122, 157), (87, 108, 67), (133, 128, 177), (103, 189, 170),
           (214, 126, 44), (80, 91, 166), (193, 90, 99), (94, 60, 108), (157, 188, 64), (224, 163, 46),
           (56, 61, 150), (70, 148, 73), (175, 54, 60), (231, 199, 31), (187, 86, 149), (8, 133, 161),
           (243, 243, 242), (200, 200, 200), (160, 160, 160), (122, 122, 121), (85, 85, 85), (52, 52, 52)]


def make_colour_chart(w, h, fps, frames):
    s = h / 1080
    _, band = barcode_geometry(h)
    img = Image.new("RGB", (w, h), (128, 128, 128))
    d = ImageDraw.Draw(img)
    patches = []
    # 6x4 ColorChecker patches on the left 45 % of a 16:9 area anchored at the left.
    pw = round(min(w * 0.45, h * 0.8) / 6)
    x0, y0 = round(40 * s), band + round(30 * s)
    for k, col in enumerate(CHECKER):
        x, y = x0 + (k % 6) * pw, y0 + (k // 6) * pw
        d.rectangle([x + 3, y + 3, x + pw - 3, y + pw - 3], fill=col)
        patches.append({"rect": [x + pw // 4, y + pw // 4, x + 3 * pw // 4, y + 3 * pw // 4], "rgb": list(col)})
    # Grey ramp and hue ramp across the full width, saturated bars.
    ry = y0 + 4 * pw + round(30 * s)
    rh = round(60 * s)
    ramp = np.tile(np.linspace(0, 255, w)[None, :, None], (rh, 1, 3)).astype(np.uint8)
    img.paste(Image.fromarray(ramp), (0, ry))
    hue = np.linspace(0, 1, w)
    h6 = hue * 6
    rgb = np.stack([np.clip(np.abs(h6 - 3) - 1, 0, 1), np.clip(2 - np.abs(h6 - 2), 0, 1),
                    np.clip(2 - np.abs(h6 - 4), 0, 1)], -1)
    rgb = (rgb[None, :, :] * 255).round().astype(np.uint8)
    img.paste(Image.fromarray(np.repeat(rgb, rh, 0)), (0, ry + rh))
    by = ry + 2 * rh + round(20 * s)
    bars = [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 0), (0, 255, 255), (255, 0, 255), (255, 255, 255), (0, 0, 0)]
    bw = w // len(bars)
    for k, col in enumerate(bars):
        d.rectangle([k * bw, by, (k + 1) * bw - 1, by + rh], fill=col)
    # Chroma text: small red on blue and blue on red (fringes show here), and black/white text.
    ty = by + rh + round(20 * s)
    ft = font(FONT_SANS, 14 * s)
    for k, (bg, fg) in enumerate([((0, 0, 200), (230, 0, 0)), ((220, 0, 0), (0, 0, 230)),
                                  ((255, 255, 255), (0, 0, 0)), ((0, 0, 0), (255, 255, 255))]):
        x = round(40 * s) + k * round(w * 0.23)
        d.rectangle([x, ty, x + round(w * 0.21), ty + round(46 * s)], fill=bg)
        d.text((x + round(8 * s), ty + round(14 * s)), "Sharp text 0123 ilI1 |O0o", font=ft, fill=fg)
    # Line gratings (1, 2, 3 px periods) and a circle with a 1-px outline on the right.
    gx = round(w * 0.55)
    gy = y0
    for k, period in enumerate([2, 4, 6]):
        for x in range(0, round(120 * s), period):
            d.line([gx + k * round(140 * s) + x, gy, gx + k * round(140 * s) + x, gy + round(120 * s)],
                   fill=(0, 0, 0) if (x // (period // 2)) % 2 == 0 else (255, 255, 255), width=period // 2)
    r = round(min(h * 0.17, w * 0.1))
    ccx, ccy = round(w * 0.55) + r + round(10 * s), gy + round(160 * s) + r
    d.ellipse([ccx - r, ccy - r, ccx + r, ccy + r], outline=(255, 255, 255), width=1)
    d.ellipse([ccx + r + round(40 * s), ccy - r, ccx + 3 * r + round(40 * s), ccy + r], fill=(250, 250, 250))
    base = img

    def render(i):
        im = base.copy()
        barcode_draw(im, i)
        return im

    truth = {"kind": "still", "patches": patches, "circle": {"center": [ccx, ccy], "r": r},
             "filled_circle": {"center": [ccx + 2 * r + round(40 * s), ccy], "r": r}}
    return render, truth


def make_still(w, h, fps, frames):
    s = h / 1080
    img = wallpaper(w, h, 7)
    img.paste(text_window(round(900 * s), round(640 * s), s, 8, "report.odt - Writer"), (round(120 * s), round(120 * s)))
    img.paste(text_window(round(700 * s), round(480 * s), s, 9, "terminal"), (round(w - 820 * s), round(h - 600 * s)))
    barcode_draw(img, 0)

    def render(i):
        return img  # the barcode stays 0: a still screen sends identical frames

    return render, {"kind": "still", "barcode_fixed": 0}


FLASH_INTERVALS = [2.0, 2.3, 1.7, 2.6, 1.9]


def flash_times(secs):
    t, k, out = 1.0, 0, []
    while t < secs - 0.5:
        out.append(round(t, 6))
        t += FLASH_INTERVALS[k % len(FLASH_INTERVALS)]
        k += 1
    return out


def make_flash_beep(w, h, fps, frames):
    times = flash_times(frames / fps)
    flash_frames = sorted({math.ceil(t * fps - 1e-9) for t in times})
    black = Image.new("RGB", (w, h), (0, 0, 0))
    white = Image.new("RGB", (w, h), (255, 255, 255))
    flash_set = set(flash_frames)

    def render(i):
        img = (white if i in flash_set else black).copy()
        barcode_draw(img, i)
        return img

    truth = {"kind": "sync", "flash_frames": flash_frames, "flash_frame_times": [f / fps for f in flash_frames],
             "audio": f"audio/flash-beep-{fps}.wav", "beep_hz": 1000, "beep_ms": 50,
             "note": "each beep starts at its flash frame's start time (frame / fps), so 0 ms offset is in sync"}
    return render, truth


SCENES = {
    # name: (maker, [(w, h, fps), ...])
    "code-scroll": (make_code_scroll, [(1920, 1080, 30), (3840, 2160, 30)]),
    "slides": (make_slides, [(1920, 1080, 30)]),
    "doc-typing": (make_doc_typing, [(1920, 1080, 30)]),
    "window-drag": (make_window_drag, [(1920, 1080, 60)]),
    "motion": (make_motion, [(1920, 1080, 60)]),
    "colour-chart": (make_colour_chart, [(1920, 1080, 30), (1920, 1200, 30), (2560, 1080, 30), (3840, 2160, 30)]),
    "still": (make_still, [(1920, 1080, 30)]),
    "flash-beep": (make_flash_beep, [(1920, 1080, 30), (1920, 1080, 60)]),
}


# ---------------------------------------------------------------------------------------------------------------
# Audio


def write_wav(path, stereo):
    pcm = (np.clip(stereo, -1, 1) * 32767).round().astype("<i2")
    with wave.open(path, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(AUDIO_RATE)
        wf.writeframes(pcm.tobytes())


def beep_track(secs, fps):
    """Beeps that start exactly at each flash frame's start time (frame / fps)."""
    n = int(secs * AUDIO_RATE)
    out = np.zeros((n, 2), np.float32)
    bl = int(0.05 * AUDIO_RATE)
    ramp = int(0.002 * AUDIO_RATE)
    env = np.ones(bl, np.float32)
    env[:ramp] = 0.5 - 0.5 * np.cos(np.linspace(0, math.pi, ramp))
    env[-ramp:] = env[:ramp][::-1]
    tone = 0.5 * np.sin(2 * math.pi * 1000 * np.arange(bl) / AUDIO_RATE) * env
    for t in flash_times(secs):
        a = round(math.ceil(t * fps - 1e-9) / fps * AUDIO_RATE)
        out[a:a + bl, 0] += tone[: max(0, min(bl, n - a))]
        out[a:a + bl, 1] += tone[: max(0, min(bl, n - a))]
    return out


def stereo_test(secs):
    """0-4 s left-only 440 Hz, 4-8 s right-only 660 Hz, 8-14 s different chords per side, 14-20 s alternating
    L/R transients every 250 ms over a log sweep 100 Hz-16 kHz in both channels."""
    n = int(secs * AUDIO_RATE)
    t = np.arange(n) / AUDIO_RATE
    out = np.zeros((n, 2), np.float32)
    seg = lambda a, b: (t >= a) & (t < b)
    out[seg(0, 4), 0] = 0.4 * np.sin(2 * math.pi * 440 * t[seg(0, 4)])
    out[seg(4, 8), 1] = 0.4 * np.sin(2 * math.pi * 660 * t[seg(4, 8)])
    m = seg(8, 14)
    for f0, ch in [(261.63, 0), (329.63, 0), (392.0, 0), (220.0, 1), (277.18, 1), (329.63, 1)]:
        for hmul, amp in [(1, 0.12), (2, 0.05), (3, 0.025)]:
            out[m, ch] += amp * np.sin(2 * math.pi * f0 * hmul * t[m]) * (0.6 + 0.4 * np.sin(2 * math.pi * 0.5 * t[m]))
    m = seg(14, 20)
    tt = t[m] - 14
    sweep = 0.2 * np.sin(2 * math.pi * 100 * 6 * (np.power(160.0, tt / 6) - 1) / math.log(160.0))
    out[m, 0] += sweep
    out[m, 1] += sweep
    rng = np.random.default_rng(10)
    for k in range(24):
        a = int((14 + k * 0.25) * AUDIO_RATE)
        burst = rng.uniform(-0.7, 0.7, 240) * np.exp(-np.arange(240) / 40)
        out[a:a + 240, k % 2] += burst
    return out


# ---------------------------------------------------------------------------------------------------------------


def sha256(path):
    hsh = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            hsh.update(chunk)
    return hsh.hexdigest()


def build(out_dir, only, secs, size=None):
    os.makedirs(os.path.join(out_dir, "audio"), exist_ok=True)
    files = {}
    for name, (maker, sizes) in SCENES.items():
        if only and name not in only:
            continue
        for (w, h, fps) in [size] if size else sizes:
            frames = int(secs * fps)
            sub = os.path.join(out_dir, f"{name}-{w}x{h}-{fps}")
            os.makedirs(sub, exist_ok=True)
            render, truth = maker(w, h, fps, frames)
            truth.update({"scene": name, "width": w, "height": h, "fps": fps, "frames": frames,
                          "barcode": {"block": barcode_geometry(h)[0], "band": barcode_geometry(h)[1]}})
            video = os.path.join(sub, "video.mkv")
            ff = subprocess.Popen(
                ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24",
                 "-s", f"{w}x{h}", "-r", str(fps), "-i", "-", "-c:v", "ffv1", "-level", "3", "-g", "1",
                 "-slices", "16", "-slicecrc", "1", "-pix_fmt", "bgr0", video],
                stdin=subprocess.PIPE)
            for i in range(frames):
                img = render(i)
                if i % 97 == 0 and truth["kind"] != "still":
                    got = barcode_read(np.asarray(img), w, h)
                    if got != i:
                        sys.exit(f"{name} {w}x{h}: barcode reads {got} for frame {i}")
                ff.stdin.write(img.tobytes())
            ff.stdin.close()
            if ff.wait() != 0:
                sys.exit(f"ffmpeg failed for {sub}")
            with open(os.path.join(sub, "truth.json"), "w") as fh:
                json.dump(truth, fh)
            for f in ("video.mkv", "truth.json"):
                files[os.path.relpath(os.path.join(sub, f), out_dir)] = sha256(os.path.join(sub, f))
            print(f"{name} {w}x{h}@{fps}: {frames} frames, {os.path.getsize(video) / 1e6:.0f} MB", flush=True)
    if not only or "flash-beep" in only:
        for fps in sorted({f for (_, _, f) in SCENES["flash-beep"][1]}):
            p = os.path.join(out_dir, "audio", f"flash-beep-{fps}.wav")
            write_wav(p, beep_track(secs, fps))
            files[os.path.relpath(p, out_dir)] = sha256(p)
    p = os.path.join(out_dir, "audio", "stereo-test.wav")
    write_wav(p, stereo_test(max(secs, 20)))
    files[os.path.relpath(p, out_dir)] = sha256(p)
    manifest_path = os.path.join(out_dir, "manifest.json")
    old = json.load(open(manifest_path)) if os.path.exists(manifest_path) else {"files": {}}
    old["files"].update(files)
    old.update({"secs": secs, "pillow": Image.__version__, "numpy": np.__version__,
                "fonts": {p: sha256(p) for p in (FONT_MONO, FONT_SANS, FONT_BOLD)},
                "script": sha256(os.path.abspath(__file__))})
    with open(manifest_path, "w") as fh:
        json.dump(old, fh, indent=1)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = ap.add_subparsers(dest="cmd", required=True)
    b = sp.add_parser("build")
    b.add_argument("out")
    b.add_argument("--only", nargs="*")
    b.add_argument("--secs", type=float, default=20)
    b.add_argument("--size", default=None, help="WxH@FPS: draw the scenes at this size instead of the table's")
    sp.add_parser("list")
    r = sp.add_parser("read")
    r.add_argument("png")
    r.add_argument("--src", default=None, help="the scene's size WxH (default: the picture's own)")
    a = ap.parse_args()
    if a.cmd == "build":
        size = None
        if a.size:
            dims, fps = a.size.split("@")
            w, h = dims.lower().split("x")
            size = (int(w), int(h), int(fps))
        build(a.out, a.only, a.secs, size)
    elif a.cmd == "list":
        for name, (_, sizes) in SCENES.items():
            print(name, " ".join(f"{w}x{h}@{f}" for w, h, f in sizes))
    else:
        arr = np.asarray(Image.open(a.png).convert("RGB"))
        sw, sh = (map(int, a.src.split("x")) if a.src else (arr.shape[1], arr.shape[0]))
        print(barcode_read(arr, sw, sh))


if __name__ == "__main__":
    main()
