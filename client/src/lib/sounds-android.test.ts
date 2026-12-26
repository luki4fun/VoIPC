import { test } from "node:test";
import assert from "node:assert/strict";

// Which host this is, is read once, at import
Object.defineProperty(globalThis, "navigator", { value: { userAgent: "Linux; Android 14; wv" }, configurable: true });
const { invoked } = await import("./stores/node-stores.mjs");
const { playChannelMessageSound, playDirectMessageSound, playPokeSound, playUserJoinedSound, playUserLeftSound } = await import("./sounds.ts");
const { CUES } = await import("./cues.ts");
const { soundSettings, defaultSoundSettings } = await import("./stores/settings.ts");
const { setWindowFocused } = await import("./stores/page-shown.ts");

test("on Android the activity makes the tones, and a message's only while the app is in front", () => {
  const played: unknown[] = [];
  (globalThis as any).__VoIPC = { playTone: (notes: string) => played.push(JSON.parse(notes)) };
  soundSettings.set({ ...defaultSoundSettings(), user_left: { enabled: false, path: null } });

  playUserJoinedSound();
  playUserLeftSound();
  playDirectMessageSound();
  assert.deepEqual(played, [CUES.user_joined, CUES.direct_message], "one switched off stays silent");

  setWindowFocused(false);
  playPokeSound();
  assert.equal(played.length, 2, "its system notification has a sound of its own");
  // In a channel only what is for us brings a notification
  playChannelMessageSound(true);
  assert.equal(played.length, 2, "a mention's notification has a sound too");
  playChannelMessageSound(false);
  assert.deepEqual(played.at(-1), CUES.channel_message, "any other message has the tone alone");
  assert.equal(played.length, 3);
  assert.deepEqual(invoked(), [], "nothing for the Rust side to play");
});
