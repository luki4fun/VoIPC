#!/usr/bin/env python3
"""Share bench, offline picture matrix (B1): runs scenes through voipc-share's `video_bench` example and scores
what a viewer gets with score_picture.py. Start it through run_picture.sh (heavy lock, TMPDIR, build).

    picture_matrix.py quick|full|look|rows OUT_NAME [--jobs 6] [--only SUBSTR ...] [--frames N]
                      [--bench PATH] [--retry 1]

  quick  every scene at its natural size into 1080p30 and 720p30 (1080p60 + 720p30 for motion and window-drag),
         levels 0 and 3, libx264 + h264_nvenc + h264_vaapi, both views (decoded, native)
  full   adds 480p30, levels 1 and 2, colour-chart 4K / 16:10 / ultrawide and code-scroll 4K into every preset,
         the walk rows (the ladder stepped at fixed times) and the film (its decode is the reference)
  look   6 telling rows with a side-by-side clip (as-app reference | native view) under target/share-q/look/
  rows   only the rows whose id contains every --only substring (from the full matrix)

Writes OUT/<row>/ (bench.json, frames.csv, timeline.csv, stream.json, stills.json, per-frame metric files,
2 PNGs) and OUT/rows.jsonl, OUT/table.md, OUT/table.csv, with OUT = target/share-q/out/B1-<OUT_NAME>.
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
SQ = os.environ.get("SHARE_Q_DIR") or os.path.abspath(os.path.join(HERE, "..", "..", "target", "share-q"))
SCENES = os.path.join(SQ, "assets/scenes")
FILM = os.path.join(SQ, "assets/film/bbb-150s-20s.mp4")
BENCH = os.path.abspath(os.path.join(HERE, "..", "..", "target", "release", "examples", "video_bench"))
PY = os.path.join(SQ, "venv/bin/python")
SCORER = os.path.join(HERE, "score_picture.py")
TAMPER = os.path.join(HERE, "tamper.py")
ENCODERS = ["libx264", "h264_nvenc", "h264_vaapi"]
NATURAL = ["code-scroll-1920x1080-30", "slides-1920x1080-30", "doc-typing-1920x1080-30",
           "colour-chart-1920x1080-30", "still-1920x1080-30", "flash-beep-1920x1080-30",
           "motion-1920x1080-60", "window-drag-1920x1080-60"]
EXTRA = ["colour-chart-1920x1200-30", "colour-chart-2560x1080-30", "colour-chart-3840x2160-30",
         "code-scroll-3840x2160-30"]
# The app's ladder walked at fixed times: start level 1, the first climb after 5 s with no loss, then a step down
# every 3 s (the step-down hold) to the last rung (screenshare/mod.rs:315-375).
WALK = "0:1,5:0,9:1,12:2,15:3"
# Still frames for OCR, colour and shape: two just after a periodic IDR and two at the end of a GOP
# (IDRs every 4 s from 0 s; code-scroll is at rest at these times).
STILL_SECS = [4.5, 7.9, 12.5, 15.9]
KEEP_PNG_SECS = 7.9
TEXT = ("code-scroll", "slides", "doc-typing", "colour-chart")
# OCR while the text moves (B3: at rest, the 4 samples above read code-scroll as well at a quarter of the
# bitrate as at the full rate, so OCR could not see a rate change): code-scroll's mid-scroll frames (it scrolls
# for 5 frames every second, frames 121-125, 241-245, ...; the even ones are fresh at a halved fps too).
# Scored as the views `decoded_moving` / `native_moving` (stills.json), against `ref_moving`.
MOVING = {"code-scroll": [122, 242, 362, 482]}


def scene_of(name):
    """(scene, w, h, fps) of a scene directory name."""
    base, size, fps = name.rsplit("-", 2)
    w, h = size.split("x")
    return base, int(w), int(h), int(fps)


def row(src, preset, fps, plan, enc, look=False):
    if src == "film":
        scene, w, h, sfps, path, truth = "film", 1920, 1080, 60, FILM, None
        name = "film-1920x1080-60"
    else:
        scene, w, h, sfps = scene_of(src)
        path, truth, name = os.path.join(SCENES, src, "video.mkv"), os.path.join(SCENES, src, "truth.json"), src
    tag = f"L{plan}" if isinstance(plan, int) else "walk"
    return {"id": f"{name}.p{preset}-{fps}.{tag}.{enc}", "scene": scene, "src": name, "path": path, "truth": truth,
            "src_w": w, "src_h": h, "src_fps": sfps, "preset": preset, "fps": fps, "plan": plan, "encoder": enc,
            "look": look}


def profiles(src, full):
    _, _, _, sfps = scene_of(src) if src != "film" else ("film", 0, 0, 60)
    out = [(1080, 60) if sfps == 60 else (1080, 30), (720, 30)]
    if full:
        out.append((480, 30))
    return out


def matrix(kind):
    rows = []
    full = kind in ("full", "rows")
    levels = [0, 1, 2, 3] if full else [0, 3]
    srcs = NATURAL + (EXTRA + ["film"] if full else [])
    for src in srcs:
        for preset, fps in profiles(src, full):
            for lv in levels:
                for enc in ENCODERS:
                    rows.append(row(src, preset, fps, lv, enc))
    if full:
        for src, preset, fps in [("code-scroll-1920x1080-30", 1080, 30), ("motion-1920x1080-60", 1080, 60),
                                 ("slides-1920x1080-30", 720, 30)]:
            for enc in ENCODERS:
                rows.append(row(src, preset, fps, WALK, enc))
    return rows


def look_rows():
    """Six rows the owner should see: text at the bottom rung, a stretch, chroma text, motion, a rebuild."""
    return [
        row("code-scroll-1920x1080-30", 1080, 30, 3, "h264_nvenc", True),
        row("code-scroll-1920x1080-30", 720, 30, 0, "libx264", True),
        row("colour-chart-1920x1200-30", 1080, 30, 0, "h264_nvenc", True),
        row("colour-chart-1920x1080-30", 1080, 30, 3, "h264_vaapi", True),
        row("motion-1920x1080-60", 1080, 60, 3, "h264_nvenc", True),
        row("slides-1920x1080-30", 720, 30, WALK, "h264_vaapi", True),
    ]


def fresh_stats(d):
    """VMAF and PSNR Y split by what the viewer shows at each source instant: `fresh` = a frame encoded for that
    instant, `held` = an older one still on screen (the halved fps of levels 2 and 3, a frame the pacing dropped).
    VMAF of a held frame mixes motion into the picture score (a scrolled page held for 33 ms scores near 0)."""
    fresh = {}
    with open(os.path.join(d, "timeline.csv")) as f:
        next(f)
        for line in f:
            k, _, _, fr = line.strip().split(",")
            fresh[int(k)] = fr == "1"
    out = {"held_instants": sum(1 for v in fresh.values() if not v), "instants": len(fresh)}
    for v in ("decoded", "native"):
        p = os.path.join(d, f"{v}.perframe.csv")
        if not os.path.exists(p):
            continue
        sel = {"fresh": [], "held": []}
        with open(p) as f:
            keys = next(f).strip().split(",")
            for line in f:
                row = dict(zip(keys, line.strip().split(",")))
                if row.get("vmaf"):
                    sel["fresh" if fresh.get(int(row["frame"]), True) else "held"].append(float(row["vmaf"]))
        for k, vals in sel.items():
            if vals:
                out[f"{v}_vmaf_{k}"] = round(sum(vals) / len(vals), 3)
    return out


def shape_of(r, out_w):
    """How the shown picture holds the scene: the desktop sharer keeps the source's shape (1.16, voipc-share
    size.rs) and the bench's viewer letterboxes it into the preset's box, so a source whose shape is not the
    box's (beyond rounding) is scored as `fit`; a 16:9 source fills the box (`stretch` = the box itself)."""
    return "fit" if abs(r["src_w"] / r["src_h"] - out_w / r["preset"]) > 0.01 * out_w / r["preset"] else "stretch"


