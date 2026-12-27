// The talk button's word when nobody hears us: a gate, a moderator's hold, and back at once.

import assert from "node:assert/strict";
import { test } from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { unheard } = await import("./unheard.ts");
const { listenOnly } = await import("./channel-ui.ts");
const { channels, voice } = await import("./channels.ts");
const { restrictions } = await import("./restrictions.ts");
const { userId } = await import("./connection.ts");

test("listening only is said, and speech granted during the call gives the button back", () => {
  const server = "a:1";
  voice.set({ server, channelId: 3 } as never);
  userId.of(server).set(7);
  channels.of(server).set([{ channel_id: 3, name: "stage" } as never]);
  assert.equal(get(unheard), null);
  listenOnly.of(server).set(new Set([3]));
  assert.equal(get(unheard)?.label, "You can only listen here");
  listenOnly.of(server).set(new Set());
  assert.equal(get(unheard), null);
  restrictions.of(server).set(new Map([[7, { voice: true } as never]]));
  assert.equal(get(unheard)?.label, "Nobody hears you");
});
