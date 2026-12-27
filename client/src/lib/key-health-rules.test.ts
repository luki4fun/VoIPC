// ivy, 2026-12-22: twenty minutes with no voice, camera or share to or from one member, and a
// call view that looked healthy. Media that does not open is said, with who it is from, what
// the app does about it, and what the person can do.
import { test } from "node:test";
import assert from "node:assert/strict";

const { unreadableLine, UNREADABLE_MARK, UNREADABLE_SHARE } = await import("./key-health-rules.ts");

test("the line names who cannot be heard or seen, what the app does, and the way out", () => {
  const one = unreadableLine(["luki"]);
  assert.match(one!, /^You cannot hear or see luki yet: what they send does not open with the room's keys this device holds\./);
  assert.match(one!, /asking for the room's keys again/);
  // Which side fell out of step cannot be told from here: the way out names both
  assert.match(one!, /leave the call and join it again, or ask them to\.$/);
  assert.match(unreadableLine(["luki", "Weee"])!, /^You cannot hear or see luki and Weee yet:/);
  assert.match(unreadableLine(["a", "b", "c", "d"])!, /^You cannot hear or see a, b and 2 more yet:/);
});

test("someone the page has no name for is still said, and nobody says nothing", () => {
  assert.match(unreadableLine([], 1)!, /^You cannot hear or see someone in the call yet:/);
  assert.match(unreadableLine([], 3)!, /^You cannot hear or see 3 people in the call yet:/);
  assert.match(unreadableLine(["luki"], 2)!, /^You cannot hear or see luki and 2 more yet:/);
  assert.equal(unreadableLine([]), null);
});

test("the tile's mark and the share's words say it is the keys, not a link, and blame neither side", () => {
  assert.match(UNREADABLE_MARK, /do not open with the room's keys this device holds/);
  assert.match(UNREADABLE_SHARE, /^This stream does not open with the room's keys this device holds yet\./);
  assert.doesNotMatch(UNREADABLE_SHARE, /Waiting/);
  for (const words of [UNREADABLE_MARK, UNREADABLE_SHARE, unreadableLine(["luki"])!]) assert.doesNotMatch(words, /out of step/);
});
