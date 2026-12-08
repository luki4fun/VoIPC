#!/usr/bin/env python3
"""Share bench (B3): negative controls. Each injects a known defect and checks that the bench's
metric for it moves past that metric's floor (the run-to-run spread, FLOORS below), the right way.
A control the bench does not catch is a bench bug.

    controls.py picture [--base B1-RUN] [--only NAME ...] [--jobs 6]   offline picture (B1), ~5 min
    controls.py live [--base B2-RUN] [--only NAME ...]                 live lanes (B2), ~1 min a control
    controls.py offline [--base B2-RUN]                                scorer-only controls, seconds
    controls.py report                                                 the table, from what ran
    controls.py all                                                    picture, live, offline, report

Writes target/share-q/out/B3-controls/{picture,live,offline}/<control>/ and results.json there,
and B3-controls/controls.md (control -> metric -> expected -> base -> measured -> delta -> floor ->
caught). Picture controls compare against the same row of a B1 quick run (--base, a run name under
out/: default B1-B3spread1) or against another control (the `null` round trip, the stretched
16:10 row); live ones against the same row of a B2 quick run (default B2-quick-B3base).

How each defect gets in (none touches product code):
- picture: video_bench's control flags (--rate-scale, --drop-every, --wire-cap: the sharer's rate,
  a capture glitch, the wire's cap), or tamper.py between the bench and the scorer (chroma shift,
  chroma blur, a BT.601 picture read as BT.709, a viewer that keeps the source's shape).
- live: lane_browser.sh's knobs: the delay100 profile, JUDDER_MS and STALL_MS (alice's page),
  AV_OFFSET_MS and MONO (the scene's sound), the burst profile with sound (300 ms of lost packets).
- offline: bob's recording replaced by alice's own (a perfect stereo transport, and its mono
  downmix): the stereo metric must pass the first and fail the second.
"""

import argparse
import concurrent.futures as cf
import json
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import picture_matrix as pm  # noqa: E402

SQ = pm.SQ
OUT = os.path.join(SQ, "out", "B3-controls")
PY = pm.PY
LOCK = os.path.abspath(os.path.join(HERE, "..", "..", "target", "heavy.lock"))
CS = "code-scroll-1920x1080-30"
MO = "motion-1920x1080-60"
CC = "colour-chart-1920x1080-30"
CC1610 = "colour-chart-1920x1200-30"
FB = "flash-beep-1920x1080-30"

# Floors: the smallest difference that means something, per metric (bench-B3.md "## Floors": the
# run-to-run spread of the noisiest encoder or lane row, at least the metric's resolution).
FLOORS = {
    # picture (B1): libx264's spread over identical runs (NVENC and VAAPI are bit-exact), or the resolution
    "vmaf_nat": 0.75, "vmaf_dec": 0.75, "vmaf_ideal_dec": 0.75, "psnr_y": 0.2, "psnr_cb": 0.2, "psnr_cr": 0.2,
    "ssim_y": 0.001, "ssim_u": 0.001, "ssim_v": 0.001, "cer_nat": 0.008, "cer_colour": 0.01, "de00_nat": 0.05,
    "cer_moving": 0.001, "geom_err": 0.005, "kbps": 50.0, "over_cap": 0.5, "held": 0.5, "vmaf_held_gap": 2.0,
    # live (B2): the spread of three runs of clean/capped x code/motion; the controls run on clean rows
    # (capped: latency p50 22, p95 15, freezes 2, longest 170)
    "lat_p50": 2.0, "lat_p95": 2.0, "freeze_count": 0.5, "freeze_longest": 170.0, "jit_step_sd": 1.0,
    "src_jit_step_sd": 3.0, "av_view": 25.0, "av_src": 25.0, "av_added": 25.0, "dropout_ms": 20.0,
    "dropouts": 0.5, "clicks": 0.5, "source_stereo": 0.5, "kept": 0.5,
}


def g(d, *path):
    for p in path:
        if not isinstance(d, dict) or p not in d or d[p] is None:
            return None
        d = d[p]
    return d


# ── Picture (B1) ─────────────────────────────────────────────────────────────────────────

