#!/usr/bin/env python3
"""What the relay (or anyone on the path) can read from voice packet sizes.
From FA-3's fa3_sizes.py (Q5), kept as the check that the size side channel
stays closed (1.15.0: constant bitrate, no DTX).

  size_channel.py DIR_A DIR_B DIR_C... [--pad N] [--label X]

Each DIR is a run with sizes.csv and timeline.json, push-to-talk held:
queue_bench --sizes (or FA-3's fa3_sweep --sizes). DIR_A and DIR_B must be
the SAME speech encoded twice (other gain, other frame alignment: --gain 0.7
--lead-in 1.007); the further DIRs are other speech with the same settings.

Prints one JSON line:
- size statistics and entropy of the payload sizes (what the relay sees is
  payload + 31 bytes of header and tag);
- speech/pause detection from the size alone (best threshold accuracy);
- correlation of size with frame level;
- phrase re-identification: every phrase of B is matched against all phrases
  of A and the other runs by the correlation of the size sequences over
  their common length. Accuracy over chance says whether a relay that has
  seen a phrase once (or can synthesise it) recognises it again. With one
  size for every packet nothing correlates and nothing is re-identified.
--pad N pads every size up to a multiple of N first (bucket padding);
--pad 0 uses the sizes as they are; --pad -1 pads to the run's maximum (CBR-like).
"""
import argparse, csv, json, math, os, sys
import numpy as np

def load(d):
    rows = list(csv.DictReader(open(os.path.join(d, "sizes.csv"))))
    t = np.array([float(r["send_ms"]) for r in rows])
    size = np.array([int(r["payload_bytes"]) for r in rows], dtype=float)
    lvl = np.array([float(r["level_db"]) for r in rows])
    tl = json.load(open(os.path.join(d, "timeline.json")))
    ph = [(a / tl["fs"] * 1000.0, b / tl["fs"] * 1000.0) for a, b in tl["phrases"]]
    return t, size, lvl, ph

def pad(size, n):
    if n == 0:
        return size
    if n < 0:
        return np.full_like(size, size.max())
    return np.ceil(size / n) * n

def entropy(x):
    _, c = np.unique(x, return_counts=True)
    p = c / c.sum()
    return float(-(p * np.log2(p)).sum())

def phrases(t, size, ph):
    out = []
    for a, b in ph:
        m = (t >= a + 25) & (t <= b + 25)
        if m.sum() >= 25:
            out.append(size[m])
    return out

def corr(a, b):
    n = min(len(a), len(b))
    best = -1.0
    for lag in (-2, -1, 0, 1, 2):
        x = a[max(0, lag):n + min(0, lag)]
        y = b[max(0, -lag):n - max(0, lag)]
        m = min(len(x), len(y))
        if m < 20:
            continue
        x, y = x[:m], y[:m]
        if x.std() == 0 or y.std() == 0:
            c = 0.0
        else:
            c = float(np.corrcoef(x, y)[0, 1])
        best = max(best, c)
    return best

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dirs", nargs="+")
    ap.add_argument("--pad", type=int, default=0)
    ap.add_argument("--label", default="")
    a = ap.parse_args()
    runs = [load(d) for d in a.dirs]
    t, size, lvl, ph = runs[0]
    raw = size.copy()
    size = pad(size, a.pad)
    speech = lvl > -50.0
    # speech/pause from size alone
    best = 0.0
    for thr in np.unique(size):
        acc = max(np.mean((size >= thr) == speech), np.mean((size < thr) == speech))
        best = max(best, acc)
    base = max(speech.mean(), 1 - speech.mean())
    r_lvl = float(np.corrcoef(size[speech], lvl[speech])[0, 1]) if size[speech].std() > 0 else 0.0
    # phrase re-identification
    A = [phrases(r[0], pad(r[1], a.pad), r[3]) for r in runs]
    gallery = [(0, i, p) for i, p in enumerate(A[0])]
    for k in range(2, len(A)):
        gallery += [(k, i, p) for i, p in enumerate(A[k])]
    hits, tied, same_r, other_r = 0, 0, [], []
    probes = A[1]
    for i, p in enumerate(probes):
        scores = [(corr(p, g), rk, gi) for rk, gi, g in gallery]
        scores.sort(reverse=True)
        # A top score shared with another phrase identifies nothing (with one
        # packet size every score is 0.0): not a hit, whatever the tie order
        if sum(1 for c, _, _ in scores if c == scores[0][0]) > 1:
            tied += 1
        elif scores[0][1] == 0 and scores[0][2] == i:
            hits += 1
        for c, rk, gi in scores:
            (same_r if (rk == 0 and gi == i) else other_r).append(c)
    n = max(1, len(probes))
    print(json.dumps({
        "label": a.label or os.path.basename(a.dirs[0].rstrip("/")),
        "pad": a.pad,
        "frames": int(len(size)),
        "mean_bytes": round(float(size.mean()), 1),
        "raw_mean_bytes": round(float(raw.mean()), 1),
        "pad_overhead_pct": round(100.0 * (size.mean() / raw.mean() - 1), 1),
        "sd_bytes": round(float(size.std()), 1),
        "min": int(size.min()), "max": int(size.max()),
        "distinct_sizes": int(len(np.unique(size))),
        "entropy_bits_per_packet": round(entropy(size), 2),
        "tiny_packets_pct(<=2B)": round(100.0 * float((raw <= 2).mean()), 1),
        "speech_frames_pct": round(100.0 * float(speech.mean()), 1),
        "speech_vs_pause_from_size_acc": round(float(best), 3),
        "speech_vs_pause_chance": round(float(base), 3),
        "corr_size_level_in_speech": round(r_lvl, 3),
        "phrases_probed": len(probes), "gallery": len(gallery),
        "phrase_reid_hits": hits, "phrase_reid_acc": round(hits / n, 3),
        "phrase_reid_top_tied": tied,
        "phrase_reid_chance": round(1 / max(1, len(gallery)), 3),
        "corr_same_phrase_median": round(float(np.median(same_r)), 3) if same_r else None,
        "corr_other_phrase_median": round(float(np.median(other_r)), 3) if other_r else None,
        "corr_other_phrase_p95": round(float(np.percentile(other_r, 95)), 3) if other_r else None,
    }))

if __name__ == "__main__":
    main()
