import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";
import { invoked, notified } from "../stores/node-stores.mjs";

const { invitesListeners } = await import("./invites.ts");
const { MAX_INVITE_NAME, pendingInvites } = await import("../stores/invites.ts");
const { blocked } = await import("../stores/blocks.ts");
const { blockKey } = await import("../block-rules.ts");
const { setWindowFocused } = await import("../stores/page-shown.ts");

(globalThis as any).__mayNotify = true;
const S = "relay.example:9987";
const settle = () => new Promise((r) => setTimeout(r, 5));
const sounds = () => invoked().filter(([cmd]: any) => cmd === "play_notification_sound").length;
const shown = () => notified().filter(([kind]: any) => kind === "show").map(([, o]: any) => o);

test("an invite to a room rings once, says who and where, and one from a blocked person never", async () => {
  setWindowFocused(false);
  blocked.of(S).set(new Map([[blockKey({ username: "ben#1234" })!, "ben"]]));
  invitesListeners["invite-received"](S, { channel_id: 3, channel_name: "Lounge", invited_by: "ben#1234" });
  await settle();
  assert.equal(sounds(), 0, "blocked");
  assert.deepEqual(shown(), []);

  invitesListeners["invite-received"](S, { channel_id: 3, channel_name: "Lounge", invited_by: "anna#1234" });
  await settle();
  assert.equal(sounds(), 1);
  assert.equal(shown().length, 1);
  assert.match(shown()[0].title, /anna invites you$/);
  assert.equal(shown()[0].body, "#Lounge");

  performance.now = () => 1e9;
  invitesListeners["invite-received"](S, { channel_id: 3, channel_name: "Lounge", invited_by: "anna#1234" });
  await settle();
  assert.equal(sounds(), 1, "the same invite again only refreshes its card");
  assert.equal(get(pendingInvites).length, 1);
});

test("a server's invites stop at five cards, quietly, and leave another server's alone", async () => {
  const other = { server: "home.example:9987", channel_id: 3, channel_name: "Lounge", invited_by: "anna#1234" };
  pendingInvites.set([other]);
  const rung = sounds();
  const said = shown().length;
  let clock = 2e9;
  performance.now = () => clock;
  for (let id = 1; id <= 50; id++) {
    clock += id <= 5 ? 3_000 : 500;
    invitesListeners["invite-received"](S, { channel_id: id, channel_name: "x".repeat(5_000), invited_by: `ben#${id}` });
  }
  await settle();
  const cards = get(pendingInvites);
  assert.deepEqual(cards.map((i) => i.channel_id), [3, 46, 47, 48, 49, 50], "the newest five, and the other server's");
  assert.deepEqual(cards[0], other);
  assert.ok(cards[1].channel_name.length <= MAX_INVITE_NAME + 1);
  assert.equal(sounds() - rung, 5, "one that only pushes another out makes no sound");
  assert.equal(shown().length - said, 5);

  // Five nobody answered do not keep the server silent for good
  clock += 40_000;
  for (const id of [60, 61]) {
    clock += 3_000;
    invitesListeners["invite-received"](S, { channel_id: id, channel_name: "Lounge", invited_by: `dora#${id}` });
  }
  await settle();
  assert.equal(sounds() - rung, 6, "one after a while, and not each");
});

test("one person's many invites push out their own, and somebody else's still rings", async () => {
  pendingInvites.set([]);
  let clock = 3e9;
  performance.now = () => clock;
  const invite = (channel_id: number, invited_by: string) => {
    clock += channel_id <= 6 ? 3_000 : 1_000;
    invitesListeners["invite-received"](S, { channel_id, channel_name: "Lounge", invited_by });
  };
  for (let id = 1; id <= 5; id++) invite(id, "cleo#1234");
  await settle();
  const rung = sounds();
  invite(6, "anna#1234");
  await settle();
  assert.equal(sounds() - rung, 1, "anna's rings");
  for (let id = 7; id <= 20; id++) invite(id, "cleo#1234");
  await settle();
  assert.deepEqual(get(pendingInvites).map((i) => [i.channel_id, i.invited_by]), [
    [6, "anna#1234"], [17, "cleo#1234"], [18, "cleo#1234"], [19, "cleo#1234"], [20, "cleo#1234"],
  ]);
  assert.equal(sounds() - rung, 1, "more of the other make no sound");
});