def pic_metrics(rec):
    """The numbers the picture controls read from one row's record (picture_matrix.run_row)."""
    if not rec or "error" in rec:
        return {}
    nat = lambda *p: g(rec, "stream", "views", "native", *p)  # noqa: E731
    by = g(rec, "stills", "native", "cer_truth_by") or {}
    col = [by[k] for k in ("red-on-blue", "blue-on-red") if k in by]
    circle = g(rec, "stills", "decoded", "circle_aspect")
    fr = rec.get("fresh") or {}
    m = {
        "vmaf_nat": nat("vmaf_app", "mean"), "vmaf_dec": g(rec, "stream", "views", "decoded", "vmaf_app", "mean"),
        "vmaf_ideal_dec": g(rec, "stream", "views", "decoded", "vmaf_ideal", "mean"),
        "psnr_y": nat("psnr_app", "y", "mean"), "psnr_cb": nat("psnr_app", "cb", "mean"),
        "psnr_cr": nat("psnr_app", "cr", "mean"), "ssim_y": nat("ssim_app", "y", "mean"),
        "ssim_u": nat("ssim_app", "u", "mean"), "ssim_v": nat("ssim_app", "v", "mean"),
        "cer_nat": g(rec, "stills", "native", "cer_truth"), "cer_colour": sum(col) / len(col) if col else None,
        "cer_moving": g(rec, "stills", "native_moving", "cer_truth"),
        "de00_nat": g(rec, "stills", "native", "de2000_mean"),
        "geom_err": abs(circle - 1) if circle is not None else None,
        "kbps": g(rec, "bench", "actual_kbps"), "over_cap": g(rec, "bench", "over_cap"),
        "held": fr.get("held_instants"),
        # a held frame against the fresh ones, in the per-frame file
        "vmaf_held_gap": (fr["native_vmaf_fresh"] - fr["native_vmaf_held"])
        if fr.get("native_vmaf_held") is not None and fr.get("native_vmaf_fresh") is not None else 0.0,
    }
    return m


def P(name, src, preset, fps, level, enc, base, checks, extra=None, tamper=None, shape=None, why=""):
    r = pm.row(src, preset, fps, level, enc)
    r["id"] = name
    r["bench_extra"] = extra or []
    if tamper:
        r["tamper"] = tamper
    if shape:
        r["shape"] = shape
    return {"name": name, "row": r, "base": base, "checks": checks, "why": why,
            "base_row": pm.row(src, preset, fps, level, enc)["id"]}


