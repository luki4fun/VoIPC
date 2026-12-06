#!/usr/bin/env python3
"""Share bench (B2): the share's sound in one live browser run.

    score_sound.py RUN_DIR [--quiet]

Inputs (lane_browser.sh): alice/rec-<k>.f32 (the share's sound where it enters the app's
share-audio capture, stereo, before the app's mono downmix), bob/rec-<k>.f32 (bob's mixer output
after its limiter, stereo), each with its chunk index in info.json (render frame per chunk, and
per render quantum the frame and the wall clock it was rendered at), alice's captures and bob's
draws (for the flash frames), the scene's truth.json.

Clock: each recorder's samples are put on the epoch clock by its quanta's wall stamps (the
median of wall - frame/rate per second, interpolated): resolution about one audio callback
(`clock_spread_ms`, the stamps' spread). Video times are the capture and draw epoch stamps.

Metrics:
- audio_latency_ms: bob's mixer output against alice's share-in, from the cross-correlation of
  2 ms envelopes per 1 s chunk (median, p95).
- A/V (flash-beep): per flash, S = beep onset at alice's share-in, C = the flash frame's capture,
  B = beep onset in bob's output, D = the flash frame's draw. av_src = S - C (the source's own
  offset), av_view = B - D (what bob sees and hears; positive = sound late), av_added = av_view -
  av_src (what the share adds). Onset: a 1 kHz demodulated envelope crossing half its beep peak.
  out_latency_ms: bob's context base + output latency (a heard sound is that much later still).
- stereo (stereo-test): left-only (0.5-3.5 s) and right-only (4.5-7.5 s) segments, located on
  alice's share-in and mapped to bob's output by the measured lag: separation in dB
  (L over R, then R over L); kept = both over 10 dB.
- clicks: tools/voice-bench/score.py's rule (1 ms blocks of second-difference energy, over -60 dB,
  15 dB over the aligned reference's max within +-4 ms and over out's own +-20 ms median, events
  5 ms apart), copied with NumPy filters; reference = alice's share-in (mono), aligned per chunk.
- dropouts: 1 ms frames where the reference is above -50 dBFS and within 30 dB of its 1 s peak
  but out is under -55 dBFS and 30 dB below it; runs of 4 ms or more (runs split by 10 ms or less
  of quiet out are one).
- bandwidth: the frequency under which 99 % (and 95 %) of the energy lies, out against the
  reference, over the active span; level: RMS dB of out minus the reference over that span.
- share_sound_delay_ms (P4b): the share's sound from its capture to bob's mix, from the pages' own
  stamps, not from matching (which a lossy run's stereo test defeats: 0-2 chunks): alice's
  trace-share-clock line (the wall clock of her share's ms 0) and bob's trace-share-heard rows
  (every fifth frame: the wall clock it leaves his mix minus its sender ms), so each row is a
  frame's delay; p50, p95, max over the watch and p50 over its last 5 s (a delay that grows).
  Bob's output latency is not in it (out_latency_ms is).
"""
import json
import os
import sys

import numpy as np

HB = 48  # 1 ms at 48 kHz


