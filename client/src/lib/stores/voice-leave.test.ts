// A-2: Leave ends the call on screen at once. The backend closes the microphone and the
// speakers before the relay answers (dive 6 F10); the voice panel ("Voice connected
// Lounge") and the phone's call notification (App.svelte stops VoiceService when `voice` is
// null) waited for the relay's answer, and stayed for good when none came.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { get } from "svelte/store";

const { invoked } = await import("./node-stores.mjs");
const { leaveVoice } = await import("./voice.ts");
const { voice } = await import("./channels.ts");
const { notifications } = await import("./notifications.ts");

const S = "voice.example:9987";

function setup(answer: (command: string, args: any) => unknown = () => undefined) {
  (globalThis as any).__answer = answer;
  voice.set({ server: S, channelId: 3 });
  invoked().length = 0;
}

test("Leave ends the call on screen without waiting for the relay's answer", async () => {
  setup();
  await leaveVoice();
  // No user-list for the lobby has come (a relay that does not answer)
  assert.equal(get(voice), null, "the voice panel and the call notification stay up");
  const joins = invoked().filter(([c]: [string]) => c === "join_channel");
  assert.deepEqual(joins, [["join_channel", { server: S, channelId: 0, password: null }]]);
  // The channel-switch cue the lobby's answer used to play, now that it ends no call
  assert.ok(
    invoked().some(([c, a]: [string, any]) => c === "play_notification_sound" && a.name === "channel_switch"),
    JSON.stringify(invoked()),
  );
});

test("a leave the backend could not send keeps the call on screen", async () => {
  setup((command) => (command === "join_channel" ? Promise.reject("not connected") : undefined));
  const before = get(notifications).length;
  await leaveVoice();
  assert.deepEqual(get(voice), { server: S, channelId: 3 });
  assert.ok(get(notifications).length > before, "the failure is said");
});

test("a call that moved while the leave was on its way is not ended by it", async () => {
  // The next seat, confirmed before the leave's invoke came back
  setup((command) => {
    if (command === "join_channel") voice.set({ server: S, channelId: 5 });
    return undefined;
  });
  await leaveVoice();
  assert.deepEqual(get(voice), { server: S, channelId: 5 });
});

test("the call notification and the voice panel go with the call", () => {
  // What A-2 is about on screen: both read `voice`, so a leave that clears it ends both
  const app = readFileSync(join(import.meta.dirname, "../../App.svelte"), "utf8");
  assert.match(app, /const voiceServiceName = \$derived\(\s*\$voiceState === "connected" && \$voice !== null/);
  const panel = readFileSync(join(import.meta.dirname, "../components/modern/VoicePanel.svelte"), "utf8");
  assert.match(panel, /const inVoice = \$derived\(\$voiceState === "connected" && \$voiceServer !== null\)/);
});