SAME = "same"
PICTURE = [
    P("x264-code", CS, 1080, 30, 0, "libx264", "run", [("vmaf_nat", SAME), ("cer_nat", SAME)],
      why="the plain row, run with the controls: the base of the rate controls for OCR while text moves"),
    P("half-rate-x264", CS, 1080, 30, 0, "libx264", "ctl:x264-code",
      [("kbps", "down"), ("vmaf_nat", "down"), ("cer_nat", "info"), ("cer_moving", "up")], ["--rate-scale", "0.5"],
      why="every level's bitrate halved (code-scroll 1080p30 L0: 5000 -> 2500 kbps)"),
    P("quarter-rate-x264", CS, 1080, 30, 0, "libx264", "ctl:x264-code",
      [("kbps", "down"), ("vmaf_nat", "down"), ("cer_nat", "info"), ("cer_moving", "up")], ["--rate-scale", "0.25"],
      why="a quarter of the bitrate, in case OCR does not move at a half"),
    P("nvenc-code-720", CS, 720, 30, 0, "h264_nvenc", "run", [("vmaf_nat", SAME), ("cer_nat", SAME)],
      why="the plain row, run with the controls (NVENC is bit-exact: its OCR has no spread)"),
    P("half-rate-nvenc-720", CS, 720, 30, 0, "h264_nvenc", "ctl:nvenc-code-720",
      [("kbps", "down"), ("vmaf_nat", "down"), ("cer_nat", "info"), ("cer_moving", "up")], ["--rate-scale", "0.5"],
      why="code-scroll 720p30 L0 at half the rate (3000 -> 1500 kbps; NVENC spends 1427 at full rate)"),
    P("half-rate-nvenc-motion", MO, 1080, 60, 0, "h264_nvenc", "run",
      [("kbps", "down"), ("vmaf_nat", "down")], ["--rate-scale", "0.5"],
      why="motion 1080p60 L0 (7500 -> 3750 kbps), NVENC (bit-exact, spread 0)"),
    P("null", CC, 1080, 30, 0, "h264_nvenc", "run",
      [("psnr_y", SAME), ("psnr_cb", SAME), ("de00_nat", SAME), ("cer_colour", SAME)], tamper="null",
      why="RGB -> YCbCr -> RGB with nothing changed: what the tamper's own round trip costs"),
    P("chroma-shift", CC, 1080, 30, 0, "h264_nvenc", "ctl:null",
      [("psnr_cb", "down"), ("psnr_cr", "down"), ("ssim_u", "down"), ("ssim_v", "down"), ("cer_colour", "up"),
       ("psnr_y", SAME), ("ssim_y", SAME)], tamper="chroma-shift",
      why="Cb/Cr moved 2 px right in the viewer's picture"),
    P("chroma-blur", CC, 1080, 30, 0, "h264_nvenc", "ctl:null",
      [("psnr_cb", "down"), ("psnr_cr", "down"), ("ssim_u", "down"), ("ssim_v", "down"), ("cer_colour", "up"),
       ("psnr_y", SAME), ("ssim_y", SAME)], tamper="chroma-blur",
      why="Cb/Cr blurred 5x5 in the viewer's picture"),
    P("matrix-601-as-709", CC, 1080, 30, 0, "h264_nvenc", "ctl:null",
      [("de00_nat", "up")], tamper="matrix", why="the picture made with BT.601 and read as BT.709"),
    P("stretch-16x10", CC1610, 1080, 30, 0, "h264_nvenc", "run:" + pm.row(CC, 1080, 30, 0, "h264_nvenc")["id"],
      [("geom_err", "up")], why="a 16:10 source stretched into the 16:9 preset (the app today) against a 16:9 source"),
    P("kept-16x10", CC1610, 1080, 30, 0, "h264_nvenc", "ctl:stretch-16x10",
      [("geom_err", "down"), ("vmaf_ideal_dec", "up")], tamper="unstretch", shape="fit",
      why="the same 16:10 source shown with its shape kept (letterboxed), scored with --shape fit"),
    P("drop-1-in-30", CS, 1080, 30, 0, "h264_nvenc", "run",
      [("held", "up")], ["--drop-every", "30"], why="one captured frame in 30 never reaches the encoder"),
    P("drop-1-in-30-motion", MO, 1080, 60, 0, "h264_nvenc", "run",
      [("held", "up"), ("vmaf_held_gap", "up")], ["--drop-every", "30"],
      why="the same on motion 1080p60, where a repeat also costs picture"),
    P("over-cap", CS, 1080, 30, 0, "h264_nvenc", "run",
      [("over_cap", "up"), ("vmaf_nat", "down")], ["--wire-cap", "60000"],
      why="the wire's cap lowered to 60,000 bytes: the keyframes (109-117 KB) go over it"),
]


def locked(argv):
    """Re-run this command under the heavy lock (and wait for memory first)."""
    if os.environ.get("B3_LOCKED") == "1":
        return
    while int(open("/proc/meminfo").read().split("MemAvailable:")[1].split()[0]) < 8 * 1048576:
        print("controls: MemAvailable below 8 GiB, waiting", flush=True)
        time.sleep(30)
    env = dict(os.environ, B3_LOCKED="1", TMPDIR=os.path.join(SQ, "tmp"))
    sys.exit(subprocess.call(["flock", LOCK, PY, "-I", os.path.abspath(__file__)] + argv, env=env))


def cmd_picture(a):
    locked(sys.argv[1:])
    subprocess.run(["cargo", "build", "--release", "--offline", "-p", "voipc-share", "--example", "video_bench"],
                   cwd=os.path.abspath(os.path.join(HERE, "..", "..")), check=True)
    out = os.path.join(OUT, "picture")
    os.makedirs(out, exist_ok=True)
    todo = [c for c in PICTURE if not a.only or c["name"] in a.only]
    print(f"picture controls: {len(todo)} rows -> {out}", flush=True)
    res_path = os.path.join(out, "results.json")
    results = json.load(open(res_path)) if os.path.exists(res_path) else {}

    def go(c):
        rec = pm.run_row(c["row"], out, 0, 4)
        results[c["name"]] = {"rec": rec, "metrics": pic_metrics(rec)}
        print(f"  {c['name']}: {'ERROR ' + rec['error'][:300] if 'error' in rec else 'ok'}", flush=True)

    with cf.ThreadPoolExecutor(a.jobs) as ex:
        list(ex.map(go, todo))
    shutil.rmtree(os.path.join(out, "_refcache"), ignore_errors=True)
    # Bases from the B1 run
    base_dir = os.path.join(SQ, "out", a.base)
    for c in PICTURE:
        if c["name"] not in results:
            continue
        b = c["base"]
        bid = b[4:] if b.startswith("run:") else c["base_row"] if b == "run" else None
        if bid:
            p = os.path.join(base_dir, bid, "row.json")
            results[c["name"]]["base"] = {"from": f"{a.base}/{bid}",
                                          "metrics": pic_metrics(json.load(open(p))) if os.path.exists(p) else {}}
    json.dump(results, open(res_path, "w"), indent=1)


