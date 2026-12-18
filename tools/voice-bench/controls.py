#!/usr/bin/env python3
"""B3: negative controls for the offline voice bench. Every metric is trusted
only if a KNOWN injected defect moves it by the expected amount and the clean
control does not.

    flock target/heavy.lock target/voice-bench/venv/bin/python -I \
        tools/voice-bench/controls.py [OUT_DIR] [--only a,b,...]

Runs the bench binary (build it first: tools/voice-bench/run.sh builds it into
target/voice-bench/build), injects defects by post-processing
out.wav or with the bench's B3 switches (--diag no-fec, --diag no-aec,
--mixer-stall), scores with score.py and writes OUT_DIR/controls.json plus a
markdown table (OUT_DIR/controls.md). Takes about 2-3 min. WAVs are kept only
for the failing controls' runs (KEEP=1 keeps all).
"""
import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys

import numpy as np
import soundfile as sf

HERE = os.path.dirname(os.path.abspath(__file__))
VB = os.environ.get("VOICE_BENCH_DIR") or os.path.abspath(os.path.join(HERE, "..", "..", "target", "voice-bench"))
BENCH = os.path.join(VB, "build", "release", "examples", "voice_bench")
DNS = os.path.join(VB, "assets", "dnsmos")
RAW = os.path.join(VB, "assets", "raw")
FS = 48_000

spec = importlib.util.spec_from_file_location("vb_score", os.path.join(HERE, "score.py"))
S = importlib.util.module_from_spec(spec)
spec.loader.exec_module(S)

ROWS = []  # (control, injected, expected, observed, pass)


def row(ctl, inj, exp, obs, ok):
    ROWS.append([ctl, inj, exp, obs, bool(ok)])
    print(f"[{'PASS' if ok else 'FAIL'}] {ctl}: {inj} | expected {exp} | observed {obs}", file=sys.stderr)


def bench(out, *args):
    os.makedirs(out, exist_ok=True)
    r = subprocess.run([BENCH, "--out", out, *args], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f"bench failed {args}: {r.stderr}")
    return json.load(open(os.path.join(out, "counters.json")))


def score(run, pesq=True, dnsmos=False):
    res = S.score(run, DNS if dnsmos else None, dnsmos, pesq)
    json.dump(res, open(os.path.join(run, "scores.json"), "w"), indent=1)
    return res


def rd(p):
    x, fs = sf.read(p, dtype="float32")
    assert fs == FS
    return x


def wr(p, x):
    sf.write(p, np.asarray(x, dtype=np.float32), FS, subtype="FLOAT")


def variant(base, name, out):
    """A copy of run `base` with out.wav replaced (ref, timeline, counters kept)."""
    d = os.path.join(os.path.dirname(base), name)
    os.makedirs(d, exist_ok=True)
    for f in ("ref.wav", "timeline.json", "counters.json"):
        shutil.copy(os.path.join(base, f), d)
    tl = json.load(open(os.path.join(d, "timeline.json")))
    tl["marks"] = []  # nothing may be "explained" by a bench mark
    json.dump(tl, open(os.path.join(d, "timeline.json"), "w"))
    wr(os.path.join(d, "out.wav"), out)
    return d


def loud_points(out, lat_ms, phrases, n, skip=0, span=480):
    """n out positions in the middle third of distinct phrases from which out
    stays loud for `span` samples (every 10 ms RMS > -30 dBFS)."""
    lag = int(lat_ms / 1000 * FS)
    pts = []
    for s, e in phrases[skip:]:
        a, b = s + lag + (e - s) // 3, s + lag + 2 * (e - s) // 3
        for c in range(a, b - span, 240):
            if all(S.level_db(out[x : x + 480]) > -30 for x in range(c, c + span - 479, 240)):
                pts.append(c + 240)
                break
        if len(pts) == n:
            break
    return pts


def near(ms_list, at_ms, tol):
    return [m for m in ms_list if abs(m - at_ms) <= tol]