def run_row(r, out, frames, threads):
    d = os.path.join(out, r["id"])
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    ppm = os.path.join(d, "ppm")
    os.makedirs(ppm)
    n_src = frames or 20 * r["src_fps"]
    stills = sorted({min(n_src - 1, round(t * r["src_fps"])) for t in STILL_SECS})
    if r["scene"] not in TEXT:
        stills = sorted({min(n_src - 1, round(KEEP_PNG_SECS * r["src_fps"]))})
    moving = [i for i in MOVING.get(r["scene"], []) if i < n_src and i not in stills]
    fifo = os.path.join(os.environ.get("TMPDIR", "/tmp"), f"b1-{os.getpid()}-{abs(hash(r['id']))}.rgb")
    if os.path.exists(fifo):
        os.unlink(fifo)
    os.mkfifo(fifo)
    # Controls (controls.py): a known defect put into the viewer's picture between the bench and the scorer
    tamper = r.get("tamper")
    bench_fifo = fifo
    if tamper:
        bench_fifo = fifo + ".raw"
        if os.path.exists(bench_fifo):
            os.unlink(bench_fifo)
        os.mkfifo(bench_fifo)
    out_w = {1080: 1920, 720: 1280, 480: 854}[r["preset"]]
    out_size = f"{out_w}x{r['preset']}"
    score = [PY, "-I", SCORER, "stream", "--ref", r["path"], "--ref-size", f"{r['src_w']}x{r['src_h']}",
             "--fps", str(r["src_fps"]), "--out-size", out_size, "--views", "decoded,native", "--stacked",
             "--input", fifo, "--log-dir", d, "--threads", str(threads)]
    if frames:
        score += ["--frames", str(frames)]
    if r["look"]:
        os.makedirs(os.path.join(SQ, "look"), exist_ok=True)
        score += ["--look", os.path.join(SQ, "look", r["id"] + ".mp4"), "--look-view", "native", "--look-secs", "10"]
    bench = [BENCH, "--src", r["path"], "--src-size", f"{r['src_w']}x{r['src_h']}", "--src-fps",
             str(r["src_fps"]), "--preset", str(r["preset"]), "--fps", str(r["fps"]), "--encoder", r["encoder"],
             "--out-views", bench_fifo, "--frames-csv", os.path.join(d, "frames.csv"), "--timeline-csv",
             os.path.join(d, "timeline.csv"), "--summary", os.path.join(d, "bench.json"), "--ppm-dir", ppm,
             "--ppm-frames", ",".join(map(str, sorted(stills + moving)))]
    bench += ["--level", str(r["plan"])] if isinstance(r["plan"], int) else ["--walk", r["plan"]]
    if frames:
        bench += ["--frames", str(frames)]
    bench += r.get("bench_extra", [])
    src_shape = f"{r['src_w']}x{r['src_h']}"
    t0 = time.time()
    with open(os.path.join(d, "stream.json"), "w") as so, open(os.path.join(d, "score.err"), "w") as se:
        sp = subprocess.Popen(score, stdout=so, stderr=se)
        tp = None
        if tamper:
            tp = subprocess.Popen([PY, "-I", TAMPER, "stream", tamper, str(out_w), str(r["preset"]), bench_fifo, fifo,
                                   "--src", src_shape], stderr=se)
        with open(os.path.join(d, "bench.err"), "w") as be:
            bp = subprocess.run(bench, stderr=be)
        if bp.returncode != 0:
            # The scorer waits on the pipe: open and close it so it sees the end, then stop it
            for p in [bench_fifo, fifo]:
                try:
                    fd = os.open(p, os.O_WRONLY | os.O_NONBLOCK)
                    os.close(fd)
                except OSError:
                    pass
            if tp:
                tp.kill()
            sp.kill()
        if tp:
            tp.wait()
        sp.wait()
    os.unlink(fifo)
    if tamper:
        os.unlink(bench_fifo)
    if bp.returncode != 0 or sp.returncode != 0 or (tp and tp.returncode != 0):
        err = open(os.path.join(d, "bench.err")).read()[-800:] + open(os.path.join(d, "score.err")).read()[-800:]
        return {"id": r["id"], "error": err.strip() or f"bench {bp.returncode}, scorer {sp.returncode}"}
    # Still frames: OCR, colour, shape
    frame_args = []
    for i in stills + moving:
        for v in ("decoded", "native"):
            p = os.path.join(ppm, f"{v}-{i:05d}.ppm")
            if os.path.exists(p):
                frame_args += ["--frame", f"{v}{'_moving' if i in moving else ''}:{i}={p}"]
    stills_json = {}
    if tamper and frame_args:
        subprocess.run([PY, "-I", TAMPER, "ppm", tamper, "--src", src_shape] + [x.split("=", 1)[1] for x in
                                                                                 frame_args[1::2]], check=True)
    if r["truth"] and frame_args:
        cache = os.path.join(out, "_refcache", r["src"])
        sc = subprocess.run([PY, "-I", SCORER, "frames", "--truth", r["truth"], "--ref", r["path"], "--out-size",
                             out_size, "--ref-cache", cache, "--shape", r.get("shape", shape_of(r, out_w))] + frame_args,
                            capture_output=True, text=True)
        if sc.returncode != 0:
            return {"id": r["id"], "error": "frames: " + sc.stderr[-800:]}
        stills_json = json.loads(sc.stdout)
        with open(os.path.join(d, "stills.json"), "w") as f:
            json.dump(stills_json, f)
    # Keep two PNGs (the end of a GOP), drop the rest
    from PIL import Image  # noqa: E402 (only the runner needs Pillow here)
    keep = min(stills, key=lambda i: abs(i - round(KEEP_PNG_SECS * r["src_fps"])))
    for v in ("decoded", "native"):
        p = os.path.join(ppm, f"{v}-{keep:05d}.ppm")
        if os.path.exists(p):
            Image.open(p).save(os.path.join(d, f"{v}-{keep:05d}.png"), optimize=False, compress_level=6)
    shutil.rmtree(ppm)
    rec = {k: r[k] for k in ("id", "scene", "src", "preset", "fps", "encoder")}
    rec["plan"] = r["plan"]
    rec["bench"] = json.load(open(os.path.join(d, "bench.json")))
    rec["stream"] = json.load(open(os.path.join(d, "stream.json")))
    rec["stills"] = stills_json.get("summary", {})
    rec["stills_sampled"] = stills_json.get("sampled", [])
    rec["fresh"] = fresh_stats(d)
    rec["row_s"] = round(time.time() - t0, 1)
    with open(os.path.join(d, "row.json"), "w") as f:
        json.dump(rec, f)
    return rec


