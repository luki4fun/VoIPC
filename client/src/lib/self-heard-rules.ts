// Whether the call hears something from our own microphone right now.

import type { VoiceMode } from "./stores/voice.js";

/** The level that counts as sound where no threshold decides what is sent (push to talk, always
 *  on): above a quiet room, below quiet speech. A dead microphone stays under it. */
export const SOUND_DB = -50;

/** How long the light stays on past the last sound: the gaps between words. */
export const HOLD_MS = 300;

/** The level our voice has to reach: voice activation sends from its threshold on. */
export const heardFrom = (mode: VoiceMode, thresholdDb: number) => (mode === "vad" ? thresholdDb : SOUND_DB);

/** One reading: when the microphone last had sound, and whether that still lights us up. */
export function heardNow(
  levelDb: number,
  fromDb: number,
  lastSound: number,
  now: number,
): { heard: boolean; lastSound: number } {
  const last = levelDb >= fromDb ? now : lastSound;
  return { heard: now - last <= HOLD_MS, lastSound: last };
}
