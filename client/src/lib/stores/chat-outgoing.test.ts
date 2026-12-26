// What we wrote just before a connection drops (stores/chat-outgoing.ts, K2): marked in its chat
// unless a later answer over the link showed that it left, and sent again under its own id.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

const { invoked } = await import("./node-stores.mjs");
const { userId, serverAddress } = await import("./connection.ts");
const { channels } = await import("./channels.ts");
const { channelMessages, chatKey, dmKey, dmMessages, dmConversations } = await import("./chat-state.ts");
const { addChannelMessage, addDmMessage, fileStoredChannelMessage } = await import("./chat.ts");
const { channelReleased, connectionDropped, linkAnswered, noteOutgoing, postGivenUp } = await import("./chat-outgoing.ts");
const { sendAgain } = await import("./chat-send.ts");
const { MAY_NOT_HAVE_ARRIVED } = await import("../chat-rules.ts");
const { dropServer } = await import("./scoped.ts");

const S = "h.example:9987";
const ME = 1;
const ROOM = { channel: "general" };
const T = 1_700_000_000_000;

const write = (id: string, at: number, waits = false) => {
  addChannelMessage(S, "general", { user_id: ME, username: "me", content: id, timestamp: at, id });
  noteOutgoing(S, ROOM, id, waits, at);
};
const rows = () => get(channelMessages).get(chatKey(S, "general")) ?? [];
const marked = () => rows().filter((m) => m.not_sent).map((m) => m.id);

beforeEach(() => {
  dropServer(S);
  serverAddress.set(S);
  userId.of(S).set(ME);
  channels.of(S).set([{ channel_id: 5, name: "general", text: true }] as never);
  channelMessages.set(new Map());
  dmMessages.set(new Map());
});

test("a post written into a dead link is marked; one an answered ping came after is not", () => {
  write("early", T);
  linkAnswered(S, 40, T + 1_900);
  linkAnswered(S, 40, T + 2_100);
  write("late", T + 3_000);
  // A ping sent before it was written says nothing of it, however late its answer
  linkAnswered(S, 4_000, T + 6_900);
  connectionDropped(S);
  assert.deepEqual(marked(), ["late"]);
  assert.equal(rows().at(-1)?.not_sent, MAY_NOT_HAVE_ARRIVED);
  connectionDropped(S);
  assert.equal(rows().length, 2, "said once");
});

test("a post that waits for the channel's keys is not proved by a ping until it went", () => {
  write("held", T, true);
  linkAnswered(S, 40, T + 10_000);
  channelReleased(S, "other", T + 20_000);
  channelReleased(S, "general", T + 20_000);
  linkAnswered(S, 40, T + 21_000);
  connectionDropped(S);
  assert.deepEqual(marked(), ["held"], "it went a second before the drop");
  write("held long", T, true);
  channelReleased(S, "general", T + 20_000);
  linkAnswered(S, 40, T + 23_000);
  connectionDropped(S);
  assert.deepEqual(marked(), ["held"], "and this one well before it");
});

test("a post given up names its own row, once", () => {
  write("a", T, true);
  write("b", T, true);
  postGivenUp(S, "general", "a", "the channel's keys were late.");
  assert.deepEqual(rows().map((m) => m.not_sent), ["the channel's keys were late.", undefined]);
  connectionDropped(S);
  assert.deepEqual(rows().map((m) => m.not_sent), ["the channel's keys were late.", MAY_NOT_HAVE_ARRIVED]);
});

test("a direct message is marked too, and changed messages are told in one line a chat", () => {
  dmConversations.of(S).set([{ user_id: 2, username: "ann#2", unread: 0 }]);
  addDmMessage(S, ME, ME, "me", 2, { user_id: ME, username: "me", content: "hi", timestamp: T, id: "d1" });
  noteOutgoing(S, { dm: "ann#2", peer: 2 }, "d1", false, T);
  noteOutgoing(S, { dm: "ann#2", peer: 2 }, undefined, false, T);
  noteOutgoing(S, ROOM, undefined, false, T);
  noteOutgoing(S, ROOM, undefined, false, T);
  connectionDropped(S);
  const dm = get(dmMessages).get(dmKey(S, "ann#2")) ?? [];
  assert.equal(dm[0].not_sent, MAY_NOT_HAVE_ARRIVED);
  assert.deepEqual(dm.slice(1).map((m) => m.kind), ["notice"]);
  assert.deepEqual(rows().map((m) => m.kind), ["notice"], "one line for both");
});

