// What the global push-to-talk key tells the page: a press opened the microphone in the backend.

import assert from "node:assert/strict";
import { test } from "node:test";
import { get } from "svelte/store";

await import("../stores/node-stores.mjs");
const { micFailed } = await import("../stores/mic-failed.ts");
const { notifications } = await import("../stores/notifications.ts");
const { voiceAppListeners } = await import("./voice.ts");
console.warn = () => {};

const busy = () =>
  voiceAppListeners["audio-device-error"]({
    payload: { device: "mic", error: "The requested device is temporarily busy.", retrying: false },
  } as never);

// REG-6: a press in the window took the warning away, one from another program did not, and a
// later failure of the same kind was then not said at all.
test("the talk key opening the microphone from another program ends the warning that it did not open", () => {
  busy();
  assert.equal(get(notifications).length, 1);
  voiceAppListeners["ptt-global-pressed"]();
  assert.deepEqual(get(notifications), []);
  assert.equal(get(micFailed), null);
  busy();
  assert.equal(get(notifications).length, 1, "the next failure is said again");
});
