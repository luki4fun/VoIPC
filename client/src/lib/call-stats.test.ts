// The call's stats panel counts from when the call began (1.15 T5.1): the backend's counts
// run per connection, so a second call on the same server starts from its own base.

import { test } from "node:test";
import assert from "node:assert/strict";

import { percentOf, sinceJoin, type CallStats } from "./call-stats.ts";
import { callStatsOf, playbackUnderruns } from "../web/backend/call-stats.ts";

const stats = (over: Partial<CallStats> = {}): CallStats => ({
  frames: 0,
  network_lost: 0,
  fec: 0,
  dred: 0,
  plc: 0,
  stall: 0,
  rebuffers: 0,
  underruns: 0,
  jitter_ms: 0,
  uplink_percent: null,
  listeners: null,
  lossy_listeners: null,
  ...over,
});

test("counts since the call began; the figures of now as they are", () => {
  const base = stats({ frames: 500, fec: 4, plc: 2, stall: 1, rebuffers: 1, underruns: 3, jitter_ms: 80 });
  const now = stats({
    frames: 800, fec: 10, plc: 2, stall: 3, rebuffers: 1, underruns: 3, jitter_ms: 60,
    uplink_percent: 2, listeners: 4, lossy_listeners: 1,
  });
  assert.deepEqual(sinceJoin(now, base), stats({
    frames: 300, fec: 6, plc: 0, stall: 2, rebuffers: 0, underruns: 0, jitter_ms: 60,
    uplink_percent: 2, listeners: 4, lossy_listeners: 1,
  }));
  assert.deepEqual(sinceJoin(now, null), now, "no base yet: the totals");
});

test("a count below its base is a new connection's, shown whole; not counted stays null", () => {
  const out = sinceJoin(stats({ frames: 40, underruns: null, rebuffers: null }), stats({ frames: 900, underruns: 2 }));
  assert.equal(out.frames, 40);
  assert.equal(out.underruns, null);
  assert.equal(out.rebuffers, null);
});

test("percent with one decimal, nothing of nothing is zero", () => {
  assert.equal(percentOf(3, 200), "1.5");
  assert.equal(percentOf(0, 0), "0.0");
});

test("the browser: the worklet's counts split as on the desktop, no DRED, no re-buffer count", () => {
  // 1000 frames, 30 concealed of which 10 stalls, 25 lost by the network, 15 rebuilt
  const s = callStatsOf([1000, 30, 25, 15, 10], 3, 1, [5, 2], 4);
  assert.deepEqual(s, stats({
    frames: 1000, network_lost: 25, fec: 15, dred: 0, plc: 20, stall: 10, rebuffers: null, underruns: 4,
    jitter_ms: 60, uplink_percent: 1, listeners: 5, lossy_listeners: 2,
  }));
  // The listener counts go with the uplink figure
  const quiet = callStatsOf([0, 0, 0, 0, 0], 0, null, [5, 2], null);
  assert.equal(quiet.listeners, null);
  assert.equal(quiet.lossy_listeners, null);
});

test("the browser's underruns: where it reports them, else null", () => {
  assert.equal(playbackUnderruns({ playbackStats: { underrunEvents: 7 } }), 7);
  assert.equal(playbackUnderruns({ playoutStats: { fallbackFramesEvents: 2 } }), 2);
  assert.equal(playbackUnderruns({}), null);
  assert.equal(playbackUnderruns(null), null);
  const throwing = {
    get playbackStats(): never {
      throw new Error("not allowed");
    },
  };
  assert.equal(playbackUnderruns(throwing), null);
});
