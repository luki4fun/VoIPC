import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { RETRY_MS, micFailed, micLost, micNotOpened, micOpened, micRetryIn, tryMicAgain } = await import("./mic-failed.ts");

beforeEach(tryMicAgain);

test("a busy or absent microphone is tried again, a refused one waits for the person", () => {
  assert.equal(micRetryIn(get(micFailed)), 0, "nothing failed: open it now");
  micNotOpened("The requested device is temporarily busy.");
  assert.equal(micRetryIn(get(micFailed)), RETRY_MS);
  micNotOpened("Windows is blocking the microphone: Settings");
  assert.equal(micRetryIn(get(micFailed)), null);
  tryMicAgain();
  assert.equal(micRetryIn(get(micFailed)), 0);
});

test("each failure is news to who waits for the next try", () => {
  let told = 0;
  const off = micFailed.subscribe(() => told++);
  micNotOpened("busy");
  micNotOpened("busy");
  off();
  assert.equal(told, 3);
});

test("a lost microphone counts as lost until the backend has it back", () => {
  micLost();
  // The next press of push to talk starts sending, on a device that is not there
  micOpened();
  assert.deepEqual(get(micFailed), { why: "lost" });
  tryMicAgain();
  micNotOpened("busy");
  micOpened();
  assert.equal(get(micFailed), null);
});

test("allowed in the browser's own settings: tried at once", async () => {
  let changed = () => {};
  const status = { state: "denied", addEventListener: (_: string, f: () => void) => (changed = f) };
  Object.defineProperty(globalThis, "navigator", { configurable: true, value: { permissions: { query: async () => status } } });
  micNotOpened("Microphone access denied");
  await new Promise((r) => setImmediate(r));
  changed();
  assert.equal(get(micFailed)?.why, "refused", "still denied");
  status.state = "granted";
  changed();
  assert.equal(get(micFailed), null);
});
