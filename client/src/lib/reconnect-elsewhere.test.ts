// One account on two devices: the one in use wins (1.18.0-rc.8). A computer that got its network
// back signed in again by itself, nobody in front of it, and the relay ended the call on the phone.
// Now the loop's own sign-in says that nobody asked for it (`auto`), and the relay refuses only that
// one while another device is live. A relay before this never refuses: the device that was shown out
// has a button for that.

import { mock, test } from "node:test";
import assert from "node:assert/strict";

(globalThis as any).document = { visibilityState: "visible", hidden: false, hasFocus: () => true, addEventListener() {}, removeEventListener() {} };
const { invoked, notified } = await import("./stores/node-stores.mjs");
const { channelListArrived, connectTo, noteRelayRun, reconnectAll, reconnectInfo, tryNow } = await import("./connect.ts");
const { connectionListeners } = await import("./events/connection.ts");
const { rosterListeners } = await import("./events/roster.ts");
const { connectionState } = await import("./stores/connection.ts");
const { openServers } = await import("./stores/servers.ts");
const { voice } = await import("./stores/channels.ts");
const { notifications, removeNotification } = await import("./stores/notifications.ts");
const { setWindowFocused } = await import("./stores/page-shown.ts");
const { draftKey, draftOf, keepDraft } = await import("./stores/chat-drafts.ts");
const { get } = await import("svelte/store");

// A cue plays once a second at most, by the page's own clock
let clock = 1_000_000;
performance.now = () => (clock += 10_000);
const RUN = "0a".repeat(16);
const MIN = 60_000;
/** What the relay answers a marked sign-in while another device is live (accounts/sign_in.rs). */
const REFUSED = "You are signed in on another device.";
const room = {
  channel_id: 7, name: "Lounge", description: "", max_users: 0, user_count: 0, has_password: false, created_by: null,
  proximity: "off", hidden: false, anonymous: false, screen_share: true, hide_members: false, routed: false, text: false,
} as any;

const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r));
};
const calls = (command: string) => invoked().filter(([c]: [string]) => c === command).map(([, args]: [string, any]) => args);
const said = (words: string) => get(notifications).filter((n: any) => n.message.includes(words));
async function pass(ms: number, step = 5_000) {
  for (let t = 0; t < ms; t += step) {
    mock.timers.tick(step);
    await settle();
  }
}

/** Signed in on `host` and in the room there; `answer` is what each later connect gets. */
async function inCall(host: string, answer: { now: () => unknown }): Promise<string> {
  let first = true;
  (globalThis as any).__answer = (command: string, args: any) => {
    if (command !== "connect") return undefined;
    noteRelayRun(args.address, RUN);
    if (!first) return answer.now();
    first = false;
    return 7;
  };
  const opened = await connectTo({ host, port: 9987, username: "ann", acceptSelfSigned: false, account: { mode: "login", password: "x" } });
  assert.ok(opened.ok, JSON.stringify(opened));
  const server = (opened as any).server as string;
  (rosterListeners as any)["channel-list"](server, [room]);
  voice.set({ server, channelId: 7 } as any);
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.now() });
  mock.method(Math, "random", () => 0.5);
  invoked().length = 0;
  return server;
}
function done() {
  mock.timers.reset();
  mock.restoreAll();
  voice.set(null);
  for (const n of get(notifications)) removeNotification(n.id);
}
const refuse = () => {
  throw REFUSED;
};
const DEVICE = { kind: "device" };
const AUTO = { kind: "device", auto: true };

test("the loop's sign-in says that nobody asked for it, and Try now does not", async () => {
  const answer = {
    now: () => {
      throw "Timed out connecting to mark.example:9987";
    },
  };
  const server = await inCall("mark.example", answer);
  try {
    connectionListeners["connection-lost"](server, { reason: "lost" });
    await pass(2_000, 500);
    assert.deepEqual(calls("connect").map((a: any) => a.account), [AUTO]);
    invoked().length = 0;
    tryNow(server);
    await pass(1_000, 500);
    assert.deepEqual(calls("connect").map((a: any) => a.account), [DEVICE], "a person asked");
    invoked().length = 0;
    await pass(30_000);
    assert.deepEqual([...new Set(calls("connect").map((a: any) => JSON.stringify(a.account)))], [JSON.stringify(AUTO)], "and the ones after it are the loop's again");
  } finally {
    done();
  }
});

test("the app's start takes the account over as it always did", async () => {
  (globalThis as any).__answer = (command: string) => (command === "connect" ? 7 : undefined);
  invoked().length = 0;
  reconnectAll([{ name: "s", host: "start.example", port: 9987, username: "ann", accept_self_signed: false, account: true }]);
  await settle();
  assert.deepEqual(calls("connect").map((a: any) => a.account.auto), [undefined]);
});

test("refused, it waits at one try a minute with its own words, and never says there is no connection", async () => {
  const server = await inCall("waits.example", { now: refuse });
  try {
    connectionListeners["connection-lost"](server, { reason: "lost" });
    await pass(2_000, 500);
    assert.equal(calls("connect").length, 1);
    assert.equal(get(reconnectInfo.peek(server)).elsewhere, true);
    assert.equal(get(reconnectInfo.peek(server)).late, true, "and the phone's call service need not wait for the call");
    assert.equal(said("Connection lost").length, 0, "the line about the drop gives way");
    const [line] = said("another device");
    assert.equal(line.sticky, true);
    assert.equal(line.action?.label, "Come back here");
    await pass(10 * MIN);
    const tries = calls("connect");
    assert.ok(tries.length >= 9 && tries.length <= 12, `about one a minute: ${tries.length} in ten`);
    assert.ok(tries.every((a: any) => a.account.auto === true));
    assert.ok(get(openServers).includes(server), "it stays in the list");
    assert.equal(said("No connection").length, 0);
    assert.equal(said("another device").length, 1, "said once");
  } finally {
    done();
  }
});

