// A drop on top of a reconnect, and what a drop leaves on screen: a second cut before the first
// reconnect had put everything back forgot the call, a relay's goodbye and the socket's end were
// told as two losses, and an open direct conversation was closed for good.

import { mock, test } from "node:test";
import assert from "node:assert/strict";

(globalThis as any).document = { visibilityState: "visible", hidden: false, hasFocus: () => true, addEventListener() {}, removeEventListener() {} };
const { invoked } = await import("./stores/node-stores.mjs");
const { connectTo, disconnectServer, noteRelayRun } = await import("./connect.ts");
const { connectionListeners } = await import("./events/connection.ts");
const { rosterListeners } = await import("./events/roster.ts");
const { connectionState, userId } = await import("./stores/connection.ts");
const { voice } = await import("./stores/channels.ts");
const { activeDmUserId, activeDmUsername, activeTextChannelId, dmConversations, joinedTextChannelIds } = await import("./stores/chat-state.ts");
const { addDmMessage, openDm, openTextChannel } = await import("./stores/chat.ts");
const { notifications, removeNotification } = await import("./stores/notifications.ts");
const { get } = await import("svelte/store");

const RUN = "0a".repeat(16);
const room = (over: Record<string, unknown>) => ({
  channel_id: 0, name: "General", description: "", max_users: 0, user_count: 0, has_password: false,
  created_by: null, proximity: "off", hidden: false, anonymous: false, screen_share: true, hide_members: false,
  routed: false, text: false, ...over,
}) as any;
const LIST = [room({}), room({ channel_id: 7, name: "Lounge" }), room({ channel_id: 9, name: "news", text: true })];
const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r));
};
const joins = () => invoked().filter(([c]: [string]) => c === "join_channel").map(([, a]: [string, any]) => a.channelId);
const list = (server: string) => (rosterListeners as any)["channel-list"](server, LIST);
const lost = (server: string, reason = "lost") => connectionListeners["connection-lost"](server, { reason });

/** In the call on `host`, with a text channel joined by hand. */
async function inCall(host: string): Promise<string> {
  (globalThis as any).__answer = (command: string, args: any) => {
    if (command !== "connect") return undefined;
    noteRelayRun(args.address, RUN);
    return 5;
  };
  const opened = await connectTo({ host, port: 9987, username: "ann#0001", acceptSelfSigned: false });
  assert.ok(opened.ok, JSON.stringify(opened));
  const server = (opened as any).server as string;
  list(server);
  voice.set({ server, channelId: 7 } as any);
  joinedTextChannelIds.of(server).set(new Set([9]));
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.now() });
  mock.method(Math, "random", () => 0.5);
  invoked().length = 0;
  return server;
}
async function until(server: string, ms = 20_000) {
  for (let t = 0; t < ms && get(connectionState.peek(server)) !== "connected"; t += 500) {
    mock.timers.tick(500);
    await settle();
  }
  assert.equal(get(connectionState.peek(server)), "connected");
}
async function pass(ms: number) {
  for (let t = 0; t < ms; t += 5_000) {
    mock.timers.tick(5_000);
    await settle();
  }
}
async function done(server: string) {
  mock.timers.reset();
  mock.restoreAll();
  voice.set(null);
  await disconnectServer(server);
  for (const n of get(notifications)) removeNotification(n.id);
}

test("cut again before the relay answered the joins, it still goes back into the call", async () => {
  const server = await inCall("again.example");
  try {
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), [7, 9]);
    // That link is dead: no answer to either join, and the news of it comes half a minute later
    await pass(30_000);
    invoked().length = 0;
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), [7, 9]);
  } finally {
    await done(server);
  }
});

test("cut again before the list came, it asks for each once", async () => {
  const server = await inCall("listless.example");
  try {
    lost(server);
    await until(server);
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), [7, 9]);
  } finally {
    await done(server);
  }
});

test("a call that was back, and left by hand, is not gone back into", async () => {
  const server = await inCall("leaves.example");
  try {
    lost(server);
    await until(server);
    list(server);
    await settle();
    voice.set({ server, channelId: 7 } as any);
    voice.set(null);
    invoked().length = 0;
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), [9]);
  } finally {
    await done(server);
  }
});

test("a link that lasted has answered the joins, whatever became of them", async () => {
  const server = await inCall("lasted.example");
  try {
    lost(server);
    await until(server);
    list(server);
    await settle();
    for (let i = 0; i < 4; i++) {
      await pass(10_000);
      connectionListeners["latency-update"](server, { ms: 20 });
    }
    invoked().length = 0;
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), []);
  } finally {
    await done(server);
  }
});

test("the five minutes count from the first cut", async () => {
  const server = await inCall("first.example");
  try {
    const works = (globalThis as any).__answer;
    (globalThis as any).__answer = (c: string) => {
      if (c === "connect") throw "Timed out connecting to first.example:9987";
    };
    lost(server);
    await pass(4 * 60_000);
    (globalThis as any).__answer = works;
    await until(server);
    // Dead at once, and only noticed once the five minutes are over
    await pass(90_000);
    invoked().length = 0;
    lost(server);
    await until(server);
    list(server);
    await settle();
    assert.deepEqual(joins(), [9], "no microphone opens that late");
  } finally {
    await done(server);
  }
});

test("the relay's goodbye and the end of its socket are one loss, gone at the reconnect", async () => {
  const server = await inCall("goodbye.example");
  try {
    lost(server, "Server shutdown: server shutting down");
    lost(server, "Connection lost (code 1006)");
    const line = () => get(notifications).filter((n: any) => n.message.includes("Connection lost"));
    assert.equal(line().length, 1);
    assert.match(line()[0].message, /stopped or is restarting/, "the one that says why");
    await until(server);
    assert.equal(line().length, 0);
    list(server);
    lost(server);
    assert.equal(line().length, 1, "and the next loss is told again");
  } finally {
    await done(server);
  }
});

test("a server that sends no channels says that the call did not come back", async () => {
  const server = await inCall("mute.example");
  try {
    lost(server);
    await until(server);
    await pass(20_000);
    assert.deepEqual(joins(), []);
    const [line] = get(notifications).filter((n: any) => n.message.includes("You are not back in Lounge"));
    assert.equal(line?.sticky, true);
  } finally {
    await done(server);
  }
});

test("the direct conversation on screen is back on screen", async () => {
  const server = await inCall("dm.example");
  try {
    const message = { user_id: 3, username: "ben#0002", content: "hi", timestamp: Date.now(), message_id: "m1" } as any;
    addDmMessage(server, get(userId.peek(server)), 3, "ben#0002", 5, message);
    openDm(server, 3, "ben#0002");
    lost(server);
    assert.equal(get(activeDmUserId.peek(server)), null);
    await until(server);
    assert.equal(get(activeDmUsername.peek(server)), "ben#0002");
    const row = get(dmConversations.peek(server)).find((c: any) => c.username === "ben#0002");
    assert.equal(get(activeDmUserId.peek(server)), row!.user_id, "under the id its row has now");

    // Something else opened meanwhile stays
    lost(server);
    openTextChannel(server, 9);
    await until(server);
    assert.equal(get(activeDmUserId.peek(server)), null);
    assert.equal(get(activeTextChannelId.peek(server)), 9);
  } finally {
    await done(server);
  }
});
