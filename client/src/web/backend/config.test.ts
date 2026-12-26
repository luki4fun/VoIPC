// The browser's settings: the switch to share history starts off, its one reset, and two
// tabs on one origin. A fake `localStorage`; each load is a fresh copy of the module.

import { test } from "node:test";
import assert from "node:assert/strict";

const stored = new Map<string, string>();
(globalThis as any).localStorage = {
  getItem: (k: string) => stored.get(k) ?? null,
  setItem: (k: string, v: string) => void stored.set(k, v),
  removeItem: (k: string) => void stored.delete(k),
};
const listeners: ((e: { key: string }) => void)[] = [];
(globalThis as any).addEventListener = (name: string, then: (e: { key: string }) => void) => {
  if (name === "storage") listeners.push(then);
};
await import("../../lib/stores/node-stores.mjs");

const KEY = "voipc.settings";
let loads = 0;
const load = () => import(new URL(`./config.ts?load=${++loads}`, import.meta.url).href);
const saved = () => JSON.parse(stored.get(KEY) ?? "null");
const start = (settings: unknown) => {
  stored.clear();
  listeners.length = 0;
  if (settings !== null) stored.set(KEY, JSON.stringify(settings));
};

test("a fresh install starts off and owes no notice", async () => {
  start(null);
  const { getConfig } = await load();
  assert.equal(getConfig().share_channel_history, false);
  assert.equal(getConfig().share_off_notice, false);
  assert.equal(saved(), null, "nothing to keep yet");
});

test("a saved true goes off once with one notice", async () => {
  start({ share_channel_history: true });
  const { getConfig } = await load();
  assert.equal(getConfig().share_channel_history, false);
  assert.equal(getConfig().share_off_notice, true);
  assert.equal(saved().share_channel_history, false, "kept, so a reload does not read it on");
  assert.equal(saved().share_off_once, true);
  const again = await load();
  assert.equal(again.getConfig().share_off_notice, true, "until it is shown");
});

test("a saved false stays off with no notice", async () => {
  start({ share_channel_history: false });
  const { getConfig } = await load();
  assert.equal(getConfig().share_channel_history, false);
  assert.equal(getConfig().share_off_notice, false);
  assert.equal(saved().share_off_once, true);
});

test("turned on after the reset stays on", async () => {
  start({ share_channel_history: true });
  const first = await load();
  first.updateConfig((c: any) => {
    c.share_channel_history = true;
    c.share_off_notice = false;
  });
  const again = await load();
  assert.equal(again.getConfig().share_channel_history, true);
  assert.equal(again.getConfig().share_off_notice, false);
});

test("a switch off in another tab reaches this one", async () => {
  start({ share_channel_history: true, share_off_once: true });
  const { getConfig, onShareMoved } = await load();
  const moved: boolean[] = [];
  onShareMoved((on: boolean) => moved.push(on));
  stored.set(KEY, JSON.stringify({ ...saved(), share_channel_history: false }));
  for (const heard of listeners) heard({ key: "something else" });
  assert.deepEqual(moved, [], "only this key");
  for (const heard of listeners) heard({ key: KEY });
  assert.equal(getConfig().share_channel_history, false);
  assert.deepEqual(moved, [false]);
  for (const heard of listeners) heard({ key: KEY });
  assert.deepEqual(moved, [false], "said once");
});

test("a tab that has not heard yet does not write the switch back on", async () => {
  start({ share_channel_history: true, share_off_once: true });
  const { getConfig, updateConfig, onShareMoved } = await load();
  const moved: boolean[] = [];
  onShareMoved((on: boolean) => moved.push(on));
  // Another tab, whose `storage` event is still on its way
  stored.set(KEY, JSON.stringify({ ...saved(), share_channel_history: false }));
  updateConfig((c: any) => {
    c.open_servers = ["a:1"];
  });
  assert.equal(saved().share_channel_history, false);
  assert.equal(getConfig().share_channel_history, false);
  assert.deepEqual(moved, [false], "and its connections hear of it now");
  assert.deepEqual(saved().open_servers, ["a:1"], "what it did change is kept");
});

