// A phone's browser, read once at import, runs what a phone does with its page on no screen, as
// the Android app does: our camera goes off (camera-away.ts), a watched share stops (share-away.ts).
// On a computer neither starts: camera-away.test.ts and share-away.test.ts start them themselves.

import { mock, test } from "node:test";
import assert from "node:assert/strict";

const UA = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/143.0 Mobile Safari/537.36";
Object.defineProperty(globalThis, "navigator", { value: { userAgent: UA }, configurable: true });
const listening = { addEventListener() {}, removeEventListener() {} };
Object.assign(globalThis, { window: globalThis, ...listening });
(globalThis as any).document = { hidden: false, visibilityState: "visible", hasFocus: () => true, ...listening };

const { invoked } = await import("./node-stores.mjs");
(globalThis as any).__WEB__ = true;
const { voice } = await import("./channels.ts");
const camera = await import("./camera.ts");
const { watchingUserId } = await import("./screenshare.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");
await import("./camera-away.ts");
await import("./share-away.ts");

const SERVER = "relay.example:9987";

test("the camera goes off and the share stops with the page away", async () => {
  camera.cameraSupport.set({ send: true, view: true });
  voice.set({ server: SERVER, channelId: 5 });
  await camera.turnCameraOn();
  camera.ownCameraOf.of(SERVER).set({ preview: true, on: true, viewers: 0, level: 0, paused: false, facing: "user" });
  watchingUserId.set(7);
  mock.timers.enable({ apis: ["setTimeout"] });
  invoked().length = 0;
  pageShownAppListeners["window-shown"]({ payload: { shown: false } } as never);
  await new Promise((r) => setImmediate(r));
  mock.timers.tick(20_000);
  const asked = invoked().map(([c]: [string]) => c).filter((c: string) => /camera|watch/.test(c));
  assert.deepEqual(asked, ["stop_camera", "stop_watching_screen_share"]);
});
