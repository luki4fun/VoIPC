// What the page says when the key or the account behind a name changed (events/e2e.ts).

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

await import("../stores/node-stores.mjs");
const { serverAddress, userId } = await import("../stores/connection.ts");
const { dmConversations, dmKey, dmMessages } = await import("../stores/chat-state.ts");
const { addDmMessage } = await import("../stores/chat.ts");
const { notifications, addNotification } = await import("../stores/notifications.ts");
const { users } = await import("../stores/users.ts");
const { e2eListeners } = await import("./e2e.ts");

const S = "h.example:9987";
const ME = 1;
const changed = (data: { user_id?: number | null; name?: string; as_guest?: boolean; replaced?: boolean }) =>
  e2eListeners["identity-key-changed"](S, data);
const said = () => get(notifications).map((n) => n.message);
const rows = (name: string) => (get(dmMessages).get(dmKey(S, name)) ?? []).map((m) => [m.kind ?? "text", m.content]);

beforeEach(() => {
  serverAddress.set(S);
  userId.of(S).set(ME);
  users.of(S).set([]);
  notifications.set([]);
  dmMessages.set(new Map());
  dmConversations.of(S).set([]);
});

test("a name that reads like a failure does not turn the warning into one", () => {
  for (const name of ["server is full", "certificate expired", "username already taken", "fingerprint changed"]) {
    notifications.set([]);
    changed({ user_id: null, name });
    assert.equal(said().length, 1);
    assert.ok(said()[0].startsWith(`Security warning: "${name}" has a new encryption key.`), said()[0]);
    changed({ user_id: null, name, as_guest: true });
    changed({ user_id: null, name, replaced: true });
    assert.equal(said().filter((m) => m.startsWith(`Security warning: "${name}" is`)).length, 2);
  }
});

test("a flood of errors, or of other names, does not take it off the screen", () => {
  changed({ user_id: null, name: "ann#0001" });
  for (let i = 0; i < 20; i++) addNotification(`noise ${i}`, "error");
  assert.match(said()[0], /"ann#0001" has a new encryption key/);
  for (let i = 0; i < 20; i++) changed({ user_id: null, name: `u${i}` });
  assert.equal(get(notifications).filter((n) => n.about).length, 1);
  assert.match(said()[0], /^Security warning: "u19", .* and 16 more have a new encryption key\./);
});

test("the conversation with them keeps a line of it, and none is made for it", () => {
  users.of(S).set([{ user_id: 7, username: "Ann#0001", channel_id: 0 }] as never);
  changed({ user_id: 7, name: "ann#0001" });
  assert.equal(get(dmMessages).size, 0, "no conversation, no line");
  addDmMessage(S, ME, 7, "Ann#0001", ME, { user_id: 7, username: "Ann#0001", content: "hi", timestamp: Date.now(), id: "m1" });
  changed({ user_id: 7, name: "ann#0001" });
  changed({ user_id: 7, name: "ann#0001" });
  assert.deepEqual(rows("Ann#0001"), [
    ["text", "hi"],
    ["notice", "Their encryption key changed. Ask them by phone or in person if it was them."],
  ]);
  // Away, and known only by the name the account's pins keep
  users.of(S).set([]);
  changed({ user_id: null, name: "ann#0001", replaced: true });
  assert.equal(rows("Ann#0001").length, 3);
  assert.match(rows("Ann#0001")[2][1], /^Another account goes by this name now/);
  // Said over and over, by turns: the messages are not pushed out by it
  for (let i = 0; i < 2_000; i++) changed({ user_id: null, name: "ann#0001", replaced: i % 2 === 0 });
  assert.equal(rows("Ann#0001").length, 3);
});