# ── controls ───────────────────────────────────────────────────────────────
def ctl_clicks(O, base_runs):
    for tag, base in base_runs:
        s0 = json.load(open(os.path.join(base, "scores.json")))
        out = rd(os.path.join(base, "out.wav"))
        ph = json.load(open(os.path.join(base, "timeline.json")))["phrases"]
        c0 = s0["clicks"]
        pts = loud_points(out, s0["latency_ms"], ph, 3, skip=1)
        # a1: one 5 ms digital-zero dropout, hard edges
        g = out.copy()
        at = pts[0]
        g[at : at + 240] = 0
        r = score(variant(base, f"{tag}-a-gap5", g), pesq=False)
        hit = near([c[0] for c in r["click_list"]], at / FS * 1000, 8)
        at_ref = (at / FS - s0["latency_ms"] / 1000) * 1000
        # +-25 ms: per-phrase lags differ from the global one by 20 ms steps
        dhit = near([x[0] for x in r["dropout_list"]], at_ref, 25)
        row(
            f"a. clicks/dropouts ({tag})",
            f"5 ms zero gap at {at / FS:.3f} s",
            f"dropouts {s0['dropouts']} -> {s0['dropouts'] + 1} at the gap (5 ms); clicks unchanged or +1 there",
            f"dropouts {r['dropouts']} ({[x for x in r['dropout_list'] if abs(x[0] - at_ref) <= 25]}); "
            f"clicks {c0} -> {r['clicks']} (at gap {len(hit)})",
            r["dropouts"] == s0["dropouts"] + 1 and len(dhit) == 1 and r["clicks"] - c0 == len(hit) <= 1,
        )
        # a2: a splice: 24 samples (0.5 ms) skipped at the point in a loud
        # 10 ms stretch where it jumps the most
        at = pts[1]
        w = np.arange(at, at + 480)
        k = 24
        jump = np.abs(out[w] - out[w + k])
        j = int(w[np.argmax(jump)])
        sp = np.concatenate([out[:j], out[j + k :], np.zeros(k, np.float32)])
        r = score(variant(base, f"{tag}-a-splice", sp), pesq=False)
        hit = near([c[0] for c in r["click_list"]], j / FS * 1000, 8)
        row(
            f"a. clicks ({tag})",
            f"splice (0.5 ms skipped, step {float(jump.max()):.3f}) at {j / FS:.3f} s",
            f"clicks {c0} -> {c0 + 1}, event at the splice; dropouts unchanged",
            f"clicks {r['clicks']} (loud {r['clicks_loud']}), event at splice: {len(hit)}; dropouts "
            f"{s0['dropouts']} -> {r['dropouts']}",
            r["clicks"] == c0 + 1 and len(hit) == 1 and r["dropouts"] == s0["dropouts"],
        )
        # sensitivity: single-sample steps (DC step from here on) of rising size
        sens = []
        for amp in (0.01, 0.02, 0.05, 0.1, 0.2):
            st = out.copy()
            st[pts[2] :] += amp
            st[pts[2] + 4800 :] -= amp  # a 100 ms DC step (two edges, 100 ms apart)
            r = score(variant(base, f"{tag}-a-step{amp}", st), pesq=False)
            hits = len(near([c[0] for c in r["click_list"]], pts[2] / FS * 1000, 8)) + len(
                near([c[0] for c in r["click_list"]], (pts[2] + 4800) / FS * 1000, 8)
            )
            sens.append(f"{amp}: {hits}/2")
            shutil.rmtree(os.path.join(os.path.dirname(base), f"{tag}-a-step{amp}"))
        row(
            f"a. clicks ({tag}) sensitivity",
            "100 ms DC step in loud speech, both edges",
            "the smallest step found (informative)",
            ", ".join(sens),
            True,
        )
        # the same in a pause between phrases (ref silent)
        lag = int(s0["latency_ms"] / 1000 * FS)
        q = (ph[3][1] + ph[4][0]) // 2 + lag
        sens = []
        for amp in (0.0003, 0.001, 0.003, 0.01):
            st = out.copy()
            st[q] += amp  # a single-sample impulse
            r = score(variant(base, f"{tag}-a-imp{amp}", st), pesq=False)
            hits = len(near([c[0] for c in r["click_list"]], q / FS * 1000, 8))
            sens.append(f"{amp}: {hits} (total {r['clicks'] - c0:+d})")
            shutil.rmtree(os.path.join(os.path.dirname(base), f"{tag}-a-imp{amp}"))
        row(
            f"a. clicks ({tag}) sensitivity",
            "single-sample impulse in a pause",
            "the smallest impulse found (informative)",
            ", ".join(sens),
            True,
        )
        row(
            f"a. clicks ({tag}) clean",
            "nothing",
            "0 events" if tag == "codec" else "baseline (informative)",
            f"clicks {c0} (loud {s0['clicks_loud']})",
            c0 == 0 if tag == "codec" else True,
        )