# ── Live (B2) ────────────────────────────────────────────────────────────────────────────

def live_metrics(run):
    t = json.load(open(os.path.join(run, "timing.json"))) if os.path.exists(os.path.join(run, "timing.json")) else {}
    s = json.load(open(os.path.join(run, "sound.json"))) if os.path.exists(os.path.join(run, "sound.json")) else {}
    v = (t.get("viewers") or [{}])[0]
    sh = t.get("sharer") or {}
    return {
        "lat_p50": g(v, "latency_ms", "p50"), "lat_p95": g(v, "latency_ms", "p95"), "ttff": v.get("ttff_ms"),
        "freeze_count": g(v, "freezes_200", "count"), "freeze_longest": g(v, "freezes_200", "longest_ms"),
        "jit_step_sd": g(v, "content_jitter_ms", "step_sd"), "jit_spread": g(v, "content_jitter_ms", "spread_p5_p95"),
        "src_jit_step_sd": g(sh, "content_jitter_ms", "step_sd"), "cadence_sd": g(v, "cadence_ms", "stdev"),
        "fps_drawn": v.get("fps_drawn"),
        "av_view": g(s, "av", "av_view_ms", "p50"), "av_src": g(s, "av", "av_src_ms", "p50"),
        "av_added": g(s, "av", "av_added_ms", "p50"), "audio_lat": g(s, "audio_latency_ms", "p50"),
        "dropouts": s.get("dropouts"), "dropout_ms": s.get("dropout_ms"), "clicks": s.get("clicks"),
        "source_stereo": g(s, "stereo", "source_stereo"), "kept": g(s, "stereo", "kept"),
        "sep_left": g(s, "stereo", "sep_left_db"), "source_sep_left": g(s, "stereo", "source_sep_left_db"),
    }


def L(name, profile, scene, env, base, checks, why):
    return {"name": name, "profile": profile, "scene": scene, "env": env, "base": base, "checks": checks, "why": why}


LIVE = [
    L("delay100", "delay100", CS, {}, "clean-code", [("lat_p50", "up", 200), ("lat_p95", "up")],
      "netem delay 100 ms on the relay's port: both hops cross it, so +200 ms glass to glass"),
    L("stall500", "clean", CS, {"STALL_MS": "500", "STALL_AT_MS": "10000"}, "clean-code",
      [("freeze_count", "up", 1), ("freeze_longest", "up", 500)],
      "alice's page busy for 500 ms, 10 s after her first frame: one freeze of about 500 ms"),
    L("judder", "clean", CS, {"JUDDER_MS": "13"}, "clean-code",
      [("src_jit_step_sd", "up", 13), ("jit_step_sd", "up"), ("lat_p50", SAME)],
      "every other frame handed over 13 ms late: capture intervals 20/46 ms, mean 33.3"),
    L("av120", "clean", FB, {"AV_OFFSET_MS": "120"}, "clean-av",
      [("av_view", "up", 120), ("av_src", "up", 120), ("av_added", SAME)],
      "the flash-beep scene's sound 120 ms late at the source"),
    L("burst-sound", "burst", CS, {"SOUND": "stereo-test"}, "clean-stereo",
      [("dropouts", "up"), ("dropout_ms", "up")],
      "300 ms of 100 % packet loss mid-run, with the share's sound on: lost share-sound packets"),
    L("mono", "clean", CS, {"SOUND": "stereo-test", "MONO": "1"}, "clean-stereo",
      [("source_stereo", "false"), ("kept", "false")], "stereo-test.wav downmixed to mono at the source"),
]


