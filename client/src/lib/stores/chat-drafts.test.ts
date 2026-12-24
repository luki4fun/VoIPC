// Drafts (stores/chat-drafts.ts): each box gets back its own text and nobody else's.

import { test } from "node:test";
import assert from "node:assert/strict";

await import("./node-stores.mjs");
const { draftKey, draftOf, dropAllDrafts, dropDrafts, giveBackDraft, givenBack, keepDraft, moveDrafts, threadKey } = await import("./chat-drafts.ts");
const { get } = await import("svelte/store");
const { dropKept, dropServer, dropShortKept } = await import("./scoped.ts");

const S = "h.example:9987";
const O = "o.example:9987";

test("a draft is offered to its own conversation only", () => {
  keepDraft(S, draftKey("channel", "ann#2"), "for the channel");
  assert.equal(draftOf(S, draftKey("dm", "ann#2")), "", "a person called as a channel is");
  assert.equal(draftOf(O, draftKey("channel", "ann#2")), "", "another server's channel of that name");
  assert.equal(draftOf(S, draftKey("channel", "ann#2", "m1")), "", "a thread in it");
  // Names are cut nowhere else than at their ends
  keepDraft(S, draftKey("channel", 'a","m1'), "odd name");
  assert.equal(draftOf(S, draftKey("channel", "a", "m1")), "");
  assert.equal(threadKey(draftKey("dm", "ben#3"), "m1"), draftKey("dm", "ben#3", "m1"));
  assert.equal(draftOf(S, draftKey("channel", "ann#2")), "for the channel");
});

test("a draft outlives the connection and goes with the server, a send, or the chat", () => {
  const [room, thread, dm] = [draftKey("channel", "general"), draftKey("channel", "general", "m1"), draftKey("dm", "general")];
  for (const key of [room, thread, dm]) keepDraft(S, key, "half a thought");
  dropServer(S);
  assert.equal(draftOf(S, room), "half a thought", "a connection drop keeps it");
  dropShortKept(S);
  assert.equal(draftOf(S, room), "half a thought", "and so does one of an hour");
  keepDraft(S, room, "");
  assert.equal(draftOf(S, room), "", "sent");
  keepDraft(S, room, "again");
  dropDrafts(S, "channel", "general");
  assert.deepEqual([room, thread, dm].map((k) => draftOf(S, k)), ["", "", "half a thought"], "the channel's chat was deleted");
  dropKept(S);
  assert.equal(draftOf(S, dm), "", "the server was closed");
  keepDraft(S, dm, "x");
  dropAllDrafts();
  assert.equal(draftOf(S, dm), "");
});

test("a renamed channel's drafts go with it", () => {
  keepDraft(S, draftKey("channel", "old"), "one");
  keepDraft(S, draftKey("channel", "old", "m1"), "two");
  moveDrafts(S, "old", "new");
  assert.equal(draftOf(S, draftKey("channel", "new")), "one");
  assert.equal(draftOf(S, draftKey("channel", "new", "m1")), "two");
  assert.equal(draftOf(S, draftKey("channel", "old")), "");
});

test("words that did not go come back to their own box, and never over new ones", () => {
  const [room, dm] = [draftKey("channel", "general"), draftKey("dm", "ben#3")];
  dropKept(S);
  assert.equal(giveBackDraft(S, room, "the caption"), true);
  assert.equal(draftOf(S, room), "the caption");
  assert.deepEqual(get(givenBack), { server: S, key: room }, "the box on screen hears whose they are");
  keepDraft(S, dm, "something new");
  assert.equal(giveBackDraft(S, dm, "old words"), false);
  assert.equal(draftOf(S, dm), "something new");
  assert.equal(giveBackDraft(S, room, ""), false, "a file without a caption");
});
