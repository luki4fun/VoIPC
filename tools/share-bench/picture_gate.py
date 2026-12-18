#!/usr/bin/env python3
"""Share bench, the CI picture gate (row 6.3): a few small rows of the offline picture bench (B1) on libx264,
scored with VMAF, PSNR and SSIM, against the baseline stored beside this file (picture_gate.json). Red only
when a row falls below its baseline by more than the margin measured run-to-run spread sets (libx264's sliced
threads make it not bit-exact), or sends more bits or more keyframes than the baseline allows.

    picture_gate.py check --bench PATH [--work DIR] [--bench-arg F]  the gate: exit 1 on a regression
    picture_gate.py measure N --bench PATH --out RUNS.jsonl [--work DIR]   N runs, one JSON line each
    picture_gate.py baseline RUNS.jsonl                              picture_gate.json from measured runs

PATH is the bench binary (`crates/voipc-share/examples/video_bench`; CI's Rust job has built it debug by the time
`cargo test --workspace` is done). Every metric is a scorer's own (score_picture.py `stream`), on the `decoded`
(the browser's and Android's picture) and `native` (the desktop viewer's JPEG) views. The scenes are drawn here
(scenes.py --size, small and short); their pixels are hashed and checked against the baseline's, which says so
when they differ (a font or Pillow that draws other pixels) instead of failing. Needs: the python of a venv with
requirements.txt, and ffmpeg (with libvmaf for VMAF; without it only PSNR and SSIM are gated) first on PATH.
Run it on the CPUs a CI runner has (4): libx264 slices its frames by the CPUs it may use.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BASELINE = os.path.join(HERE, "picture_gate.json")
SECS = 6

# The rows: what each guards, in one line. All libx264 (CI has no GPU), the decoded and native views.
ROWS = [
    # Text scrolling at the box's own size: the same-size convert (l4f-video's AREA, +5 VMAF), the text rungs'
    # quantiser floor (qmin), one start key and no periodic one (keys.rs)
    {"id": "code-scroll-1280x720.p720.L0", "scene": "code-scroll", "size": (1280, 720, 30), "preset": 720,
     "fps": 30, "level": 0},
    # A 16:10 source keeps its shape in the 720p box (size.rs), scored against the letterboxed `ideal`
    {"id": "colour-chart-1280x800.p720.L0", "scene": "colour-chart", "size": (1280, 800, 30), "preset": 720,
     "fps": 30, "level": 0, "fit": True},
    # Slides at the bottom rung: what text keeps when the link is smallest (row 4.3's rungs)
    {"id": "slides-1280x720.p720.L3", "scene": "slides", "size": (1280, 720, 30), "preset": 720, "fps": 30,
     "level": 3},
    # Motion at the top rung: rate control on a picture that changes everywhere
    {"id": "motion-1280x720.p720.L0", "scene": "motion", "size": (1280, 720, 30), "preset": 720, "fps": 30,
     "level": 0},
]
VIEWS = ("decoded", "native")

# Margins: a metric fails only past the worst baseline run by max(SPREAD_TIMES x its spread, its floor here).
SPREAD_TIMES = 3
FLOOR = {"vmaf": 1.5, "vmaf_p5": 3.0, "psnr_y": 0.5, "ssim_y": 0.005, "kbps": 0.15}
# Higher is better for the picture; for the bits and the keyframes, lower is
HIGHER = {"vmaf": True, "vmaf_p5": True, "psnr_y": True, "ssim_y": True, "kbps": False, "keys": False}


def scene_dir(work, r):
    w, h, fps = r["size"]
    return os.path.join(work, "scenes", f"{r['scene']}-{w}x{h}-{fps}")


def make_scenes(work):
    """Draw each row's scene (once per work dir) and hash its pixels."""
    hashes = {}
    for r in ROWS:
        d = scene_dir(work, r)
        if not os.path.exists(os.path.join(d, "video.mkv")):
            w, h, fps = r["size"]
            subprocess.run([sys.executable, "-I", os.path.join(HERE, "scenes.py"), "build",
                            os.path.join(work, "scenes"), "--only", r["scene"], "--secs", str(SECS),
                            "--size", f"{w}x{h}@{fps}"], check=True, stdout=subprocess.DEVNULL)
        if d not in hashes:
            out = subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-i",
                                  os.path.join(d, "video.mkv"), "-map", "0:v", "-f", "hash", "-hash", "sha256",
                                  "-"], check=True, capture_output=True, text=True).stdout.strip()
            hashes[os.path.basename(d)] = out
    return hashes


def has_vmaf():
    out = subprocess.run(["ffmpeg", "-hide_banner", "-filters"], capture_output=True, text=True).stdout
    return any(line.split()[1:2] == ["libvmaf"] for line in out.splitlines() if line.strip())


