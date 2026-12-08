#!/usr/bin/env python3
"""B3: score browser-lane runs (live-browser.sh output) with score.py.

    target/voice-bench/venv/bin/python -I tools/voice-bench/live-browser-score.py RUN_DIR [...]

Per run: RUN_DIR/scores.json is out.wav against ref.wav (end to end, the
browser's own AEC/NS/AGC included), and RUN_DIR/vs-sent/scores.json is
out.wav against sent.wav (codec + network + playout only; B2 F3: the
browser's processing changes level, delay and phase, so this is the score a
playout change should move). Writes timeline.json from manifest.json's
track segments when live-browser-post.py did not (runs before B3).
No DNSMOS unless --dnsmos.
"""
import importlib.util
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("vb_score", os.path.join(HERE, "score.py"))
S = importlib.util.module_from_spec(spec)
spec.loader.exec_module(S)
DNS = os.path.join(S.bench_dir(), "assets", "dnsmos")


def main():
    dns = "--dnsmos" in sys.argv
    for run in [a for a in sys.argv[1:] if not a.startswith("--")]:
        m = json.load(open(os.path.join(run, "manifest.json")))
        segs = m["track"]["segments"]
        tl = os.path.join(run, "timeline.json")
        if not os.path.exists(tl):
            json.dump({"fs": 48000, "phrases": [[int(a * 48000), int(b * 48000)] for a, b in segs], "marks": []},
                      open(tl, "w"))
        res = S.score(run, DNS if dns else None, dns, True)
        res["lane"] = {"profile": m["profile"], "counters": m["worklet_counters"]}
        json.dump(res, open(os.path.join(run, "scores.json"), "w"), indent=1)
        # out against what alice's encoder got: phrases shifted to sent's time
        vs = os.path.join(run, "vs-sent")
        os.makedirs(vs, exist_ok=True)
        for f, src in (("out.wav", "out.wav"), ("ref.wav", "sent.wav")):
            p = os.path.join(vs, f)
            if os.path.lexists(p):
                os.remove(p)
            os.symlink(os.path.join("..", src), p)
        off = m["align"]["ref_at_sent_s"]
        json.dump({"fs": 48000, "phrases": [[int((a + off) * 48000), int((b + off) * 48000)] for a, b in segs],
                   "marks": []}, open(os.path.join(vs, "timeline.json"), "w"))
        r2 = S.score(vs, DNS if dns else None, dns, True)
        json.dump(r2, open(os.path.join(vs, "scores.json"), "w"), indent=1)
        print(f"{os.path.basename(os.path.normpath(run))}: vs ref PESQ {res.get('pesq_wb'):.3f} STOI {res['stoi']:.4f} "
              f"lat {res['latency_ms']:.1f} (phrase {res['latency_phrase_ms']['min']:.0f}..{res['latency_phrase_ms']['max']:.0f}) "
              f"drop {res['dropouts']} clicks {res['clicks']} (loud {res['clicks_loud']}) onset {res['onset_loss_ms_mean']:.1f} | "
              f"vs sent PESQ {r2.get('pesq_wb'):.3f} STOI {r2['stoi']:.4f} lat {r2['latency_ms']:.1f} drop {r2['dropouts']} "
              f"clicks {r2['clicks']} | lane {m['worklet_counters']}")


if __name__ == "__main__":
    main()
