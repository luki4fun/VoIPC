#!/usr/bin/env python3
"""The browser live lane's noisy microphone: the conversation track plus a noise bed.

live-browser.sh plays this file through alice's fake microphone when NOISE is set; the run's
ref.wav stays the clean track, so every score is against clean speech (the noise is what the
talker's chain must remove). The noise runs over the whole file, pauses included.

  demand  real recorded noise: the VoiceBank-DEMAND test set's noise, taken as noisy minus clean
          (the two sets are sample-aligned), every file's residual set to the same RMS and
          joined with 20 ms cross-fades, in a seeded order. Mostly non-stationary (cafe, bus,
          street, living room, office: the test set's five DEMAND scenes).
  fan     stationary pink noise (1/f power from 50 Hz up, rolled off above 8 kHz), seeded: the
          case a classic noise estimator (WebRTC's suppressor) is built for.

The bed's RMS is the track's active speech level (-26 dBFS) minus the SNR.

  live-browser-noise.py --track <ref.wav> --clips <dir holding clean_testset_wav and
      noisy_testset_wav> --type demand|fan --snr 10 --out <noisy.wav> [--seed 1]

Dev only, like live-browser-track.py: the clips are never committed.
"""

import argparse
import json
import os
import random

import numpy as np
import soundfile as sf

SR = 48000
SPEECH_DB = -26.0  # live-browser-track.py's TARGET_DB
XFADE = int(0.02 * SR)


def demand_bed(clips, n, rng):
    clean_dir = os.path.join(clips, "clean_testset_wav")
    noisy_dir = os.path.join(clips, "noisy_testset_wav")
    names = sorted(f for f in os.listdir(noisy_dir) if f.endswith(".wav"))
    rng.shuffle(names)
    parts, have = [], 0
    for name in names:
        noisy, sr1 = sf.read(os.path.join(noisy_dir, name), dtype="float64")
        clean, sr2 = sf.read(os.path.join(clean_dir, name), dtype="float64")
        assert sr1 == sr2 == SR and len(noisy) == len(clean), name
        r = noisy - clean
        rms = np.sqrt(np.mean(r * r))
        if rms < 1e-5 or len(r) < 2 * SR:
            continue
        r = r / rms
        if parts:
            ramp = np.linspace(0.0, 1.0, XFADE)
            tail = parts[-1][-XFADE:] * (1 - ramp) + r[:XFADE] * ramp
            parts[-1] = parts[-1][:-XFADE]
            have -= XFADE
            r = np.concatenate([tail, r[XFADE:]])
        parts.append(r)
        have += len(r)
        if have >= n:
            break
    bed = np.concatenate(parts)[:n]
    assert len(bed) == n, "not enough DEMAND residuals"
    return bed


def fan_bed(n, rng):
    g = np.random.default_rng(rng.randrange(1 << 30))
    spec = np.fft.rfft(g.standard_normal(n))
    f = np.fft.rfftfreq(n, 1 / SR)
    shape = 1 / np.sqrt(np.maximum(f, 50.0))
    shape *= 1 / (1 + (f / 8000.0) ** 4)
    bed = np.fft.irfft(spec * shape, n)
    return bed / np.sqrt(np.mean(bed * bed))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--track", required=True)
    ap.add_argument("--clips", required=True)
    ap.add_argument("--type", required=True, choices=["demand", "fan"])
    ap.add_argument("--snr", type=float, default=10.0)
    ap.add_argument("--out", required=True)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()

    x, sr = sf.read(a.track, dtype="float64")
    assert sr == SR and x.ndim == 1
    rng = random.Random(a.seed)
    bed = demand_bed(a.clips, len(x), rng) if a.type == "demand" else fan_bed(len(x), rng)
    bed *= 10 ** ((SPEECH_DB - a.snr) / 20)
    y = x + bed
    peak = float(np.max(np.abs(y)))
    if peak > 0.99:
        y *= 0.99 / peak
    sf.write(a.out, y, SR, subtype="PCM_16")
    json.dump({"type": a.type, "snr_db": a.snr, "seed": a.seed, "bed_dbfs": SPEECH_DB - a.snr,
               "scaled_for_peak": peak > 0.99}, open(a.out + ".json", "w"), indent=1)


if __name__ == "__main__":
    main()
