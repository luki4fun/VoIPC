// What a drop switches off and nothing brings back: our camera and our screen share. The line about
// the reconnect says so; it said only "Reconnected to server", and whoever was presenting went on
// talking to nobody (seen in the 1.18.0-rc.6 call run, the relay restarted under a call).

import { mock, test } from "node:test";
import assert from "node:assert/strict";

(globalThis as any).document = { visibilityState: "visible", hidden: false, hasFocus: () => true, addEventListener() {}, removeEventListener() {} };
await import("./stores/node-stores.mjs");
const { connectTo, noteRelayRun } = await import("./connect.ts");
const { connectionListeners } = await import("./events/connection.ts");
const { cameraListeners } = await import("./events/camera.ts");
const { rosterListeners } = await import("./events/roster.ts");
const { isSharingScreen } = await import("./stores/screenshare.ts");
const { voice } = await import("./stores/channels.ts");
const { connectionState } = await import("./stores/connection.ts");
const { notifications, removeNotification } = await import("./stores/notifications.ts");
const { get } = await import("svelte/store");

const RUN = "0a".repeat(16);
const room = {
  channel_id: 7, name: "Lounge", description: "", max_users: 0, user_count: 0, has_password: false, created_by: null,
  proximity: "off", hidden: false, anonymous: false, screen_share: true, hide_members: false, routed: false, text: false,
} as any;
const camera = (on: boolean) => ({ preview: on, on, viewers: 0, level: 0, paused: false, facing: null });
const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r));
};

/** A call on `host`, cut and back within seconds; what the line about the reconnect says. */
async function lineAfterCut(host: string, before: (server: string) => void): Promise<any> {
  (globalThis as any).__answer = (command: string, args: any) => {
    if (command !== "connect") return undefined;
    noteRelayRun(args.address, RUN);
    return 7;
  };
  const opened = await connectTo({ host, port: 9987, username: "ann#0001", acceptSelfSigned: false });
  assert.ok(opened.ok, JSON.stringify(opened));
  const server = (opened as any).server as string;
  (rosterListeners as any)["channel-list"](server, [room]);
  voice.set({ server, channelId: 7 } as any);
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.now() });
  try {
    before(server);
    connectionListeners["connection-lost"](server, { reason: "Server shutdown: restart" });
    for (let i = 0; i < 10 && get(connectionState.peek(server)) !== "connected"; i++) {
      mock.timers.tick(1000);
      await settle();
    }
    assert.equal(get(connectionState.peek(server)), "connected");
    return get(notifications).findLast((n: any) => n.message.includes("Reconnected to server"));
  } finally {
    mock.timers.reset();
    isSharingScreen.set(false);
    voice.set(null);
    for (const n of get(notifications)) removeNotification(n.id);
  }
}

test("a call cut with the camera and the share on says that both are off", async () => {
  const line = await lineAfterCut("both.example", (server) => {
    cameraListeners["camera-own"](server, camera(true));
    isSharingScreen.set(true);
  });
  assert.match(line.message, /Your camera and screen share are off now/);
  assert.equal(line.sticky, true, "whoever presents looks at another window");
});

test("a relay that says goodbye has the camera closed before the drop is told", async () => {
  const line = await lineAfterCut("goodbye.example", (server) => {
    cameraListeners["camera-own"](server, camera(true));
    cameraListeners["camera-own"](server, camera(false));
  });
  assert.match(line.message, /Your camera is off now/);
});

test("a camera turned off earlier, or none, is no news", async () => {
  const line = await lineAfterCut("none.example", (server) => {
    cameraListeners["camera-own"](server, camera(true));
    cameraListeners["camera-own"](server, camera(false));
    mock.timers.tick(5000);
  });
  assert.equal(line.message.endsWith("Reconnected to server"), true, line.message);
  assert.notEqual(line.sticky, true);
});
