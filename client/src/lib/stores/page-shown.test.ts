// Whether the person is looking at this page (stores/page-shown.ts): shown, focused, and its
// window not minimized. What is read and what is news goes by it (CHAT-1).

import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const page = Object.assign(new EventTarget(), {
  visibilityState: "visible",
  hidden: false,
  focused: true,
  hasFocus: () => page.focused,
});
const win = new EventTarget();
Object.assign(globalThis, { document: page, window: win });
const { pageInFront, pageShown, pageShownAppListeners, setWindowFocused } = await import("./page-shown.ts");

const show = (shown: boolean) => {
  page.hidden = !shown;
  page.visibilityState = shown ? "visible" : "hidden";
  page.dispatchEvent(new Event("visibilitychange"));
};
const focus = (on: boolean) => {
  page.focused = on;
  win.dispatchEvent(new Event(on ? "focus" : "blur"));
};
const minimized = (away: boolean) => pageShownAppListeners["window-shown"]({ payload: { shown: !away } } as never);

test("in front is shown, focused and on screen, and each change is told", () => {
  const told: boolean[] = [];
  const stop = pageInFront.subscribe((v) => told.push(v));
  assert.equal(get(pageInFront), true);
  focus(false);
  assert.equal(get(pageInFront), false, "another window has the focus: a game, say");
  assert.equal(get(pageShown), true, "still on screen beside it");
  focus(true);
  assert.equal(get(pageInFront), true, "back: what came meanwhile is read now");
  show(false);
  assert.equal(get(pageInFront), false, "another tab, or a WebView behind HOME, which says it has focus");
  show(true);
  // The Android shade over the app: shown and focused, says the page; not the window
  setWindowFocused(false);
  assert.equal(get(pageInFront), false);
  setWindowFocused(true);
  minimized(true);
  assert.equal(get(pageInFront), false, "in the tray");
  minimized(false);
  assert.deepEqual(told, [true, false, true, false, true, false, true, false, true]);
  stop();
});
