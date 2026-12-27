import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { notifications, removeNotification } = await import("./notifications.ts");
const { deviceBack, deviceFailed, deviceOpened, forgetDevice } = await import("./device-notice.ts");

const nothing = () => {};
const lost = { device: "mic" as const, error: "gone", retrying: true };
const texts = () => get(notifications).map((n) => n.message);
console.warn = nothing;

beforeEach(() => {
  forgetDevice("mic");
  forgetDevice("speaker");
  notifications.set([]);
});

test("one toast per device, gone when that device is back", () => {
  deviceFailed(lost, false, nothing);
  deviceFailed({ device: "speaker", error: "gone", retrying: true }, false, nothing);
  assert.equal(texts().length, 2);
  // The speakers come back: the dead microphone is still said
  deviceBack("speaker");
  assert.ok(texts().some((t) => /Your microphone stopped/.test(t)));
  assert.ok(!texts().some((t) => /speakers or headset/.test(t)));
  deviceBack("mic");
  assert.ok(!texts().some((t) => /stopped working/.test(t)));
});

test("a retry that fails the same way says nothing, also after the toast was closed", () => {
  deviceFailed({ device: "mic", error: "busy" }, false, nothing);
  removeNotification(get(notifications)[0].id);
  deviceFailed({ device: "mic", error: "busy" }, false, nothing);
  assert.deepEqual(texts(), []);
  // Another reason replaces the one before
  deviceFailed(lost, false, nothing);
  deviceFailed({ device: "mic", error: "Microphone access denied" }, false, nothing);
  assert.equal(texts().length, 1);
});

test("back says nothing when nothing was said", () => {
  deviceBack("mic");
  assert.deepEqual(texts(), []);
});

test("only a refused microphone gets a button, and not with push to talk", () => {
  let tried = 0;
  const refused = { device: "mic" as const, error: "Microphone access denied" };
  deviceFailed(refused, false, () => tried++);
  get(notifications)[0].action?.run();
  assert.equal(tried, 1);
  forgetDevice("mic");
  deviceFailed(refused, true, nothing);
  assert.equal(get(notifications)[0].action, undefined);
});

test("the stand-in device's note stays when the microphone opens on it", () => {
  deviceFailed({ device: "mic", error: "Yeti is not connected: using the default microphone", fallback: true }, false, nothing);
  deviceOpened("mic");
  assert.equal(texts().length, 1);
  deviceBack("mic");
  assert.deepEqual(texts(), ["Your microphone is back."]);
});
