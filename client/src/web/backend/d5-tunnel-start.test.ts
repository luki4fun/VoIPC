// The browser sharer's ladder at a share's start over the TCP fallback (P4b item 1, review R2 and
// N4), end to end through d5-sim.ts (the real transport.ts and ladder rules on a fake clock, the
// sharer a port of share.ts ShareSender's ladder and encode path). On a link with room the
// tunnel's lower start climbs once 2 s of frames went out (ROOM_SHOWN_MS), and the climb after it
// comes 5 s after that one (FIRST_CLIMB_MS), counted from the climb as the desktop sharer counts it
// (voipc-share sender/tests.rs over_the_tunnel_a_share_with_room_reaches_full_quality_seven_seconds_in).

import { test } from "node:test";
import assert from "node:assert/strict";
import { simulate } from "./d5-sim.ts";
import { FIRST_CLIMB_MS, ROOM_SHOWN_MS, START_LEVEL, startLevel } from "../../lib/share-rules.ts";

const START = 12_000;

test("P4b: over the TCP fallback with room, the share climbs 2 s after its first frame out, and again 5 s after that climb", async () => {
  const r = await simulate({
    tcp: true,
    link: { bps: () => Infinity, rttMs: () => 40, ordered: true },
    share: { frameBytes: (_t, key) => (key ? 60_000 : 8_000) },
    startAt: START,
    ms: START + 12_000,
  });
  const steps = r.steps.map((s) => ({ ...s, at: s.at - START }));
  const shown = steps.map((s) => `${s.change} ${s.level} @${s.at}`).join(", ");
  assert.equal(steps.length, 3, shown);
  assert.deepEqual(
    steps.map((s) => [s.change, s.level]),
    [
      ["start", startLevel(true)],
      ["up", START_LEVEL],
      ["up", 0],
    ],
    shown,
  );
  // 2 s after the first frame out (its keyframe's encode), at the next frame
  assert.ok(steps[1].at >= ROOM_SHOWN_MS && steps[1].at <= ROOM_SHOWN_MS + 100, shown);
  // 5 s after that climb, at the next frame
  assert.ok(steps[2].at - steps[1].at >= FIRST_CLIMB_MS && steps[2].at - steps[1].at <= FIRST_CLIMB_MS + 40, shown);
});