def ctl_fec(O, seeds):
    for sd in seeds:
        res = {}
        for tag, extra in (("fec", []), ("nofec", ["--diag", "no-fec"])):
            d = os.path.join(O, f"b-loss3-s{sd}-{tag}")
            bench(d, "--net", "loss3", "--mode", "always", "--seed", str(sd), *extra)
            res[tag] = score(d)
        a, b = res["fec"], res["nofec"]
        ca, cb = a["counters"], b["counters"]
        ok = (
            cb["fec"] == 0
            and ca["fec"] > 0
            and cb["plc"] > ca["plc"]
            and b["pesq_wb"] < a["pesq_wb"]
            and b["stoi"] < a["stoi"]
        )
        row(
            f"b. FEC (loss3, always, seed {sd})",
            "--diag no-fec (decode_fec skipped)",
            "FEC -> 0, PLC up, PESQ-WB and STOI down",
            f"FEC {ca['fec']} -> {cb['fec']}, PLC {ca['plc']} -> {cb['plc']}, "
            f"PESQ {a['pesq_wb']:.3f} -> {b['pesq_wb']:.3f}, STOI {a['stoi']:.4f} -> {b['stoi']:.4f}, "
            f"ESTOI {a['estoi']:.4f} -> {b['estoi']:.4f}",
            ok,
        )


def ctl_clip(O, base):
    s0 = json.load(open(os.path.join(base, "scores.json")))
    out = rd(os.path.join(base, "out.wav"))
    ph = json.load(open(os.path.join(base, "timeline.json")))["phrases"]
    at = loud_points(out, s0["latency_ms"], ph, 1, skip=2)[0] - 2400
    g = out.copy()
    g[at : at + 14400] *= 8  # 300 ms
    r = score(variant(base, "c-gain8", g), pesq=False)
    inside = [m for m in r["clip_list"] if at / FS * 1000 <= m <= (at + 14400) / FS * 1000]
    row(
        "c. clipping",
        f"x8 on 300 ms at {at / FS:.3f} s",
        f"clipped {s0['clipped_samples']} -> > 0, all inside the stretch",
        f"clipped {s0['clipped_samples']} -> {r['clipped_samples']}, runs {r['clip_runs']}, inside {len(inside)}",
        s0["clipped_samples"] == 0 and r["clipped_samples"] > 0 and len(inside) == r["clip_runs"],
    )


def ctl_onset(O, base, cut_ms=100):
    s0 = json.load(open(os.path.join(base, "scores.json")))
    out = rd(os.path.join(base, "out.wav"))
    ref = rd(os.path.join(base, "ref.wav"))
    ph = json.load(open(os.path.join(base, "timeline.json")))["phrases"]
    lag = int(round(s0["latency_ms"] / 1000 * FS))
    # phrase 4: its ref onset by the scorer's own rule, then cut out from there
    k = 4
    s, e = ph[k]
    hr = S.hp100(ref.astype(np.float64))
    lv = S.frame_levels(hr[s:e], 240)
    thr = max(lv.max() - 30, -45)
    on = next(i for i in range(len(lv)) if lv[i] >= thr and (lv[i : i + 4] >= thr).sum() >= 3)
    a = s + on * 240 + lag
    g = out.copy()
    n = int(cut_ms / 1000 * FS)
    g[a : a + n] = 0
    r = score(variant(base, "d-onset", g), pesq=False)
    before = {p[0]: p[1] for p in s0["onset_list"]}
    after = {p[0]: p[1] for p in r["onset_list"]}
    key = round(s / FS * 1000, 1)
    others = [p for p in after if p != key and after[p] != before.get(p)]
    row(
        "d. onset",
        f"{cut_ms} ms cut at phrase {k}'s onset ({a / FS:.3f} s)",
        f"that phrase ~{cut_ms} ms (+-10), others unchanged",
        f"phrase {before.get(key)} -> {after.get(key)} ms; other phrases changed: {len(others)}",
        after.get(key) is not None and abs(after[key] - before[key] - cut_ms) <= 10 and not others,
    )


