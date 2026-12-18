#!/usr/bin/env python3
"""Share bench (B2): timing of one live browser run, glass to glass.

    score_timing.py RUN_DIR [--quiet]

Reads what lane_browser.sh pulled: alice/info.json (each frame handed to her capture track:
barcode number, epoch ms), <viewer>/info.json (each picture drawn: barcode number, epoch ms),
lane/*.txt (the pages' SELFTEST lines: share-ladder, trace-frames, voice-tick,
screenshare-stats), lane/times.json (the burst hole's times). Both browsers run on one machine,
so their epoch clocks are the same clock. Writes RUN_DIR/timing.json and, per viewer,
RUN_DIR/<viewer>/frames.csv (one row per drawn picture).

Metrics per viewer (ms unless named otherwise):
- latency_p50/p95/max: draw time minus capture time of the same frame (the barcode number; the
  scene loops, so the latest capture of that number at or before the draw), over each frame's
  first draw.
- ttff_ms: first picture drawn minus the moment the viewer asked to watch.
- freezes: gaps between consecutive distinct pictures drawn, after the first one:
  stall = over 3 source frame intervals, freeze = over 200 ms (count, longest, total).
- cadence: draw intervals of distinct pictures: stdev, p5-p95 spread, against the scene's interval.
- fps_drawn / fps_source: distinct pictures drawn per second over the watch, and frames handed
  to the capture per second over the same span of capture times.
- never_drawn: captured frames inside the drawn span (first to last drawn capture) that were
  never drawn, as a count and a share; repeats: draws of a frame already drawn.
- unread: draws whose barcode did not read (a broken picture, or probe=0).
- burst: hole_freeze_ms (the longest gap that overlaps the hole), recovery_ms (hole end to the
  first draw back within the pre-hole latency, p95 x 1.5 + 50 ms).
- ladder: the sharer's share-ladder line (steps [ms after start, level, ...], paced skips,
  uplink finds) and her encoded frames (share-trace: count, keys, kbps, level time shares).
- voice: bob's voice counters while alice talked over the share: lost share over the first 4 s
  after the first picture and over the whole watch.
"""
import json
import os
import re
import sys

import numpy as np


def selftest_lines(path, name):
    """[(epoch ms, payload)] of every `SELFTEST <name> {json} @epoch` line."""
    out = []
    if not os.path.exists(path):
        return out
    pat = re.compile(r"^SELFTEST " + re.escape(name) + r"(?: (.*))? @(\d+)\s*$")
    with open(path, errors="replace") as fh:
        for line in fh:
            m = pat.match(line.strip())
            if not m:
                continue
            payload = None
            if m.group(1):
                try:
                    payload = json.loads(m.group(1))
                except json.JSONDecodeError:
                    payload = m.group(1)
            out.append((int(m.group(2)), payload))
    return out


def pct(a, q):
    return float(np.percentile(a, q)) if len(a) else None


def rnd(x, n=1):
    return None if x is None else round(float(x), n)


def gaps_over(times, thr):
    g = np.diff(times) if len(times) > 1 else np.array([])
    big = g[g > thr]
    return {"count": int(len(big)), "longest_ms": rnd(big.max()) if len(big) else 0.0,
            "total_ms": rnd(big.sum()) if len(big) else 0.0}


SCENE_SECS = 20  # every scene loops after 20 s (scenes.py)


def unwrap(nums, fps):
    """Each capture's frame on the scene's own clock: barcode numbers unwrapped over the loops
    (-1 where the barcode did not read)."""
    loop = SCENE_SECS * fps
    out, loops, last = [], 0, None
    for n in nums:
        if n < 0:
            out.append(-1)
            continue
        if last is not None and n < last - fps:
            loops += 1
        last = n
        out.append(n + loops * loop)
    return out


