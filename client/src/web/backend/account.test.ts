// The browser's sign-in driver around a stand-in for the wasm machine: the order things
// go in, and what a Cancel reaches. The machine's own rules are voipc_crypto's tests, and
// the whole of it runs in test-provider.mjs.

import { test } from "node:test";
import assert from "node:assert/strict";

(globalThis as any).localStorage = { getItem: () => null, setItem: () => {} };
await import("../../lib/stores/node-stores.mjs");
const { ACCOUNT_STEP_MS, AccountDriver, frameGoesOn } = await import("./account.ts");

const choice = { name: "luki", claim: false, has_password: false, known_as: "" };

/** A driver, the calls its machine got, and what it did to its host. */
function driver(frames: unknown[][]) {
  const calls: string[] = [];
  const signIn = {
    step: () => frames.shift() ?? [],
    midPairing: () => false,
    pairStart: () => (calls.push("pairStart"), new Uint8Array([1])),
    providerClaimKey: () => (calls.push("providerClaimKey"), "THE-KEY"),
    providerClaim: () => (calls.push("providerClaim"), [{ send: new Uint8Array([2]) }]),
    pairSame: (yes: boolean) => {
      calls.push(`pairSame ${yes}`);
      if (!yes) throw new Error("Nothing was opened.");
      return [{ send: new Uint8Array([3]) }];
    },
    free: () => {},
  };
  const host = {
    server: "a:1",
    sent: [] as Uint8Array[],
    emitted: [] as [string, unknown][],
    failed: [] as string[],
    waits: [] as number[],
    sendRaw(p: Uint8Array) {
      this.sent.push(p);
    },
    sendControl() {},
    emit(name: string, data: unknown) {
      this.emitted.push([name, data]);
    },
    replaceSignal() {},
    failAuth(e: Error) {
      this.failed.push(e.message);
    },
    authWait(ms: number) {
      this.waits.push(ms);
    },
  };
  const d = new (AccountDriver as any)(signIn, true, null);
  return { d, host, calls };
}

const tick = () => new Promise((r) => setImmediate(r));
const asked = (host: { emitted: [string, unknown][] }) => host.emitted.at(-1)?.[0];

test("a Cancel reaches a sign-in waiting for the other device, with no prompt up to answer", async () => {
  const { d, host, calls } = driver([[{ providerChoice: choice }]]);
  d.onPayload(host, new Uint8Array());
  d.answerProvider({ kind: "pair" });
  await tick();
  assert.deepEqual(calls, ["pairStart"]);
  assert.equal(host.failed.length, 0);
  d.cancel();
  assert.deepEqual(host.failed, ["Sign-in cancelled."]);
  d.dispose();
});

test("the Cancel is over once the other device answered: the question has its own", async () => {
  const { d, host } = driver([[{ providerChoice: choice }], [{ pairRefused: "Your other device said no." }]]);
  d.onPayload(host, new Uint8Array());
  d.answerProvider({ kind: "pair" });
  await tick();
  d.onPayload(host, new Uint8Array());
  await tick();
  assert.equal(asked(host), "account-provider-choice", "asked again");
  assert.deepEqual(host.emitted.at(-1)?.[1], { ...choice, problem: "Your other device said no." });
  d.answerProvider({ kind: "password" });
  await tick();
  d.cancel();
  assert.equal(host.failed.length, 1, "the password's end and nothing from the wait before it");
  d.dispose();
});

test("no claim goes out before the key was written down", async () => {
  const { d, host, calls } = driver([[{ providerChoice: { ...choice, claim: true } }]]);
  d.onPayload(host, new Uint8Array());
  d.answerProvider({ kind: "claim" });
  await tick();
  assert.equal(asked(host), "account-provider-key");
  assert.deepEqual(host.emitted.at(-1)?.[1], { key: "THE-KEY" });
  assert.deepEqual(calls, ["providerClaimKey"], "nothing has gone");
  assert.equal(host.sent.length, 0);
  d.answerProvider({ kind: "keysaved" });
  await tick();
  assert.deepEqual(calls, ["providerClaimKey", "providerClaim"]);
  assert.equal(host.sent.length, 1);
  d.dispose();
});

test("a Cancel at the key sends no claim", async () => {
  const { d, host, calls } = driver([[{ providerChoice: { ...choice, claim: true } }]]);
  d.onPayload(host, new Uint8Array());
  d.answerProvider({ kind: "claim" });
  await tick();
  d.cancel();
  await tick();
  assert.deepEqual(calls, ["providerClaimKey"]);
  assert.equal(host.failed.length, 1);
  assert.equal(host.sent.length, 0);
  d.dispose();
});