def g(d, *path):
    for p in path:
        if not isinstance(d, dict) or p not in d or d[p] is None:
            return None
        d = d[p]
    return d


def f1(v, nd=1):
    return "" if v is None else f"{v:.{nd}f}"


def table(recs, path_md, path_csv):
    cols = [
        ("scene", lambda r: r["src"].replace("-1920x1080", "")),
        ("out", lambda r: f"{r['preset']}p{r['fps']}"),
        ("L", lambda r: str(r["plan"]) if isinstance(r["plan"], int) else "walk"),
        ("enc", lambda r: r["encoder"].replace("h264_", "")),
        ("kbps tgt", lambda r: f1(g(r, "bench", "target_kbps"), 0)),
        ("kbps act", lambda r: f1(g(r, "bench", "actual_kbps"), 0)),
        ("key KB p50", lambda r: f1((g(r, "bench", "key_bytes", "p50") or 0) / 1000, 0)),
        ("key KB max", lambda r: f1((g(r, "bench", "key_bytes", "max") or 0) / 1000, 0)),
        ("frame KB p95", lambda r: f1((g(r, "bench", "frame_bytes", "p95") or 0) / 1000, 0)),
        (">cap", lambda r: f1(g(r, "bench", "over_cap"), 0)),
        ("enc ms p50/p95/max", lambda r: "/".join(f1(g(r, "bench", "enc_ms", k)) for k in ("p50", "p95", "max"))),
        ("dec ms p50/p95", lambda r: "/".join(f1(g(r, "bench", "dec_ms", k)) for k in ("p50", "p95"))),
        ("jpeg ms p50", lambda r: f1(g(r, "bench", "jpeg_ms", "p50"))),
    ]
    for v, tag in (("decoded", "dec"), ("native", "nat")):
        cols += [
            (f"VMAF {tag} mean/p5/min", lambda r, v=v: "/".join(
                f1(g(r, "stream", "views", v, "vmaf_app", k)) for k in ("mean", "p5", "min"))),
            (f"PSNR {tag} Y/Cb/Cr", lambda r, v=v: "/".join(
                f1(g(r, "stream", "views", v, "psnr_app", c, "mean")) for c in ("y", "cb", "cr"))),
            (f"SSIM {tag} Y/U/V", lambda r, v=v: "/".join(
                f1(g(r, "stream", "views", v, "ssim_app", c, "mean"), 3) for c in ("y", "u", "v"))),
        ]
    cols += [
        ("VMAF nat fresh/held", lambda r: "/".join(f1(g(r, "fresh", f"native_vmaf_{k}")) for k in ("fresh", "held"))),
        ("VMAF ideal dec", lambda r: f1(g(r, "stream", "views", "decoded", "vmaf_ideal", "mean"))),
        ("CER ref dec/nat", lambda r: "/".join(f1(g(r, "stills", v, "cer_ref"), 3) for v in ("decoded", "native"))),
        ("CER truth ref/dec/nat", lambda r: "/".join(
            f1(g(r, "stills", v, "cer_truth"), 3) for v in ("ref", "decoded", "native"))),
        ("CER moving truth ref/nat", lambda r: "/".join(
            f1(g(r, "stills", v, "cer_truth"), 3) for v in ("ref_moving", "native_moving"))),
        ("dE00 ref/dec/nat", lambda r: "/".join(
            f1(g(r, "stills", v, "de2000_mean"), 2) for v in ("ref", "decoded", "native"))),
        ("circle dec", lambda r: f1(g(r, "stills", "decoded", "circle_aspect"), 3)),
    ]
    with open(path_md, "w") as f:
        f.write("| " + " | ".join(c for c, _ in cols) + " |\n")
        f.write("|" + "---|" * len(cols) + "\n")
        for r in recs:
            if "error" in r:
                f.write(f"| {r['id']} | ERROR: {r['error'][:120]!r} |\n")
                continue
            f.write("| " + " | ".join(fn(r) for _, fn in cols) + " |\n")
    with open(path_csv, "w") as f:
        f.write("id," + ",".join(c.replace(",", ";") for c, _ in cols) + "\n")
        for r in recs:
            if "error" not in r:
                f.write(r["id"] + "," + ",".join(fn(r) for _, fn in cols) + "\n")