def content_jitter(at, u, fps):
    """How evenly frames reach a point against the scene's own clock: e = time - frame / fps,
    detrended (clock drift), then the p5..p95 spread of e and the stdev of its frame-to-frame
    steps. Judder (intervals 20/46 at 30 fps) moves both by its 13 ms; a steady stream that skips
    frames does not."""
    at, u = np.asarray(at, float), np.asarray(u, float)
    ok = u >= 0
    at, u = at[ok], u[ok]
    if len(at) < 10:
        return None
    e = at - u * 1000.0 / fps
    e = e - np.polyval(np.polyfit(at - at[0], e, 1), at - at[0])
    de = np.diff(e)
    return {"spread_p5_p95": rnd(pct(e, 95) - pct(e, 5)), "step_sd": rnd(de.std()),
            "step_p95_abs": rnd(pct(np.abs(de), 95)), "n": int(len(e))}


def score_viewer(run, viewer, caps, fps, hole, talked):
    info = json.load(open(os.path.join(run, viewer, "info.json")))
    draws = info["draws"]
    asked = info.get("watch_asked_at") or 0
    res = {"viewer": viewer, "draws": len(draws), "probe": info.get("probe", True)}
    if not draws:
        res["error"] = "nothing drawn"
        return res
    d_at = np.array([d[1] for d in draws], float)
    d_n = np.array([d[0] for d in draws], int)
    res["ttff_ms"] = rnd(d_at[0] - asked) if asked else None
    res["sizes"] = sorted({f"{d[2]}x{d[3]}" for d in draws})
    interval = 1000.0 / fps
    probe = res["probe"]
    rows = []
    if probe:
        # Each capture of a number, in time order: the scene loops, so a number recurs
        by_n = {}
        for i, (n, at) in enumerate(caps):
            if n >= 0:
                by_n.setdefault(n, []).append((at, i))
        seen = set()
        first_draws = []  # (draw at, capture index, latency)
        repeats = unread = unmatched = 0
        for (n, at, w, h) in draws:
            if n < 0:
                unread += 1
                rows.append((n, at, "", "", ""))
                continue
            cands = [c for c in by_n.get(n, []) if c[0] <= at + 0.5]
            if not cands:
                unmatched += 1
                rows.append((n, at, "", "", ""))
                continue
            cat, ci = cands[-1]
            if ci in seen:
                repeats += 1
                rows.append((n, at, ci, cat, "rep"))
                continue
            seen.add(ci)
            first_draws.append((at, ci, at - cat))
            rows.append((n, at, ci, cat, round(at - cat, 1)))
        res.update({"unread": unread, "unmatched": unmatched, "repeats": repeats})
        if not first_draws:
            res["error"] = "no drawn picture matched a capture"
            return res
        fd = np.array(first_draws)
        lat = fd[:, 2]
        res["latency_ms"] = {"p50": rnd(pct(lat, 50)), "p95": rnd(pct(lat, 95)), "max": rnd(lat.max()),
                             "min": rnd(lat.min()), "mean": rnd(lat.mean())}
        t_new = fd[:, 0]
        cidx = fd[:, 1].astype(int)
        lo, hi = cidx.min(), cidx.max()
        res["never_drawn"] = int((hi - lo + 1) - len(set(cidx)))
        res["never_drawn_share"] = rnd(res["never_drawn"] / max(1, hi - lo + 1), 4)
        span_cap = caps[hi][1] - caps[lo][1]
        res["fps_source"] = rnd((hi - lo) / span_cap * 1000, 2) if span_cap > 0 else None
        # frames that went backwards in number (drawn out of order)
        res["out_of_order"] = int(np.sum(np.diff(cidx) < 0))
        # Draws against the scene's clock (judder the viewer sees, whoever made it)
        u = unwrap([c[0] for c in caps], fps)
        res["content_jitter_ms"] = content_jitter(t_new, [u[i] for i in cidx], fps)
    else:
        t_new = d_at
        lat = None
    span = t_new[-1] - t_new[0]
    res["watch_ms"] = rnd(span)
    res["fps_drawn"] = rnd((len(t_new) - 1) / span * 1000, 2) if span > 0 else None
    res["fps_scene"] = fps
    res["stalls_3iv"] = gaps_over(t_new, 3 * interval)
    res["freezes_200"] = gaps_over(t_new, 200.0)
    iv = np.diff(t_new)
    if len(iv) > 2:
        res["cadence_ms"] = {"ideal": rnd(interval, 2), "mean": rnd(iv.mean(), 2), "stdev": rnd(iv.std(), 2),
                             "p5": rnd(pct(iv, 5)), "p95": rnd(pct(iv, 95)),
                             "spread_p5_p95": rnd(pct(iv, 95) - pct(iv, 5))}
    # The burst hole: the gap around it, and when the picture is fresh again
    if hole and probe and lat is not None:
        h_on, h_off = hole[1], hole[3]
        pre = lat[(t_new < h_on - 500)]
        base = pct(pre, 95) if len(pre) else pct(lat, 50)
        gaps = [(t_new[i], t_new[i + 1]) for i in range(len(t_new) - 1)]
        over = [b - a for (a, b) in gaps if b >= h_on and a <= h_off + 3000]
        res["hole"] = {"start": h_on, "end": h_off, "len_ms": h_off - h_on,
                       "hole_freeze_ms": rnd(max(over)) if over else None, "pre_p95_ms": rnd(base)}
        ok = np.nonzero((t_new > h_off) & (lat <= base * 1.5 + 50))[0]
        res["hole"]["recovery_ms"] = rnd(t_new[ok[0]] - h_off) if len(ok) else None
        first_after = np.nonzero(t_new > h_off)[0]
        res["hole"]["first_draw_after_ms"] = rnd(t_new[first_after[0]] - h_off) if len(first_after) else None
    # Per-frame file
    with open(os.path.join(run, viewer, "frames.csv"), "w") as fh:
        fh.write("number,draw_at,capture_index,capture_at,latency_ms\n")
        for r in rows:
            fh.write(",".join(str(x) for x in r) + "\n")
    # Viewer's own counters
    st = selftest_lines(os.path.join(run, "lane", f"{viewer}.txt"), "screenshare-stats")
    if st:
        p = st[-1][1]
        res["stats"] = {k: p.get(k) for k in ("frames_recv", "frames_dropped", "frames_drawn", "canvas_draws",
                                              "bytes_recv", "width", "height")}
    # Voice while sharing: the counters as they moved, from the first picture on
    if talked:
        ticks = selftest_lines(os.path.join(run, "lane", f"{viewer}.txt"), "voice-tick")
        t0 = t_new[0]
        tk = [(at, p["played"], p["lost"]) for at, p in ticks if isinstance(p, dict)]
        def loss(a, b):
            before = [x for x in tk if x[0] <= a]
            within = [x for x in tk if x[0] <= b]
            if not within:
                return None
            p0, l0 = (before[-1][1], before[-1][2]) if before else (0, 0)
            p1, l1 = within[-1][1], within[-1][2]
            tot = (p1 - p0) + (l1 - l0)
            return {"lost": l1 - l0, "frames": tot, "share": rnd((l1 - l0) / tot, 4) if tot > 0 else None}
        res["voice"] = {"start_4s": loss(t0, t0 + 4000), "watch": loss(t0, t_new[-1])}
    return res


