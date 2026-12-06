// The share's self-test trace (test builds only): the frame rows the lanes read, with row 4.7's
// hook, whether the encode that made a frame was asked for a key.

import { test } from "node:test";
import assert from "node:assert/strict";
import { traceFrame, traceFrames, traceShareClock, traceShareClockStart, traceShareHeard, traceShareHeardAt } from "./share-trace.ts";

test("row 4.7's hook: a frame row says whether its encode was asked for a key (1), was not (0), or nobody knows (-1)", () => {
  traceFrames.length = 0;
  traceFrame(60_000, true, 1, true, 1, 0, true);
  traceFrame(55_000, true, 2, true, 3, 120, false);
  traceFrame(9_000, false, 2, true, 4, 30);
  assert.deepEqual(
    traceFrames.map((r) => r.slice(1)),
    [
      [60_000, 1, 1, 1, 1, 0, 1],
      [55_000, 1, 2, 1, 3, 120, 0],
      [9_000, 0, 2, 1, 4, 30, -1],
    ],
  );
  // The lanes' readers index the first seven columns as before
  assert.ok(traceFrames.every((r) => r.length === 8));
  traceFrames.length = 0;
});

test("P4b: the share sound's delay from the pages' own stamps: the sharer's share ms 0 and the viewer's heard minus sender ms, as wall clocks", () => {
  traceShareClock.length = 0;
  traceShareHeard.length = 0;
  // The sharer's share started 1000 ms into its page; the viewer hears sender ms t at page ms t + 4000
  traceShareClockStart(1000);
  traceShareHeardAt(4000);
  const origin = traceShareClock[0][0];
  const heardMinusSender = traceShareHeard[0][1];
  assert.ok(Math.abs(origin - (performance.timeOrigin + 1000)) < 0.1);
  // One page here, so its delay is the offset less the share's start: 3000 ms
  assert.ok(Math.abs(heardMinusSender - origin - 3000) < 0.2);
  assert.ok(Math.abs(traceShareHeard[0][0] - (performance.timeOrigin + performance.now())) < 1000);
  traceShareClock.length = 0;
  traceShareHeard.length = 0;
});
