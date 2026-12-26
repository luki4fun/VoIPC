// The call view's stores (stores/call-view.ts, stores/call-focus.ts): a tile per share and per
// person in the call; a click puts one big and the same again gives the grid back; a share we
// start to watch is big and stopping gives the grid back; our own share big is the stream view's
// preview and shows the preview; a focus lapses when its tile leaves, waits while another server
// is on screen, and starts over when our seat changes; Back over a watched share gives the grid
// back first, and only then stops it.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./node-stores.mjs");
const { serverAddress, userId } = await import("./connection.ts");
const { voice, currentChannelId } = await import("./channels.ts");
const { users } = await import("./users.ts");
const { callFocus, toggleFocus, unfocus } = await import("./call-focus.ts");
const { backFromWatch, callArrangement, callTiles, callViewOnScreen, callViewShown } = await import("./call-view.ts");
const s = await import("./screenshare.ts");
const { tileKey } = await import("../call-view-rules.ts");
const { get } = await import("svelte/store");

const SERVER = "relay.example:9987";
const person = (user_id: number) =>
  ({ user_id, username: `p${user_id}`, channel_id: 5, is_muted: false, is_deafened: false }) as never;

beforeEach(() => {
  s.watchingUserId.set(null);
  s.isSharingScreen.set(false);
  serverAddress.set(SERVER);
  userId.of(SERVER).set(4);
  currentChannelId.of(SERVER).set(5);
  voice.set({ server: SERVER, channelId: 5 });
  users.of(SERVER).set([person(4), person(7), person(9)]);
  unfocus();
});

const big = () => {
  const f = get(callArrangement).focused;
  return f && tileKey(f);
};

test("a tile per person in the call; a click puts one big, the same again gives the grid back", () => {
  assert.deepEqual(get(callTiles).map(tileKey), ["person:4", "person:7", "person:9"]);
  toggleFocus("person:7");
  assert.equal(big(), "person:7");
  assert.deepEqual(get(callArrangement).others.map(tileKey), ["person:4", "person:9"]);
  toggleFocus("person:7");
  assert.equal(big(), null);
});

test("the big tile's person leaving gives the grid back, and their return does not make it big again", () => {
  toggleFocus("person:9");
  users.of(SERVER).set([person(4), person(7)]);
  assert.equal(get(callFocus), null);
  users.of(SERVER).set([person(4), person(7), person(9)]);
  assert.equal(big(), null);
});

test("another server on screen keeps the focus for the call's return", () => {
  toggleFocus("person:4");
  serverAddress.set("other.example:9987");
  assert.deepEqual(get(callTiles), []);
  serverAddress.set(SERVER);
  assert.equal(big(), "person:4");
});

test("another seat starts with the grid", () => {
  toggleFocus("person:4");
  voice.set({ server: SERVER, channelId: 6 });
  assert.equal(get(callFocus), null);
});

test("a share we start to watch is big at once, and stopping gives the grid back", () => {
  users.of(SERVER).set([person(4), { ...person(7), is_screen_sharing: true }, person(9)]);
  assert.deepEqual(get(callTiles).map(tileKey), ["share:7", "person:4", "person:7", "person:9"]);
  s.watchingUserId.set(7);
  assert.equal(big(), "share:7");
  assert.equal(get(s.streamStage), "watch");
  // Show everyone: still watched, in the grid
  toggleFocus("share:7");
  assert.equal(big(), null);
  assert.equal(get(s.streamStage), "watch");
  toggleFocus("share:7");
  s.watchingUserId.set(null);
  assert.equal(get(callFocus), null);
  // A person big stays big when a watch ends
  s.watchingUserId.set(7);
  toggleFocus("person:9");
  s.watchingUserId.set(null);
  assert.equal(big(), "person:9");
});

test("Back over a share that started big gives the grid back, and only the next one stops it", async () => {
  users.of(SERVER).set([person(4), { ...person(7), is_screen_sharing: true }]);
  s.watchingUserId.set(7);
  const before = invoked().length;
  backFromWatch();
  assert.equal(big(), null);
  assert.equal(get(s.watchingUserId), 7);
  assert.equal(invoked().length, before, "still watched");
  backFromWatch();
  await new Promise((done) => setTimeout(done));
  assert.deepEqual(invoked().slice(before).map(([command]) => command), ["stop_watching_screen_share"]);
  assert.equal(get(s.watchingUserId), null);
});

test("our own share big is the stream view's preview, and shows the preview", () => {
  s.isSharingScreen.set(true);
  s.setOwnPreview(false);
  assert.equal(get(s.previewShown), false);
  s.showOwnShareBig();
  assert.equal(big(), "share:4");
  assert.equal(get(s.streamStage), "preview");
  assert.equal(get(s.previewShown), true);
  // The preview off takes it out of big
  s.setOwnPreview(false);
  assert.equal(big(), null);
  assert.equal(get(s.streamStage), null);
  // Our share ending lets its focus go
  s.showOwnShareBig();
  s.isSharingScreen.set(false);
  assert.equal(get(callFocus), null);
});

test("whether a call view is on screen, counted by the views that are", () => {
  assert.equal(get(callViewShown), false);
  const a = callViewOnScreen();
  const b = callViewOnScreen();
  a();
  a();
  assert.equal(get(callViewShown), true);
  b();
  assert.equal(get(callViewShown), false);
});
