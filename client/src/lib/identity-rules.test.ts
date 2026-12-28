// The identity warnings' words: whose name it is never changes what they say.

import assert from "node:assert/strict";
import { test } from "node:test";
import { identityLine, identityWarning } from "./identity-rules.ts";

test("one name, several, and more than are said one by one", () => {
  assert.match(identityWarning("key", ["ann#0001"]), /^Security warning: "ann#0001" has a new encryption key\./);
  assert.match(identityWarning("key", ["ann", "ben"]), /^Security warning: "ann" and "ben" have a new encryption key\./);
  assert.match(identityWarning("guest", ["a", "b", "c", "d", "e", "f", "g"]), /"a", "b", "c", "d", "e" and 2 more are not signed in/);
  assert.match(identityWarning("account", ["ann"]), /^Security warning: "ann" is another account now/);
});

test("a long name does not push the warning away", () => {
  const said = identityWarning("key", ["x".repeat(60_000)]);
  assert.ok(said.length < 400, `${said.length}`);
  assert.match(said, /has a new encryption key/);
});

test("each kind has a line of its own for the conversation", () => {
  assert.equal(new Set((["key", "guest", "account"] as const).map(identityLine)).size, 3);
});
