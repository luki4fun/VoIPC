// Forgetting a remembered account, from whichever door: what it cleared here is not written back
// by a save that comes later, and another account's still is.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const { invoked } = await import("./stores/node-stores.mjs");
(globalThis as any).__WEB__ = true;
const rows = new Map<string, string>();
(globalThis as any).localStorage = {
  getItem: (k: string) => rows.get(k) ?? null,
  setItem: (k: string, v: string) => void rows.set(k, v),
  removeItem: (k: string) => void rows.delete(k),
};
const { loadBrowserMarks, releaseBrowserMarks } = await import("./stores/chat-save.ts");
const { forgetOnThisDevice } = await import("./forget-account.ts");

test("a later save writes nothing of a forgotten account", async () => {
  const marks = (server: string, name: string) => `voipc.marks.${server}|${name}`;
  loadBrowserMarks("a:1", "luki");
  loadBrowserMarks("b:2", "luki");
  await forgetOnThisDevice("a:1", "anna");
  releaseBrowserMarks("c:3");
  assert.ok(rows.has(marks("a:1", "luki")), "somebody else's was forgotten there");
  rows.clear();
  await forgetOnThisDevice("a:1", "luki");
  assert.deepEqual(invoked().at(-1), ["forget_device", { server: "a:1", name: "luki" }]);
  // Any server closed, or the chat saved: every account's marks are written
  releaseBrowserMarks("c:3");
  assert.deepEqual([...rows.keys()], [marks("b:2", "luki")]);
});

test("no place forgets an account past that", () => {
  for (const f of ["components/AccountPrompts.svelte", "components/settings/PrivacyTab.svelte"]) {
    const src = readFileSync(new URL(f, import.meta.url), "utf8");
    assert.match(src, /forgetOnThisDevice\(/, f);
    assert.doesNotMatch(src, /"forget_device"/, f);
  }
});
