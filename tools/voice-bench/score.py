#!/usr/bin/env python3
"""Score one voice-bench run: RUN_DIR/out.wav (what the listener's device
played) against RUN_DIR/ref.wav (the clean near-end talker, not shifted).
Writes RUN_DIR/scores.json.

Run with the bench venv:  target/voice-bench/venv/bin/python -I score.py RUN_DIR [...]

Needs only out.wav + ref.wav (any rate, mono or first channel). Uses, when
present: timeline.json (phrase spans in ref samples at 48 kHz, event marks in
out samples), counters.json, and for echo scenes mic.wav / echo.wav /
aec.wav / sent.wav.

Methods (tools/voice-bench/README.md has the comparison rules):
- latency: cross-correlation of out vs ref on 2 ms cube-root envelopes
  (lags 0..2 s; no pitch-period ambiguity), refined on the waveform within
  +-3 ms at 48 kHz; then per phrase (ref span +-100 ms against out within
  +-300 ms of the global lag), so drift, sheds and stalls show as lag
  changes. A chunk lag over 30 ms from both accepted neighbours, on a peak
  under 0.5, is dropped as a false match (B3) when a neighbour's lag
  explains it about as well, its level is 12 dB+ off ref's, or out is 30 dB+
  under ref at the neighbours' lags (a gated phrase has no lag). Scoring runs on an aligned copy of out built phrase by phrase
  (the seams lie in the middle of the pauses).
- PESQ-WB (ITU-T P.862.2, `pesq` package) on out shifted by the global lag
  (PESQ aligns utterances itself); STOI / ESTOI (`pystoi`) on the chunk-
  aligned copy (lag changes under 1 ms are held, seams crossfaded 2.5 ms);
  all at 16 kHz.
- DNSMOS P.835 SIG/BAK/OVRL and P.808: the official dnsmos_local.py
  preprocessing reimplemented (16 kHz, 9.01 s windows, 1 s hop, input
  repeated up to 9.01 s, P.808 log-mel 120 bands n_fft 321 hop 160 on
  seg[:-160], the non-personalised polyfit mappings), on out over the span
  the talker's audio occupies. Also on ref for the ceiling.
- clicks: per 1 ms block, the energy of the second difference
  d2 = x[n] - 2x[n-1] + x[n-2] (a +12 dB/octave high-pass, so a step or an
  impulse is loud and voiced speech is quiet). A click block is > -60 dB,
  > 15 dB over the aligned ref's maximum within +-4 ms (the codec smears an
  onset a few ms ahead), and > 15 dB over out's own median within +-20 ms;
  blocks within 5 ms are one event. It runs on out itself, against ref
  mapped into out's time chunk by chunk (B3: running it on the ref-time
  aligned copy skipped or repeated out at every seam where the lag changed,
  and mapped event times back with the wrong chunk's lag near a seam).
  `clicks_loud` counts events whose HF
  block is over -40 dB (a step of about 0.07 or more). Calibration (bench --inject): 10/10
  single-sample steps of 0.3, 3/3 hard clips and the hard edges of 10 ms
  gaps are found; the app's codec path on clean speech gives 0. The
  codec changes the waveform's phase, so this compares short-time HF
  energy rather than sample values; the talker's own transients are in
  ref and do not count. Events within +-15 ms of a bench mark (underrun,
  shed, stall, ...) are listed as explained.
- dropouts: 1 ms frames; inside a phrase, from where out first carries it,
  ref frames within 30 dB of the phrase peak (peak of 2.5 ms frames; frame
  above -50 dBFS) whose out frame (unfiltered) is below -55 dBFS and 30 dB
  under ref; runs of >= 4 dead frames, so every hole of >= 5 ms is found
  wherever it falls (B3: the old rule, two whole 2.5 ms frames, missed 5 ms
  holes that straddled a frame edge). Runs split only by a dip of ref (out
  still under -55 dBFS, gap <= 10 ms) are one hole.
- clipping: out samples with |x| >= 0.999.
- level rules (onset, dropouts) run on 100 Hz high-passed copies of both
  signals: the recordings carry rumble Opus's VoIP high-pass removes.
- onset loss: per phrase, ref onset = first 5 ms frame within 30 dB of the
  phrase's ref peak and above -45 dBFS (the clips' recording floor sits
  near -50) that starts a sustained run (3 of 4 frames over it); loss = ms
  from there to the first such ref frame that out carries (out within
  10 dB of ref, +-1 frame of alignment slack). A phrase whose out
  stays under -60 dBFS is "lost" (its whole length counts).
- ERLE (echo scenes): 20 ms frames where the echo at the mic is above
  -55 dBFS and the near talker is silent (ref under -70 dBFS):
  10 log10(sum mic^2 / sum x^2) for x = aec.wav (canceller only) and
  sent.wav (what went into the encoder; 0 while the gate is shut, capped at
  80 dB); the share of those frames that were transmitted; and the out level
  there. Double-talk: near-end level change in out vs ref on frames where
  both talk, relative to near-only frames.
"""
import argparse
import json
import os
import sys