def ctl_echo(O):
    res = {}
    for tag, extra in (("aec", []), ("noaec", ["--diag", "no-aec"])):
        d = os.path.join(O, f"e-echo-{tag}")
        bench(d, "--echo", "--mode", "always", *extra)
        res[tag] = (d, score(d, pesq=False))
    a, b = res["aec"][1]["echo"], res["noaec"][1]["echo"]
    row(
        "e. echo (ERLE)",
        "--diag no-aec (EchoCanceller bypassed)",
        "ERLE falls by > 20 dB (to ~0)",
        f"ERLE {a['erle_aec_db']:.1f} -> {b['erle_aec_db']:.1f} dB (after 5 s {a['erle_aec_db_after5s']:.1f} -> "
        f"{b['erle_aec_db_after5s']:.1f}); residual echo {a.get('out_level_echo_only_dbfs', 0):.1f} -> "
        f"{b.get('out_level_echo_only_dbfs', 0):.1f} dBFS",
        a["erle_aec_db"] - b["erle_aec_db"] > 20 and abs(b["erle_aec_db"]) < 1,
    )
    # arithmetic: aec.wav = mic x 0.1 (exactly 20 dB) must read 20.0
    d0 = res["noaec"][0]
    d = os.path.join(O, "e-echo-arith")
    shutil.copytree(d0, d, dirs_exist_ok=True)
    wr(os.path.join(d, "aec.wav"), rd(os.path.join(d0, "mic.wav")) * 0.1)
    r = S.erle(d, rd(os.path.join(d, "ref.wav")).astype(np.float64), np.zeros(10))
    row(
        "e. echo (ERLE arithmetic)",
        "aec.wav := mic.wav x 0.1",
        "ERLE 20.0 dB",
        f"{r['erle_aec_db']:.2f} dB over {r['echo_only_frames']} echo-only frames",
        abs(r["erle_aec_db"] - 20) < 0.05,
    )


def ctl_latency(O, base, ms=60):
    s0 = json.load(open(os.path.join(base, "scores.json")))
    out = rd(os.path.join(base, "out.wav"))
    n = int(ms / 1000 * FS)
    r = score(variant(base, "f-delay60", np.concatenate([np.zeros(n, np.float32), out])))
    dl = r["latency_ms"] - s0["latency_ms"]
    dm = r["latency_phrase_ms"]["median"] - s0["latency_phrase_ms"]["median"]
    row(
        "f. latency",
        f"out.wav delayed by {ms} ms",
        f"+{ms} +-5 ms",
        f"global {s0['latency_ms']:.2f} -> {r['latency_ms']:.2f} (+{dl:.2f}); per-phrase median +{dm:.2f}; "
        f"PESQ {s0['pesq_wb']:.3f} -> {r['pesq_wb']:.3f}, STOI {s0['stoi']:.4f} -> {r['stoi']:.4f}",
        abs(dl - ms) <= 5 and abs(dm - ms) <= 5,
    )


