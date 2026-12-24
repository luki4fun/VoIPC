import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";
import { invoked, notified } from "../stores/node-stores.mjs";

const { invitesListeners } = await import("./invites.ts");
const { pendingInvites } = await import("../stores/invites.ts");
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
