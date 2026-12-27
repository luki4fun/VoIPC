// What the browser refuses before it connects. The connection itself is a stand-in.

import { test } from "node:test";
import assert from "node:assert/strict";
import { registerHooks } from "node:module";

await import("../../../lib/stores/node-stores.mjs");
const STAND_INS: Record<string, string> = {
  "connecting.ts": "export const connect = async (address, name, args) => args ?? name;",
  "session.ts": "export {};",
  "sessions.ts": "export const sessionFor = () => undefined;",
  "call.ts": "export const voiceSession = () => null;",
};
registerHooks({
  load(url, context, next) {
    const source = STAND_INS[/\/web\/backend\/([a-z-]+\.ts)$/.exec(url)?.[1] ?? ""];
    return source === undefined ? next(url, context) : { format: "module", source, shortCircuit: true };
  },
});
const { connectionCommands } = await import("./connection.ts");

test("a name counts by its letters, in any script", async () => {
  const connect = (username: string) => connectionCommands.connect({ address: "relay.example:9987", username });
  const tooLong = (e: unknown) => e === "username must be 1-32 characters";
  for (const letter of ["a", "я", "字", "😀"]) {
    const longest = letter.repeat(32) + "#1234";
    assert.equal(await connect(longest), longest);
    assert.throws(() => connect(letter + longest), tooLong);
  }
  assert.throws(() => connect(""), tooLong);
});

test("a reconnect's own sign-in keeps its mark, and one by hand has none", async () => {
  const connect = (account: unknown) => connectionCommands.connect({ address: "relay.example:9987", username: "luki", account });
  assert.deepEqual(await connect({ kind: "device", auto: true }), { kind: "device", auto: true });
  assert.deepEqual(await connect({ kind: "device" }), { kind: "device", auto: false });
});