def ctl_determinism(O):
    args = ["--input", "noisy", "--net", "loss10r", "--device", "d441", "--mode", "vad",
            "--send-ppm", "50", "--recv-ppm", "-30", "--seed", "7"]
    hs = []
    for i in (1, 2):
        d = os.path.join(O, f"g-det-{i}")
        c = bench(d, *args)
        c.pop("wall_seconds")
        h = hashlib.sha256()
        for f in ("out.wav", "ref.wav", "timeline.json"):
            h.update(open(os.path.join(d, f), "rb").read())
        h.update(json.dumps(c, sort_keys=True).encode())
        hs.append((h.hexdigest()[:16], c["receiver"]["fec_frames"], c["receiver"]["plc_frames"]))
    # a different seed must differ (else "identical" proves nothing)
    d = os.path.join(O, "g-det-3")
    c = bench(d, *args[:-1], "8")
    h3 = hashlib.sha256(open(os.path.join(d, "out.wav"), "rb").read()).hexdigest()[:16]
    h1 = hashlib.sha256(open(os.path.join(O, "g-det-1", "out.wav"), "rb").read()).hexdigest()[:16]
    row(
        "g. determinism",
        "noisy, loss10r, d441, vad, drift +50/-30 ppm, seed 7, twice (+ seed 8)",
        "byte-identical out/ref/timeline/counters; seed 8 differs",
        f"run1 {hs[0]}, run2 {hs[1]}; seed 8 out.wav {'differs' if h3 != h1 else 'SAME'}",
        hs[0] == hs[1] and h3 != h1,
    )
    for i in (1, 2, 3):
        shutil.rmtree(os.path.join(O, f"g-det-{i}"))


def ctl_underrun(O, base, device="d1024"):
    s0 = json.load(open(os.path.join(base, "scores.json")))
    c0 = json.load(open(os.path.join(base, "counters.json")))["playback"]
    out = rd(os.path.join(base, "out.wav"))
    ph = json.load(open(os.path.join(base, "timeline.json")))["phrases"]
    # 3 stalls of 150 ms, each starting so that the starved output falls in
    # the middle of a phrase: the device plays what is in the ring (cushion
    # + device buffer) first
    # the hole starts when the device has eaten what the ring held (~60 ms
    # cushion) and lasts ~90 ms; out index n is played at (n - first +
    # period) / FS, so place the stall that far ahead of a loud 150 ms stretch
    args0 = json.load(open(os.path.join(base, "counters.json")))["args"]
    first, period = args0["device_first"], args0["device_period"]
    pts = loud_points(out, s0["latency_ms"], ph, 3, skip=3, span=7200)
    st = [((p - first + period) / FS - 0.06, 150) for p in pts]
    d = os.path.join(O, f"h-stall-{device}")
    c = bench(d, "--device", device, "--mixer-stall", ",".join(f"{t:.3f}:{ms}" for t, ms in st))
    r = score(d)
    pb = c["playback"]
    und = pb["underrun_partial"] + pb["underrun_empty"]
    und0 = c0["underrun_partial"] + c0["underrun_empty"]
    dl = [x[0] for x in r["dropout_list"]]
    lag = r["latency_ms"]
    # each stall's gap, in ref ms: from the stall start + what the ring held
    found = sum(1 for p in pts if any(abs(x - (p / FS * 1000 - lag)) <= 45 for x in dl))
    row(
        f"h. underruns ({device})",
        f"3 mixer stalls of 150 ms in phrases ({', '.join(f'{t:.2f}' for t, _ in st)} s)",
        "underrun counters > 0, 3 dropouts flagged there; clean run 0",
        f"underruns {und0} -> {und} (partial {pb['underrun_partial']}, empty {pb['underrun_empty']}, audible "
        f"{pb['underrun_audible']}, app-logged seconds {pb['underrun_warn_seconds']}); dropouts {s0['dropouts']} -> "
        f"{r['dropouts']} ({found}/3 at a stall); clicks {s0['clicks']} -> {r['clicks']} (explained "
        f"{r['clicks_explained']}); PESQ {s0['pesq_wb']:.2f} -> {r['pesq_wb']:.2f}",
        und0 == 0 and und > 0 and found == 3,
    )