def main():
    global BENCH
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("kind", choices=["quick", "full", "look", "rows", "retable"])
    ap.add_argument("name")
    ap.add_argument("--jobs", type=int, default=6)
    ap.add_argument("--threads", type=int, default=4, help="ffmpeg/libvmaf threads per row")
    ap.add_argument("--only", nargs="*", default=[])
    ap.add_argument("--frames", type=int, default=0, help="limit each row to N source frames (smoke runs)")
    ap.add_argument("--bench", default=BENCH)
    ap.add_argument("--retry", type=int, default=1, help="re-run failed rows one at a time, this many rounds")
    a = ap.parse_args()
    BENCH = a.bench
    if a.kind == "retable":
        # Re-read every row folder of an existing run (after a scorer change that needs no re-run)
        out = os.path.join(SQ, "out", f"B1-{a.name}")
        recs = [json.loads(x) for x in open(os.path.join(out, "rows.jsonl"))]
        for r in recs:
            if "error" not in r:
                r["fresh"] = fresh_stats(os.path.join(out, r["id"]))
        with open(os.path.join(out, "rows.jsonl"), "w") as f:
            for r in recs:
                f.write(json.dumps(r) + "\n")
        table(recs, os.path.join(out, "table.md"), os.path.join(out, "table.csv"))
        return
    rows = look_rows() if a.kind == "look" else matrix(a.kind)
    if a.only:
        rows = [r for r in rows if all(s in r["id"] for s in a.only)]
    out = os.path.join(SQ, "out", f"B1-{a.name}")
    os.makedirs(out, exist_ok=True)
    print(f"{len(rows)} rows -> {out} ({a.jobs} at a time)", flush=True)
    t0 = time.time()
    recs = {}

    def go(r, jobs):
        res = run_row(r, out, a.frames, a.threads)
        recs[r["id"]] = res
        st = "ERROR " + res["error"][:200].replace("\n", " ") if "error" in res else (
            f"VMAF nat {g(res, 'stream', 'views', 'native', 'vmaf_app', 'mean')} {res['row_s']} s")
        print(f"[{len(recs)}/{len(rows)} {time.time() - t0:.0f} s] {r['id']}: {st}", flush=True)

    with cf.ThreadPoolExecutor(a.jobs) as ex:
        list(ex.map(lambda r: go(r, a.jobs), rows))
    for _ in range(a.retry):
        bad = [r for r in rows if "error" in recs.get(r["id"], {})]
        if not bad:
            break
        print(f"retrying {len(bad)} failed rows one at a time", flush=True)
        for r in bad:
            go(r, 1)
    ordered = [recs[r["id"]] for r in rows]
    with open(os.path.join(out, "rows.jsonl"), "w") as f:
        for r in ordered:
            f.write(json.dumps(r) + "\n")
    table(ordered, os.path.join(out, "table.md"), os.path.join(out, "table.csv"))
    shutil.rmtree(os.path.join(out, "_refcache"), ignore_errors=True)
    errs = sum("error" in r for r in ordered)
    print(f"done in {time.time() - t0:.0f} s, {errs} rows failed; table: {os.path.join(out, 'table.md')}")
    sys.exit(1 if errs else 0)


if __name__ == "__main__":
    main()
