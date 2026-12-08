// A watched share's stats count what was drawn on this device (row 6.1, OP-F6): frames that
// came and were never drawn are no frame rate, and a picture that stood while newer frames came
// is a freeze, but a still screen is not.

import { test } from "node:test";
import assert from "node:assert/strict";

import { DrawTally, FREEZE_MS } from "./share-view-stats.ts";

/** `n` frames at `fps` from `t0`, each drawn `delay` ms after it came. */
function steady(t: DrawTally, t0: number, n: number, fps: number, delay = 20): number {
  const step = 1000 / fps;
  for (let i = 0; i < n; i++) {
    t.came(t0 + i * step);
    t.drawn(t0 + i * step + delay);
  }
  return t0 + n * step;
}

test("the frame rate is the pictures drawn in the last second, not the frames that came", () => {
  const t = new DrawTally();
  const end = steady(t, 0, 30, 30);
  assert.equal(t.read(end).fps, 30);
  // The lossy viewer of OP-F6: 9 frames a second come, the decoder waits for a key, 1 is drawn
  for (let i = 0; i < 9; i++) t.came(end + i * 111);
  t.drawn(end + 990);
  const f = t.read(end + 1000);
  assert.equal(f.fps, 1, "drawn, not came");
});

test("a picture that stood while newer frames came is a freeze, its length from the first of them", () => {
  const t = new DrawTally();
  let now = steady(t, 0, 30, 30);
  // Lost at 1 s: deltas come for 1.5 s, none drawn, then the key
  for (let i = 0; i < 45; i++) t.came(now + i * 33);
  now += 1500;
  t.drawn(now);
  const f = t.read(now);
  assert.equal(f.freezes, 1);
  assert.ok(f.longestMs >= 1480 && f.longestMs <= 1500, `longest ${f.longestMs}`);
  assert.equal(f.frozenMs, 0, "over with the draw");
});

test("a still screen is no freeze: the picture stands, but nothing newer came", () => {
  const t = new DrawTally();
  let now = steady(t, 0, 10, 30);
  // Five seconds of nothing, then the sharer moves again: drawn as it comes
  now += 5000;
  now = steady(t, now, 30, 30);
  const f = t.read(now);
  assert.equal(f.freezes, 0);
  assert.equal(f.longestMs, 0);
});

test("frames held a little before their draw (the playout clock) are no freeze", () => {
  const t = new DrawTally();
  // Each frame drawn 150 ms after it came, at 60 fps: two or more are always waiting
  const end = steady(t, 0, 120, 60, 150);
  assert.equal(t.read(end).freezes, 0);
});

test("a freeze going on now shows, and counts", () => {
  const t = new DrawTally();
  const now = steady(t, 0, 30, 30);
  t.came(now);
  t.came(now + 33);
  const f = t.read(now + 900);
  assert.equal(f.frozenMs, 900);
  assert.equal(f.freezes, 1);
  assert.equal(f.longestMs, 900);
  // Not yet one
  assert.equal(t.read(now + FREEZE_MS).freezes, 0);
});

test("the freezes are the last minute's", () => {
  const t = new DrawTally();
  let now = steady(t, 0, 30, 30);
  t.came(now);
  now += 2000;
  t.drawn(now);
  assert.equal(t.read(now + 59_000).freezes, 1);
  assert.equal(t.read(now + 61_000).freezes, 0);
  assert.equal(t.read(now + 61_000).longestMs, 0);
});

test("the wait for the first picture is no freeze; a frame told late counts from the last draw", () => {
  const t = new DrawTally();
  t.came(0);
  t.came(1000);
  t.drawn(3000);
  assert.equal(t.read(3000).freezes, 0, "before the first picture");
  // The apps' JPEG path: the next picture says its decoder took a frame at 2990, before the
  // draw at 3000 that this one follows; it counts from that draw
  t.came(2990);
  t.drawn(3500);
  const f = t.read(3500);
  assert.equal(f.freezes, 1);
  assert.equal(f.longestMs, 500);
});

// W5 review R2: while the relay drops a viewer's frames (its window, a viewer behind, the deltas
// until a keyframe) nothing comes; the keyframe that ends the drop comes whole and is drawn at
// once. Only the gap in the frame ids before it tells that the picture stood.
test("a freeze the relay causes counts: nothing comes, then a frame after a gap, drawn at once", () => {
  const t = new DrawTally();
  const now = steady(t, 0, 30, 30);
  const lastDraw = now - 1000 / 30 + 20;
  // 18 s of nothing (the bench's slow viewer), then the keyframe, drawn 15 ms after it came
  const key = now + 18_000;
  t.came(key, true);
  t.drawn(key + 15);
  const f = t.read(key + 15);
  assert.equal(f.freezes, 1);
  assert.equal(f.longestMs, Math.round(key + 15 - lastDraw), "from the picture's own draw");
  // The same keyframe told without the gap: the old rule's "none"
  const old = new DrawTally();
  steady(old, 0, 30, 30);
  old.came(key);
  old.drawn(key + 15);
  assert.equal(old.read(key + 15).freezes, 0);
});

test("a loss on the way counts from the last draw: the frame after the gap waits for its key", () => {
  const t = new DrawTally();
  let now = steady(t, 0, 30, 30);
  const lastDraw = now - 1000 / 30 + 20;
  // One frame lost; the next comes 100 ms later (the reorder window gave the lost one up), then
  // deltas that cannot be drawn, then the key at 600 ms
  now += 100;
  t.came(now, true);
  for (let i = 1; i < 15; i++) t.came(now + i * 33);
  t.drawn(now + 500);
  const f = t.read(now + 500);
  assert.equal(f.freezes, 1);
  assert.equal(f.longestMs, Math.round(now + 500 - lastDraw));
});

test("a frame after a gap drawn within 200 ms of the last draw is no freeze", () => {
  const t = new DrawTally();
  const now = steady(t, 0, 30, 30);
  // A frame lost, the next a keyframe (nothing to wait for), drawn 53 ms after the last draw
  t.came(now + 30, true);
  t.drawn(now + 40);
  assert.equal(t.read(now + 40).freezes, 0);
  // And a gap before the first picture is nothing to count
  const fresh = new DrawTally();
  fresh.came(0, true);
  fresh.drawn(5000);
  assert.equal(fresh.read(5000).freezes, 0);
});

test("a still screen's heartbeat after a gap counts from the last draw; one that came in order does not", () => {
  const t = new DrawTally();
  let now = steady(t, 0, 10, 30);
  // Still: a heartbeat each second, each the next frame id, drawn as it comes
  for (let i = 1; i <= 3; i++) {
    t.came(now + i * 1000);
    t.drawn(now + i * 1000 + 10);
  }
  assert.equal(t.read(now + 3010).freezes, 0, "a still screen is no freeze");
  // The next heartbeat lost: the one after it comes after a gap, and its key 300 ms later
  now += 3010;
  t.came(now + 2000, true);
  t.drawn(now + 2300);
  const f = t.read(now + 2300);
  assert.equal(f.freezes, 1, "this device cannot tell what the lost frame held");
  assert.equal(f.longestMs, 2300);
});