def score_sharer(run, fps):
    info = json.load(open(os.path.join(run, "alice", "info.json")))
    caps = info["captures"]
    res = {"captures": len(caps), "unread": sum(1 for c in caps if c[0] < 0)}
    if len(caps) > 1:
        at = np.array([c[1] for c in caps])
        res["fps_source"] = rnd((len(at) - 1) / (at[-1] - at[0]) * 1000, 2)
        iv = np.diff(at)
        res["capture_interval_ms"] = {"p50": rnd(pct(iv, 50)), "p95": rnd(pct(iv, 95)), "max": rnd(iv.max())}
        ns = [c[0] for c in caps if c[0] >= 0]
        steps = np.diff(ns)
        res["source_skipped"] = int(np.sum(steps[steps > 1] - 1))
        res["source_repeated"] = int(np.sum(steps == 0))
        # The source's own judder: hand-over times against the scene's clock (the floor of the
        # viewer's content_jitter_ms)
        res["content_jitter_ms"] = content_jitter(at, unwrap([c[0] for c in caps], fps), fps)
    res["source"] = info.get("source")
    res["source_quality"] = info.get("source_quality")
    lane = os.path.join(run, "lane", "alice.txt")
    lad = selftest_lines(lane, "share-ladder")
    if lad:
        res["ladder"] = lad[-1][1]
    started = selftest_lines(lane, "share-started")
    frames = []
    for _, rows in selftest_lines(lane, "trace-frames"):
        frames.extend(rows or [])
    if frames:
        f = np.array(frames, float)  # [at, bytes, key, level, sent, inflight, paced]
        span = (f[-1, 0] - f[0, 0]) / 1000
        lv = f[:, 3].astype(int)
        res["encoded"] = {
            "frames": int(len(f)), "keys": int(f[:, 2].sum()), "not_sent": int(np.sum(f[:, 4] == 0)),
            "kbps": rnd(f[:, 1].sum() * 8 / 1000 / span) if span > 0 else None,
            "fps": rnd((len(f) - 1) / span, 2) if span > 0 else None,
            "key_bytes_max": int(f[f[:, 2] == 1, 1].max()) if f[:, 2].sum() else 0,
            "delta_bytes_p95": rnd(pct(f[f[:, 2] == 0, 1], 95), 0) if np.sum(f[:, 2] == 0) else None,
            "level_share": {str(k): rnd(np.mean(lv == k), 3) for k in sorted(set(lv.tolist()))},
            "trace_capped": len(f) >= 2400,
        }
    if started:
        res["share_started_at"] = started[0][0]
    return res, [(c[0], c[1]) for c in caps]


