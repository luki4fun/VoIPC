// A toast's words and its button: the internal text said plainly, one toast per standing error.

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { addNotification, notifications, refused } = await import("./notifications.ts");

const shown = () => get(notifications).map((n) => ({ message: n.message, action: n.action?.label }));
beforeEach(() => notifications.set([]));

test("an internal text is said in plain words, and logged as it was", (t) => {
  const warn = t.mock.method(console, "warn", () => {});
  addNotification("Could not join #lobby: Signal not initialized", "error");
  assert.deepEqual(shown(), [{ message: "Could not join #lobby: you are not connected right now.", action: undefined }]);
  assert.deepEqual(warn.mock.calls[0].arguments, ["Could not join #lobby: Signal not initialized"]);
  // News is nobody's failure: a channel may be called that
  addNotification("Signal not initialized", "info");
  assert.equal(get(notifications)[1].message, "Signal not initialized");
  notifications.set([]);
});

test("the same error again keeps one toast, and its button does the newer thing", () => {
  const ran: string[] = [];
  const first = addNotification("Not sent", "error", 0, { label: "Try again", run: () => ran.push("first") });
  const again = addNotification("Not sent", "error", 0, { label: "Try again", run: () => ran.push("second") });
  assert.equal(first, again);
  assert.equal(get(notifications).length, 1);
  get(notifications)[0].action?.run();
  assert.deepEqual(ran, ["second"]);
});

test("a refusal stays on screen as an error, and does not offer to tell the developer", () => {
  refused("You were kicked: spam");
  addNotification("The picture could not be drawn", "error");
  const [kick, fault] = get(notifications);
  assert.deepEqual([kick.type, kick.sticky, kick.report], ["error", true, false]);
  assert.notEqual(fault.report, false);
  // Refused twice: one toast, still without the button
  refused("You were kicked: spam");
  assert.equal(get(notifications).length, 2);
});
