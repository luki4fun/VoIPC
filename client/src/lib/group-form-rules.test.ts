import { test } from "node:test";
import assert from "node:assert/strict";
import { rebasedGroup, sameGroup } from "./group-form-rules.ts";

const helpers = { name: "helpers", description: "They help", badge: "", scopes: ["voipc:bans", "voipc:kick"], builtin: false };

test("a privilege somebody else took away stays away, and my badge stays mine (GAP-2)", () => {
  const mine = { ...helpers, badge: "Helper" };
  const now = { ...helpers, scopes: ["voipc:kick"] };
  assert.ok(!sameGroup(helpers, now));
  assert.deepEqual(rebasedGroup(helpers, mine, now), { ...helpers, badge: "Helper", scopes: ["voipc:kick"] });
});

test("what I ticked and unticked goes onto theirs, and what I left alone is theirs", () => {
  const mine = { ...helpers, scopes: ["voipc:bans", "voipc:modlog"] };
  const now = { ...helpers, description: "New words", scopes: ["voipc:bans", "voipc:emotes", "voipc:kick", "voipc:modlog"] };
  assert.deepEqual(rebasedGroup(helpers, mine, now), { ...now, scopes: ["voipc:bans", "voipc:emotes", "voipc:modlog"] });
});

test("the order of the privileges is no change", () => {
  assert.ok(sameGroup(helpers, { ...helpers, scopes: ["voipc:kick", "voipc:bans"] }));
  assert.ok(!sameGroup(helpers, { ...helpers, badge: "x" }));
  assert.ok(!sameGroup(helpers, { ...helpers, description: "x" }));
});
