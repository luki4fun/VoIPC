// Direct messages and posts as they arrive (events/messaging.ts): whose timer a row takes.

import { test, beforeEach, mock } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("../stores/node-stores.mjs");
const { userId, serverAddress, username } = await import("../stores/connection.ts");
const { activeDmUserId, activeDmUsername, channelMessages, dmConversations, dmKey, dmMessages } = await import("../stores/chat-state.ts");
const { messagingListeners } = await import("./messaging.ts");
const { cycleChannelNotify, setDmMessageTtl } = await import("../stores/channel-ui.ts");
const { channels, previewChannelId } = await import("../stores/channels.ts");
const { spokenLines } = await import("../stores/spoken-lines.ts");
const { blocked } = await import("../stores/blocks.ts");
const { chatKey, unreadPerChannel, unseenChannels } = await import("../stores/chat-state.ts");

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

test("our own stored post from another device: what stands before it was read there (DEV-5)", () => {
  const channel = { channel_id: 4, name: "general", text: true, log: "c:1", user_count: 3 } as never;
  channels.of(S).set([channel]);
  const key = chatKey(S, "general");
  const post = (at: number, from_me = false) =>
    messagingListeners["stored-channel-message"](S, {
      conv: "c:1",
      sender_account: from_me ? "aa" : "b0",
      sender_name: from_me ? "me#1" : "ann#2",
      from_me,
      message_id: `m${at}`,
      content: "words",
      ttl_secs: null,
      timestamp: Date.now() - 100_000 + at,
    });
  for (const at of [1, 2, 3]) post(at);
  assert.equal(get(unreadPerChannel).get(key), 3, "the control");
  post(4, true);
  assert.equal(get(unreadPerChannel).get(key), undefined);
  post(5);
  assert.equal(get(unreadPerChannel).get(key), 1);

  // Mentions only: nothing is counted, and the mark on the row goes the same way
  channelMessages.set(new Map());
  unreadPerChannel.set(new Map());
  cycleChannelNotify(S, channel);
  post(6);
  assert.ok(get(unseenChannels).has(key), "the control");
  post(7, true);
  assert.ok(!get(unseenChannels).has(key));
});

test("a screen reader hears what others write here now, and nothing else (DAY-7)", (t) => {
  mock.timers.enable({ apis: ["setTimeout"] });
  t.after(() => mock.timers.reset());
  const heard = () => {
    const lines = get(spokenLines);
    mock.timers.tick(3000);
    return lines;
  };
  // A channel, on screen
  channels.of(S).set([{ channel_id: 4, name: "general", text: true, log: "c:1", user_count: 3 } as never]);
  activeDmUserId.of(S).set(null);
  previewChannelId.of(S).set(4);
  let n = 0;
  const post = (over: object = {}) =>
    messagingListeners["channel-chat-message"](S, {
      channel_id: 4,
      user_id: 2,
      username: "ann#0002",
      content: "hello",
      timestamp: Date.now(),
      message_id: `p${n++}`,
      ...over,
    });
  post();
  assert.deepEqual(heard(), ["ann: hello"]);
  post({ user_id: ME, username: "me#1" });
  assert.deepEqual(heard(), [], "our own");
  post({ content: "", event: { kind: "edit", target: "p0", text: "changed" } });
  assert.deepEqual(heard(), [], "an edit");
  blocked.of(S).set(new Map([["g:ann#0002", "ann#0002"]]));
  post();
  assert.deepEqual(heard(), [], "somebody blocked");
  blocked.of(S).set(new Map());
  messagingListeners["stored-channel-message"](S, {
    conv: "c:1", sender_account: "b0", sender_name: "ann#0002", from_me: false, message_id: "s1",
    content: "yesterday", ttl_secs: null, timestamp: Date.now() - 100_000,
  });
  assert.deepEqual(heard(), [], "history");

  // A direct conversation over it
  const from = (id: number, name: string) =>
    messagingListeners["direct-chat-message"](S, {
      from_user_id: id, from_username: name, to_user_id: ME, content: "psst", timestamp: Date.now(), message_id: `d${n++}`,
    });
  dmConversations.of(S).set([{ user_id: 3, username: "ben#0003" }] as never);
  activeDmUserId.of(S).set(3);
  activeDmUsername.of(S).set("ben#0003");
  from(2, "ann#0002");
  post();
  assert.deepEqual(heard(), [], "not the one on screen");
  from(3, "ben#0003");
  assert.deepEqual(heard(), ["ben: psst"]);
  direct(3, "mine");
  assert.deepEqual(heard(), [], "our own");
});
