// A server that stays away: the tries go on for as long as it takes (1.18). They ended for good
// after five minutes by the clock, so a laptop that slept through the wait gave up as it woke,
// without one try. What a long cut does change is held here too: no microphone opens by itself.

import { mock, test } from "node:test";
import assert from "node:assert/strict";

// A page somebody looks at
(globalThis as any).document = { visibilityState: "visible", hidden: false, hasFocus: () => true, addEventListener() {}, removeEventListener() {} };
const { invoked } = await import("./stores/node-stores.mjs");
const { askAgain, cancelReconnect, channelListArrived, connectTo, noteAnswer, noteRelayRun, reconnectInfo, resetServer, showConnectDialog, signInAgain, startReconnect, tryNow } =
  await import("./connect.ts");
const { connectionState } = await import("./stores/connection.ts");
const { openServers } = await import("./stores/servers.ts");
const { notifications } = await import("./stores/notifications.ts");
const { roomAtDrop } = await import("./rejoin-rules.ts");
const { get } = await import("svelte/store");

const RUN = "0a".repeat(16);
const MIN = 60_000;
const room = {
  channel_id: 7, name: "Lounge", description: "", max_users: 0, user_count: 0, has_password: false, created_by: null,
  proximity: "off", hidden: false, anonymous: false, screen_share: true, hide_members: false, routed: false, text: false,
} as any;

const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r));
};
const connects = (from: number) => invoked().slice(from).filter(([c]: [string]) => c === "connect");
const asked = (from: number, command: string) => invoked().slice(from).filter(([c]: [string]) => c === command);

/** A server open and then lost from a voice room; `answer` is what each later connect gets. */
async function lost(host: string, answer: { now: () => unknown }): Promise<{ server: string; from: number }> {
  let first = true;
  (globalThis as any).__answer = (command: string, args: any) => {
    if (command !== "connect") return undefined;
    noteRelayRun(args.address, RUN);
    if (first) {
      first = false;
      return 7;
    }
    return answer.now();
  };
  const opened = await connectTo({ host, port: 9987, username: "ann#0001", acceptSelfSigned: false });
  assert.ok(opened.ok, JSON.stringify(opened));
  const server = opened.ok ? opened.server : "";
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.now() });
  mock.method(Math, "random", () => 0.5);
  noteAnswer(server);
  const from = invoked().length;
  resetServer(server);
  void startReconnect(server, { voice: roomAtDrop(room, RUN), text: [] }, "lost");
  return { server, from };
}
const away = () => {
  throw "Timed out connecting to x:9987";
};
async function pass(ms: number, step = 5_000) {
  for (let t = 0; t < ms; t += step) {
    mock.timers.tick(step);
    await settle();
  }
}
function done() {
  mock.timers.reset();
  mock.restoreAll();
}

test("after seven minutes it still tries, says so once, and comes back without the call", async () => {
  const answer = { now: away as () => unknown };
  const { server, from } = await lost("long.example", answer);
  try {
    await pass(7 * MIN);
    assert.ok(get(openServers).includes(server), "the server stays in the list");
    assert.equal(get(connectionState.peek(server)), "reconnecting");
    assert.equal(get(reconnectInfo.peek(server)).slow, true);
    assert.equal(get(reconnectInfo.peek(server)).late, true);
    const said = get(notifications).filter((n: any) => n.message.includes("VoIPC keeps trying"));
    assert.equal(said.length, 1, "said once");
    assert.equal(asked(from, "import_forget").length, 1, "docs/MOVING.md: the bot's token goes");
    assert.ok(asked(from, "disconnect").every(([, a]: any) => a.keepSessions === true), "what its sessions were is kept");

    answer.now = () => 8;
    for (let i = 0; i < 24 && get(connectionState.peek(server)) !== "connected"; i++) await pass(5_000);
    assert.equal(get(connectionState.peek(server)), "connected");
    channelListArrived(server, [room]);
    await settle();
    assert.deepEqual(asked(from, "join_channel"), [], "no microphone opens by itself after that long");
    const back = get(notifications).find((n: any) => n.message.includes("Reconnected to server"));
    assert.match(back!.message, /You were in Lounge: join it again/);
    assert.equal(back!.sticky, true, "seen when the phone comes out of the pocket");
    assert.ok(!get(notifications).some((n: any) => n.message.includes("VoIPC keeps trying")), "its line goes");
  } finally {
    done();
  }
});

test("given up on, nothing says any more that it keeps trying", async () => {
  const { server } = await lost("gone.example", { now: away });
  try {
    await pass(6 * MIN);
    const saysSo = () => get(notifications).some((n: any) => n.message.includes("VoIPC keeps trying"));
    assert.ok(saysSo());
    cancelReconnect(server);
    await settle();
    assert.ok(!saysSo());
  } finally {
    done();
  }
});

test("a short cut goes back into the call", async () => {
  const { server, from } = await lost("short.example", { now: () => 8 });
  try {
    await pass(5_000);
    channelListArrived(server, [room]);
    await settle();
    assert.equal(asked(from, "join_channel").length, 1);
  } finally {
    done();
  }
});

