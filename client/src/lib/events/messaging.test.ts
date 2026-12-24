// Direct messages and posts as they arrive (events/messaging.ts): whose timer a row takes.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("../stores/node-stores.mjs");
const { userId, serverAddress, username } = await import("../stores/connection.ts");
const { activeDmUserId, activeDmUsername, channelMessages, dmConversations, dmKey, dmMessages } = await import("../stores/chat-state.ts");
const { messagingListeners } = await import("./messaging.ts");
const { setDmMessageTtl } = await import("../stores/channel-ui.ts");

const S = "h.example:9987";
const ME = 1;

beforeEach(() => {
  serverAddress.set(S);
  userId.of(S).set(ME);
  username.of(S).set("me#1");
  channelMessages.set(new Map());
  dmMessages.set(new Map());
  dmConversations.of(S).set([]);
});

const direct = (to: number, content: string) =>
  messagingListeners["direct-chat-message"](S, {
    from_user_id: ME,
    from_username: "me#1",
    to_user_id: to,
    content,
    timestamp: Date.now(),
    message_id: content,
  });

test("our own copy of a direct message takes the timer of who it went to, not of the one on screen (MISS-6)", () => {
  dmConversations.of(S).set([
    { user_id: 2, username: "ann#2" },
    { user_id: 3, username: "ben#3" },
  ] as never);
  setDmMessageTtl(S, "ben#3", 300);
  // Ben's conversation is open while a forward goes to Ann
  activeDmUserId.of(S).set(3);
  activeDmUsername.of(S).set("ben#3");
  direct(2, "forwarded");
  const row = get(dmMessages).get(dmKey(S, "ann#2"))?.[0];
  assert.equal(row?.content, "forwarded");
  assert.equal(row?.expires_at, undefined, "Ann has no timer");
  direct(3, "to ben");
  assert.ok(get(dmMessages).get(dmKey(S, "ben#3"))?.[0].expires_at, "Ben has one");
});
