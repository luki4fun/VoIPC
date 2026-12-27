import assert from "node:assert/strict";
import test from "node:test";

await import("./node-stores.mjs");

/** The browser's lock: what is held, and an answer that can be made to wait. */
const locks = { asked: 0, held: 0, answer: Promise.resolve() };
Object.defineProperty(globalThis, "navigator", {
  configurable: true,
  value: {
    wakeLock: {
      request: async (kind: string) => {
        assert.equal(kind, "screen");
        locks.asked++;
        await locks.answer;
        locks.held++;
        const sentinel = { released: false, release: async () => void (sentinel.released || (sentinel.released = true, locks.held--)) };
        return sentinel;
      },
    },
  },
});

const { keepAwake } = await import("./keep-awake.ts");
const { pageShownAppListeners } = await import("./page-shown.ts");
const windowShown = (shown: boolean) => pageShownAppListeners["window-shown"]({ payload: { shown } } as never);
const settle = () => new Promise((r) => setImmediate(r));

test("one lock for any number of pictures, let go with the last", async () => {
  const share = keepAwake();
  const camera = keepAwake();
  await settle();
  assert.deepEqual([locks.asked, locks.held], [1, 1]);
  camera();
  camera();
  await settle();
  assert.equal(locks.held, 1, "the share is still watched, and a double release counts once");
  share();
  await settle();
  assert.equal(locks.held, 0);
});

test("a window nobody sees holds nothing, and asks again when it is back", async () => {
  const share = keepAwake();
  await settle();
  windowShown(false);
  await settle();
  assert.equal(locks.held, 0);
  windowShown(true);
  await settle();
  assert.equal(locks.held, 1);
  share();
  await settle();
  assert.equal(locks.held, 0);
});

test("a lock that comes after the picture went is let go", async () => {
  let give = () => {};
  locks.answer = new Promise((r) => (give = r));
  const share = keepAwake();
  await settle();
  share();
  give();
  await settle();
  await settle();
  assert.equal(locks.held, 0);
});

test("the Android app's window does it itself", async () => {
  const told: boolean[] = [];
  (globalThis as { __VoIPC?: unknown }).__VoIPC = { setKeepScreenOn: (on: boolean) => told.push(on) };
  const before = locks.asked;
  keepAwake()();
  await settle();
  assert.deepEqual(told, [true, false]);
  assert.equal(locks.asked, before);
});