test("a sleep during a wait is followed by a try, and the try after it by no microphone", async () => {
  const { server, from } = await lost("asleep.example", { now: () => 8 });
  try {
    // The clock jumps, as it does over a sleep, and the wait that was running ends
    mock.timers.setTime(Date.now() + 8 * 60 * MIN);
    await pass(5_000);
    assert.equal(connects(from).length, 1, "tried as it woke");
    channelListArrived(server, [room]);
    await settle();
    assert.deepEqual(asked(from, "join_channel"), []);
  } finally {
    done();
  }
});

test("a drop noticed only in the morning began in the evening", async () => {
  let first = true;
  (globalThis as any).__answer = (command: string) => (command === "connect" ? (first ? ((first = false), 7) : 8) : undefined);
  const opened = await connectTo({ host: "evening.example", port: 9987, username: "ann#0001", acceptSelfSigned: false });
  const server = opened.ok ? opened.server : "";
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.now() });
  try {
    noteAnswer(server);
    mock.timers.setTime(Date.now() + 9 * 60 * MIN);
    const from = invoked().length;
    noteRelayRun(server, RUN);
    resetServer(server);
    void startReconnect(server, { voice: roomAtDrop(room, RUN), text: [] }, "lost");
    await pass(5_000);
    assert.equal(connects(from).length, 1);
    channelListArrived(server, [room]);
    await settle();
    assert.deepEqual(asked(from, "join_channel"), []);
  } finally {
    done();
  }
});

test("Try now tries at once, and pressed twice only once a second", async () => {
  const { server, from } = await lost("now.example", { now: away });
  try {
    await pass(8 * MIN);
    const before = connects(from).length;
    tryNow(server);
    await pass(1_000, 500);
    assert.equal(connects(from).length, before + 1);
    tryNow(server);
    mock.timers.tick(100);
    await settle();
    assert.equal(connects(from).length, before + 1, "not again within the second");
    await pass(1_000, 500);
    assert.equal(connects(from).length, before + 2);
  } finally {
    done();
  }
});

test("Try now during a try is not lost: the next one follows at once", async () => {
  let fail: (e: string) => void = () => {};
  const answer = { now: away as () => unknown };
  const { server, from } = await lost("busy.example", answer);
  try {
    await pass(8 * MIN);
    answer.now = () => new Promise((_, reject) => (fail = reject));
    const before = connects(from).length;
    tryNow(server);
    await pass(1_000, 500);
    assert.equal(connects(from).length, before + 1, "one is on its way");
    tryNow(server);
    await pass(10_000, 1_000);
    assert.equal(connects(from).length, before + 1);
    fail("Timed out connecting to busy.example:9987");
    await settle();
    await pass(1_000, 500);
    assert.equal(connects(from).length, before + 2, "in the slow phase the next was over half a minute away");
  } finally {
    done();
  }
});

test("a second server that refuses waits until the form is free", async () => {
  const ask = (host: string) => ({ host, port: 1, name: "ann", account: true, acceptSelfSigned: false, error: "x" });
  signInAgain.set(null);
  showConnectDialog.set(false);
  askAgain(ask("one.example"));
  assert.equal(get(signInAgain)?.host, "one.example");
  signInAgain.set(null); // the form took it
  askAgain(ask("two.example"));
  assert.equal(get(signInAgain), null, "nothing changes under somebody's hands");
  showConnectDialog.set(false);
  await settle();
  assert.equal(get(signInAgain)?.host, "two.example");
  assert.equal(get(showConnectDialog), true);
  signInAgain.set(null);
  showConnectDialog.set(false);
  await settle();
  assert.equal(get(showConnectDialog), false);
});

test("an answer only the person can change ends the tries and opens the form on that server", async () => {
  const refusal = "Server certificate fingerprint changed for pin.example:9987.";
  const { server, from } = await lost("pin.example", {
    now: () => {
      throw refusal;
    },
  });
  try {
    await pass(MIN);
    assert.equal(connects(from).length, 1, "asked once");
    assert.ok(!get(openServers).includes(server));
    const ask = get(signInAgain);
    assert.equal(ask?.host, "pin.example");
    assert.equal(ask?.error, refusal);
  } finally {
    signInAgain.set(null);
    showConnectDialog.set(false);
    done();
  }
});

test("a connect by hand takes over from the tries", async () => {
  const answer = { now: away as () => unknown };
  const { server, from } = await lost("hand.example", answer);
  try {
    await pass(MIN);
    const before = connects(from).length;
    answer.now = () => 9;
    const result = await connectTo({ host: "hand.example", port: 9987, username: "ann", acceptSelfSigned: true, account: { mode: "login", password: "x" } });
    assert.ok(result.ok);
    const made = connects(from).slice(before);
    assert.equal(made.length, 1);
    assert.equal(made[0][1].account.kind, "login", "with what was typed, not what the tries had");
    await pass(3 * MIN);
    assert.equal(connects(from).length, before + 1, "and the old tries are over");
    assert.equal(get(connectionState.peek(server)), "connected");
  } finally {
    done();
  }
});