def load_rec(run, side, what):
    info = json.load(open(os.path.join(run, side, "info.json")))
    ctx = info.get("ctx") or []
    nodes = [i for i, c in enumerate(ctx) if c.get("what") == what]
    best = None
    for k in nodes:
        chunks = [c for c in info["rec"] if c["node"] == k]
        if not chunks:
            continue
        path = os.path.join(run, side, f"rec-{k}.f32")
        if not os.path.exists(path):
            continue
        raw = np.fromfile(path, dtype="<f4").reshape(-1, 2)
        n = sum(c["n"] for c in chunks)
        if best is None or n > best[2]:
            best = (k, chunks, n, raw)
    if best is None:
        return None
    k, chunks, n, raw = best
    sr = chunks[0]["sampleRate"]
    f0 = chunks[0]["frame"]
    total = chunks[-1]["frame"] + chunks[-1]["n"] - f0
    x = np.zeros((total, 2), np.float32)
    o = 0
    walls = []
    for c in chunks:
        a = c["frame"] - f0
        x[a:a + c["n"]] = raw[o:o + c["n"]]
        o += c["n"]
        w = c["walls"]
        walls.extend(zip(w[0::2], w[1::2]))
    walls = np.array(walls, float)
    off = walls[:, 1] - walls[:, 0] / sr * 1000.0  # epoch ms of frame 0 (plus callback jitter)
    sec = ((walls[:, 0] - f0) // sr).astype(int)
    knots_f, knots_o, spread = [], [], []
    for s in np.unique(sec):
        m = sec == s
        knots_f.append(walls[m, 0].mean())
        knots_o.append(np.median(off[m]))
        spread.append(np.percentile(off[m], 90) - np.percentile(off[m], 10))
    knots_f, knots_o = np.array(knots_f), np.array(knots_o)

    def epoch(sample_idx):
        f = f0 + np.asarray(sample_idx, float)
        return np.interp(f, knots_f, knots_o) + f / sr * 1000.0

    return {"x": x, "sr": sr, "epoch": epoch, "spread_ms": float(np.median(spread)) if spread else None,
            "ctx": ctx[k], "out_ts": (info.get("out_ts") or [[]])[k] if k < len(info.get("out_ts") or []) else []}


def env(x, n=96):
    m = len(x) // n
    return np.cbrt(np.sqrt(np.mean(x[: m * n].reshape(m, n) ** 2, axis=1)))


def xcorr_best(a, b, lo, hi):
    """Lag L in [lo, hi] (b lags a by L) maximising the correlation; returns (L, peak)."""
    n = len(a) + len(b)
    nfft = 1 << (n - 1).bit_length()
    c = np.fft.irfft(np.fft.rfft(b, nfft) * np.conj(np.fft.rfft(a, nfft)), nfft)
    lags = np.arange(lo, hi + 1)
    vals = c[lags % nfft]
    k = int(np.argmax(vals))
    L = int(lags[k])
    bb = b[max(0, L):max(0, L) + len(a)]
    na = np.sqrt(np.sum(a * a)) * np.sqrt(np.sum(bb * bb))
    return L, float(vals[k] / max(na, 1e-12))


def sliding(x, size, fn):
    pad = size // 2
    xp = np.pad(x, (pad, size - 1 - pad), mode="edge")
    w = np.lib.stride_tricks.sliding_window_view(xp, size)
    return fn(w, axis=1)


def hf_db(x):
    d2 = np.zeros_like(x)
    d2[2:] = x[2:] - 2 * x[1:-1] + x[:-2]
    m = len(d2) // HB
    e = np.mean(d2[: m * HB].reshape(m, HB) ** 2, axis=1)
    return 10 * np.log10(e + 1e-14)


def click_events(out, ref, margin=15.0, floor=-60.0):
    eo, er = hf_db(out), hf_db(ref)
    n = min(len(eo), len(er))
    eo, er = eo[:n], er[:n]
    envr = sliding(er, 9, np.max)
    med = sliding(eo, 41, np.median)
    cand = np.nonzero((eo - envr > margin) & (eo - med > 15.0) & (eo > floor))[0]
    ev = []
    for b in cand:
        if not ev or b - ev[-1][1] > 5:
            ev.append([b, b, eo[b] - envr[b], eo[b]])
        else:
            ev[-1][1] = b
    return ev


def levels(x, n):
    m = len(x) // n
    return 10 * np.log10(np.maximum(np.mean(x[: m * n].reshape(m, n) ** 2, axis=1), 1e-12))


def dropouts(out, ref):
    rl, ol = levels(ref, HB), levels(out, HB)
    n = min(len(rl), len(ol))
    rl, ol = rl[:n], ol[:n]
    peak = sliding(rl, 1001, np.max)
    dead = (rl > -50) & (rl >= peak - 30) & (ol < -55) & (ol < rl - 30)
    quiet = ol < -55
    runs = []
    i = 0
    while i < n:
        if not dead[i]:
            i += 1
            continue
        j = i
        while j < n and dead[j]:
            j += 1
        if runs and i - runs[-1][1] <= 10 and quiet[runs[-1][1]:i].all():
            runs[-1][1] = j
            runs[-1][2] += j - i
        else:
            runs.append([i, j, j - i])
        i = j
    holes = [(a, b) for a, b, nd in runs if nd >= 4]
    return holes


def rolloff(x, sr, q):
    nf = 4096
    m = len(x) // nf
    if m == 0:
        return None
    seg = x[: m * nf].reshape(m, nf) * np.hanning(nf)
    p = np.mean(np.abs(np.fft.rfft(seg, axis=1)) ** 2, axis=0)
    c = np.cumsum(p)
    return float(np.searchsorted(c, q * c[-1]) * sr / nf)


def beep_env(x, sr):
    """1 kHz envelope (quadrature demodulation, 2 ms moving average)."""
    t = np.arange(len(x)) / sr
    i = x * np.cos(2 * np.pi * 1000 * t)
    q = x * np.sin(2 * np.pi * 1000 * t)
    k = int(sr * 0.002)
    ker = np.ones(k) / k
    return 2 * np.sqrt(np.convolve(i, ker, "same") ** 2 + np.convolve(q, ker, "same") ** 2)


def onset_near(e, sr, a, b, floor=0.02):
    """First crossing of half the peak inside samples [a, b), or None."""
    a, b = max(0, int(a)), min(len(e), int(b))
    if b - a < 10:
        return None
    seg = e[a:b]
    pk = seg.max()
    if pk < floor:
        return None
    k = int(np.argmax(seg >= pk / 2))
    return a + k


def selftest_rows(run, side, name):
    """The rows of every `SELFTEST <name> [...] @epoch` line in lane/<side>.txt, joined."""
    rows = []
    path = os.path.join(run, "lane", f"{side}.txt")
    if not os.path.exists(path):
        return rows
    head = f"SELFTEST {name} "
    with open(path, errors="replace") as fh:
        for line in fh:
            if line.startswith(head):
                try:
                    rows += json.loads(line[len(head):].rsplit(" @", 1)[0])
                except json.JSONDecodeError:
                    pass
    return rows


def share_sound_delay(run):
    """share_sound_delay_ms: capture to bob's mix per reported frame (module doc), or None."""
    origin = selftest_rows(run, "alice", "trace-share-clock")
    heard = selftest_rows(run, "bob", "trace-share-heard")
    if not origin or not heard:
        return None
    d = np.array([h[1] - origin[0][0] for h in heard], float)
    at = np.array([h[0] for h in heard], float)
    end = d[at >= at[-1] - 5000]
    return {"p50": round(float(np.median(d)), 1), "p95": round(float(np.percentile(d, 95)), 1),
            "max": round(float(d.max()), 1), "end_p50": round(float(np.median(end)), 1), "n": int(len(d))}


def main():
    run = sys.argv[1]
    quiet = "--quiet" in sys.argv
    meta = json.load(open(os.path.join(run, "run.json")))
    out = {"run": os.path.basename(os.path.normpath(run)), "sound": meta.get("sound")}
    out["share_sound_delay_ms"] = share_sound_delay(run)
    src = load_rec(run, "alice", "share-in")
    dst = load_rec(run, "bob", "mixer-out")
    if src is None or dst is None:
        out["error"] = f"missing recording (share-in {src is not None}, mixer-out {dst is not None})"
        json.dump(out, open(os.path.join(run, "sound.json"), "w"), indent=1)
        print(f"sound {out['run']}: {out['error']}")
        return 1
    sr = src["sr"]
    out["clock_spread_ms"] = {"share_in": src["spread_ms"], "mixer_out": dst["spread_ms"]}
    out["out_latency_ms"] = round(1000 * ((dst["ctx"].get("baseLatency") or 0) + (dst["ctx"].get("outputLatency") or 0)), 1)
    smono = src["x"].mean(axis=1)
    dmono = dst["x"].mean(axis=1)
    # Where bob's recording lies on alice's: sample offset of equal epoch times
    d0 = dst["epoch"](0)
    s_idx0 = int(round((d0 - src["epoch"](0)) / 1000 * sr))  # alice sample at bob's sample 0
    # Per 1 s chunk of alice's sound: the lag (ms on the epoch clock) to the same sound at bob
    es, ed = env(smono), env(dmono)
    step = 500  # 1 s of 2 ms envelope frames
    def chunk_lags(lo, hi):
        """Per 1 s chunk with sound: (alice sample, bob sample) of the best envelope match with bob
        between lo and hi envelope frames (2 ms) later on the epoch clock, peak >= 0.5."""
        found = []
        for c0 in range(0, len(es) - step, step):
            a = es[c0:c0 + step]
            # silence, or a steady sound with no envelope to match on
            if a.max() < 0.05 or a.std() < 0.1 * a.mean():
                continue
            b0 = (c0 * 96 - s_idx0) // 96
            if b0 + lo < 0 or b0 + step + hi > len(ed):
                continue
            b = ed[b0 + lo:b0 + step + hi]
            L, peak = xcorr_best(a - a.mean(), b - b.mean(), 0, hi - lo)
            if peak < 0.5:
                continue
            found.append((c0 * 96, (b0 + lo + L) * 96))
        return found

    # A first pass over 0..2 s; then each chunk again within +-150 ms of the median (a periodic
    # sound, the beeps or a steady tone, matches a neighbour as well)
    first = chunk_lags(0, 1000)
    chunk_lag = []
    if first:
        med = int(np.median([(sb - sa + s_idx0) // 96 for sa, sb in first]))
        chunk_lag = chunk_lags(max(0, med - 75), med + 75)
    lat = [dst["epoch"](sb) - src["epoch"](sa) for sa, sb in chunk_lag]
    if lat:
        out["audio_latency_ms"] = {"p50": round(float(np.median(lat)), 1), "p95": round(float(np.percentile(lat, 95)), 1),
                                   "min": round(float(np.min(lat)), 1), "chunks": len(lat)}
    if not chunk_lag:
        out["error"] = "the share's sound was not found in bob's output"
        json.dump(out, open(os.path.join(run, "sound.json"), "w"), indent=1)
        print(f"sound {out['run']}: {out['error']}")
        return 1
    # bob sample minus alice sample of the same sound: per aligned 1 s chunk, else the median
    g_shift = int(np.median([sb - sa for sa, sb in chunk_lag]))
    shift_of = {sa // 48000: sb - sa for sa, sb in chunk_lag}

    def to_bob(sa):
        return sa + shift_of.get(sa // 48000, g_shift)

    # Reference aligned onto bob's timeline, chunk by chunk (stretches with sound at alice only)
    ref_on = np.zeros_like(dmono)
    covered = np.zeros(len(dmono), bool)
    for sa in range(0, len(smono) - 48000, 48000):
        sb = to_bob(sa)
        if sb < 0 or sb + 48000 > len(dmono):
            continue
        ref_on[sb:sb + 48000] = smono[sa:sa + 48000]
        covered[sb:sb + 48000] = True
    # Only what bob could hear: from his first picture on (the share's sound before his watch
    # is not sent to him, and would read as a dropout)
    bdraws = json.load(open(os.path.join(run, "bob", "info.json")))["draws"]
    if bdraws:
        first = int((bdraws[0][1] - dst["epoch"](0)) / 1000 * sr)
        covered[:max(0, first)] = False
    if covered.any():
        lo, hi = np.nonzero(covered)[0][[0, -1]]
        out["scored_s"] = round(float(covered.sum()) / sr, 1)
        o_seg, r_seg = dmono[lo:hi], ref_on[lo:hi]
        ev = click_events(o_seg, r_seg)
        out["clicks"] = len(ev)
        out["clicks_loud"] = sum(1 for e in ev if e[3] > -40)
        holes = dropouts(o_seg, r_seg)
        out["dropouts"] = len(holes)
        out["dropout_ms"] = float(sum(b - a for a, b in holes))
        out["dropout_list"] = [[round(float(dst["epoch"](lo + a * HB)), 0), b - a] for a, b in holes[:20]]
        act = levels(r_seg, 4800) > -50
        if act.any():
            m = np.repeat(act, 4800)[: len(r_seg)]
            m = np.concatenate([m, np.zeros(len(r_seg) - len(m), bool)])
            out["level_delta_db"] = round(float(10 * np.log10(np.mean(o_seg[m] ** 2) / max(np.mean(r_seg[m] ** 2), 1e-12))), 2)
            out["rolloff99_hz"] = {"out": rolloff(o_seg[m], sr, 0.99), "ref": rolloff(r_seg[m], sr, 0.99)}
            out["rolloff95_hz"] = {"out": rolloff(o_seg[m], sr, 0.95), "ref": rolloff(r_seg[m], sr, 0.95)}
        out["clip_samples"] = int(np.sum(np.abs(dst["x"]) >= 0.999))
    # Stereo: the left-only and right-only stretches, found on alice's share-in
    if meta.get("sound") == "stereo-test":
        sl, srr = src["x"][:, 0], src["x"][:, 1]
        fl = levels(sl, 4800)
        fr = levels(srr, 4800)
        left_only = np.nonzero((fl > -20) & (fr < -60))[0]
        right_only = np.nonzero((fr > -20) & (fl < -60))[0]
        res = {"located": "level"}
        if not len(left_only) or not len(right_only):
            # No one-sided stretch at alice (a mono source): take them from the file's own layout,
            # left-only 0.5-3.5 s and right-only 4.5-7.5 s of each 20 s loop from her first picture
            caps = json.load(open(os.path.join(run, "alice", "info.json")))["captures"]
            if caps:
                grid = np.arange(0, len(sl), 4800)
                eg = src["epoch"](grid)
                def frames_in(a_ms, b_ms):
                    out_f = []
                    for loop in range(0, 8):
                        t0 = caps[0][1] + loop * 20000
                        for t in np.arange(t0 + a_ms, t0 + b_ms, 100.0):
                            if eg[0] <= t <= eg[-1]:
                                out_f.append(int(np.interp(t, eg, grid) // 4800))
                    return np.array(sorted(set(out_f)), int)
                left_only, right_only = frames_in(500, 3400), frames_in(4500, 7400)
                res["located"] = "layout"
        for name, frames, num, den in (("left", left_only, 0, 1), ("right", right_only, 1, 0)):
            vals, svals = [], []
            for f in frames:
                sa = f * 4800
                s_seg = src["x"][sa + 960:sa + 3840]
                if len(s_seg):
                    s_num, s_den = np.mean(s_seg[:, num] ** 2), np.mean(s_seg[:, den] ** 2)
                    if s_num + s_den > 1e-9:
                        svals.append(10 * np.log10(max(s_num, 1e-12) / max(s_den, 1e-12)))
                sb = to_bob(sa)
                if sb + 4800 > len(dst["x"]) or sb < 0:
                    continue
                seg = dst["x"][sb + 960:sb + 3840]
                e_num, e_den = np.mean(seg[:, num] ** 2), np.mean(seg[:, den] ** 2)
                if e_num + e_den > 1e-9:
                    vals.append(10 * np.log10(max(e_num, 1e-12) / max(e_den, 1e-12)))
            res[f"sep_{name}_db"] = round(float(np.median(vals)), 1) if vals else None
            res[f"{name}_frames"] = len(vals)
            # The same stretches where the sound enters the share: the source's own separation
            res[f"source_sep_{name}_db"] = round(float(min(60.0, np.median(svals))), 1) if svals else None
        res["kept"] = bool(res.get("sep_left_db") is not None and res.get("sep_right_db") is not None
                           and res["sep_left_db"] > 10 and res["sep_right_db"] > 10)
        res["source_stereo"] = bool(res.get("source_sep_left_db") is not None
                                    and res.get("source_sep_right_db") is not None
                                    and res["source_sep_left_db"] > 10 and res["source_sep_right_db"] > 10)
        out["stereo"] = res
    # A/V: flash frames against beeps
    if meta.get("sound") == "flash-beep":
        sq = os.environ.get("SHARE_Q_DIR") or os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "target", "share-q"))
        tpath = os.path.join(sq, "assets", "scenes", meta["scene"], "truth.json")
        truth = json.load(open(tpath))
        flashes = set(truth["flash_frames"])
        ainfo = json.load(open(os.path.join(run, "alice", "info.json")))
        binfo = json.load(open(os.path.join(run, "bob", "info.json")))
        caps = ainfo["captures"]
        draws = binfo["draws"]
        es_b = beep_env(smono, sr)
        ed_b = beep_env(dmono, sr)
        s_ep0 = src["epoch"](0)
        d_ep0 = dst["epoch"](0)
        rows = []
        not_drawn = 0
        # Flashes captured while bob watched (from his first picture to 1 s before his last)
        w0 = draws[0][1] if draws else 0
        w1 = draws[-1][1] - 1000 if draws else 0
        for ci, (n, cat) in enumerate(caps):
            if n not in flashes or not (w0 <= cat <= w1):
                continue
            # the draw of this capture (the first draw of n after it, before the next loop)
            dr = [d[1] for d in draws if d[0] == n and cat <= d[1] < cat + 5000]
            # S: beep at alice near the capture
            sa = (cat - s_ep0) / 1000 * sr
            s_on = onset_near(es_b, sr, sa - 0.3 * sr, sa + 0.3 * sr)
            if s_on is None:
                continue
            S = float(src["epoch"](s_on))
            # B: the same beep at bob, 0..1.5 s after S
            ba = (S - d_ep0) / 1000 * sr
            b_on = onset_near(ed_b, sr, ba, ba + 1.5 * sr, floor=0.01)
            B = float(dst["epoch"](b_on)) if b_on is not None else None
            if not dr:
                not_drawn += 1
            D = dr[0] if dr else None
            rows.append({"n": n, "C": cat, "S": round(S, 1), "D": D, "B": None if B is None else round(B, 1),
                         "av_src": round(S - cat, 1),
                         "av_view": None if (B is None or D is None) else round(B - D, 1),
                         "audio_lat": None if B is None else round(B - S, 1),
                         "video_lat": None if D is None else round(D - cat, 1)})
        ok = [r for r in rows if r["av_view"] is not None]
        out["av"] = {"flashes": len(rows), "flashes_not_drawn": not_drawn,
                     "beeps_not_heard": sum(1 for r in rows if r["B"] is None)}
        if ok:
            av = np.array([r["av_view"] for r in ok])
            avs = np.array([r["av_src"] for r in ok])
            add = av - avs
            out["av"].update({
                "av_view_ms": {"p50": round(float(np.median(av)), 1), "min": round(float(av.min()), 1), "max": round(float(av.max()), 1)},
                "av_src_ms": {"p50": round(float(np.median(avs)), 1), "min": round(float(avs.min()), 1), "max": round(float(avs.max()), 1)},
                "av_added_ms": {"p50": round(float(np.median(add)), 1), "min": round(float(add.min()), 1), "max": round(float(add.max()), 1)},
            })
        out["av"]["rows"] = rows
    json.dump(out, open(os.path.join(run, "sound.json"), "w"), indent=1)
    if not quiet:
        brief = {k: out.get(k) for k in ("audio_latency_ms", "share_sound_delay_ms", "clicks", "dropouts", "dropout_ms",
                                         "level_delta_db", "rolloff99_hz")}
        if "stereo" in out:
            brief["stereo"] = out["stereo"]
        if "av" in out:
            brief["av"] = {k: v for k, v in out["av"].items() if k != "rows"}
        print(f"sound {out['run']}: {json.dumps(brief)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
