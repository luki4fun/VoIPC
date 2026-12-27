// A pressed Download belongs to files.ts, not to the card it was pressed on.

import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { get } from "svelte/store";
import { invoked } from "./stores/node-stores.mjs";

const { cancelFile, downloadFile, downloads, fetchFile } = await import("./files.ts");
const { loadKey } = await import("./file-rules.ts");
const { notifications } = await import("./stores/notifications.ts");

const S = "relay.example:9987";
const clip = { hash: "h1", key: "k1", size: 3, name: "clip.mp4" };
const conv = { channel: 7 };

/** What the backend's `fetch_file` waits for. */
let answer: { bytes: (b: ArrayBuffer) => void; fail: (why: string) => void };
(globalThis as any).__answer = (command: string) =>
  command === "fetch_file" ? new Promise((ok, no) => (answer = { bytes: ok, fail: no })) : command === "save_file" ? "/home/me/clip.mp4" : null;

/** The card the button is on: what it was handed, and whether it is still there. */
function card() {
  const seen = { here: true, bytes: [] as Uint8Array[], errors: [] as string[] };
  return {
    seen,
    here: () => seen.here,
    loaded: async (b: Uint8Array) => void seen.bytes.push(b),
    failed: (why: string) => void seen.errors.push(why),
  };
}
const saves = () => invoked().filter((i: any) => i[0] === "save_file");
const cancels = () => invoked().filter((i: any) => i[0] === "cancel_file");
beforeEach(() => {
  invoked().length = 0;
  notifications.set([]);
});

test("a download goes on and is saved when its card is gone, and another card of the file sees it", async () => {
  const c = card();
  const done = downloadFile(S, conv, clip, c);
  const op = get(downloads).get(loadKey(S, clip));
  assert.ok(op, "what a card made anew for the file shows and cancels");
  c.seen.here = false;
  answer.bytes(new Uint8Array([1, 2, 3]).buffer);
  await done;
  assert.equal(cancels().length, 0);
  assert.equal(saves().length, 1);
  assert.deepEqual(c.seen.bytes, [], "nothing is drawn in a card that is gone");
  assert.equal(get(downloads).size, 0);
});

test("a card still there is handed the bytes before the save asks where", async () => {
  const c = card();
  const done = downloadFile(S, conv, clip, { ...c, loaded: async (b) => void (assert.equal(saves().length, 0), c.seen.bytes.push(b)) });
  answer.bytes(new Uint8Array([1, 2, 3]).buffer);
  await done;
  assert.equal(c.seen.bytes.length, 1);
  assert.equal(saves().length, 1);
});

test("a failure is said in its card, and where the card is gone in a toast", async () => {
  const c = card();
  let done = downloadFile(S, conv, clip, c);
  answer.fail("Nobody online has this file");
  await done;
  assert.deepEqual(c.seen.errors, ["Nobody online has this file"]);
  assert.deepEqual(get(notifications), []);

  done = downloadFile(S, conv, clip, c);
  c.seen.here = false;
  answer.fail("Nobody online has this file");
  await done;
  const [toast] = get(notifications);
  assert.equal(toast.message, "clip.mp4 was not downloaded: Nobody online has this file");
  assert.equal(toast.report, false, "no fault of the app's");
});

test("a cancelled one says nothing", async () => {
  const c = card();
  const done = downloadFile(S, conv, clip, c);
  c.seen.here = false;
  answer.fail("cancelled");
  await done;
  assert.deepEqual([c.seen.errors, get(notifications), saves()], [[], [], []]);
});

const fetches = () => invoked().filter((i: any) => i[0] === "fetch_file");
const tick = () => new Promise((r) => setTimeout(r, 0));

test("a download that shares another card's load goes on when that card takes its load away", async () => {
  const load = fetchFile(S, conv, clip, "their load").catch(String);
  const c = card();
  const done = downloadFile(S, conv, clip, c);
  assert.equal(fetches().length, 1, "one fetch for both");
  answer.fail("cancelled"); // The other card went
  assert.equal(await load, "cancelled");
  await tick();
  assert.equal(fetches().length, 2, "now under its own name");
  answer.bytes(new Uint8Array([1, 2, 3]).buffer);
  await done;
  assert.equal(saves().length, 1);
  assert.deepEqual(c.seen.errors, []);
});

test("cancelled while it shares another card's load, it saves nothing and leaves that load alone", async () => {
  const load = fetchFile(S, conv, clip, "their load");
  const c = card();
  const done = downloadFile(S, conv, clip, c);
  await cancelFile(get(downloads).get(loadKey(S, clip))!);
  assert.equal(get(downloads).size, 0, "the card is back at once");
  answer.bytes(new Uint8Array([1, 2, 3]).buffer);
  await done;
  assert.equal((await load).length, 3);
  assert.deepEqual([c.seen.bytes, c.seen.errors, saves()], [[], [], []]);
});
