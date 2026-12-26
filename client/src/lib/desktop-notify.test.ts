import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { notified } from "./stores/node-stores.mjs";

const { notifyUnfocused, onNotificationClick, withdrawNotification } = await import("./desktop-notify.ts");
const { setWindowFocused } = await import("./stores/page-shown.ts");
const { isSharingScreen } = await import("./stores/screenshare.ts");

(globalThis as any).__mayNotify = true;
const S = "relay.example:9987";
const anna = { server: S, kind: "dm" as const, name: "anna#1234" };

/** The clock `notifyUnfocused` spaces notifications by. */
let clock = 10_000;
performance.now = () => clock;
/** What one call shows, `after` ms after the last, and whether the window asked for attention. */
async function shownBy(run: () => Promise<void>, after = 5000): Promise<{ shown: any[]; flashed: boolean }> {
  notified().length = 0;
  clock += after;
  await run();
  await new Promise((r) => setTimeout(r, 5));
  const all = notified();
  return { shown: all.filter((n: any) => n[0] === "show").map((n: any) => n[1]), flashed: all.some((n: any) => n[0] === "flash") };
}

test("nothing while the person has the window in front of them", async () => {
  setWindowFocused(true);
  assert.deepEqual(await shownBy(() => notifyUnfocused("anna", "hello", anna)), { shown: [], flashed: false });
});

test("a message asks for attention and names its conversation, for the click", async () => {
  setWindowFocused(false);
  const { shown: [options], flashed } = await shownBy(() => notifyUnfocused("anna", "hello", anna));
  assert.ok(flashed);
  assert.equal(options.title, "anna");
  assert.equal(options.body, "hello");
  assert.deepEqual(options.extra, anna);
  assert.ok(Number.isInteger(options.id) && options.id > 0);
});

const ben = { server: S, kind: "dm" as const, name: "ben#1234" };
const texts = () => notified().filter((n: any) => n[0] === "show").map((n: any) => n[1].body);
/** What two notifications a moment apart have shown `after` ms later, `between` having happened. */
async function heldBack(between: () => unknown, after = 2000): Promise<string[]> {
  notified().length = 0;
  clock += 5000;
  mock.timers.enable({ apis: ["setTimeout"] });
  await notifyUnfocused("anna", "one", anna);
  clock += 500;
  await notifyUnfocused("anna", "two", anna);
  await notifyUnfocused("ben", "three", ben);
  await between();
  mock.timers.tick(1499);
  assert.deepEqual(texts(), ["one"], "the rest waits for the two seconds");
  clock += after;
  mock.timers.tick(after);
  mock.timers.reset();
  await new Promise((r) => setTimeout(r, 5));
  return texts();
}

test("within two seconds the newest waits, and shows when they are over", async () => {
  assert.deepEqual(await heldBack(() => {}), ["one", "three"]);
  assert.equal(notified().filter((n: any) => n[0] === "flash").length, 3, "the window asks each time");
});

test("one that waits does not show over a window back in front, a place read or a shared screen", async () => {
  assert.deepEqual(await heldBack(() => setWindowFocused(true)), ["one"]);
  setWindowFocused(false);
  assert.deepEqual(await heldBack(() => withdrawNotification(ben)), ["one"]);
  assert.deepEqual(await heldBack(() => withdrawNotification({ ...ben, name: "cem#1" })), ["one", "three"]);
  assert.deepEqual(await heldBack(() => isSharingScreen.set(true)), ["one", "New message"]);
  isSharingScreen.set(false);
});

test("while our screen is shared, no name and no text", async () => {
  isSharingScreen.set(true);
  const { shown: [hidden] } = await shownBy(() => notifyUnfocused("anna", "the password is 1234", anna));
  const { shown: [about] } = await shownBy(() => notifyUnfocused("Home server", "No connection for 5 minutes."));
  isSharingScreen.set(false);
  assert.equal(hidden.title, "VoIPC");
  assert.equal(hidden.body, "New message");
  assert.deepEqual(hidden.extra, anna, "the click still opens it");
  assert.equal(about.body, "No connection for 5 minutes.", "nothing private in that");
});

test("a click brings the window back and opens the conversation", async () => {
  const opened: unknown[] = [];
  await onNotificationClick((place) => opened.push(place));
  const { shown: [options] } = await shownBy(() => notifyUnfocused("anna", "hello", anna));
  (globalThis as any).__clicked(options);
  (globalThis as any).__clicked({ title: "Home server", body: "No connection" });
  assert.deepEqual(opened, [anna], "one with no conversation only raises the window");
});

test("a conversation read takes its notification away, once", async () => {
  const { shown: [options] } = await shownBy(() => notifyUnfocused("anna", "hello", anna));
  notified().length = 0;
  await withdrawNotification({ server: S, kind: "dm", name: "ben#1" });
  assert.deepEqual(notified(), [], "none was shown for that one");
  await withdrawNotification(anna);
  await withdrawNotification(anna);
  assert.deepEqual(notified(), [["remove", [options.id]]]);
});
