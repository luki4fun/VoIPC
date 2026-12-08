// The share's stats (row 6.1): rates from two reads, counts since the watch began, and the
// support text, which carries figures only.

import { test } from "node:test";
import assert from "node:assert/strict";

import { figuresOf, sizeOf, viewShown, type ShareStats } from "./share-stats.ts";
import { shareDiagnostics } from "./share-diagnostics.ts";
import type { ViewFigures } from "./share-view-stats.ts";

const stats = (over: Partial<ShareStats> = {}): ShareStats => ({
  frames_sent: 0,
  bytes_sent: 0,
  level: null,
  width: 0,
  height: 0,
  fps: 0,
  codec: null,
  frames_recv: 0,
  frames_dropped: 0,
  bytes_recv: 0,
  resolution: 0,
  sound_frames: 0,
  sound_lost: 0,
  sound_concealed: 0,
  ...over,
});
const view: ViewFigures = { fps: 1, freezes: 2, longestMs: 1500, frozenMs: 0 };

test("rates come from two reads; a restarted share never reads as a negative rate", () => {
  const last = stats({ frames_sent: 100, bytes_sent: 50_000, frames_recv: 400, bytes_recv: 10_000 });
  const now = stats({ frames_sent: 115, bytes_sent: 112_500, frames_recv: 409, bytes_recv: 72_500, level: 1, width: 1920, height: 1080, fps: 15 });
  const f = figuresOf(now, last, 500, null, view);
  assert.equal(f.sentFps, 30);
  assert.equal(f.sentKbps, 1000);
  assert.equal(f.sentSize, "1920x1080");
  assert.equal(f.level, 1);
  assert.equal(f.levelFps, 15);
  assert.equal(f.cameFps, 18, "frames that came, beside the drawn ones");
  assert.equal(f.view.fps, 1, "the frame rate shown is what was drawn");
  assert.equal(f.recvKbps, 1000);
  const restarted = figuresOf(stats({ frames_sent: 3 }), now, 500, null, view);
  assert.equal(restarted.sentFps, 0);
  assert.equal(figuresOf(now, null, 0, null, view).sentFps, 0, "the first read has no rate");
});

test("the watched share's losses and its sound count from when the watch began", () => {
  const base = stats({ frames_dropped: 40, sound_frames: 1000, sound_lost: 10, sound_concealed: 20 });
  const now = stats({ frames_dropped: 45, sound_frames: 1500, sound_lost: 25, sound_concealed: 30, resolution: (1280 << 16) | 720 });
  const f = figuresOf(now, base, 500, base, view);
  assert.deepEqual([f.framesLost, f.soundFrames, f.soundLost, f.soundConcealed], [5, 500, 15, 10]);
  assert.equal(f.resolution, "1280x720");
  // A new connection's counts start below the base: they are this watch's whole
  const fresh = figuresOf(stats({ sound_frames: 50 }), null, 0, base, view);
  assert.equal(fresh.soundFrames, 50);
  assert.equal(sizeOf(0), "");
});

test("the support text carries the figures, and no name, id, key or address", () => {
  const now = stats({ level: 2, width: 960, height: 540, fps: 15, codec: "H264", frames_dropped: 3, resolution: (1920 << 16) | 1080, sound_frames: 200, sound_lost: 4, sound_concealed: 6 });
  const f = figuresOf(now, null, 0, null, view);
  const text = shareDiagnostics(
    { figures: f, sharing: true, watching: true, content: "text", preset: { height: 1080, fps: 30 }, host: "desktop", version: "1.16.0" },
    new Date(Date.UTC(2026, 11, 6, 3, 0, 0)),
  );
  assert.match(text, /^VoIPC 1\.16\.0 share diagnostics \(desktop\), 2026-12-06T03:00:00\.000Z/);
  assert.match(text, /going out: 960x540, ladder level 2 \(15 fps there\)/);
  assert.match(text, /drawn: 1 fps/);
  assert.match(text, /freezes over 0\.2 s in the last minute: 2, longest 1\.5 s/);
  assert.match(text, /share sound: 200 frames played, 4 lost on the way \(2\.0 %\), 6 concealed \(3\.0 %\)/);
  // Only the figures above: nothing that names or reaches anyone
  assert.doesNotMatch(text, /@|https?:|\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b|user|session|key/i);
});

// W5 review R3: with the share popped out (the desktop app) only the pop-out draws it; the main
// window's own tally drew nothing and its stats read "Drawn 0 of 30 fps".
test("while the share is popped out the stats show what the pop-out drew, not this window's nothing", () => {
  const own: ViewFigures = { fps: 0, freezes: 0, longestMs: 0, frozenMs: 0 };
  const popout: ViewFigures = { fps: 30, freezes: 1, longestMs: 400, frozenMs: 0 };
  assert.deepEqual(viewShown(true, popout, own), popout);
  assert.deepEqual(viewShown(false, popout, view), view, "in this window: its own");
  // Popped out, nothing from the pop-out yet: none drawn, not this window's last freezes
  assert.deepEqual(viewShown(true, null, view), own);
  const f = figuresOf(stats({ frames_recv: 30 }), stats(), 1000, stats(), viewShown(true, popout, own));
  assert.equal(f.view.fps, 30);
  assert.match(
    shareDiagnostics(
      { figures: f, sharing: false, watching: true, content: "text", preset: { height: 1080, fps: 30 }, host: "desktop", version: "1.16.0" },
      new Date(0),
    ),
    /drawn: 30 fps/,
  );
});
