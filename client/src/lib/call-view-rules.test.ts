// The call view's rules (call-view-rules.ts): the shares first and then a tile per person, in the
// call's order; a focus that lapses when its tile goes (but waits while the call is not on
// screen); the focused person's id; and a grid that fits its tiles biggest into the room it has.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  arrange,
  callTiles,
  fitGrid,
  focusLapsed,
  focusedPerson,
  gridColumns,
  shareKey,
  tileKey,
} from "./call-view-rules.ts";

const call = { members: [{ user_id: 4 }, { user_id: 7 }, { user_id: 9 }], own: 4, ownSharing: false, watching: null };
const tiles = callTiles(call);

test("a tile per person, in the call's order", () => {
  assert.deepEqual(tiles.map(tileKey), ["person:4", "person:7", "person:9"]);
});

test("each share is a tile before the people, ours by our own word", () => {
  const members = [{ user_id: 4, is_screen_sharing: true }, { user_id: 7, is_screen_sharing: true }, { user_id: 9 }];
  // The relay says we share, but we stopped: no tile of ours
  assert.deepEqual(callTiles({ ...call, members }).map(tileKey), ["share:7", "person:4", "person:7", "person:9"]);
  assert.deepEqual(callTiles({ ...call, members, ownSharing: true }).map(tileKey), [
    "share:4", "share:7", "person:4", "person:7", "person:9",
  ]);
  assert.equal(shareKey(7), "share:7");
});

test("the share we watch always has its tile, its sharer in the list or not", () => {
  assert.deepEqual(callTiles({ ...call, watching: 12 }).map(tileKey), ["share:12", "person:4", "person:7", "person:9"]);
  // Another server on screen: no people, the watched share still shows
  assert.deepEqual(callTiles({ members: [], own: 4, ownSharing: false, watching: 12 }).map(tileKey), ["share:12"]);
  const members = [{ user_id: 4 }, { user_id: 7, is_screen_sharing: true }];
  assert.deepEqual(callTiles({ ...call, members, watching: 7 }).map(tileKey), ["share:7", "person:4", "person:7"]);
});

test("the focused tile is big and the rest keep their order beside it", () => {
  const a = arrange(tiles, "person:7");
  assert.equal(a.focused && tileKey(a.focused), "person:7");
  assert.deepEqual(a.others.map(tileKey), ["person:4", "person:9"]);
  assert.deepEqual(arrange(tiles, null), { focused: null, others: tiles });
});

test("a focus whose tile went has lapsed: the grid is back", () => {
  assert.deepEqual(arrange(tiles, "person:5"), { focused: null, others: tiles });
  assert.equal(focusLapsed(tiles, "person:5"), true);
  assert.equal(focusLapsed(tiles, "person:9"), false);
  assert.equal(focusLapsed(tiles, null), false);
  // No tiles: the call is not on screen (another server shown), and the focus waits
  assert.equal(focusLapsed([], "person:9"), false);
});

test("the focused person, or none", () => {
  assert.equal(focusedPerson("person:12"), 12);
  assert.equal(focusedPerson(null), null);
  assert.equal(focusedPerson("share:12"), null);
});

test("columns as square as the count allows, never more than the most", () => {
  assert.deepEqual([1, 2, 4, 5, 9, 10, 30].map((n) => gridColumns(n, 4)), [1, 2, 2, 3, 3, 4, 4]);
  assert.equal(gridColumns(0, 4), 1);
});

test("the grid fits its tiles biggest into the room", () => {
  // One person: as big as the room's height allows at 16:9
  assert.deepEqual(fitGrid(1, 1600, 900, { gap: 0 }), { columns: 1, width: 1600 });
  assert.deepEqual(fitGrid(1, 1600, 450, { gap: 0 }), { columns: 1, width: 800 });
  // Two in a wide room sit side by side, in a tall one above each other
  assert.equal(fitGrid(2, 1600, 450, { gap: 0 }).columns, 2);
  assert.equal(fitGrid(2, 400, 900, { gap: 0 }).columns, 1);
  // Four in a 16:9 room: two by two
  assert.deepEqual(fitGrid(4, 1600, 900, { gap: 0 }), { columns: 2, width: 800 });
  // Never more columns than people, nor than the most
  assert.equal(fitGrid(3, 4000, 200, { gap: 0 }).columns, 3);
  assert.equal(fitGrid(12, 8000, 300, { gap: 0, max: 4 }).columns, 4);
});

test("too many for the room keeps tiles at the least width, and the grid scrolls", () => {
  const f = fitGrid(20, 800, 300, { gap: 10, least: 180 });
  assert.equal(f.columns, 4);
  assert.equal(f.width, 180);
  // A phone: one column of the least width at most as wide as the room
  assert.deepEqual(fitGrid(6, 160, 300, { gap: 10, least: 180 }), { columns: 1, width: 160 });
  // An unknown room (not measured yet): the square count
  assert.deepEqual(fitGrid(5, 0, 0, { least: 180 }), { columns: 3, width: 180 });
});
