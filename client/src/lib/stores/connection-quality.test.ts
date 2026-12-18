// The connection bars colour what a listener hears (1.15.0): frames concealed, past a single
// one per window. Frames the next packet's FEC rebuilt are network loss, shown as a number,
// and no colour. Before, every lost frame counted, so 3 % of scattered loss (inaudible with
// FEC) turned the bars red.

import { test } from "node:test";
import assert from "node:assert/strict";

await import("./node-stores.mjs");
const { judgeWindow, networkLossOf, QUIET_CONCEALED_FRAMES } = await import("./connection-quality.ts");

test("frames FEC rebuilt are network loss, not a colour", () => {
  // One talker, 2 s: 100 frames, 4 packets lost, all rebuilt from the next packet
  const w = { frames: 100, concealed: 0, networkLost: 4 };
  assert.equal(judgeWindow(w), "good");
  assert.equal(networkLossOf(w), 4);
});

test("one concealed frame in a window is never a colour", () => {
  assert.equal(QUIET_CONCEALED_FRAMES, 1);
  assert.equal(judgeWindow({ frames: 100, concealed: 1, networkLost: 1 }), "good");
  // ...even when the window is short (a phrase that ended early in it)
  assert.equal(judgeWindow({ frames: 10, concealed: 1, networkLost: 0 }), "good");
});

test("concealed frames past one colour the window: 1 % yellow, 5 % red", () => {
  assert.equal(judgeWindow({ frames: 100, concealed: 2, networkLost: 2 }), "warn");
  assert.equal(judgeWindow({ frames: 100, concealed: 4, networkLost: 6 }), "warn");
  assert.equal(judgeWindow({ frames: 100, concealed: 5, networkLost: 9 }), "bad");
  // A burst of three in a short window is a large share of what was heard
  assert.equal(judgeWindow({ frames: 40, concealed: 3, networkLost: 3 }), "bad");
  // Four talkers: 400 frames, 3 concealed is under 1 %
  assert.equal(judgeWindow({ frames: 400, concealed: 3, networkLost: 12 }), "good");
});

test("a window with no voice is good and shows no loss", () => {
  const w = { frames: 0, concealed: 0, networkLost: 0 };
  assert.equal(judgeWindow(w), "good");
  assert.equal(networkLossOf(w), 0);
});
