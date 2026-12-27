import { test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";
import "../stores/node-stores.mjs";

const { channelsListeners } = await import("./channels.ts");
const { pendingInvites } = await import("../stores/invites.ts");

test("an invite to a room that is gone takes its card with it, and no other's", () => {
  const card = (server: string, channel_id: number) => ({ server, channel_id, channel_name: "Lounge", invited_by: "anna#1234" });
  pendingInvites.set([card("a:9987", 3), card("a:9987", 4), card("b:9987", 3)]);
  channelsListeners["channel-deleted"]("a:9987", { channel_id: 3 });
  assert.deepEqual(get(pendingInvites), [card("a:9987", 4), card("b:9987", 3)]);
});