test("this tab's own move goes through", async () => {
  start({ share_channel_history: false, share_off_once: true });
  const { updateConfig, onShareMoved } = await load();
  const moved: boolean[] = [];
  onShareMoved((on: boolean) => moved.push(on));
  updateConfig((c: any) => {
    c.share_channel_history = true;
  });
  assert.equal(saved().share_channel_history, true);
  assert.deepEqual(moved, [], "nobody else moved it");
});

test("another tab's choices survive this tab's save", async () => {
  start({ share_off_once: true, input_gain: 1, ui_prefs: { palette: "night", layout_asked_version: 0, marks: {} } });
  const a = await load();
  const b = await load();
  b.updateConfig((c: any) => {
    c.input_gain = 2;
    c.ui_prefs = { ...c.ui_prefs, palette: "day", layout_asked_version: 2 };
  });
  // A background tab with its old view flushes a read mark: the whole blob, as set_ui_prefs does
  a.updateConfig((c: any) => {
    c.ui_prefs = { ...c.ui_prefs, marks: { room: 7 } };
  });
  assert.equal(saved().input_gain, 2, "a field this tab never touched");
  assert.deepEqual(saved().ui_prefs, { palette: "day", layout_asked_version: 2, marks: { room: 7 } });
  // Its next save, with the same old view, still does not put them back
  a.updateConfig((c: any) => {
    c.open_servers = ["a:1"];
  });
  assert.equal(saved().input_gain, 2);
  assert.equal(saved().ui_prefs.palette, "day");
});

test("this tab's own change wins, also over another tab's earlier one", async () => {
  start({ share_off_once: true, volume: 1 });
  const a = await load();
  const b = await load();
  b.updateConfig((c: any) => {
    c.volume = 0.8;
  });
  a.updateConfig((c: any) => {
    c.volume = 0.5;
  });
  assert.equal(saved().volume, 0.5);
  b.updateConfig((c: any) => {
    c.volume = 0.8;
  });
  assert.equal(saved().volume, 0.5, "B wrote what it already had: no change, A's stays");
  b.updateConfig((c: any) => {
    c.volume = 0.6;
  });
  assert.equal(saved().volume, 0.6, "B moved it, so B's change goes in");
});

test("an unreadable stored copy is replaced by this tab's", async () => {
  start(null);
  const { updateConfig } = await load();
  stored.set(KEY, "{not json");
  updateConfig((c: any) => {
    c.volume = 0.3;
  });
  assert.equal(saved().volume, 0.3);
});

test("settings the browser does not keep are said once, and again when it does", async () => {
  start({ volume: 0.5 });
  const { updateConfig, storageTrouble } = await load();
  const { subscribe } = await import("./events.ts");
  const told: any[] = [];
  const off = subscribe("storage-trouble", (t: unknown) => told.push(t));
  const keeps = localStorage.setItem;
  (localStorage as any).setItem = () => {
    throw new DOMException("no", "QuotaExceededError");
  };
  updateConfig((c: any) => void (c.volume = 0.6));
  updateConfig((c: any) => void (c.volume = 0.7));
  assert.deepEqual(told.map((t) => t.settings), ["this browser's storage for this page is full"]);
  assert.equal(storageTrouble().settings, told[0].settings, "a page that asks later hears it too");
  (localStorage as any).setItem = keeps;
  updateConfig((c: any) => void (c.volume = 0.8));
  assert.deepEqual(told.map((t) => t.settings), [told[0].settings, null]);
  off();
});

test("settings that could not be read are kept beside the new ones, and the page can say so", async () => {
  start(null);
  stored.set(KEY, "{ no json");
  const { storageTrouble } = await load();
  assert.equal(stored.get(`${KEY}.unreadable`), "{ no json");
  assert.match(storageTrouble().replaced, /^voipc\.settings\.unreadable/);
});
