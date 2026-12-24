import assert from "node:assert/strict";
import test from "node:test";

import { HOLD_MS, SOUND_DB, heardFrom, heardNow } from "./self-heard-rules.ts";

test("voice activation goes by its threshold, the other modes by sound at all", () => {
  assert.equal(heardFrom("vad", -35), -35);
  assert.equal(heardFrom("ptt", -35), SOUND_DB);
  assert.equal(heardFrom("always_on", -35), SOUND_DB);
});

test("sound lights us up, a gap between words does not put it out, silence does", () => {
  let last = -Infinity;
  const at = (now: number, db: number) => {
    const r = heardNow(db, SOUND_DB, last, now);
    last = r.lastSound;
    return r.heard;
  };
  assert.equal(at(0, -96), false, "an open microphone with nothing in it");
  assert.equal(at(100, -30), true);
  assert.equal(at(100 + HOLD_MS, -80), true);
  assert.equal(at(101 + HOLD_MS, -80), false);
});
