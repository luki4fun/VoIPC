// A connect by hand to a server that is open already shows it, but not where it asks to be somebody
// else there: a guest who made an account from the dialog was still the guest, and the dialog closed
// as if it had worked.

import { test } from "node:test";
import assert from "node:assert/strict";

const { invoked } = await import("./stores/node-stores.mjs");
const { connectTo } = await import("./connect.ts");
const { openServers } = await import("./stores/servers.ts");
const { voice } = await import("./stores/channels.ts");
const { answerConfirm, pendingConfirm } = await import("./stores/confirm.ts");
const { get } = await import("svelte/store");

(globalThis as any).__answer = (command: string) => (command === "connect" ? 7 : undefined);
const settle = async () => {
  for (let i = 0; i < 8; i++) await new Promise((r) => setImmediate(r));
};
const at = (host: string) => ({ host, port: 9987, acceptSelfSigned: false });
/** `connect` and `disconnect`, in order, with who the connect asked to be. */
const asked = () =>
  invoked()
    .filter(([c]: [string]) => c === "connect" || c === "disconnect")
    .map(([c, a]: [string, any]) => (c === "connect" ? `${a.username} ${a.account?.kind ?? "guest"}` : c));

async function openAs(host: string, username: string, password?: string): Promise<string> {
  const r = await connectTo({ ...at(host), username, account: password ? { mode: "login", password } : undefined });
  assert.ok(r.ok);
  invoked().length = 0;
  return (r as any).server;
}

test("a guest who creates an account there leaves as the guest first", async () => {
  await openAs("create.example", "ann#0001");
  const r = await connectTo({ ...at("create.example"), username: "ann", account: { mode: "register", password: "long enough" } });
  assert.ok(r.ok);
  assert.deepEqual(asked(), ["disconnect", "ann register"]);
  assert.equal(get(pendingConfirm), null, "nothing running there to ask about");
});

test("in a call there it asks first, and No leaves the call and the form alone", async () => {
  const server = await openAs("call.example", "ann#0001");
  voice.set({ server, channelId: 7 } as any);
  const first = connectTo({ ...at("call.example"), username: "ann", account: { mode: "login", password: "x" } });
  await settle();
  assert.match(get(pendingConfirm)!.body, /call/);
  answerConfirm(false);
  assert.deepEqual(await first, { ok: false, code: "cancelled", error: "" });
  assert.deepEqual(asked(), []);
  assert.ok(get(openServers).includes(server));

  const second = connectTo({ ...at("call.example"), username: "ann", account: { mode: "login", password: "x" } });
  await settle();
  answerConfirm(true);
  assert.ok((await second).ok);
  assert.deepEqual(asked(), ["disconnect", "ann login"]);
  assert.equal(get(voice), null);
});

test("another account takes the place of the open one, and the same one is only shown", async () => {
  await openAs("other.example", "ann", "x");
  assert.ok((await connectTo({ ...at("other.example"), username: "Ann", account: { mode: "device" } })).ok);
  assert.deepEqual(asked(), []);
  assert.ok((await connectTo({ ...at("other.example"), username: "ben", account: { mode: "login", password: "x" } })).ok);
  assert.deepEqual(asked(), ["disconnect", "ben login"]);
});

test("a forgotten password is reset on a server that is open, too", async () => {
  await openAs("reset.example", "ann", "x");
  await connectTo({ ...at("reset.example"), username: "ann", account: { mode: "reset", recovery: "ABCD", password: "long enough" } });
  assert.deepEqual(asked(), ["disconnect", "ann reset"]);
});

test("signed in, coming as a guest asks: an invite link pasted in the dialog must not sign them out", async () => {
  const server = await openAs("guest.example", "ann", "x");
  const r = connectTo({ ...at("guest.example"), username: "bob#0001" });
  await settle();
  assert.match(get(pendingConfirm)!.body, /ann/);
  answerConfirm(false);
  assert.equal((await r).ok, false);
  assert.deepEqual(asked(), []);
  assert.ok(get(openServers).includes(server));
});

test("a guest under another name is shown the open connection, as before", async () => {
  await openAs("rename.example", "ann#0001");
  assert.ok((await connectTo({ ...at("rename.example"), username: "bob#0002" })).ok);
  assert.deepEqual(asked(), []);
});