test("the new device's question goes to the machine, and a no ends the sign-in with its reason", async () => {
  for (const yes of [true, false]) {
    const { d, host, calls } = driver([[{ pairSame: { code: "123456", known_as: "" } }]]);
    d.onPayload(host, new Uint8Array());
    assert.equal(asked(host), "account-pair-same");
    assert.deepEqual(host.emitted.at(-1)?.[1], { code: "123456", known_as: "" });
    assert.deepEqual(calls, [], "nothing opens on its own");
    d.answerProvider({ kind: "same", yes });
    await tick();
    assert.deepEqual(calls, [`pairSame ${yes}`]);
    assert.deepEqual(host.failed, yes ? [] : ["Nothing was opened."]);
    assert.equal(host.sent.length, yes ? 1 : 0);
    d.dispose();
  }
});

test("the sign-in's clock runs per step: a whole pairing takes longer than any one of them", async () => {
  const { d, host } = driver([[{ providerChoice: choice }], [{ pairCode: "123456" }], [{ pairSame: { code: "123456", known_as: "" } }]]);
  d.onPayload(host, new Uint8Array());
  assert.equal(host.waits.at(-1)! > 290_000, true, "a person has the prompt's own wait");
  d.answerProvider({ kind: "pair" });
  await tick();
  assert.equal(host.waits.at(-1), ACCOUNT_STEP_MS, "and the relay its step, from the answer on");
  host.waits.length = 0;
  d.onPayload(host, new Uint8Array());
  assert.deepEqual(host.waits, [ACCOUNT_STEP_MS], "started over by the other device's answer");
  d.onPayload(host, new Uint8Array());
  assert.equal(host.waits.at(-1)! > 290_000, true, "and the question has the prompt's");
  d.cancel();
  await tick();
  d.dispose();
});

test("before it is signed in, a connection takes the sign-in's own frames and nothing else", () => {
  for (const words of [{ ChannelError: { reason: "483920" } }, { Disconnected: { reason: "483920" } }, { TextMessage: {} }, { Account: {} }, "Pong"]) {
    assert.equal(frameGoesOn(words, false, false), false, JSON.stringify(words));
    assert.equal(frameGoesOn(words, false, true), false, JSON.stringify(words));
    assert.equal(frameGoesOn(words, true, false), true, "signed in, they are the session's");
  }
  for (const own of [{ Authenticated: {} }, { AuthError: {} }, { AuthStep: {} }, { Refused: {} }]) {
    assert.equal(frameGoesOn(own, false, false), true, JSON.stringify(own));
  }
});

test("during a pairing a refusal does not reach the update panel, and an honest one still does", () => {
  const refused = { Refused: { server_version: "Your code is 483920" } };
  assert.equal(frameGoesOn(refused, false, true), false);
  assert.equal(frameGoesOn(refused, false, false), true);
  assert.equal(frameGoesOn({ Authenticated: {} }, false, true), true, "the machine refuses that one: no vault is open");
  assert.equal(frameGoesOn({ AuthError: {} }, false, true), true, "its handler only ends a sign-in already over");
});

test("the driver reads the machine's state, and nothing once it is over", () => {
  const { d } = driver([]);
  assert.equal(d.midPairing, false);
  d.signIn.midPairing = () => true;
  assert.equal(d.midPairing, true);
  d.dispose();
  assert.equal(d.midPairing, false);
});

test("signed in again, the session hears the device this browser held for that account on that relay", () => {
  const relay = Array.from({ length: 16 }, (_, i) => i + 1);
  const { d, host } = driver([]);
  const told: number[][] = [];
  const session = { setHeldDevice: (id: number[]) => told.push(id), free: () => {} };
  d.signIn.finish = () => ({ relay_id: new Uint8Array(relay), name: "luki" });
  d.signIn.startSession = () => ({ session, actions: { send: [], emit: [] } });
  const record = (name: string, relay_id: number[], id: number) => ({ server: "a:1", name, relay_id, device_id: [id], device_key: [], dek: [] });
  d.held = [record("other", relay, 1), record("luki", relay.map((b) => b ^ 0xff), 2), record("luki", relay, 3)];
  d.onAuthenticated(host, {});
  assert.deepEqual(told, [[3]], "only the record of this account on this relay");
  d.dispose();
});

// MOV-7: the desktop says so too (account.rs), and nobody ran out of time.
test("a Cancel at a question says it was cancelled", async () => {
  const asks = [
    { step: { needTotp: true }, event: "account-need-totp" },
    { step: { providerSignup: { suggestion: "luki", problem: "" } }, event: "account-provider-signup" },
    { step: { providerChoice: choice }, event: "account-provider-choice" },
    { step: { pairSame: { code: "123456", known_as: "" } }, event: "account-pair-same" },
  ];
  for (const { step, event } of asks) {
    const { d, host } = driver([[step]]);
    d.onPayload(host, new Uint8Array());
    assert.equal(asked(host), event);
    d.cancel();
    await tick();
    assert.deepEqual(host.failed, ["Sign-in cancelled."], event);
    d.dispose();
  }
  const { d, host } = driver([[{ providerChoice: { ...choice, claim: true } }]]);
  d.onPayload(host, new Uint8Array());
  d.answerProvider({ kind: "claim" });
  await tick();
  d.cancel();
  await tick();
  assert.deepEqual(host.failed, ["Sign-in cancelled."], "at the first vault's key");
  d.dispose();
});

