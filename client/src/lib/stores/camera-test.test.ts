// The camera test in Settings (stores/camera-test.ts): it opens the camera picked here, a picked
// one that is gone gives way to the system's choice, a refusal is said in place and closes the
// device, a stop keeps the last error, and the call's camera taking the device ends it.

import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";

const kept = new Map<string, string>();
(globalThis as { localStorage?: unknown }).localStorage = {
  getItem: (k: string) => kept.get(k) ?? null,
  setItem: (k: string, v: string) => void kept.set(k, v),
  removeItem: (k: string) => void kept.delete(k),
};

const { invoked } = await import("./node-stores.mjs");
const { voice } = await import("./channels.ts");
const camera = await import("./camera.ts");
const t = await import("./camera-test.ts");
const { CAMERA_GONE } = await import("../camera-stage-rules.ts");
const { get } = await import("svelte/store");

const SERVER = "relay.example:9987";
type Answer = (command: string, args: Record<string, unknown>) => unknown;
const answer = (f: Answer | undefined) => ((globalThis as { __answer?: Answer }).__answer = f);

let from = 0;
const asked = () =>
  invoked()
    .slice(from)
    .filter(([c]: [string]) => /camera_test/.test(c))
    .map(([c, a]: [string, { deviceId?: string | null } | undefined]) =>
      a && "deviceId" in a ? `${c}(${a.deviceId})` : c,
    );

beforeEach(async () => {
  answer(undefined);
  await t.stopCameraTest();
  t.cameraTestError.set(null);
  kept.clear();
  camera.ownCameraOf.of(SERVER).set({ preview: false, on: false, viewers: 0, level: 0, paused: false, facing: null });
  voice.set({ server: SERVER, channelId: 5 });
  from = invoked().length;
});

test("the test opens the camera picked here", async () => {
  kept.set("voipc.cameraDevice", "front");
  await t.startCameraTest();
  assert.deepEqual(asked(), ["open_camera_test(front)"]);
  assert.equal(get(t.cameraTesting), true);
  assert.equal(get(t.cameraTestOpening), false);
  await t.stopCameraTest();
  assert.deepEqual(asked(), ["open_camera_test(front)", "close_camera_test"]);
  assert.equal(get(t.cameraTesting), false);
});

test("a picked camera that is gone gives way to the system's choice", async () => {
  kept.set("voipc.cameraDevice", "unplugged");
  answer((c, a) => {
    if (c === "open_camera_test" && a.deviceId === "unplugged") throw CAMERA_GONE;
  });
  await t.startCameraTest();
  assert.deepEqual(asked(), ["open_camera_test(unplugged)", "open_camera_test(null)"]);
  assert.equal(get(t.cameraTesting), true);
});

test("a refusal is said in place, and the device closes", async () => {
  answer((c) => {
    if (c === "open_camera_test") throw "Your camera is on in the call: its picture is your own tile.";
  });
  await t.startCameraTest();
  assert.deepEqual(asked(), ["open_camera_test(null)", "close_camera_test"]);
  assert.equal(get(t.cameraTesting), false);
  assert.equal(get(t.cameraTestError), "Your camera is on in the call: its picture is your own tile.");
});

test("a stop while the test is still starting opens nothing", async () => {
  const starting = t.startCameraTest();
  // Settings closed at once: its listeners are not registered yet
  await t.stopCameraTest();
  await starting;
  assert.deepEqual(asked(), ["close_camera_test"], "nothing opened that no button can close");
  assert.equal(get(t.cameraTesting), false);
  // And the next test works
  await t.startCameraTest();
  assert.deepEqual(asked(), ["close_camera_test", "open_camera_test(null)"]);
  assert.equal(get(t.cameraTesting), true);
});

test("the call's camera taking the device ends the test", async () => {
  await t.startCameraTest();
  assert.equal(get(t.cameraTesting), true);
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: false, viewers: 0, level: 0, paused: false, facing: null });
  assert.equal(get(t.cameraTesting), false);
  // The backend closed it already: not asked again
  assert.deepEqual(asked(), ["open_camera_test(null)"]);
});
