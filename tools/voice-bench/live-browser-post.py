#!/usr/bin/env python3
"""The browser live lane's post-processing (live-browser.sh runs it): from what the lane pulled
over DevTools to out.wav, sent.wav and manifest.json, with sanity checks. No PESQ/DNSMOS here:
scoring is the scorer's job (tools/voice-bench/score.py).

Clocks: both browsers run on this machine, so their Date.now() is one wall clock.
  bob    each 1 s tap chunk carries the render frame and Date.now() its first quantum was
         rendered at; wall(frame) = median(wall - frame / sr) + frame / sr.
  alice  each 20 ms capture frame's arrival on her main thread; the stream's start is the
         lower envelope min(arrival_k - (k + 1) * 20 ms) (arrival is never early, often late).
Alignment is by cross-correlation with ref.wav: ref sample 0 in sent and in out. The mouth-to-
ear estimate is bob's render wall clock of ref sample 0 minus alice's capture wall clock of it:
it holds the encoder, the network, the relay, the jitter buffer and the decoder, and leaves out
both fake devices (no real input or output latency).
"""

import argparse
import json
import os
import re
import subprocess

import numpy as np
import soundfile as sf
from scipy import signal

FRAME = 960


def lines(path):
    """SELFTEST lines as (name, data, wall_ms)."""
    out = []
    if not os.path.exists(path):
        return out
    for ln in open(path, errors="replace"):
        m = re.match(r"SELFTEST (\S+)(?: (.*))? @(\d+)\s*$", ln.strip())
        if not m:
            continue
        data = None
        if m.group(2):
            try:
                data = json.loads(m.group(2))
            except ValueError:
                data = m.group(2)
        out.append((m.group(1), data, int(m.group(3))))
    return out


def first(ls, name):
    return next(((d, w) for n, d, w in ls if n == name), (None, None))


def last(ls, name):
    return next(((d, w) for n, d, w in reversed(ls) if n == name), (None, None))


def frame_db(x):
    n = len(x) // FRAME
    f = x[: n * FRAME].reshape(n, FRAME)
    return 10 * np.log10(np.mean(f * f, axis=1) + 1e-12)


def xcorr_lag(ref, sig):
    """Lag (samples) of ref in sig, the peak, and the second peak outside +-20 ms of it."""
    c = signal.correlate(sig, ref, mode="full", method="fft")
    lags = np.arange(-len(ref) + 1, len(sig))
    a = np.abs(c)
    i = int(np.argmax(a))
    lag = int(lags[i])
    guard = 960
    a2 = a.copy()
    a2[max(0, i - guard): i + guard] = 0
    second = float(a2.max() / a[i]) if a[i] > 0 else 0.0
    return lag, second


def pearson_at(ref, sig, lag):
    """Correlation of ref with sig[lag:lag+len(ref)], the overlap only."""
    a0 = max(0, -lag)
    b0 = max(0, lag)
    n = min(len(ref) - a0, len(sig) - b0)
    if n <= FRAME:
        return 0.0, 0.0
    r = ref[a0: a0 + n]
    s = sig[b0: b0 + n]
    c = float(np.corrcoef(r, s)[0, 1])
    gain_db = 20 * np.log10((np.std(s) + 1e-12) / (np.std(r) + 1e-12))
    return c, gain_db


GOOD_WINDOW = 0.4  # |waveform corr| a window needs before its lag is trusted


def windowed_lags(ref, sig, lag, sr, win_s=2.0, search_s=0.3):
    """Per 2 s window of ref with speech energy: its own best lag (samples) within +-0.3 s of
    `lag`, and |corr| there. The browser's AEC/NS/AGC (and Opus) shift phase by frequency, so
    the sign of a waveform correlation means nothing here: only its size, and the lag."""
    rows = []
    w = int(win_s * sr)
    s = int(search_s * sr)
    for t0 in range(0, len(ref) - w + 1, w):
        t1 = t0 + w
        r = ref[t0:t1]
        if 20 * np.log10(np.std(r) + 1e-12) < -40:
            continue
        o0 = t0 + lag - s
        o1 = t1 + lag + s
        if o0 < 0 or o1 > len(sig):
            continue
        c = np.abs(signal.correlate(sig[o0:o1], r, mode="valid", method="fft"))
        i = int(np.argmax(c))
        wl = lag - s + i
        cc, _ = pearson_at(r, sig[t0 + wl: t1 + wl], 0)
        # A second copy of the same speech would be a second peak away from the first
        c2 = c.copy()
        c2[max(0, i - 960): i + 960] = 0
        rows.append((t0, wl, abs(cc), float(c2.max() / c[i]) if c[i] > 0 else 0.0))
    return rows


