import { test } from "node:test";
import assert from "node:assert/strict";
import { invoked } from "./stores/node-stores.mjs";

const { playDirectMessageSound, previewTone } = await import("./sounds.ts");
const { CUES } = await import("./cues.ts");

test("an event's tone goes along for the backend to play, at most once a second", async () => {
  let clock = 5000;
  performance.now = () => clock;
  playDirectMessageSound();
  playDirectMessageSound();
  assert.deepEqual(invoked(), [["play_notification_sound", { name: "direct_message", tone: CUES.direct_message }]]);
  clock += 1000;
  playDirectMessageSound();
  assert.equal(invoked().length, 2);
  await previewTone("poke");
  assert.deepEqual(invoked()[2], ["preview_tone", { tone: CUES.poke }]);
});