test("one failed try between two refusals changes nothing it says, and a server that stays away is said", async () => {
  const answer = { now: refuse as () => unknown };
  const server = await inCall("blip.example", answer);
  const timeout = () => {
    throw "Timed out connecting to blip.example:9987";
  };
  (globalThis as any).__mayNotify = true;
  setWindowFocused(false);
  notified().length = 0;
  const shown = () => notified().filter((n: any) => n[0] === "show").length;
  try {
    connectionListeners["connection-lost"](server, { reason: "lost" });
    await pass(6 * MIN);
    const [line] = said("another device");
    const before = shown();
    answer.now = timeout;
    invoked().length = 0;
    await pass(90_000);
    assert.ok(calls("connect").length <= 2, "still about one a minute");
    assert.ok(calls("connect").length >= 1);
    answer.now = refuse;
    await pass(90_000);
    assert.equal(said("No connection").length, 0, "it answered a minute ago");
    assert.deepEqual(said("another device").map((n: any) => n.id), [line.id], "the same line with its button");
    assert.equal(shown(), before, "nothing new on the screen");

    answer.now = timeout;
    await pass(8 * MIN);
    assert.equal(said("No connection").length, 1);
    assert.equal(said("another device").length, 0);
    answer.now = refuse;
    await pass(90_000);
    assert.equal(said("another device").length, 1, "back with its button");
    assert.equal(said("No connection").length, 0);
  } finally {
    setWindowFocused(true);
    (globalThis as any).__mayNotify = false;
    done();
  }
});

test("let in once the other device has left, it opens no microphone by itself", async () => {
  const answer = { now: refuse as () => unknown };
  const server = await inCall("left.example", answer);
  try {
    connectionListeners["connection-lost"](server, { reason: "lost" });
    await pass(2_000, 500);
    answer.now = () => 8;
    await pass(90_000);
    assert.equal(get(connectionState.peek(server)), "connected");
    channelListArrived(server, [room]);
    await settle();
    assert.deepEqual(calls("join_channel"), [], "the call went on elsewhere, and so did its person");
    assert.equal(said("another device").length, 0, "its line goes");
    assert.equal(said("You were in Lounge").length, 1);
  } finally {
    done();
  }
});

test("Come back here signs in by hand and goes back into the call", async () => {
  const answer = { now: refuse as () => unknown };
  const server = await inCall("back.example", answer);
  try {
    connectionListeners["connection-lost"](server, { reason: "lost" });
    await pass(2_000, 500);
    answer.now = () => 8;
    invoked().length = 0;
    said("another device")[0].action!.run();
    await pass(1_000, 500);
    assert.deepEqual(calls("connect").map((a: any) => a.account), [DEVICE]);
    channelListArrived(server, [room]);
    await settle();
    assert.equal(calls("join_channel").length, 1);
  } finally {
    done();
  }
});

test("shown out by another device, a press comes back into the room it was in", async () => {
  const server = await inCall("out.example", { now: () => 8 });
  (globalThis as any).__mayNotify = true;
  setWindowFocused(false);
  notified().length = 0;
  const box = draftKey("channel", "general");
  keepDraft(server, box, "half a sentence");
  try {
    connectionListeners["server-disconnected"](server, { reason: "signed in on another device" });
    await settle();
    assert.equal(draftOf(server, box), "", "gone with the server");
    assert.ok(!get(openServers).includes(server), "it does not take the account back by itself");
    assert.equal(calls("play_notification_sound").length, 1, "heard in a game or a pocket");
    assert.match(notified().find((n: any) => n[0] === "show")?.[1].body ?? "", /somewhere else/);
    await pass(3 * MIN);
    assert.equal(calls("connect").length, 0);

    const [line] = said("another browser tab");
    assert.equal(line.action?.label, "Come back here");
    line.action!.run();
    assert.equal(draftOf(server, box), "half a sentence");
    await pass(1_000, 500);
    assert.deepEqual(calls("connect").map((a: any) => a.account), [DEVICE]);
    assert.equal(get(connectionState.peek(server)), "connected");
    channelListArrived(server, [room]);
    await settle();
    assert.equal(calls("join_channel").length, 1);
  } finally {
    setWindowFocused(true);
    (globalThis as any).__mayNotify = false;
    done();
  }
});

test("pressed an hour later it opens no microphone", async () => {
  const server = await inCall("hour.example", { now: () => 8 });
  try {
    connectionListeners["server-disconnected"](server, { reason: "signed in on another device" });
    await settle();
    const [line] = said("another browser tab");
    await pass(60 * MIN, MIN);
    line.action!.run();
    await pass(1_000, 500);
    channelListArrived(server, [room]);
    await settle();
    assert.equal(get(connectionState.peek(server)), "connected");
    assert.deepEqual(calls("join_channel"), []);
    assert.equal(said("You were in Lounge").length, 1);
  } finally {
    done();
  }
});

test("kicked or banned, there is no way back to offer, but it is heard and seen", async () => {
  const server = await inCall("kick.example", { now: () => 8 });
  (globalThis as any).__mayNotify = true;
  setWindowFocused(false);
  notified().length = 0;
  try {
    connectionListeners["server-disconnected"](server, { reason: "You are banned from this server: spam" });
    await settle();
    const [line] = said("banned from this server");
    assert.equal(line.action, undefined);
    assert.equal(line.report, false, "nothing the developer can do about it");
    assert.equal(calls("play_notification_sound").length, 1);
    assert.equal(notified().filter((n: any) => n[0] === "show").length, 1);
  } finally {
    setWindowFocused(true);
    (globalThis as any).__mayNotify = false;
    done();
  }
});
