// The phone's side of voice.ts: muted by a phone call, the word about it waits for the person;
// the talk button takes a mute and a deafen off in one press; and the volume key and Android's
// other calls into the page (platform.ts) talk only where a press is what talks.

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

// The Android app: read once, at import
Object.defineProperty(globalThis, "navigator", { value: { userAgent: "Linux; Android 14; wv" }, configurable: true });
const listening = { addEventListener() {}, removeEventListener() {} };
Object.assign(globalThis, { window: globalThis, ...listening });
(globalThis as any).document = { hidden: false, visibilityState: "visible", hasFocus: () => true, ...listening };
const modes: boolean[] = [];
(globalThis as any).__VoIPC = { setPushToTalk: (on: boolean) => modes.push(on) };

const { invoked } = await import("./node-stores.mjs");
const { leaveVoice, muteForPhoneCall, toggleMute, unsilence, voiceMode } = await import("./voice.ts");
const { voice } = await import("./channels.ts");
const { isDeafened, isMuted, isTransmitting } = await import("./connection.ts");
const { notifications } = await import("./notifications.ts");
await import("./platform.ts");

const shell = globalThis as any as { __voipc_ptt_press(): void; __voipc_ptt_release(): void };
const settled = () => new Promise((r) => setTimeout(r, 5));
const said = () => get(notifications).filter((n) => /^Muted for the phone call/.test(n.message));

let deafened = false;
beforeEach(() => {
  (globalThis as any).__answer = (command: string, args: any) => {
    if (command === "set_mute") return args.muted;
    if (command === "toggle_mute") return !get(isMuted);
    if (command === "toggle_deafen") return (deafened = !deafened);
  };
  deafened = false;
  isMuted.set(false);
  isDeafened.set(false);
  isTransmitting.set(false);
  voiceMode.set("ptt");
  voice.set({ server: "voice.example:9987", channelId: 3 });
  notifications.set([]);
  invoked().length = 0;
});

test("muted for a phone call: said until the person unmutes", async () => {
  await muteForPhoneCall();
  assert.equal(said().length, 1);
  assert.equal(said()[0].sticky, true, "they are on the phone while it comes");
  // The next call while still muted says nothing new
  await muteForPhoneCall();
  assert.equal(said().length, 1);
  await toggleMute();
  assert.equal(said().length, 0);
});

test("and gone with a call that is left, not with one that drops", async () => {
  await muteForPhoneCall();
  voice.set(null);
  assert.equal(said().length, 1, "a phone call often cuts the mobile data, and back in the room we are muted still");
  voice.set({ server: "voice.example:9987", channelId: 3 });
  await leaveVoice();
  assert.equal(said().length, 0);
});

test("the talk button takes a mute and a deafen off, and opens no microphone", async () => {
  isMuted.set(true);
  await unsilence();
  assert.equal(get(isMuted), false);
  isMuted.set(true);
  isDeafened.set(true);
  deafened = true;
  await unsilence();
  assert.deepEqual([get(isMuted), get(isDeafened)], [false, false]);
  assert.equal(get(isTransmitting), false);
  assert.ok(!invoked().some(([c]: [string]) => c === "start_transmit"));
});

test("the volume key talks in push to talk, and touches nothing in the other modes", async () => {
  shell.__voipc_ptt_press();
  await settled();
  assert.equal(get(isTransmitting), true);
  shell.__voipc_ptt_release();
  await settled();
  assert.equal(get(isTransmitting), false);
  voiceMode.set("vad");
  isTransmitting.set(true);
  shell.__voipc_ptt_release();
  await settled();
  assert.equal(get(isTransmitting), true, "voice activation had it open");
});

test("the shell is told whether a press talks, at start and at each change", () => {
  modes.length = 0;
  voiceMode.set("always_on");
  voiceMode.set("ptt");
  assert.deepEqual(modes, [false, true]);
});