def cmd_live(a):
    out = os.path.join(OUT, "live")
    os.makedirs(out, exist_ok=True)
    res_path = os.path.join(out, "results.json")
    results = json.load(open(res_path)) if os.path.exists(res_path) else {}
    for c in LIVE:
        if a.only and c["name"] not in a.only:
            continue
        run = os.path.join(out, c["name"])
        env = dict(os.environ, **c["env"])
        print(f"live control {c['name']}: {c['profile']} {c['scene']} {c['env']}", flush=True)
        with open(run + ".log", "w") as lf:
            st = subprocess.call([os.path.join(HERE, "lane_browser.sh"), c["profile"], c["scene"], run], env=env,
                                 stdout=lf, stderr=subprocess.STDOUT)
        results[c["name"]] = {"exit": st, "metrics": live_metrics(run)}
    base_dir = os.path.join(SQ, "out", a.base)
    for c in LIVE:
        if c["name"] in results:
            results[c["name"]]["base"] = {"from": f"{a.base}/{c['base']}",
                                          "metrics": live_metrics(os.path.join(base_dir, c["base"]))}
    json.dump(results, open(res_path, "w"), indent=1)


# ── Offline (scorer only) ────────────────────────────────────────────────────────────────

def cmd_offline(a):
    """bob's recording replaced by alice's, as a lossless stereo share would give it (70 ms later),
    and by its mono downmix: score_sound must call the first kept and the second not."""
    import numpy as np
    import score_sound as ss
    out = os.path.join(OUT, "offline")
    os.makedirs(out, exist_ok=True)
    src_run = os.path.join(SQ, "out", a.base, "clean-stereo")
    results = {}
    for name, mono in (("stereo-perfect", False), ("stereo-perfect-mono", True)):
        run = os.path.join(out, name)
        shutil.rmtree(run, ignore_errors=True)
        shutil.copytree(src_run, run)
        src = ss.load_rec(run, "alice", "share-in")
        info = json.load(open(os.path.join(run, "bob", "info.json")))
        k = next(i for i, c in enumerate(info["ctx"]) if c.get("what") == "mixer-out")
        dst = ss.load_rec(run, "bob", "mixer-out")
        grid = np.arange(0, len(src["x"]), 480)
        eg = src["epoch"](grid)
        tb = dst["epoch"](np.arange(len(dst["x"]))) - 70.0
        # one constant sample offset (the clocks' median), so the copy has no skipped or repeated
        # sample: a lossless transport, 70 ms late
        j = np.arange(len(dst["x"]))
        off = int(np.median(np.interp(tb, eg, grid) - j))
        ia = j + off
        x = src["x"][np.clip(ia, 0, len(src["x"]) - 1)].copy()
        x[(ia < 0) | (ia >= len(src["x"]))] = 0
        if mono:
            x[:] = x.mean(axis=1, keepdims=True)
        chunks = [c for c in info["rec"] if c["node"] == k]
        f0 = chunks[0]["frame"]
        raw = np.zeros((sum(c["n"] for c in chunks), 2), np.float32)
        o = 0
        for c in chunks:
            s0 = c["frame"] - f0
            raw[o:o + c["n"]] = x[s0:s0 + c["n"]]
            o += c["n"]
        raw.astype("<f4").tofile(os.path.join(run, "bob", f"rec-{k}.f32"))
        subprocess.run([PY, "-I", os.path.join(HERE, "score_sound.py"), run, "--quiet"], check=False)
        results[name] = {"metrics": live_metrics(run)}
        for side in ("alice", "bob"):
            for f in os.listdir(os.path.join(run, side)):
                if f.endswith(".f32"):
                    os.unlink(os.path.join(run, side, f))
    json.dump(results, open(os.path.join(out, "results.json"), "w"), indent=1)


# ── Report ───────────────────────────────────────────────────────────────────────────────

def judge(metric, how, base, val, expect=None):
    """(delta, floor, caught, note)."""
    floor = FLOORS.get(metric, 0.0)
    if how == "info":
        d = None if base is None or val is None else float(val) - float(base)
        return d, floor, None, "shown, not judged"
    if how in ("true", "false"):
        want = how == "true"
        return None, None, val is want, ""
    if base is None or val is None:
        return None, floor, False, "missing"
    d = float(val) - float(base)
    if how == SAME:
        return d, floor, abs(d) <= floor, "stays within its floor"
    ok = d > floor if how == "up" else d < -floor
    note = ""
    if expect is not None:
        # a size was predicted: the delta must land within the floor (at least 20 % of it) of it
        tol = max(floor, 0.2 * abs(expect))
        ok = ok and abs(abs(d) - abs(expect)) <= tol
        note = f"expected {'+' if how == 'up' else '-'}{expect} +-{tol:g}"
    return d, floor, ok, note


