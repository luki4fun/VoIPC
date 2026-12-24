// Whether a post arrives in front of its reader (stores/chat-arrival.ts viewingChannel): only in the
// open conversation of the server on screen, and only while the shell shows the chat at all.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";

await import("./node-stores.mjs");
const { serverAddress } = await import("./connection.ts");
const { currentChannelId, previewChannelId } = await import("./channels.ts");
const { activeDmUserId, activeTextChannelId } = await import("./chat-state.ts");
const { chatOnScreen } = await import("./platform.ts");
const { setWindowFocused } = await import("./page-shown.ts");
const { viewingChannel } = await import("./chat-arrival.ts");

const S = "h.example:9987";
const ROOM = 5;
const TEXT = 8;

beforeEach(() => {
  serverAddress.set(S);
  currentChannelId.of(S).set(ROOM);
  activeTextChannelId.of(S).set(null);
  activeDmUserId.of(S).set(null);
  previewChannelId.of(S).set(null);
  chatOnScreen.set(true);
  setWindowFocused(true);
});

test("nothing is being read while another window is in front (CHAT-1)", () => {
  assert.equal(viewingChannel(S, ROOM), true);
  setWindowFocused(false);
  assert.equal(viewingChannel(S, ROOM), false, "it counts and sounds as any other channel's");
  setWindowFocused(true);
  assert.equal(viewingChannel(S, ROOM), true);
});

test("the open conversation is the one being read", () => {
  assert.equal(viewingChannel(S, ROOM), true);
  assert.equal(viewingChannel(S, TEXT), false);
  activeTextChannelId.of(S).set(TEXT);
  assert.equal(viewingChannel(S, TEXT), true);
  assert.equal(viewingChannel(S, ROOM), false);
  activeDmUserId.of(S).set(3);
  assert.equal(viewingChannel(S, TEXT), false, "a direct conversation is over it");
  activeDmUserId.of(S).set(null);
  serverAddress.set("o.example:9987");
  assert.equal(viewingChannel(S, TEXT), false, "another server is on screen");
});

test("a channel looked at in the pane is the one being read, not ours behind it", () => {
  previewChannelId.of(S).set(TEXT);
  assert.equal(viewingChannel(S, ROOM), false);
  assert.equal(viewingChannel(S, TEXT), true);
});

test("nothing is being read while the call, the mixer or a shut drawer hides the chat", () => {
  chatOnScreen.set(false);
  assert.equal(viewingChannel(S, ROOM), false);
  chatOnScreen.set(true);
  assert.equal(viewingChannel(S, ROOM), true);
});