def lag_steps(rows, sr, min_ms=5.0):
    """Where the lag of trusted windows moves by min_ms or more: (ref time s, step ms)."""
    good = [(t, wl) for t, wl, cc, _ in rows if cc >= GOOD_WINDOW]
    return [[round(good[i][0] / sr, 1), round((good[i][1] - good[i - 1][1]) / sr * 1000, 1)]
            for i in range(1, len(good)) if abs(good[i][1] - good[i - 1][1]) / sr * 1000 >= min_ms]


def piecewise(ref, sig, rows, lag, sr):
    """sig aligned to ref window by window (trusted windows' own lags, else the nearest)."""
    good = [(t, wl) for t, wl, cc, _ in rows if cc >= GOOD_WINDOW] or [(0, lag)]
    out = np.zeros(len(ref))
    w = int(2.0 * sr)
    for t0 in range(0, len(ref), w):
        wl = min(good, key=lambda g: abs(g[0] - t0))[1]
        a, b = t0, min(len(ref), t0 + w)
        s0, s1 = max(0, a + wl), min(len(sig), b + wl)
        if s1 > s0:
            out[s0 - wl: s1 - wl] = sig[s0:s1]
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--run", required=True)
    ap.add_argument("--profile", required=True)
    ap.add_argument("--qdisc", default="")
    ap.add_argument("--track", required=True)
    ap.add_argument("--root", required=True)
    ap.add_argument("--chrome", default="")
    ap.add_argument("--lane-seconds", type=int, default=0)
    ap.add_argument("--apm", default="1")
    ap.add_argument("--keep-raw", action="store_true", help="keep raw-tap/raw-sent (to run this again)")
    a = ap.parse_args()
    run = a.run
    lane = os.path.join(run, "lane")
    track = json.load(open(a.track))
    ref, sr = sf.read(os.path.join(run, "ref.wav"), dtype="float64")
    alice = lines(os.path.join(lane, "alice.txt"))
    bob = lines(os.path.join(lane, "bob.txt"))
    checks = {}
    problems = []

    # ── bob's tap ──
    tinfo = json.load(open(os.path.join(run, "raw-tap.json")))
    tap = np.fromfile(os.path.join(run, "raw-tap.f32"), dtype="<f4").astype(np.float64)
    chunks = tinfo["tap"]
    nodes = sorted({c["node"] for c in chunks})
    if len(nodes) > 1:
        problems.append(f"{len(nodes)} mixer nodes (graph rebuilt): only the last is used")
        keep = [i for i, c in enumerate(chunks) if c["node"] == nodes[-1]]
        starts = np.cumsum([0] + [c["n"] for c in chunks])
        tap = np.concatenate([tap[starts[i]: starts[i] + chunks[i]["n"]] for i in keep])
        chunks = [chunks[i] for i in keep]
    tap_sr = chunks[0]["sampleRate"]
    if tap_sr != sr:
        problems.append(f"tap sample rate {tap_sr} != {sr}")
    holes = [i for i in range(1, len(chunks)) if chunks[i]["frame"] != chunks[i - 1]["frame"] + chunks[i - 1]["n"]]
    if holes:
        problems.append(f"tap not contiguous at chunks {holes[:5]}")
    frame0 = chunks[0]["frame"]
    offs = np.array([c["wall"] / 1000 - c["frame"] / tap_sr for c in chunks if c["n"] > 0])
    bob_off = float(np.median(offs))
    bob_wall = lambda i: bob_off + (frame0 + i) / tap_sr  # noqa: E731
    render_spread_ms = float((np.percentile(offs, 95) - np.percentile(offs, 5)) * 1000)

    # ── alice's sent frames ──
    sinfo = json.load(open(os.path.join(run, "raw-sent.json")))
    sent = np.fromfile(os.path.join(run, "raw-sent.f32"), dtype="<f4").astype(np.float64)
    arr = np.array(sinfo["sent_arrivals"], dtype=np.float64) / 1000
    flen = sinfo["sent_frame_len"] or FRAME
    sent_start = float(np.min(arr - (np.arange(len(arr)) + 1) * flen / sr)) if len(arr) else None
    late = arr - (sent_start + (np.arange(len(arr)) + 1) * flen / sr) if len(arr) else np.array([0.0])

    # ── talk window ──
    _, talk_start = first(alice, "transmit-started")
    _, talk_stop = first(alice, "transmit-stopped")
    gum, _ = first(alice, "bench-gum")

    # ── alignment ──
    lag_sent, second_sent = xcorr_lag(ref, sent) if len(sent) else (0, 0.0)
    corr_sent, gain_sent = pearson_at(ref, sent, lag_sent) if len(sent) else (0.0, 0.0)
    lag_out, second_out = xcorr_lag(ref, tap)
    corr_out, gain_out = pearson_at(ref, tap, lag_out)
    segs = track["segments"]
    win_out = windowed_lags(ref, tap, lag_out, sr)
    win_sent = windowed_lags(ref, sent, lag_sent, sr) if len(sent) else []
    good_out = [r for r in win_out if r[2] >= GOOD_WINDOW]
    wl_ms = [r[1] / sr * 1000 for r in good_out]
    # The start of the track is the alignment a single offset gives
    if good_out:
        lag_out = good_out[0][1]
    # Mouth to ear per window both sides trust: bob's render clock of that ref window minus
    # alice's capture clock of it (both carry any capture slip, so it cancels)
    sent_by_t = {t: wl for t, wl, cc, _ in win_sent if cc >= GOOD_WINDOW}
    m2e = [(bob_wall(wl) - (sent_start + sent_by_t[t] / sr)) * 1000
           for t, wl, cc, _ in good_out if t in sent_by_t and sent_start is not None]
    second_win = float(np.median([r[3] for r in good_out])) if good_out else 1.0
    m2e_ms = float(np.median(m2e)) if m2e else None

    # ── trim: 1 s before the talk to 2 s after it ──
    def idx(wall_s):
        return int(round((wall_s - bob_off) * tap_sr)) - frame0

    lo = max(0, idx(talk_start / 1000 - 1.0)) if talk_start else 0
    hi = min(len(tap), idx(talk_stop / 1000 + 2.0)) if talk_stop else len(tap)
    if talk_stop and idx(talk_stop / 1000 + 2.0) > len(tap):
        problems.append(f"tap ends {(idx(talk_stop / 1000 + 2.0) - len(tap)) / sr:.2f} s before talk end + 2 s")
    out = tap[lo:hi]
    ref_at_out = lag_out - lo
    if ref_at_out < 0 or ref_at_out + len(ref) > len(out):
        problems.append("out.wav does not hold all of ref at the found lag")

    # ── sanity on the aligned overlap ──
    rdb = frame_db(ref)
    aligned = piecewise(ref, tap, win_out, lag_out, sr)
    odb = frame_db(aligned)
    speech = rdb > -40
    pause = rdb < -70
    out_speech_db = float(10 * np.log10(np.mean(10 ** (odb[speech] / 10)))) if speech.any() else None
    out_pause_db = float(10 * np.log10(np.mean(10 ** (odb[pause] / 10)))) if pause.any() else None
    # A 20 ms frame of speech that came out 30 dB or more below the ref's
    dropouts = int(np.sum(speech & (odb < rdb - 30)))
    env_corr = float(np.corrcoef(np.maximum(rdb, -60), np.maximum(odb, -60))[0, 1])
    sent_env_corr = None
    if len(sent):
        sdb = frame_db(piecewise(ref, sent, win_sent, lag_sent, sr))
        sent_env_corr = float(np.corrcoef(np.maximum(rdb, -60), np.maximum(sdb, -60))[0, 1])
    exact_zero_runs = 0
    z = (aligned == 0).astype(np.int8)
    if z.any():
        d = np.diff(np.concatenate([[0], z, [0]]))
        runs = np.nonzero(d == -1)[0] - np.nonzero(d == 1)[0]
        exact_zero_runs = int(np.sum(runs >= 48))  # >= 1 ms of digital silence

    def inserted_zeros(x_aligned):
        """Runs of >= 1 ms exact zeros in x (aligned to ref window by window) where the ref
        itself is above -40 dBFS: digital silence that was not in the input."""
        zz = (x_aligned == 0).astype(np.int8)
        if not zz.any():
            return []
        d = np.diff(np.concatenate([[0], zz, [0]]))
        st, en = np.nonzero(d == 1)[0], np.nonzero(d == -1)[0]
        found = []
        for u, v in zip(st, en):
            if v - u < 48 or u == 0 or v >= len(ref):
                continue
            r = ref[u:v]
            if 20 * np.log10(np.sqrt(np.mean(r * r)) + 1e-12) > -40:
                found.append([round(u / sr, 3), int(v - u)])
        return found

    sent_zero_runs = inserted_zeros(piecewise(ref, sent, win_sent, lag_sent, sr)) if len(sent) else []
    out_zero_runs = inserted_zeros(aligned)
    final = chunks[-1].get("counters") or {}
    vstats, _ = last(bob, "voice-stats")
    decoder, _ = last(bob, "voice-decoder")
    tapdone, _ = last(bob, "bench-tap-done")
    lossy = a.profile in ("lossy5", "burst")
    checks["out_not_silent"] = out_speech_db is not None and out_speech_db > -50
    checks["out_is_ref_speech"] = env_corr > 0.8 and len(good_out) >= 0.8 * max(1, len(win_out))
    checks["out_not_doubled"] = second_win < 0.5
    checks["pauses_quiet"] = out_pause_db is not None and out_pause_db < -50
    checks["aligned_window_lags_within_200ms"] = bool(wl_ms) and (max(wl_ms) - min(wl_ms)) <= 200
    checks["out_covers_ref"] = 0 <= ref_at_out and ref_at_out + len(ref) <= len(out)
    checks["sent_is_ref"] = sent_env_corr is not None and sent_env_corr > 0.8
    checks["decoder_is_worklet"] = (decoder or {}).get("decoder") == "worklet"
    if lossy:
        checks["concealment_seen"] = (final.get("fec", 0) + final.get("plc", 0)) > 0
    elif a.profile == "clean":
        checks["no_loss_counted"] = final.get("lost", 0) == 0

    qstats = ""
    qp = os.path.join(lane, "qdisc-stats.txt")
    if os.path.exists(qp):
        qstats = open(qp).read().strip()
    relay_log = os.path.join(lane, "server.log")
    tunnel = 0
    if os.path.exists(relay_log):
        tunnel = sum(1 for ln in open(relay_log, errors="replace") if re.search(r"tunnel|tcp fallback", ln, re.I))
    times = {}
    tp = os.path.join(lane, "times.json")
    if os.path.exists(tp):
        times = json.load(open(tp))
    try:
        commit = subprocess.run(["git", "-C", a.root, "rev-parse", "--short", "HEAD"], capture_output=True,
                                text=True).stdout.strip()
        dirty = subprocess.run(["git", "-C", a.root, "status", "--porcelain", "--untracked-files=no"],
                               capture_output=True, text=True).stdout.strip()
    except OSError:
        commit, dirty = "", ""

    sf.write(os.path.join(run, "out.wav"), np.clip(out, -1, 1), sr, subtype="PCM_16")
    if len(sent):
        sf.write(os.path.join(run, "sent.wav"), np.clip(sent, -1, 1), sr, subtype="PCM_16")

    manifest = {
        "lane": "browser-live (B2)",
        "profile": a.profile,
        "qdisc": a.qdisc or None,
        "qdisc_note": "on loopback: voice crosses it twice (alice->relay, relay->bob)",
        "commit": commit + ("+edits" if dirty else ""),
        "chrome": a.chrome,
        "browser_apm": "as the app asks (AEC/NS/AGC on)" if a.apm != "0" else "off (bench_apm=0)",
        "lane_seconds": a.lane_seconds,
        "sample_rate": sr,
        "files": {
            "ref": "ref.wav: the file alice's fake microphone played",
            "out": "out.wav: bob's mixer-worklet output after the limiter, before the master gain",
            "sent": "sent.wav: alice's capture-worklet frames as handed to her encoder",
        },
        "align": {
            "ref_at_out_s": round(ref_at_out / sr, 5),
            "ref_at_sent_s": round(lag_sent / sr, 5),
            "note": "ref_at_out_s aligns the start of the track; the lag can move later (lag_steps). "
                    "Waveform correlation is unsigned: the browser's processing shifts phase by band",
            "out_env_corr": round(env_corr, 4),
            "out_abs_corr_global": round(abs(corr_out), 4),
            "out_gain_db": round(gain_out, 2),
            "out_second_peak_ratio": round(second_out, 3),
            "out_second_peak_ratio_window_median": round(second_win, 3),
            "sent_env_corr": round(sent_env_corr, 4) if sent_env_corr is not None else None,
            "sent_abs_corr_global": round(abs(corr_sent), 4),
            "sent_gain_db": round(gain_sent, 2),
            "sent_second_peak_ratio": round(second_sent, 3),
            "windows_trusted": [len(good_out), len(win_out)],
            "window_lags": {"cols": ["ref_t_s", "out_lag_ms", "out_abs_corr", "sent_lag_ms", "sent_abs_corr"],
                            "rows": [[round(t / sr, 1), round(wl / sr * 1000, 1), round(cc, 3),
                                      next((round(x / sr * 1000, 1) for tt, x, _, _ in win_sent if tt == t), None),
                                      next((round(c2, 3) for tt, _, c2, _ in win_sent if tt == t), None)]
                                     for t, wl, cc, _ in win_out]},
            "lag_steps_out": lag_steps(win_out, sr),
            "lag_steps_sent": lag_steps(win_sent, sr),
            "window_lag_span_ms": round(max(wl_ms) - min(wl_ms), 1) if wl_ms else None,
        },
        "timing": {
            "talk_start_wall_ms": talk_start,
            "talk_stop_wall_ms": talk_stop,
            "gum": gum,
            "sent_start_wall_ms": round(sent_start * 1000, 1) if sent_start is not None else None,
            "sent_arrival_late_ms_p50_p99_max": [round(float(np.percentile(late, q)) * 1000, 1) for q in (50, 99, 100)],
            "bob_render_offset_spread_ms_p5_p95": round(render_spread_ms, 1),
            "mouth_to_ear_ms": round(m2e_ms, 1) if m2e_ms is not None else None,
            "mouth_to_ear_ms_min_max": [round(min(m2e), 1), round(max(m2e), 1)] if m2e else None,
            "mouth_to_ear_note": "alice capture-worklet frame (main-thread arrival envelope) to bob render; "
                                 "no real device latency on either side",
            "out_trim": {"from_wall_ms": round(bob_wall(lo) * 1000, 1), "to_wall_ms": round(bob_wall(hi) * 1000, 1)},
            "lane_times": times,
        },
        "levels": {
            "out_speech_dbfs": round(out_speech_db, 2) if out_speech_db is not None else None,
            "out_pause_dbfs": round(out_pause_db, 2) if out_pause_db is not None else None,
            "ref_speech_dbfs": round(float(10 * np.log10(np.mean(10 ** (rdb[speech] / 10)))), 2),
            "dropout_frames_in_speech": dropouts,
            "speech_frames": int(speech.sum()),
            "exact_zero_runs_ge_1ms": exact_zero_runs,
            "inserted_zero_runs_sent": sent_zero_runs,
            "inserted_zero_runs_out": out_zero_runs,
            "inserted_zero_runs_note": "[ref time s, samples]: >= 1 ms of exact zeros where ref.wav is above -40 dBFS "
                                       "(window-by-window alignment, so a run near a lag step can be off by its step)",
        },
        "worklet_counters": final,
        "worklet_counters_note": "decoded: packets played; fec: lost frames rebuilt from the next packet's FEC; "
                                 "plc: concealed; stallPlc: of fec+plc, bridged with the buffer empty; "
                                 "silentLost: lost, nothing to conceal with; gaps: a playing lane went silent "
                                 "(eotEnds of them at end of transmission); sheds: surplus frames dropped; "
                                 "maxTarget: jitter target (frames); played/lost: the app's own voice stats "
                                 "(lost = fec + plc + silentLost)",
        "per_second": {"cols": ["t_s", "target_frames", "depth_avg"],
                       "rows": [[round((c["frame"] - frame0) / tap_sr, 2), c["target"], round(c["depth"], 2)]
                                for c in chunks]},
        "voice_stats": vstats,
        "voice_decoder": decoder,
        "tap_done": tapdone,
        "relay_tunnel_lines": tunnel,
        "qdisc_stats": qstats,
        "checks": checks,
        "problems": problems,
        "track": track,
    }
    json.dump(manifest, open(os.path.join(run, "manifest.json"), "w"), indent=1)
    # B3: the phrase spans (ref.wav samples) for score.py, which chunks its
    # alignment and runs its onset/dropout rules per phrase
    json.dump({"fs": 48000, "phrases": [[int(s0 * 48000), int(e0 * 48000)] for s0, e0 in segs], "marks": []},
              open(os.path.join(run, "timeline.json"), "w"))
    for f in () if a.keep_raw else ("raw-tap.f32", "raw-sent.f32", "raw-tap.json", "raw-sent.json"):
        p = os.path.join(run, f)
        if os.path.exists(p):
            os.remove(p)

    bad = [k for k, v in checks.items() if not v]
    print(f"{a.profile}: env corr {env_corr:.3f} (sent {sent_env_corr}), gain {gain_out:+.1f} dB, "
          f"m2e {m2e_ms if m2e_ms is None else round(m2e_ms)} ms, lag span "
          f"{manifest['align']['window_lag_span_ms']} ms (steps out {manifest['align']['lag_steps_out']}, sent "
          f"{manifest['align']['lag_steps_sent']}), counters {final}, dropouts {dropouts}/{int(speech.sum())}")
    print("checks: " + ("all pass" if not bad else "FAIL " + ", ".join(bad)) +
          ("" if not problems else " | problems: " + "; ".join(problems)))
    return 0 if not bad else 1


if __name__ == "__main__":
    raise SystemExit(main())