def fmt(v, nd=3):
    if v is None:
        return "-"
    if isinstance(v, bool):
        return str(v).lower()
    if isinstance(v, (int, float)):
        return f"{v:.{nd}g}" if abs(v) < 1 and v != 0 else f"{v:.1f}" if abs(v) < 1000 else f"{v:.0f}"
    return str(v)


def cmd_report(a):
    lines = ["| control | metric | expected | base | control | delta | floor | caught |", "|---|---|---|---|---|---|---|---|"]
    caught = total = 0
    pres = json.load(open(os.path.join(OUT, "picture", "results.json"))) if os.path.exists(
        os.path.join(OUT, "picture", "results.json")) else {}
    for c in PICTURE:
        r = pres.get(c["name"])
        if not r:
            continue
        b = c["base"]
        bm = pres.get(b[4:], {}).get("metrics", {}) if b.startswith("ctl:") else (r.get("base") or {}).get("metrics", {})
        for chk in c["checks"]:
            metric, how = chk[0], chk[1]
            d, fl, ok, note = judge(metric, how, bm.get(metric), r["metrics"].get(metric), chk[2] if len(chk) > 2 else None)
            total += ok is not None
            caught += bool(ok)
            verdict = "-" if ok is None else "yes" if ok else "**NO**"
            lines.append(f"| {c['name']} | {metric} | {how} {note} | {fmt(bm.get(metric))} | {fmt(r['metrics'].get(metric))} "
                         f"| {fmt(d)} | {fmt(fl)} | {verdict} |")
    lres = json.load(open(os.path.join(OUT, "live", "results.json"))) if os.path.exists(
        os.path.join(OUT, "live", "results.json")) else {}
    for c in LIVE:
        r = lres.get(c["name"])
        if not r:
            continue
        bm = (r.get("base") or {}).get("metrics", {})
        for chk in c["checks"]:
            metric, how = chk[0], chk[1]
            d, fl, ok, note = judge(metric, how, bm.get(metric), r["metrics"].get(metric), chk[2] if len(chk) > 2 else None)
            total += ok is not None
            caught += bool(ok)
            verdict = "-" if ok is None else "yes" if ok else "**NO**"
            lines.append(f"| {c['name']} | {metric} | {how} {note} | {fmt(bm.get(metric))} | {fmt(r['metrics'].get(metric))} "
                         f"| {fmt(d)} | {fmt(fl)} | {verdict} |")
    ores = json.load(open(os.path.join(OUT, "offline", "results.json"))) if os.path.exists(
        os.path.join(OUT, "offline", "results.json")) else {}
    for name, want in (("stereo-perfect", True), ("stereo-perfect-mono", False)):
        if name in ores:
            m = ores[name]["metrics"]
            ok = m.get("kept") is want
            total += 1
            caught += ok
            lines.append(f"| {name} (offline) | kept | {str(want).lower()} | - | {fmt(m.get('kept'))} (L/R {fmt(m.get('sep_left'))} dB) "
                         f"| - | - | {'yes' if ok else '**NO**'} |")
    text = "\n".join(lines) + f"\n\n{caught} of {total} checks caught.\n"
    open(os.path.join(OUT, "controls.md"), "w").write(text)
    print(text)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("cmd", choices=["picture", "live", "offline", "report", "all"])
    ap.add_argument("--base", default=None)
    ap.add_argument("--only", nargs="*", default=[])
    ap.add_argument("--jobs", type=int, default=6)
    a = ap.parse_args()
    os.environ.setdefault("TMPDIR", os.path.join(SQ, "tmp"))
    if a.cmd in ("picture", "all"):
        a.base = a.base or "B1-B3spread1"
        if a.cmd == "all":
            subprocess.call([PY, "-I", os.path.abspath(__file__), "picture", "--base", a.base])
        else:
            cmd_picture(a)
    if a.cmd in ("live", "all"):
        a.base = (a.base if a.cmd == "live" else None) or "B2-quick-B3base"
        cmd_live(a)
    if a.cmd in ("offline", "all"):
        a.base = (a.base if a.cmd == "offline" else None) or "B2-quick-B3base"
        cmd_offline(a)
    if a.cmd in ("report", "all"):
        cmd_report(a)


if __name__ == "__main__":
    main()
