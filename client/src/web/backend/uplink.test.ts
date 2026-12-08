// The uplink figure: the relay's count of our voice lost on the way to it, shown only while
// a recent count is there (1.15.0, VoiceLossSummary, protocol 27).

import { test } from "node:test";
import assert from "node:assert/strict";

import { UPLINK_FIGURE_MS, uplinkPercent } from "./uplink.ts";

test("no summary yet, nothing to show", () => {
  assert.equal(uplinkPercent(0, null, 1000), null);
});

test("the relay's per thousand, as whole percent", () => {
  assert.equal(uplinkPercent(0, 1000, 1500), 0);
  assert.equal(uplinkPercent(4, 1000, 1500), 0);
  assert.equal(uplinkPercent(5, 1000, 1500), 1);
  assert.equal(uplinkPercent(60, 1000, 1500), 6);
  assert.equal(uplinkPercent(1000, 1000, 1500), 100);
});

test("an old count is not shown: we stopped talking, or the relay stopped counting", () => {
  assert.equal(uplinkPercent(60, 1000, 1000 + UPLINK_FIGURE_MS - 1), 6);
  assert.equal(uplinkPercent(60, 1000, 1000 + UPLINK_FIGURE_MS), null);
});
