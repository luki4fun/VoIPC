import assert from "node:assert/strict";
import test from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { askGlobalKeys, globalKeysProblem, keysDoNotWork } = await import("./global-keys.ts");
const { notifications } = await import("./notifications.ts");

test("keys that do not work outside the window are said once, however the page hears of it", async () => {
  (globalThis as { __answer?: unknown }).__answer = () => null;
  await askGlobalKeys();
  assert.equal(get(globalKeysProblem), null);
  assert.equal(get(notifications).length, 0);
  // Known before the page listened: it asks, and an event after that says nothing new
  (globalThis as { __answer?: unknown }).__answer = () => "no access";
  await askGlobalKeys();
  keysDoNotWork("no access");
  assert.equal(get(globalKeysProblem), "no access");
  assert.deepEqual(get(notifications).map((n) => n.message), ["Push-to-talk outside the window: no access"]);
});
