#!/usr/bin/env python3
"""A camera's row of the browser lane (lane_browser.sh with CAMERA=1, or scene `none`): camera.json.

- refused: how often the relay started to drop alice's camera for bob, or refused its keyframe
  (`camera video dropped for the viewer`, voipc-server video_link).
- levels: every level her face ladder took, and `paused`; steps_down counts the steps down.
- drawn: what bob drew of what she sent.
- voice: bob's copy of her voice, packet by packet (share-trace.ts): one-way delay over the row's
  least, and the share of packets more than 60 and 100 ms over it.
"""
import json
import os
import re
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from score_timing import selftest_lines


def text(path):
    return open(path, errors="replace").read() if os.path.exists(path) else ""


def rows(path, name):
    return [row for _, part in selftest_lines(path, name) for row in part or []]


def main():
    lane = os.path.join(sys.argv[1], "lane")
    alice, bob = (os.path.join(lane, f"{n}.txt") for n in ("alice", "bob"))
    out = {"refused": text(os.path.join(lane, "server.log")).count("camera video dropped for the viewer")}
    said = [m for m in re.findall(r'"camera (level \d|paused)', text(os.path.join(lane, "alice-camera.txt")))]
    levels = [4 if s == "paused" else int(s[-1]) for s in said]
    out["levels"] = levels
    out["steps_down"] = sum(b > a for a, b in zip([0] + levels, levels))
    out["paused"] = levels.count(4)
    sent = selftest_lines(alice, "camera-sent")
    seen = selftest_lines(bob, "camera-view")
    out["sent"] = sent[-1][1]["frames_sent"] if sent else None
    out["drawn"] = seen[-1][1]["frames_drawn"] if seen else None
    went = {seq: at for seq, at in rows(alice, "trace-voice-out")}
    late = np.array([at - went[seq] for _, seq, at in rows(bob, "trace-voice-in") if seq in went])
    if len(late):
        late -= late.min()
        out["voice"] = {
            "packets": len(late), "of": len(went),
            "late_ms": {f"p{q}": round(float(np.percentile(late, q)), 1) for q in (50, 95, 99)},
            "over_60": round(float(np.mean(late > 60)), 4), "over_100": round(float(np.mean(late > 100)), 4),
        }
    json.dump(out, open(os.path.join(sys.argv[1], "camera.json"), "w"), indent=1)
    print(f"camera {os.path.basename(os.path.normpath(sys.argv[1]))}: {json.dumps(out)}")
    return 0 if out["drawn"] else 1


if __name__ == "__main__":
    sys.exit(main())