def main():
    run = sys.argv[1]
    quiet = "--quiet" in sys.argv
    meta = json.load(open(os.path.join(run, "run.json")))
    fps = meta["scene_fps"]
    times = json.load(open(os.path.join(run, "lane", "times.json"))) if os.path.exists(
        os.path.join(run, "lane", "times.json")) else {}
    hole = (times.get("events") or {}).get("hole")
    out = {"run": os.path.basename(os.path.normpath(run)), "meta": meta}
    if not os.path.exists(os.path.join(run, "alice", "info.json")):
        out["error"] = "no sharer data"
        json.dump(out, open(os.path.join(run, "timing.json"), "w"), indent=1)
        print(f"timing {out['run']}: no sharer data")
        return 1
    out["sharer"], caps = score_sharer(run, fps)
    out["viewers"] = []
    for v in ("bob", "bob2", "bob3"):
        if os.path.exists(os.path.join(run, v, "info.json")):
            out["viewers"].append(score_viewer(run, v, caps, fps, hole, meta.get("talk", 0) == 1))
    json.dump(out, open(os.path.join(run, "timing.json"), "w"), indent=1)
    if not quiet:
        for v in out["viewers"]:
            lat = v.get("latency_ms") or {}
            print(f"timing {out['run']} {v['viewer']}: latency p50 {lat.get('p50')} p95 {lat.get('p95')} "
                  f"max {lat.get('max')} ms, ttff {v.get('ttff_ms')} ms, fps {v.get('fps_drawn')}/"
                  f"{out['sharer'].get('fps_source')}, freezes>200 {v.get('freezes_200')}, "
                  f"never drawn {v.get('never_drawn')}, unread {v.get('unread')}"
                  + (f", hole {v['hole']}" if v.get("hole") else "") + (f", voice {v['voice']}" if v.get("voice") else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main())
