// A post slow mode counts tells its sender at once (chat-send.ts `onSlowPost`): the composer's
// countdown starts then, before the backend answers, as it did when the composer sent it itself.

import { test } from "node:test";
import assert from "node:assert/strict";
import type { ChannelInfo } from "../types.js";

const { invoked } = await import("./node-stores.mjs");
const { sendTo } = await import("./chat-send.ts");
const { channels } = await import("./channels.ts");
const { lastPostAt } = await import("./channel-ui.ts");

const ch = (id: number, slow: number): ChannelInfo =>
  ({ channel_id: id, name: `c${id}`, text: true, slow_mode_secs: slow }) as unknown as ChannelInfo;

const sends = () => (invoked() as [string, unknown][]).filter(([c]) => c === "send_channel_message").length;

test("a post into slow mode is noted and told once; elsewhere nothing is told", async () => {
  const server = "chat-send-test:1";
  channels.of(server).set([ch(1, 30), ch(2, 0)]);
  let told = 0;
  const onSlowPost = () => told++;

  const before = sends();
  assert.equal(await sendTo({ server, channelId: 1 }, "hi", null, null, undefined, { onSlowPost }), true);
  assert.equal(told, 1, "slow mode counted the post");
  assert.ok(lastPostAt(server, 1) !== undefined, "and noted when");
  assert.equal(sends(), before + 1, "and it went");

  assert.equal(await sendTo({ server, channelId: 2 }, "hi", null, null, undefined, { onSlowPost }), true);
  assert.equal(told, 1, "no slow mode: nothing told");
  assert.equal(lastPostAt(server, 2), undefined);

  // The hook is the caller's: without one the post still goes, and is still noted
  assert.equal(await sendTo({ server, channelId: 1 }, "again", null, null), true);
  assert.equal(sends(), before + 3);
});