import numpy as np
import soundfile as sf

FS = 48_000
F16 = 16_000


def load(path):
    x, fs = sf.read(path, dtype="float64", always_2d=True)
    return x[:, 0], fs


def to_rate(x, fs, target):
    if fs == target:
        return x
    import librosa

    return librosa.resample(x, orig_sr=fs, target_sr=target)


def level_db(x):
    if len(x) == 0:
        return -120.0
    return 10 * np.log10(max(np.mean(x * x), 1e-12))


def frame_levels(x, n):
    m = len(x) // n
    if m == 0:
        return np.array([])
    e = np.mean(x[: m * n].reshape(m, n) ** 2, axis=1)
    return 10 * np.log10(np.maximum(e, 1e-12))


def xcorr_lag(a, b, lo, hi):
    """Lag L in [lo, hi] maximising sum a[n] * b[n + L] (b lags a)."""
    from scipy.signal import correlate

    c = correlate(b, a, mode="full", method="fft")  # index k ↔ lag k - (len(a) - 1)
    zero = len(a) - 1
    lo_i = max(0, zero + lo)
    hi_i = min(len(c) - 1, zero + hi)
    if hi_i < lo_i:
        return None, 0.0
    seg = c[lo_i : hi_i + 1]
    k = int(np.argmax(seg))
    lag = lo_i + k - zero
    na = np.sqrt(np.sum(a * a))
    # normalise by the energy of the matched out stretch
    s0 = max(0, lag)
    bb = b[s0 : s0 + len(a)]
    nb = np.sqrt(np.sum(bb * bb))
    return lag, float(seg[k] / max(na * nb, 1e-12))


def envelope(x, n=96):
    """2 ms RMS envelope, cube-root compressed (onsets dominate, not level)."""
    m = len(x) // n
    e = np.sqrt(np.mean(x[: m * n].reshape(m, n) ** 2, axis=1))
    e = np.cbrt(e)
    return e - e.mean()


