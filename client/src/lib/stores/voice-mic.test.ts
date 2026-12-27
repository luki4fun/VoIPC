// A microphone lost or refused in the middle of a call, as the backend tells it: what the page
// then says of it, and when it stops the transmission (stores/voice.ts).

import { beforeEach, test } from "node:test";
import assert from "node:assert/strict";
import { get } from "svelte/store";

const { invoked } = await import("./node-stores.mjs");
const { deviceTrouble, setVoiceMode, startTransmit, stopTransmit, voiceMode } = await import("./voice.ts");
const { pickInput } = await import("./audio-devices.ts");
const { micFailed, micSeatChanged, tryMicAgain } = await import("./mic-failed.ts");
const { voice } = await import("./channels.ts");
const { isTransmitting } = await import("./connection.ts");
const { notifications } = await import("./notifications.ts");

const lost = { device: "mic", error: "The microphone stopped", retrying: true } as const;
const refused = { device: "mic", error: "Microphone access denied", retrying: false } as const;

beforeEach(async () => {
  (globalThis as any).__WEB__ = true;
  await stopTransmit();
  tryMicAgain();
  voice.set({ server: "voice.example:9987", channelId: 3 });
  invoked().length = 0;
});

test("the permission taken back in a call: refused, and the transmission ends", async () => {
  voiceMode.set("vad");
  await startTransmit();
  deviceTrouble(lost);
  assert.equal(get(micFailed)?.why, "lost");
  const seen: unknown[] = [];
  const off = isTransmitting.subscribe((on) => seen.push([on, get(micFailed)?.why]));
  deviceTrouble(refused);
  await new Promise((r) => setImmediate(r));
  off();
  assert.deepEqual(seen, [[true, "lost"], [false, "refused"]], "never free to be opened again at once");
  assert.equal(get(notifications).at(-1)?.action?.label, "Try again");
});

test("lost, and still lost in the next room; over with the call", async () => {
  voiceMode.set("always_on");
  await startTransmit();
  deviceTrouble(lost);
  voice.set({ server: "voice.example:9987", channelId: 4 });
  micSeatChanged();
  assert.equal(get(micFailed)?.why, "lost", "the backend has said it once and does not again");
  voice.set({ server: "other.example:9987", channelId: 1 });
  micSeatChanged();
  assert.equal(get(micFailed), null, "its capture ended with the call");
});

test("a start the browser refused is not stopped: there is nothing open", async () => {
  voiceMode.set("vad");
  deviceTrouble(refused);
  assert.equal(get(micFailed), null, "the start's own rejection says it");
  assert.equal(invoked().length, 0);
});

test("push to talk: a release ends the opening again, and the next press starts afresh", async () => {
  voiceMode.set("ptt");
  await startTransmit();
  deviceTrouble(lost);
  await stopTransmit();
  assert.equal(get(micFailed), null, "nothing would say that it is back");
});

test("push to talk on the desktop: the microphone is held between presses, so it is still lost", async () => {
  (globalThis as any).__WEB__ = false;
  voiceMode.set("ptt");
  await startTransmit();
  deviceTrouble(lost);
  await stopTransmit();
  assert.equal(get(micFailed)?.why, "lost");
});

test("lost, then changed to push to talk on the desktop: it is held on, so it is still lost", async () => {
  (globalThis as any).__WEB__ = false;
  voiceMode.set("always_on");
  await startTransmit();
  deviceTrouble(lost);
  await setVoiceMode("ptt");
  assert.equal(get(micFailed)?.why, "lost", "the backend has said it once and does not again");
});

test("another microphone that fails as it is picked: its trouble stays told", async () => {
  voiceMode.set("always_on");
  await startTransmit();
  deviceTrouble(lost);
  // As the browser's backend does: the event comes before the command's answer
  (globalThis as any).__answer = (command: string) => (command === "set_input_device" ? deviceTrouble(lost) : undefined);
  try {
    await pickInput("USB Headset");
  } finally {
    (globalThis as any).__answer = undefined;
  }
  assert.equal(get(micFailed)?.why, "lost");
  assert.ok(get(notifications).some((n) => n.message.includes("icrophone")));
});
