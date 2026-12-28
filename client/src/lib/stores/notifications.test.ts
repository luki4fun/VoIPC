// A toast's words and its button: the internal text said plainly, one toast per standing error.

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { addAsWritten, addNotification, notifications, refused, securityWarning } = await import("./notifications.ts");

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

test("a sentence with a name in it is shown as it stands", () => {
  addAsWritten("#server is full no longer has a gate.", "warning", 0);
  addAsWritten("You were removed from #general: certificate expired", "error");
  assert.deepEqual(
    get(notifications).map((n) => [n.message, n.type]),
    [
      ["#server is full no longer has a gate.", "warning"],
      ["You were removed from #general: certificate expired", "error"],
    ],
  );
});

test("a security warning keeps its words and its place, whatever comes after it", () => {
  const say = (names: readonly string[]) => `Security warning: ${names.join(", ")} changed`;
  addNotification("one before it", "error");
  securityWarning("key a", "server is full", say);
  for (let i = 0; i < 30; i++) addNotification(`noise ${i}`, "error");
  const all = get(notifications);
  assert.equal(all[0].message, "Security warning: server is full changed", "first, where the stack starts");
  assert.equal(all.length, 9, "beside the eight others");
  assert.equal(all[0].sticky, true);
});

test("security warnings of one kind gather in one toast, the newest name first", () => {
  const say = (names: readonly string[]) => `changed: ${names.slice(0, 3).join(", ")} of ${names.length}`;
  const id = securityWarning("key a", "ann", say);
  securityWarning("key b", "ann", say);
  for (const who of ["ben", "ann", "cid"]) assert.equal(securityWarning("key a", who, say), id);
  assert.deepEqual(
    get(notifications).map((n) => n.message),
    ["changed: cid, ann, ben of 3", "changed: ann of 1"],
  );
  // A server that names thousands makes neither a thousand toasts nor a list without end
  for (let i = 0; i < 5_000; i++) securityWarning("key a", `u${i}`, say);
  assert.equal(get(notifications).length, 2);
  assert.equal(get(notifications)[0].about?.names.length, 200);
  // Closed, the next one starts anew
  notifications.set([]);
  securityWarning("key a", "dora", say);
  assert.equal(get(notifications)[0].message, "changed: dora of 1");
});

test("a toast's text ends somewhere", () => {
  addNotification("z".repeat(60_000), "error");
  assert.ok(get(notifications)[0].message.length <= 1_001);
});
