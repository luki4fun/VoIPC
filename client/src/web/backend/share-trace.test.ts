// The share's self-test trace (test builds only): the frame rows the lanes read, with row 4.7's
// hook, whether the encode that made a frame was asked for a key.

import { test } from "node:test";
import assert from "node:assert/strict";
import { traceFrame, traceFrames } from "./share-trace.ts";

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
