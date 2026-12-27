import assert from "node:assert/strict";
import test from "node:test";
import { get } from "svelte/store";

await import("./node-stores.mjs");
const { followOwnVoice, selfHeard } = await import("./self-heard.ts");
const { isMuted, isTransmitting, userId } = await import("./connection.ts");
const { speakingUsers } = await import("./users.ts");
const { voice } = await import("./channels.ts");
const { audioLevel, voiceMode } = await import("./voice.ts");

/** The next readings have come and been judged. */
const read = () => new Promise((r) => setTimeout(r, 200));

test("our own light follows the sound of an open microphone, in every mode", async () => {
  let level = -20;
  (globalThis as { __answer?: unknown }).__answer = (command: string) => (command === "get_audio_level" ? level : undefined);
  const id = 7;
  userId.of("voice.example:9987").set(id);
  voice.set({ server: "voice.example:9987", channelId: 3 });
  const stop = followOwnVoice();
  try {
    for (const mode of ["ptt", "vad", "always_on"] as const) {
      voiceMode.set(mode);
      level = -20;
      await read();
      assert.equal(get(selfHeard), false, `${mode}: closed`);
      isTransmitting.set(true);
      await read();
      assert.equal(get(selfHeard), true, `${mode}: talking`);
      assert.ok(get(speakingUsers).has(id));
      isMuted.set(true);
      assert.equal(get(selfHeard), false, `${mode}: muted`);
      assert.ok(!get(speakingUsers).has(id));
      assert.equal(get(audioLevel), -96);
      isMuted.set(false);
      isTransmitting.set(false);
    }
    // Open, and nothing comes from it: a dead microphone stays dark
    level = -96;
    isTransmitting.set(true);
    await read();
    assert.equal(get(selfHeard), false);
  } finally {
    isTransmitting.set(false);
    stop();
  }
});
