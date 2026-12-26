import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { askStorageTrouble, noteStorageTrouble } = await import("./storage-trouble.ts");
const { notifications } = await import("./notifications.ts");

const WELL = { history: null, settings: null, replaced: null };
const lines = () => get(notifications).map((n: { message: string }) => n.message);

test("a history that is not written is said once, stays, and goes when it is written again", () => {
  const full = { ...WELL, history: "the disk is full (/x/chat_history.bin)" };
  noteStorageTrouble(WELL);
  assert.deepEqual(lines(), []);
  noteStorageTrouble(full);
  noteStorageTrouble(full);
  assert.deepEqual(lines(), [
    "Your chat history is not being saved: the disk is full (/x/chat_history.bin). Until it is, new messages are gone when VoIPC closes.",
  ]);
  assert.ok(get(notifications)[0].sticky, "stays until it works");
  noteStorageTrouble({ ...full, history: "that folder is not there (/x/chat_history.bin)" });
  assert.equal(lines().length, 1, "another reason takes the line's place");
  noteStorageTrouble(WELL);
  assert.deepEqual(lines(), []);
});

test("the settings' reasons are said as they come", () => {
  for (const why of [
    "a newer VoIPC wrote them, and this one would damage them. Update VoIPC",
    "VoIPC may not write there (/x/settings.json)",
    "this browser keeps no data for this page",
  ]) {
    noteStorageTrouble({ ...WELL, settings: why });
    assert.ok(lines()[0].startsWith(`Your settings are not being saved: ${why}.`), lines()[0]);
  }
  noteStorageTrouble(WELL);
});

test("what went wrong before the page listened is asked for at its start", async () => {
  (globalThis as any).__answer = (cmd: string) =>
    cmd === "storage_trouble" ? { ...WELL, replaced: "/x/settings.json.unreadable-1" } : undefined;
  await askStorageTrouble();
  assert.match(lines()[0], /started with new ones.*unreadable-1$/);
});
