// The phone's camera while the app is away (camera-away.ts): off as the app leaves the screen, on
// again, looking the same way, once it is back in the same call; never in another room or after a
// cut, never where the room allows it no more, and never a camera that was off or just switched off.
// While it is on the screen stays on, and a test that opens while the app is away ends.

import { test, beforeEach, after } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./node-stores.mjs");
const { get } = await import("svelte/store");
const { channels, voice } = await import("./channels.ts");
const { notifications } = await import("./notifications.ts");
const { cameraTesting } = await import("./camera-test.ts");
const camera = await import("./camera.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");
const { followAway } = await import("./camera-away.ts");

const SERVER = "relay.example:9987";
const own = (on: boolean, facing: "user" | "environment" | null = "environment") =>
  camera.ownCameraOf.of(SERVER).set({ preview: on, on, viewers: 0, level: 0, paused: false, facing });
/** The person pressed the button, and the device is open. */
const turnedOn = async () => {
  await camera.turnCameraOn();
  from = invoked().length;
  own(true);
};
const show = (shown: boolean) =>
  pageShownAppListeners["window-shown"]({ payload: { shown } } as never);

let from = 0;
const asked = () =>
  invoked()
    .slice(from)
    .filter(([c]: [string]) => ["stop_camera", "open_camera_preview", "start_camera"].includes(c))
    .map(([c, a]: [string, { facing?: string } | undefined]) => (a?.facing ? `${c}(${a.facing})` : c));
const settled = () => new Promise((r) => setTimeout(r, 5));

const unfollow = followAway();
after(unfollow);

/** What the shell was told of the screen, last. */
let screenOn = false;
(globalThis as { __VoIPC?: unknown }).__VoIPC = { setKeepScreenOn: (on: boolean) => (screenOn = on) };

beforeEach(async () => {
  camera.cameraSupport.set({ send: true, view: true });
  channels.of(SERVER).set([]);
  voice.set({ server: SERVER, channelId: 5 });
  own(false);
  show(true);
  await settled();
  notifications.set([]);
  from = invoked().length;
});

test("off as the app leaves the screen, on again looking the same way when it is back", async () => {
  await turnedOn();
  show(false);
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
  own(false);
  show(true);
  await settled();
  assert.deepEqual(asked(), ["stop_camera", "open_camera_preview(environment)", "start_camera"]);
});

test("one that goes on while the app is already away goes off too", async () => {
  show(false);
  await turnedOn();
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
});

test("switched off just before the app went away, its device still closing: it stays off", async () => {
  await turnedOn();
  void camera.turnCameraOff();
  show(false);
  own(false);
  show(true);
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
});

test("in another room it stays off", async () => {
  await turnedOn();
  show(false);
  own(false);
  voice.set({ server: SERVER, channelId: 6 });
  show(true);
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
});

test("a cut meanwhile: it stays off, in the same room too, and the reconnect knows to say so", async () => {
  await turnedOn();
  show(false);
  own(false);
  assert.equal(camera.cameraOnAtDrop(SERVER), true);
  voice.set(null);
  show(true); // the shell holds the page awake for the reconnect
  voice.set({ server: SERVER, channelId: 5 });
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
  assert.equal(get(camera.cameraHeldAway), false);
});

test("cameras switched off in the room meanwhile: the device stays closed, and why is said", async () => {
  await turnedOn();
  show(false);
  own(false);
  channels.of(SERVER).set([{ channel_id: 5, name: "Lounge", cameras: false } as never]);
  show(true);
  await settled();
  assert.deepEqual(asked(), ["stop_camera"]);
  assert.deepEqual(get(notifications).map((n) => n.message), ["Cameras are off in this channel"]);
});

test("a camera that was off stays off, and one turned off later does not come back", async () => {
  show(false);
  show(true);
  await turnedOn();
  own(false);
  await settled();
  assert.deepEqual(asked(), []);
});

test("the screen stays on while it films", async () => {
  own(true);
  assert.equal(screenOn, true);
  own(false);
  assert.equal(screenOn, false);
});

test("a test in Settings that opens while the app is away ends", async () => {
  show(false);
  cameraTesting.set(true);
  await settled();
  assert.equal(get(cameraTesting), false);
  assert.equal(invoked().at(-1)[0], "close_camera_test");
});