def lag_env_then_wave(r, o, lo, hi):
    """Lag (48 kHz samples) of o behind r within [lo, hi]: first on 2 ms
    envelopes (no pitch-period ambiguity: a periodic voice gives waveform
    peaks one period apart), then refined on the waveform within +-3 ms."""
    n = 96
    lag_e, ce = xcorr_lag(envelope(r, n), envelope(o, n), lo // n - 1, hi // n + 1)
    if lag_e is None:
        return None, 0.0
    c0 = lag_e * n
    lag_w, cw = xcorr_lag(r, o, max(lo, c0 - 144), min(hi, c0 + 144))
    if lag_w is None:
        return c0, ce
    return lag_w, cw


def chunks_of(ref, phrases, max_len=FS):
    """Split phrases into pieces of <= 1 s, cut at the quietest 10 ms frame
    of the last 300 ms before each boundary: latency can change inside a
    phrase (a stall bridged, a frame shed), and one lag per phrase would
    misalign the part before the change."""
    out = []
    for s, e in phrases:
        a = s
        while e - a > max_len + FS // 4:
            lo, hi = a + max_len - int(0.3 * FS), a + max_len
            m = (hi - lo) // 480
            lv = np.mean(ref[lo : lo + m * 480].reshape(m, 480) ** 2, axis=1)
            cut = lo + int(np.argmin(lv)) * 480 + 240
            out.append((a, cut))
            a = cut
        out.append((a, e))
    return out


def align(out, ref, phrases):
    """Global and per-chunk lags (48 kHz samples), and an aligned out."""
    g, gcorr = lag_env_then_wave(ref, out, 0, 2 * FS)
    if g is None:
        return None
    phrases = chunks_of(ref, phrases)
    lags = []
    for s, e in phrases:
        a0, a1 = max(0, s - FS // 10), min(len(ref), e + FS // 10)
        seg = ref[a0:a1]
        lo, hi = g - int(0.3 * FS), g + int(0.3 * FS)
        b0 = max(0, a0 + lo)
        b1 = min(len(out), a1 + hi)
        if b1 - b0 < len(seg) or np.sum(seg * seg) < 1e-9:
            lags.append((g, 0.0, False))
            continue
        lag, corr = lag_env_then_wave(seg, out[b0:b1], lo + a0 - b0, hi + a0 - b0)
        if lag is None or corr < 0.3:
            lags.append((g, corr, False))
        else:
            lags.append((lag - (a0 - b0), corr, True))
    # An isolated lag far from both accepted neighbours, on a weak peak, that
    # a neighbour's lag explains about as well (2 ms envelope correlation
    # within 0.05), or whose level is 12 dB+ off ref's, is a false match, not
    # latency (B3: a gated quiet phrase read 420 ms between two at 207 ms,
    # corr 0.34, matched to the next phrase 20 dB louder). On lossy nets single chunks do sit
    # 40-50 ms off their neighbours for real (a stall bridged, then evicted
    # back): there the own lag explains the chunk far better, and is kept.
    def env_corr(s0, e0, L):
        a = out[max(0, s0 + L) : max(0, e0 + L)]
        b = ref[s0:e0]
        n = min(len(a), len(b)) // 96 * 96
        if n < 960:
            return -1.0
        ea, eb = envelope(a[:n]), envelope(b[:n])
        return float(np.dot(ea, eb) / np.sqrt(np.dot(ea, ea) * np.dot(eb, eb) + 1e-12))

    ok_i = [i for i, (_, _, ok) in enumerate(lags) if ok]
    drop = []
    for k, i in enumerate(ok_i):
        L, c, _ = lags[i]
        nb = [lags[j][0] for j in (ok_i[k - 1] if k > 0 else None, ok_i[k + 1] if k + 1 < len(ok_i) else None)
              if j is not None]
        if c < 0.5 and nb and all(abs(L - x) > 0.03 * FS for x in nb):
            s0, e0 = phrases[i]
            own = env_corr(s0, e0, L)
            # out carries the talker at ~0 dB: a match 12 dB+ off ref's
            # level is another phrase (e.g. this one was gated, out is silent)
            rl = level_db(ref[s0:e0])
            lv = abs(level_db(out[max(0, s0 + L) : max(0, e0 + L)]) - rl)
            # out 30 dB+ under ref at every neighbour's lag: the phrase was
            # not carried (gated), so it has no lag of its own to find
            gated = all(level_db(out[max(0, s0 + x) : max(0, e0 + x)]) < rl - 30 for x in nb)
            if gated or lv > 12 or max(env_corr(s0, e0, x) for x in nb) >= own - 0.05:
                drop.append(i)
    for i in drop:
        lags[i] = (lags[i][0], lags[i][1], False)
    # Hysteresis: a lag within 1 ms of the one in use is alignment noise, not
    # a latency change (those come in 20 ms steps, or slowly with drift)
    used = g
    held = []
    for L, c, ok in lags:
        if ok and abs(L - used) > FS // 1000:
            used = L
        held.append((used, c, ok))
    lags = held
    # aligned copy: each ref sample takes the lag of its chunk; seams in the
    # middle of the pauses (or at a chunk's quietest point), crossfaded over
    # 2.5 ms where the lag changes
    al = np.zeros(len(ref))
    bounds = [0]
    for i in range(len(phrases) - 1):
        bounds.append((phrases[i][1] + phrases[i + 1][0]) // 2)
    bounds.append(len(ref))
    if not phrases:
        bounds = [0, len(ref)]
        lags = [(g, gcorr, True)]

    def shifted(a, b, L):
        seg = np.zeros(max(0, b - a))
        src0 = a + L
        lo, hi = max(src0, 0), min(b + L, len(out))
        if hi > lo:
            seg[lo - src0 : hi - src0] = out[lo:hi]
        return seg

    X = 120
    prevL = None
    for i in range(len(bounds) - 1):
        L = lags[i][0] if i < len(lags) else g
        a, b = bounds[i], bounds[i + 1]
        al[a:b] = shifted(a, b, L)
        if prevL is not None and prevL != L and b - a > X:
            w = np.linspace(0, 1, X)
            al[a : a + X] = shifted(a, a + X, prevL) * (1 - w) + al[a : a + X] * w
        prevL = L
    return g, gcorr, lags, al, phrases


def ref_on_out(ref, n_out, phrases, lags, g):
    """ref mapped into out's time: out sample m shows ref[m - L] with L the
    lag of the chunk that out sample belongs to (chunk i covers out
    [bound_i + L_i, bound_i+1 + L_i); a stretch two chunks share takes the
    later one, a stretch none covers keeps the earlier one's lag; both lie
    mid-pause). Every out sample
    is looked at exactly once: an aligned copy built in ref time skips or
    repeats out at each seam where the lag changes (B3: VAD runs alternate
    207/227 ms per phrase, so ~20 ms per seam went unseen)."""
    if not phrases:
        bounds, Ls = [0, len(ref)], [g]
    else:
        bounds = [0] + [(phrases[i][1] + phrases[i + 1][0]) // 2 for i in range(len(phrases) - 1)]
        bounds.append(len(ref))
        Ls = [lags[i][0] if i < len(lags) else g for i in range(len(bounds) - 1)]
    lag = np.full(n_out, Ls[-1], dtype=np.int64)
    filled_to = n_out
    # backwards: a later chunk wins where two overlap, a gap takes the next
    for i in range(len(Ls) - 1, -1, -1):
        a = max(0, bounds[i] + Ls[i]) if i > 0 else 0
        b = min(n_out, filled_to)
        if b > a:
            lag[a:b] = Ls[i]
        filled_to = min(filled_to, a)
    src = np.arange(n_out) - lag
    ok = (src >= 0) & (src < len(ref))
    r = np.zeros(n_out)
    r[ok] = ref[src[ok]]
    return r


# ── DNSMOS (official preprocessing, reimplemented) ──────────────────────
INPUT_LENGTH = 9.01
P_OVR = np.poly1d([-0.06766283, 1.11546468, 0.04602535])
P_SIG = np.poly1d([-0.08397278, 1.22083953, 0.0052439])
P_BAK = np.poly1d([-0.13166888, 1.60915514, -0.39604546])
_SESS = {}


def _sessions(model_dir):
    if model_dir not in _SESS:
        import onnxruntime as ort

        so = ort.SessionOptions()
        so.intra_op_num_threads = int(os.environ.get("VB_ORT_THREADS", "4"))
        so.inter_op_num_threads = 1
        p = ["CPUExecutionProvider"]
        _SESS[model_dir] = (
            ort.InferenceSession(os.path.join(model_dir, "sig_bak_ovr.onnx"), so, providers=p),
            ort.InferenceSession(os.path.join(model_dir, "model_v8.onnx"), so, providers=p),
        )
    return _SESS[model_dir]


def _melspec(audio):
    import librosa

    mel = librosa.feature.melspectrogram(y=audio, sr=F16, n_fft=321, hop_length=160, n_mels=120)
    mel = (librosa.power_to_db(mel, ref=np.max) + 40) / 40
    return mel.T


def dnsmos(audio16, model_dir):
    sess, p808 = _sessions(model_dir)
    audio = np.asarray(audio16, dtype=np.float64)
    len_samples = int(INPUT_LENGTH * F16)
    while len(audio) < len_samples:
        audio = np.append(audio, audio)
    num_hops = int(np.floor(len(audio) / F16) - INPUT_LENGTH) + 1
    sig, bak, ovr, p8 = [], [], [], []
    for idx in range(num_hops):
        seg = audio[int(idx * F16) : int((idx + INPUT_LENGTH) * F16)]
        if len(seg) < len_samples:
            continue
        feats = np.array(seg).astype("float32")[np.newaxis, :]
        mel = np.array(_melspec(seg[:-160])).astype("float32")[np.newaxis, :, :]
        p8.append(float(p808.run(None, {"input_1": mel})[0][0][0]))
        s, b, o = sess.run(None, {"input_1": feats})[0][0]
        sig.append(P_SIG(s))
        bak.append(P_BAK(b))
        ovr.append(P_OVR(o))
    if not sig:
        return None
    return {
        "SIG": float(np.mean(sig)),
        "BAK": float(np.mean(bak)),
        "OVRL": float(np.mean(ovr)),
        "P808": float(np.mean(p8)),
        "windows": len(sig),
    }


# ── signal-level metrics ────────────────────────────────────────────────
HB = 48  # 1 ms blocks for the click detector


def hf_db(x):
    """Per 1 ms block: energy of the second difference (a +12 dB/octave
    high-pass), in dB."""
    d2 = np.zeros_like(x)
    d2[2:] = x[2:] - 2 * x[1:-1] + x[:-2]
    m = len(d2) // HB
    e = np.mean(d2[: m * HB].reshape(m, HB) ** 2, axis=1)
    return 10 * np.log10(e + 1e-14)


def click_events(al, ref, margin=15.0, floor=-60.0, ref_global=None):
    """Blocks where out has a high-frequency burst that ref does not (ref's
    max within +-3 ms) and that stands out of out's own +-20 ms median.
    Robust to the codec changing the waveform's phase; a smooth onset is in
    both signals and does not count. `ref_global`: ref at the one global lag;
    a burst either mapping explains is the talker's own (1.15 W4: a chunk's
    noisy lag, or a seam, mapped plosives away and read them as clicks)."""
    from scipy.ndimage import maximum_filter1d, median_filter

    eo = hf_db(al)
    er = hf_db(ref)
    n = min(len(eo), len(er))
    if ref_global is not None:
        eg = hf_db(ref_global)
        n = min(n, len(eg))
        er = np.maximum(er[:n], eg[:n])
    eo, er = eo[:n], er[:n]
    # ref's max within +-4 ms: covers the codec's onset smear (lookahead,
    # pre-echo) ahead of a transient that is really in ref
    env = maximum_filter1d(er, size=9, mode="nearest")
    med = median_filter(eo, size=41, mode="nearest")
    cand = np.nonzero((eo - env > margin) & (eo - med > 15.0) & (eo > floor))[0]
    ev = []
    for b in cand:
        if not ev or b - ev[-1][1] > 5:  # 5 ms apart = a new event
            ev.append([b, b, eo[b] - env[b], eo[b]])
        else:
            ev[-1][1] = b
            ev[-1][2] = max(ev[-1][2], eo[b] - env[b])
            ev[-1][3] = max(ev[-1][3], eo[b])
    return [(int(s * HB), float(x), float(lv)) for s, _, x, lv in ev]


def hp100(x):
    """Zero-phase 4th-order 100 Hz high-pass. The VCTK recordings carry
    rumble below 80 Hz near -45 dBFS, which Opus's VoIP high-pass rightly
    removes; level rules must not read that as lost speech."""
    from scipy.signal import butter, sosfiltfilt

    return sosfiltfilt(butter(4, 100, "hp", fs=FS, output="sos"), x)


def onset_and_dropouts(ref, al, phrases):
    al_raw = al
    ref, al = hp100(ref), hp100(al)
    F = FS // 200  # 5 ms
    rl = frame_levels(ref, F)
    ol = frame_levels(al, F)
    onset, lost = [], 0
    onset_list = []  # [phrase start in ref ms, onset loss ms] (B3)
    carried_at = {}  # phrase start → sample where out first carries it
    for s, e in phrases:
        a, b = s // F, min(e // F, len(rl), len(ol))
        if b <= a:
            continue
        rp = rl[a:b].max()
        thr = max(rp - 30, -45)
        # a sustained onset: 3 of 4 frames (20 ms) over the threshold, so a
        # lone lip smack ahead of the phrase does not define it
        above = rl[a:b] >= thr
        sus = [i for i in range(len(above)) if above[i] and above[i : i + 4].sum() >= 3]
        if not sus:
            continue
        r_on = a + sus[0]
        if ol[a:b].max() < -60:
            lost += 1
            onset.append((e - s) / FS * 1000)
            onset_list.append([round(s / FS * 1000, 1), onset[-1]])
            continue
        # first ref speech frame that out carries (within 10 dB of ref, +-1
        # frame for alignment slack)
        f = r_on
        while f < b and not (rl[f] >= thr and ol[max(f - 1, 0) : f + 2].max() >= rl[f] - 10):
            f += 1
        onset.append((f - r_on) * 5.0)
        onset_list.append([round(s / FS * 1000, 1), onset[-1]])
        carried_at[s] = f * F
    onset = np.array(onset) if onset else np.array([0.0])
    # dropouts: 2.5 ms frames inside phrases. "Dead" is judged on the raw
    # out: the zero-phase high-pass rings into a hole and fills it.
    D = FS // 1000  # 1 ms
    P = FS // 400  # the phrase peak is read on 2.5 ms frames, as before
    rl2 = frame_levels(ref, D)
    ol2 = frame_levels(al, D)
    raw2 = frame_levels(al_raw, D)
    rlp = frame_levels(ref, P)
    drop_runs, drop_ms = 0, 0.0
    drop_list = []  # [ref ms where the run starts, ms] (B3)
    for s, e in phrases:
        a, b = s // D, min(e // D, len(rl2), len(ol2))
        if b <= a or e // P <= s // P:
            continue
        rp = rlp[s // P : e // P].max()
        # start where the onset rule found out carrying the phrase (onset
        # loss is its own metric)
        if s not in carried_at:
            continue
        # dead 1 ms frames, then runs of them; two runs split only by a
        # dip of ref under the speech threshold (out still dead-quiet, gap
        # <= 10 ms) are one hole (B3: a 1 ms ref level dips between pitch
        # pulses and in weak stretches, which split one hole into several)
        f0 = carried_at[s] // D
        if f0 >= b:
            continue
        thr = max(rp - 30, -50)
        seg_r, seg_o = rl2[f0:b], raw2[f0:b]
        dead = (seg_r >= thr) & (seg_o < -55) & (seg_o < seg_r - 30)
        quiet = seg_o < -55
        runs = []  # [start, end, dead frames]
        i, n = 0, len(dead)
        while i < n:
            if not dead[i]:
                i += 1
                continue
            j = i
            while j < n and dead[j]:
                j += 1
            if runs and i - runs[-1][1] <= 10 and quiet[runs[-1][1] : i].all():
                runs[-1][1] = j
                runs[-1][2] += j - i
            else:
                runs.append([i, j, j - i])
            i = j
        for r0, r1, nd in runs:
            if nd >= 4:
                drop_runs += 1
                drop_ms += (r1 - r0) * 1.0
                if len(drop_list) < 40:
                    drop_list.append([round((f0 + r0) * D / FS * 1000, 1), (r1 - r0) * 1.0])
    return {
        "onset_loss_ms_mean": float(np.mean(onset)),
        "onset_loss_ms_p90": float(np.percentile(onset, 90)),
        "onset_loss_ms_max": float(np.max(onset)),
        "onsets_over_20ms": int(np.sum(onset > 20)),
        "phrases": len(phrases),
        "phrases_lost": lost,
        "onset_list": onset_list,
    }, {"dropouts": drop_runs, "dropout_ms": drop_ms, "dropout_list": drop_list}


def erle(run, ref, al):
    p = lambda n: os.path.join(run, n)
    if not all(os.path.exists(p(n)) for n in ("mic.wav", "echo.wav", "aec.wav", "sent.wav")):
        return None
    mic, _ = load(p("mic.wav"))
    echo, _ = load(p("echo.wav"))
    aec, _ = load(p("aec.wav"))
    sent, _ = load(p("sent.wav"))
    n = min(len(mic), len(echo), len(aec), len(sent), len(ref))
    F = FS // 50
    m = n // F
    fr = lambda x: x[: m * F].reshape(m, F)
    em, ee, ea, es, er = (np.sum(fr(x) ** 2, axis=1) for x in (mic, echo, aec, sent, ref))
    lv = lambda e: 10 * np.log10(np.maximum(e / F, 1e-12))
    echo_only = (lv(ee) > -55) & (lv(er) < -70)
    conv = echo_only.copy()
    conv[: 5 * 50] = False  # after 5 s
    res = {"echo_only_frames": int(echo_only.sum())}

    def ratio(mask, num, den, cap=80.0):
        if mask.sum() == 0:
            return None
        return float(min(cap, 10 * np.log10(max(num[mask].sum(), 1e-12) / max(den[mask].sum(), 1e-12))))

    res["erle_aec_db"] = ratio(echo_only, em, ea)
    res["erle_aec_db_after5s"] = ratio(conv, em, ea)
    res["erle_sent_db"] = ratio(echo_only, em, es)
    res["echo_gate_open_pct"] = (
        float(100 * np.mean(es[echo_only] > 0)) if echo_only.sum() else None
    )
    ol = frame_levels(al[: m * F], F)
    if len(ol) == m and echo_only.sum():
        res["out_level_echo_only_dbfs"] = float(level_db(al[: m * F].reshape(m, F)[echo_only].ravel()))
    # double talk
    near = lv(er) > -40
    dt = near & (lv(ee) > -45)
    nonly = near & (lv(ee) < -60)
    if dt.sum() > 10 and nonly.sum() > 10 and len(ol) == m:
        d = lambda mask: float(np.mean(ol[mask] - lv(er)[mask]))
        res["doubletalk_frames"] = int(dt.sum())
        res["doubletalk_near_change_db"] = d(dt) - d(nonly)
    return res


def score(run, model_dir, do_dnsmos=True, do_pesq=True, ref_cache=None):
    out, fo = load(os.path.join(run, "out.wav"))
    ref, fr = load(os.path.join(run, "ref.wav"))
    out = to_rate(out, fo, FS)
    ref = to_rate(ref, fr, FS)
    tl_path = os.path.join(run, "timeline.json")
    tl = json.load(open(tl_path)) if os.path.exists(tl_path) else {}
    phrases = [tuple(p) for p in tl.get("phrases", [])]
    marks = tl.get("marks", [])
    res = {"run": os.path.basename(os.path.normpath(run))}
    a = align(out, ref, phrases)
    if a is None:
        res["error"] = "no alignment"
        return res
    g, gcorr, lags, al, chunks = a
    pl = np.array([L for L, _, ok in lags if ok]) if lags else np.array([g])
    if len(pl) == 0:
        pl = np.array([g])
    res["latency_ms"] = g / FS * 1000
    res["align_corr"] = gcorr
    res["latency_phrase_ms"] = {
        "min": float(pl.min() / FS * 1000),
        "median": float(np.median(pl) / FS * 1000),
        "max": float(pl.max() / FS * 1000),
        "first_to_last": float((pl[-1] - pl[0]) / FS * 1000),
        "chunks_aligned": int(len(pl)),
        "chunks_total": len(lags),
    }
    r16 = to_rate(ref, FS, F16)
    a16 = to_rate(al, FS, F16)
    if do_pesq:
        try:
            from pesq import pesq

            # PESQ aligns utterances itself: give it out shifted by the global
            # lag only, with no seams of ours in it
            raw = np.zeros(len(ref))
            seg = out[max(0, g) : max(0, g) + len(ref)]
            raw[: len(seg)] = seg
            res["pesq_wb"] = float(pesq(F16, r16, to_rate(raw, FS, F16), "wb"))
        except Exception as e:  # noqa: BLE001
            res["pesq_wb"] = None
            res["pesq_error"] = str(e)
    from pystoi import stoi

    res["stoi"] = float(stoi(r16, a16, F16, extended=False))
    res["estoi"] = float(stoi(r16, a16, F16, extended=True))
    if do_dnsmos and model_dir:
        span = out[max(0, g) : max(0, g) + len(ref)]
        res["dnsmos"] = dnsmos(to_rate(span, FS, F16), model_dir)
        if ref_cache is not None:
            key = ref_cache.get("key")
            if key and os.path.exists(key):
                res["dnsmos_ref"] = json.load(open(key))
            else:
                res["dnsmos_ref"] = dnsmos(r16, model_dir)
                if key:
                    os.makedirs(os.path.dirname(key), exist_ok=True)
                    json.dump(res["dnsmos_ref"], open(key, "w"))
    # clicks: on out itself (positions are out samples), against ref mapped
    # into out's time chunk by chunk
    at_g = np.zeros(len(out))
    if g >= 0:
        k = max(0, min(len(ref), len(out) - g))
        at_g[g : g + k] = ref[:k]
    clicks = click_events(out, ref_on_out(ref, len(out), chunks, lags, g), ref_global=at_g)
    mk = np.array([m[0] for m in marks]) if marks else np.array([])
    explained, listed = 0, []
    for o, excess, hf in clicks:
        why = None
        if len(mk):
            j = int(np.argmin(np.abs(mk - o)))
            if abs(mk[j] - o) <= int(0.015 * FS):
                why = marks[j][1]
                explained += 1
        if len(listed) < 40:
            listed.append([round(o / FS * 1000, 1), round(excess, 1), round(hf, 1), why])
    dur_min = len(ref) / FS / 60
    res["clicks"] = len(clicks)
    res["clicks_per_min"] = len(clicks) / dur_min
    res["clicks_explained"] = explained
    # loud: the burst's HF block is over -40 dB (a step of ~0.07 or more);
    # the injected controls sit at -20..-34 dB
    res["clicks_loud"] = sum(1 for _, _, hf in clicks if hf > -40)
    res["click_list"] = listed  # [out ms, dB over ref, HF dB, nearest bench mark]
    res["clipped_samples"] = int(np.sum(np.abs(out) >= 0.999))
    # where (B3): out ms of each clipped run's first sample (runs 5 ms apart
    # are separate), first 40
    ci = np.nonzero(np.abs(out) >= 0.999)[0]
    starts = ci[np.concatenate(([True], np.diff(ci) > FS // 200))] if len(ci) else ci
    res["clip_runs"] = int(len(starts))
    res["clip_list"] = [round(i / FS * 1000, 1) for i in starts[:40]]
    on, dr = onset_and_dropouts(ref, al, phrases)
    res.update(on)
    res.update(dr)
    e = erle(run, ref, al)
    if e is not None:
        res["echo"] = e
    # bench counters worth having next to the scores
    cpath = os.path.join(run, "counters.json")
    if os.path.exists(cpath):
        c = json.load(open(cpath))
        pb, rx, net = c.get("playback", {}), c.get("receiver", {}), c.get("network", {})
        res["counters"] = {
            "underrun_partial": pb.get("underrun_partial"),
            "underrun_empty": pb.get("underrun_empty"),
            "underrun_audible": pb.get("underrun_audible"),
            "fec": rx.get("fec_frames"),
            "plc": rx.get("plc_frames"),
            "stall_plc": rx.get("stall_plc_frames"),
            "sheds": rx.get("sheds"),
            "rebuffers": rx.get("rebuffers"),
            "overflow_evictions": rx.get("overflow_evictions"),
            "late_discards": rx.get("late_discards"),
            "jitter_target_avg": (rx.get("jitter_target_frames") or {}).get("avg"),
            "jitter_target_max": (rx.get("jitter_target_frames") or {}).get("max"),
            "cushion_ms_avg": (pb.get("cushion_ms") or {}).get("avg"),
            "ring_ms_avg": (pb.get("ring_fill_ms_at_callback") or {}).get("avg"),
            "loss_pct": net.get("loss_pct"),
            "vad_opens": c.get("sender", {}).get("vad_opens"),
            "eots": c.get("sender", {}).get("eots"),
        }
        res["args"] = c.get("args")
    return res



def bench_dir():
    """The bench's working directory: $VOICE_BENCH_DIR, else <repo>/target/voice-bench
    (venv, assets, out, tmp, build; see tools/voice-bench/README.md)."""
    here = os.path.dirname(os.path.abspath(__file__))
    return os.environ.get("VOICE_BENCH_DIR") or os.path.join(here, "..", "..", "target", "voice-bench")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("runs", nargs="+")
    ap.add_argument("--dnsmos-dir", default=os.path.join(bench_dir(), "assets", "dnsmos"))
    ap.add_argument("--no-dnsmos", action="store_true")
    ap.add_argument("--no-pesq", action="store_true")
    ap.add_argument("--ref-cache", default=None, help="dir for DNSMOS-of-ref results")
    a = ap.parse_args()
    for run in a.runs:
        cache = None
        if a.ref_cache:
            import hashlib

            h = hashlib.sha1(open(os.path.join(run, "ref.wav"), "rb").read()).hexdigest()[:16]
            cache = {"key": os.path.join(a.ref_cache, h + ".json")}
        res = score(run, a.dnsmos_dir, not a.no_dnsmos, not a.no_pesq, cache)
        json.dump(res, open(os.path.join(run, "scores.json"), "w"), indent=1)
        d = res.get("dnsmos") or {}
        print(
            f"{res['run']}: lat {res.get('latency_ms', 0):.1f} ms  pesq {res.get('pesq_wb')}  "
            f"stoi {res.get('stoi', 0):.3f}  ovrl {d.get('OVRL')}  clicks {res.get('clicks')}  "
            f"onset {res.get('onset_loss_ms_mean', 0):.1f} ms  drop {res.get('dropouts')}",
            file=sys.stderr,
        )


if __name__ == "__main__":
    main()