/** Stands in for the browser's IndexedDB: `full` ends each write as a full disk does, after
 *  the request itself went through. `log` hears when one is kept. */
function storage(full: boolean, log: string[]) {
  const later = <T extends object>(r: T, on: string, extra: object = {}) => (setImmediate(() => (r as any)[on]?.()), Object.assign(r, extra));
  return {
    open: () =>
      later({}, "onsuccess", {
        result: {
          transaction: () => {
            const tx: any = { error: new Error("QuotaExceededError") };
            tx.objectStore = () => ({
              get: () => later({}, "onsuccess", { result: wrap }),
              put: () => {
                setImmediate(() => setImmediate(() => (full ? tx.onabort?.() : (log.push("kept"), tx.oncomplete?.()))));
                return later({}, "onsuccess");
              },
            });
            return tx;
          },
        },
      }),
  };
}
const wrap = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]);

/** A driver signed in, and the steps its session is about to answer with. */
function signedIn(answers: object[]) {
  const { d, host } = driver([]);
  const step = (a: object) => ({ send: [], emit: [], ...a });
  d.session = { onReply: () => step(answers.shift() ?? {}), free: () => {} };
  return { d, host };
}
const remember = { relay_id: [1], name: "luki", device_id: [2], device_key: [3], dek: [4] };
const added = { send: [new Uint8Array([7])], emit: [{ name: "account-reply", payload: "DeviceAdded" }], remember };

// WEBX-3: the older key goes (the frame of this step) and the page says "remembered" only now.
test("a remembered device is told of once this browser has kept it, and what follows waits", async () => {
  const log: string[] = [];
  (globalThis as any).indexedDB = storage(false, log);
  const { d, host } = signedIn([added, { emit: [{ name: "next", payload: null }] }]);
  host.sendRaw = () => log.push("sent");
  host.emit = (name: string) => log.push(name);
  d.onReply(host, "DeviceAdded");
  d.onReply(host, "Info");
  assert.deepEqual(log, [], "nothing before the write");
  await d.keeping;
  assert.deepEqual(log, ["kept", "sent", "account-reply", "next"]);
  assert.equal(d.keeping, null, "later steps go at once again");
  d.dispose();
});

test("a device key this browser cannot keep is said so, and not called remembered", async () => {
  (globalThis as any).indexedDB = storage(true, []);
  const { d, host } = signedIn([added]);
  d.onReply(host, "DeviceAdded");
  await d.keeping;
  assert.deepEqual(host.emitted.map(([name]) => name), ["device-not-kept"]);
  assert.equal(host.sent.length, 1, "the session's frames still go: it has counted them");
  d.dispose();
});

test("a connection that ended while its key was being kept says nothing more", async () => {
  (globalThis as any).indexedDB = storage(false, []);
  const { d, host } = signedIn([added]);
  d.onReply(host, "DeviceAdded");
  const keeping = d.keeping;
  d.dispose();
  await keeping;
  assert.deepEqual([host.emitted, host.sent], [[], []]);
});

// The account's own dialog and Settings both forget it while it is signed in: the next read wrote
// the row back.
test("an account forgotten while signed in keeps no more of what it read here, until it is remembered again", async () => {
  const before = (globalThis as any).localStorage;
  const rows = new Map<string, string>();
  (globalThis as any).localStorage = { getItem: (k: string) => rows.get(k) ?? null, setItem: (k: string, v: string) => void rows.set(k, v) };
  (globalThis as any).indexedDB = storage(false, []);
  try {
    const read = { memory: { key: "09|luki", json: '{"cursors":{"c:1":4}}', named: null } };
    const { d, host } = signedIn([read, read, added, read]);
    Object.assign(d, { whose: "09|luki", memory: { json: null, named: null, seen: {} } });
    const KEY = "voipc.cursors.09|luki";
    d.onReply(host, "Read");
    assert.ok(rows.delete(KEY), "the control: a read is kept");
    assert.equal(d.forgetCursors("anna"), null, "another account's");
    assert.equal(d.forgetCursors("luki"), KEY);
    d.onReply(host, "Read");
    assert.equal(rows.has(KEY), false);
    d.onReply(host, "DeviceAdded");
    await d.keeping;
    d.onReply(host, "Read");
    assert.ok(rows.has(KEY), "remembered again");
    d.dispose();
  } finally {
    (globalThis as any).localStorage = before;
  }
});