def ffmpeg_version():
    out = subprocess.run(["ffmpeg", "-hide_banner", "-version"], capture_output=True, text=True).stdout
    return out.split("\n", 1)[0].replace("ffmpeg version ", "").split(" ")[0]


def run_row(r, bench, work, vmaf, extra=()):
    """One row through the bench into the scorer; its metrics, or {"error": ...}. `extra`: more bench flags
    (the negative controls: --rate-scale, --drop-every, --wire-cap)."""
    d = os.path.join(work, "rows", r["id"])
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    src = os.path.join(scene_dir(work, r), "video.mkv")
    w, h, sfps = r["size"]
    out_w = {1080: 1920, 720: 1280, 480: 854}[r["preset"]]
    fifo = os.path.join(d, "views.rgb")
    os.mkfifo(fifo)
    score = [sys.executable, "-I", os.path.join(HERE, "score_picture.py"), "stream", "--ref", src, "--ref-size",
             f"{w}x{h}", "--fps", str(sfps), "--out-size", f"{out_w}x{r['preset']}", "--views", ",".join(VIEWS),
             "--stacked", "--input", fifo, "--log-dir", d, "--threads", "4"]
    if not vmaf:
        score.append("--no-vmaf")
    cmd = [bench, "--src", src, "--src-size", f"{w}x{h}", "--src-fps", str(sfps), "--preset", str(r["preset"]),
           "--fps", str(r["fps"]), "--encoder", "libx264", "--level", str(r["level"]), "--out-views", fifo,
           "--summary", os.path.join(d, "bench.json")] + list(extra)
    with open(os.path.join(d, "stream.json"), "w") as so, open(os.path.join(d, "score.err"), "w") as se:
        sp = subprocess.Popen(score, stdout=so, stderr=se)
        with open(os.path.join(d, "bench.err"), "w") as be:
            bp = subprocess.run(cmd, stderr=be)
        if bp.returncode != 0:
            # The scorer waits on the pipe: open and close it so it sees the end, then stop it
            try:
                os.close(os.open(fifo, os.O_WRONLY | os.O_NONBLOCK))
            except OSError:
                pass
            sp.kill()
        sp.wait()
    os.unlink(fifo)
    if bp.returncode != 0 or sp.returncode != 0:
        tail = open(os.path.join(d, "bench.err")).read()[-800:] + open(os.path.join(d, "score.err")).read()[-800:]
        return {"error": tail.strip() or f"bench {bp.returncode}, scorer {sp.returncode}"}
    bench_json = json.load(open(os.path.join(d, "bench.json")))
    stream = json.load(open(os.path.join(d, "stream.json")))
    m = {"kbps": round(bench_json["actual_kbps"], 1), "keys": bench_json["keyframes"]}
    for v in VIEWS:
        s = stream["views"][v]
        # A shape-kept row is scored against the letterboxed picture, which VMAF's `ideal` run holds
        if r.get("fit"):
            vm, ps = s.get("vmaf_ideal"), s.get("psnr_y_ideal")
        else:
            vm, ps = s.get("vmaf_app"), (s.get("psnr_app") or {}).get("y")
            m[f"{v}.ssim_y"] = s["ssim_app"]["y"]["mean"]
        if vm:
            m[f"{v}.vmaf"] = vm["mean"]
            m[f"{v}.vmaf_p5"] = vm["p5"]
        if ps:
            m[f"{v}.psnr_y"] = ps["mean"]
    shutil.rmtree(d, ignore_errors=True)
    return m


def run_all(bench, work, extra=()):
    os.makedirs(work, exist_ok=True)
    vmaf = has_vmaf()
    hashes = make_scenes(work)
    out = {"ffmpeg": ffmpeg_version(), "vmaf": vmaf, "cpus": len(os.sched_getaffinity(0)), "scenes": hashes,
           "rows": {}}
    for r in ROWS:
        t0 = time.time()
        res = run_row(r, bench, work, vmaf, extra)
        out["rows"][r["id"]] = res
        print(f"  {r['id']}: {time.time() - t0:.0f} s", file=sys.stderr, flush=True)
    return out


def metric_kind(name):
    return name.split(".", 1)[-1]


def cmd_measure(a):
    with open(a.out, "a") as f:
        for i in range(a.n):
            t0 = time.time()
            res = run_all(a.bench, a.work)
            res["run_s"] = round(time.time() - t0, 1)
            f.write(json.dumps(res) + "\n")
            print(f"run {i + 1}/{a.n}: {res['run_s']} s", flush=True)