test("sent again it goes under its own id, and its new row takes the marked one's place", async () => {
  write("again", T);
  addChannelMessage(S, "general", { user_id: 7, username: "ann", content: "x", timestamp: T + 1, id: "x" });
  connectionDropped(S);
  const [m] = rows();
  // Refused at once: the row stands as it did
  (globalThis as { __answer?: unknown }).__answer = () => Promise.reject(new Error("no"));
  assert.equal(await sendAgain({ server: S, channelId: 5 }, m, null), false);
  assert.deepEqual(marked(), ["again"]);
  (globalThis as { __answer?: unknown }).__answer = undefined;
  assert.equal(await sendAgain({ server: S, channelId: 5 }, m, null), true);
  const [command, args] = invoked().at(-1)! as [string, { messageId?: string; content: string }];
  assert.deepEqual([command, args.messageId, args.content], ["send_channel_message", "again", "again"]);
  // The backend shows it as any post of ours
  addChannelMessage(S, "general", { user_id: ME, username: "me", content: "again", timestamp: T + 9, id: "again" });
  assert.deepEqual(rows().map((r) => [r.id, r.not_sent]), [["x", undefined], ["again", undefined]]);
  // Nobody else's post takes a marked row of ours away
  postGivenUp(S, "general", "again", "why");
  addChannelMessage(S, "general", { user_id: 7, username: "ann", content: "mine now", timestamp: T + 10, id: "again" });
  assert.deepEqual(marked(), ["again"]);
});

test("sent again it lives no longer than it had left", async () => {
  const at = Date.now();
  const row = { user_id: ME, username: "me", content: "short", timestamp: at, id: "short" };
  // The channel has no timer (any more); the message has a minute left
  assert.equal(await sendAgain({ server: S, channelId: 5 }, { ...row, expires_at: at + 60_500 }, null), true);
  assert.equal((invoked().at(-1)![1] as { ttlSecs: number | null }).ttlSecs, 60);
  const before = invoked().length;
  assert.equal(await sendAgain({ server: S, channelId: 5 }, { ...row, expires_at: at - 1 }, null), false);
  assert.equal(invoked().length, before, "run out: it does not go");
});

test("a guest's message sent again is shown once", () => {
  const from = (username: string, more = {}) => ({ user_id: 7, username, content: "see you at 8", timestamp: T, id: "g", ...more });
  assert.equal(addChannelMessage(S, "general", from("ben#0001")), true);
  assert.equal(addChannelMessage(S, "general", from("ben#0001", { user_id: 9, timestamp: T + 40_000 })), false, "under a new slot, after a reconnect");
  assert.equal(addChannelMessage(S, "general", from("eve#0002")), true, "another person's under that id is no repeat");
  assert.equal(rows().length, 2);
});

test("what a member handed over in a guest's name does not hold up the guest's own", () => {
  const row = { user_id: 0, username: "ben#0001", content: "changed", timestamp: T, id: "h" };
  addChannelMessage(S, "general", { ...row, kind: "shared" });
  assert.equal(addChannelMessage(S, "general", { ...row, user_id: 7, content: "as written" }), true);
});

test("the server's own copy of a marked message takes the mark off", () => {
  addChannelMessage(S, "general", { user_id: ME, username: "me", content: "kept", timestamp: T, id: "k", account: "aa".repeat(16) });
  noteOutgoing(S, ROOM, "k", false, T);
  connectionDropped(S);
  assert.deepEqual(marked(), ["k"]);
  const copy = { user_id: 9, username: "me", content: "kept", timestamp: T, id: "k", account: "aa".repeat(16), relay_at: T + 5 };
  fileStoredChannelMessage(S, "general", copy);
  assert.deepEqual(marked(), []);
  assert.equal(rows().length, 1);
});
