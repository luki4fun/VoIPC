#!/usr/bin/env python3
"""Share bench (B2): one table of a live matrix (matrix.sh).

    report.py MATRIX_DIR      writes MATRIX_DIR/report.md and report.json
"""
import json
import os
import sys


def get(d, *path):
    for p in path:
        if not isinstance(d, dict):
            return None
        d = d.get(p)
    return d


def fmt(x, nd=0):
    if x is None:
        return "-"
    if isinstance(x, float):
        return f"{x:.{nd}f}"
    return str(x)


def main():
    top = sys.argv[1]
    rows = []
    for name in sorted(os.listdir(top)):
        run = os.path.join(top, name)
        if not os.path.isdir(run) or not os.path.exists(os.path.join(run, "run.json")):
            continue
        t = json.load(open(os.path.join(run, "timing.json"))) if os.path.exists(os.path.join(run, "timing.json")) else {}
        s = json.load(open(os.path.join(run, "sound.json"))) if os.path.exists(os.path.join(run, "sound.json")) else {}
        rows.append({"row": name, "timing": t, "sound": s})
    json.dump(rows, open(os.path.join(top, "report.json"), "w"), indent=1)
    out = ["# Share bench live matrix: " + os.path.basename(top.rstrip("/")), ""]
    out.append("| row | viewer | lat p50 | lat p95 | lat max | ttff | fps drawn/src | stalls>3iv | freezes>200 (n/longest/total) "
               "| cadence sd | never drawn | rep | unread | enc kbps | keys | ladder steps | voice lost start/all | hole: freeze / recovery |")
    out.append("|" + "---|" * 18)
    for r in rows:
        t = r["timing"]
        sh = t.get("sharer") or {}
        enc = sh.get("encoded") or {}
        steps = get(sh, "ladder", "steps")
        for v in t.get("viewers") or [{"viewer": "-", "error": t.get("error", "no timing")}]:
            lat = v.get("latency_ms") or {}
            fr = v.get("freezes_200") or {}
            st = v.get("stalls_3iv") or {}
            vo = v.get("voice") or {}
            hole = v.get("hole") or {}
            out.append("| " + " | ".join([
                r["row"], v["viewer"], fmt(lat.get("p50")), fmt(lat.get("p95")), fmt(lat.get("max")), fmt(v.get("ttff_ms")),
                f"{fmt(v.get('fps_drawn'), 1)}/{fmt(sh.get('fps_source'), 1)}", fmt(st.get("count")),
                f"{fmt(fr.get('count'))}/{fmt(fr.get('longest_ms'))}/{fmt(fr.get('total_ms'))}",
                fmt(get(v, "cadence_ms", "stdev"), 1), fmt(v.get("never_drawn")), fmt(v.get("repeats")), fmt(v.get("unread")),
                fmt(enc.get("kbps")), fmt(enc.get("keys")), fmt(len(steps) if isinstance(steps, list) else None),
                f"{fmt(get(vo, 'start_4s', 'share'), 3)}/{fmt(get(vo, 'watch', 'share'), 3)}",
                f"{fmt(hole.get('hole_freeze_ms'))} / {fmt(hole.get('recovery_ms'))}" if hole else "-",
            ]) + " |" + (f" {v['error']}" if v.get("error") else ""))
    snd = [r for r in rows if r["sound"]]
    if snd:
        out += ["", "| row | audio lat p50 | A/V view p50 (min..max) | A/V src p50 | A/V added p50 | flashes (not drawn / not heard) "
                "| stereo L/R sep dB | clicks (loud) | dropouts (ms) | level dB | rolloff99 out/ref Hz | out latency |",
                "|" + "---|" * 12]
        for r in snd:
            s = r["sound"]
            av = s.get("av") or {}
            st = s.get("stereo") or {}
            ro = s.get("rolloff99_hz") or {}
            out.append("| " + " | ".join([
                r["row"], fmt(get(s, "audio_latency_ms", "p50")),
                f"{fmt(get(av, 'av_view_ms', 'p50'))} ({fmt(get(av, 'av_view_ms', 'min'))}..{fmt(get(av, 'av_view_ms', 'max'))})" if av else "-",
                fmt(get(av, "av_src_ms", "p50")) if av else "-", fmt(get(av, "av_added_ms", "p50")) if av else "-",
                f"{fmt(av.get('flashes'))} ({fmt(av.get('flashes_not_drawn'))}/{fmt(av.get('beeps_not_heard'))})" if av else "-",
                f"{fmt(st.get('sep_left_db'), 1)}/{fmt(st.get('sep_right_db'), 1)}" if st else "-",
                f"{fmt(s.get('clicks'))} ({fmt(s.get('clicks_loud'))})", f"{fmt(s.get('dropouts'))} ({fmt(s.get('dropout_ms'))})",
                fmt(s.get("level_delta_db"), 1), f"{fmt(ro.get('out'))}/{fmt(ro.get('ref'))}", fmt(s.get("out_latency_ms"), 1),
            ]) + " |" + (f" {s['error']}" if s.get("error") else ""))
    open(os.path.join(top, "report.md"), "w").write("\n".join(out) + "\n")
    print("\n".join(out))


if __name__ == "__main__":
    main()