def ctl_dnsmos(O, n=40):
    names = sorted(os.listdir(os.path.join(RAW, "clean_testset_wav")))
    rng = np.random.default_rng(1)
    pick = [names[i] for i in rng.choice(len(names), n, replace=False)]
    wins = 0
    dc, dn = [], []
    for f in pick:
        c = S.to_rate(S.load(os.path.join(RAW, "clean_testset_wav", f))[0], FS, 16000)
        z = S.to_rate(S.load(os.path.join(RAW, "noisy_testset_wav", f))[0], FS, 16000)
        a, b = S.dnsmos(c, DNS), S.dnsmos(z, DNS)
        dc.append(a["BAK"])
        dn.append(b["BAK"])
        wins += a["BAK"] > b["BAK"]
    row(
        "i. DNSMOS (clips)",
        f"{n} clean VCTK clips vs their noisy twins",
        "BAK(clean) > BAK(noisy) for nearly all",
        f"{wins}/{n}; BAK mean {np.mean(dc):.2f} vs {np.mean(dn):.2f}",
        wins >= 0.9 * n,
    )
    res = {}
    for ns in ("on", "off"):
        r = []
        for sd in (1, 2):
            d = os.path.join(O, f"i-noisy-ns{ns}-s{sd}")
            bench(d, "--input", "noisy", "--mode", "always", "--ns", ns, "--seed", str(sd))
            r.append(score(d, pesq=True, dnsmos=True))
        res[ns] = r
    bak = {k: [x["dnsmos"]["BAK"] for x in v] for k, v in res.items()}
    ovr = {k: [x["dnsmos"]["OVRL"] for x in v] for k, v in res.items()}
    row(
        "i. DNSMOS (NS)",
        "noisy input, always-on, NS on vs off, seeds 1+2",
        "BAK(NS on) > BAK(NS off) on each seed",
        f"BAK on {bak['on'][0]:.2f}/{bak['on'][1]:.2f} vs off {bak['off'][0]:.2f}/{bak['off'][1]:.2f}; "
        f"OVRL on {ovr['on'][0]:.2f}/{ovr['on'][1]:.2f} vs off {ovr['off'][0]:.2f}/{ovr['off'][1]:.2f}",
        all(a > b for a, b in zip(bak["on"], bak["off"])),
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out", nargs="?", default=os.path.join(VB, "out", "controls"))
    ap.add_argument("--only", default="a,b,c,d,e,f,g,h,i")
    a = ap.parse_args()
    O = a.out
    os.makedirs(O, exist_ok=True)
    only = set(a.only.split(","))
    # the shared clean bases
    codec = os.path.join(O, "base-codec")
    vad = os.path.join(O, "base-vad")
    if only & {"a", "c", "d", "f", "h"}:
        bench(codec, "--mode", "always", "--ns", "off", "--diag", "no-aec,no-dtx")
        score(codec)
        bench(vad)
        score(vad)
    if "a" in only:
        ctl_clicks(O, [("codec", codec), ("app-vad", vad)])
    if "b" in only:
        ctl_fec(O, (1, 2))
    if "c" in only:
        ctl_clip(O, vad)
    if "d" in only:
        ctl_onset(O, codec)
        ctl_onset(O, vad)
    if "e" in only:
        ctl_echo(O)
    if "f" in only:
        ctl_latency(O, vad)
    if "g" in only:
        ctl_determinism(O)
    if "h" in only:
        ctl_underrun(O, vad, "d1024")
        vad480 = os.path.join(O, "base-vad-d480")
        bench(vad480, "--device", "d480")
        score(vad480)
        ctl_underrun(O, vad480, "d480")
    if "i" in only:
        ctl_dnsmos(O)
    json.dump(ROWS, open(os.path.join(O, "controls.json"), "w"), indent=1)
    with open(os.path.join(O, "controls.md"), "w") as f:
        f.write("| control | injected | expected | observed | pass |\n|---|---|---|---|---|\n")
        for r in ROWS:
            f.write("| " + " | ".join(str(x) for x in r[:4]) + f" | {'yes' if r[4] else 'NO'} |\n")
    if os.environ.get("KEEP") != "1":
        for root, _, files in os.walk(O):
            for fn in files:
                if fn.endswith(".wav"):
                    os.remove(os.path.join(root, fn))
    print(open(os.path.join(O, "controls.md")).read())
    sys.exit(0 if all(r[4] for r in ROWS) else 1)


if __name__ == "__main__":
    main()
