// The chat docked to a share on a phone turned on its side (stores/ui-prefs.ts): it starts shut
// there, opens when asked, starts shut again at the next turn, and what it is upright, which is
// what is saved, stays as it was.

import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

const asked: string[] = [];
let turned = () => {};
const onSide = { matches: false, addEventListener: (_: string, f: () => void) => (turned = f) };
Object.assign(globalThis, { matchMedia: (q: string) => (asked.push(q), onSide) });

await import("./node-stores.mjs");
const { activeStreamChat, uiPrefs, updateActiveStreamChat } = await import("./ui-prefs.ts");

const turn = (side: boolean) => {
  onSide.matches = side;
  turned();
};
const open = () => get(activeStreamChat).open;
const saved = () => get(uiPrefs).stream_chat.modern;

test("a phone on its side shows the share alone until its chat is asked for, and keeps none of it", () => {
  assert.ok(asked.every((q) => !/\((max|min)-height|orientation/.test(q)), "asked of the screen: a keyboard is no turn");
  updateActiveStreamChat((c) => (c.open = true));
  assert.equal(open(), true);
  turn(true);
  assert.deepEqual([open(), saved().open], [false, true], "turned: the picture has the room");
  updateActiveStreamChat((c) => (c.open = !c.open));
  assert.deepEqual([open(), saved().open], [true, true], "its button opens it");
  updateActiveStreamChat((c) => (c.height = 200));
  assert.deepEqual([open(), saved().height], [true, 200], "a size is kept as ever");
  updateActiveStreamChat((c) => (c.open = false));
  turn(false);
  assert.deepEqual([open(), saved().open], [true, true], "upright it is as it was left there");
  updateActiveStreamChat((c) => (c.open = false));
  turn(true);
  updateActiveStreamChat((c) => (c.open = true));
  turn(false);
  assert.equal(open(), false, "and what was opened on its side does not stay open upright");
});