def cmd_baseline(a):
    runs = [json.loads(x) for x in open(a.runs)]
    for run in runs:
        bad = [k for k, v in run["rows"].items() if "error" in v]
        if bad:
            sys.exit(f"a run has failed rows ({', '.join(bad)}): measure again")
    base = {
        "about": "picture_gate.py's baseline: per row and metric the worst of the runs, their spread (max - min) "
                 "and the limit (worst minus max(3 x spread, the metric's floor) for the picture; for kbps the "
                 "worst plus that; keyframes no more than the most any run sent)",
        "runs": len(runs), "ffmpeg": runs[0]["ffmpeg"], "vmaf": runs[0]["vmaf"], "cpus": runs[0]["cpus"],
        "secs": SECS, "scenes": runs[0]["scenes"], "rows": {},
    }
    for r in ROWS:
        rid = r["id"]
        names = sorted(runs[0]["rows"][rid])
        out = {}
        for name in names:
            vals = [run["rows"][rid][name] for run in runs]
            kind = metric_kind(name)
            hi = HIGHER[kind]
            worst = min(vals) if hi else max(vals)
            spread = max(vals) - min(vals)
            if kind == "keys":
                limit = max(vals)
            elif kind == "kbps":
                limit = worst + max(SPREAD_TIMES * spread, FLOOR["kbps"] * worst)
            else:
                limit = worst - max(SPREAD_TIMES * spread, FLOOR[kind])
            out[name] = {"worst": round(worst, 4), "spread": round(spread, 4), "limit": round(limit, 4)}
        base["rows"][rid] = out
    with open(BASELINE, "w") as f:
        json.dump(base, f, indent=1)
        f.write("\n")
    print(f"wrote {BASELINE} from {len(runs)} runs")


def judge(res, base):
    """Each metric against its limit: (lines, failures)."""
    lines, fails = [], 0
    for rid, metrics in base["rows"].items():
        got = res["rows"].get(rid, {"error": "not run"})
        if "error" in got:
            lines.append(f"FAIL {rid}: {got['error'][-400:]}")
            fails += 1
            continue
        for name, b in metrics.items():
            if name not in got:
                # VMAF is not there without libvmaf: said once below, not a failure
                if metric_kind(name).startswith("vmaf") and not res["vmaf"]:
                    continue
                lines.append(f"FAIL {rid} {name}: not measured")
                fails += 1
                continue
            v = got[name]
            hi = HIGHER[metric_kind(name)]
            ok = v >= b["limit"] if hi else v <= b["limit"]
            rel = ">=" if hi else "<="
            lines.append(f"{'PASS' if ok else 'FAIL'} {rid} {name} {v:g} (limit {rel} {b['limit']:g}; "
                         f"baseline worst {b['worst']:g}, spread {b['spread']:g})")
            fails += 0 if ok else 1
    return lines, fails


def cmd_check(a):
    base = json.load(open(BASELINE))
    t0 = time.time()
    res = run_all(a.bench, a.work, a.bench_arg)
    lines, fails = judge(res, base)
    # The failures last: a red CI step repeats its tail as the annotation (tools/ci-run.sh)
    print("\n".join(sorted(lines, key=lambda line: line.startswith("FAIL"))))
    notes = []
    if not res["vmaf"]:
        notes.append("this ffmpeg has no libvmaf: VMAF not gated, PSNR from ffmpeg's psnr filter")
    for name, hsh in res["scenes"].items():
        if base["scenes"].get(name) != hsh:
            notes.append(f"{name}: its pixels differ from the baseline's (another font or Pillow?): the limits were "
                         f"set on other pixels")
    if res["ffmpeg"] != base["ffmpeg"]:
        notes.append(f"ffmpeg {res['ffmpeg']}, the baseline's {base['ffmpeg']}")
    if res["cpus"] != base["cpus"]:
        notes.append(f"{res['cpus']} CPUs, the baseline's {base['cpus']}: libx264 slices by the CPUs")
    for n in notes:
        print(f"NOTE {n}")
    print(f"picture gate: {fails} of {len(lines)} checks failed, {time.time() - t0:.0f} s")
    sys.exit(1 if fails else 0)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sp = ap.add_subparsers(dest="cmd", required=True)
    c = sp.add_parser("check")
    c.add_argument("--bench", required=True)
    c.add_argument("--work", default=os.path.join(os.environ.get("TMPDIR", "/tmp"), "picture-gate"))
    c.add_argument("--bench-arg", action="append", default=[],
                   help="one more flag for the bench, repeated (the negative controls: --bench-arg=--rate-scale "
                        "--bench-arg=0.6)")
    m = sp.add_parser("measure")
    m.add_argument("n", type=int)
    m.add_argument("--bench", required=True)
    m.add_argument("--out", required=True)
    m.add_argument("--work", default=os.path.join(os.environ.get("TMPDIR", "/tmp"), "picture-gate"))
    b = sp.add_parser("baseline")
    b.add_argument("runs")
    a = ap.parse_args()
    {"check": cmd_check, "measure": cmd_measure, "baseline": cmd_baseline}[a.cmd](a)


if __name__ == "__main__":
    main()
