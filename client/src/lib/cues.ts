// The built-in tone of each notification event: what plays while no sound file is chosen for it.
// The one table; each host makes the sound of it itself (`tones.rs`, `Tones.kt`, and the
// browser's `web/backend/sounds.ts`).

import type { SoundSettings } from "./stores/settings.js";

/** One note, about 120 ms: its pitch in Hz, and when it starts in ms. */
export type Note = [hz: number, at: number];

export const CUES: Record<keyof SoundSettings, Note[]> = {
  channel_switch: [[660, 0], [880, 90]],
  user_joined: [[523, 0], [784, 110]],
  user_left: [[784, 0], [523, 110]],
  disconnected: [[440, 0], [330, 140], [220, 280]],
  direct_message: [[880, 0], [1175, 80]],
  channel_message: [[988, 0]],
  poke: [[1047, 0], [1047, 140], [1319, 280]],
};
