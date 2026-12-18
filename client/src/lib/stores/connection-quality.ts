// The call's quality over a rolling two-second window, for the connection bars.
//
// The colour is what a listener hears: voice frames the jitter buffer had to
// conceal (Opus PLC, and the frames that bridge a packet not here yet). A frame
// the next packet's FEC rebuilt is not a hole, and a single concealed frame in a
// window is never a colour of its own: until 1.15.0 every recovered frame
// counted as lost, so the bars turned yellow at 1 % of scattered loss with
// nothing audible missing, and red at 3 %. Screen-share audio is not the call
// and is not counted. The network's loss is shown beside the colour as a
// number: voice frames whose packet never came, rebuilt or not.
//
// Lived in StatusBar until the modern layout needed the same figure in its
// voice panel; polling it twice would have been two intervals asking the same
// backend the same question and computing two different answers from
// interleaved samples.

import { derived, writable, type Readable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";

import { voiceServer } from "./channels.js";
import { connectionState } from "./connection.js";

const POLL_MS = 2000;

/** More concealed frames than this in a window before the bars change colour
 *  at all: one frame is 20 ms, and one in a 2 s window is never heard as damage. */
export const QUIET_CONCEALED_FRAMES = 1;
/** Share of a window's voice frames concealed from which the bars turn yellow, and red. */
export const WARN_CONCEALED_PERCENT = 1;
export const BAD_CONCEALED_PERCENT = 5;

/** One poll window of the voice lanes' counts (see `get_voice_stats`). */
export interface VoiceWindow {
  /** Voice frames played: decoded, rebuilt from FEC, or concealed. */
  frames: number;
  /** Of those, concealed: heard as a repair. */
  concealed: number;
  /** Of those, frames whose packet the network lost, rebuilt or not. */
  networkLost: number;
}

export type Quality = "good" | "warn" | "bad";

/** The colour of one window: by concealed frames, past a single one. */
export function judgeWindow(w: VoiceWindow): Quality {
  if (w.frames <= 0 || w.concealed <= QUIET_CONCEALED_FRAMES) return "good";
  const pct = (w.concealed / w.frames) * 100;
  return pct >= BAD_CONCEALED_PERCENT ? "bad" : pct >= WARN_CONCEALED_PERCENT ? "warn" : "good";
}

/** The network's loss in a window, in whole percent (shown as a number). */
export function networkLossOf(w: VoiceWindow): number {
  return w.frames > 0 ? Math.round((w.networkLost / w.frames) * 100) : 0;
}

/** The voice lanes' counts of the last window: what the colour is made of. */
export const voiceWindow = writable<VoiceWindow>({ frames: 0, concealed: 0, networkLost: 0 });

/** Voice packets the network lost on their way to us, last window, percent. */
export const lossPercent: Readable<number> = derived(voiceWindow, networkLossOf);

/** Our own voice lost on the way to the server, percent: the relay's count
 *  (`VoiceLossSummary`, protocol 27, once a second while we talk), which older relays
 *  never send. Null while no count came lately: nothing is shown rather than a number
 *  this end cannot know. */
export const uplinkLossPercent = writable<number | null>(null);

/** Buckets the bars colour themselves by. */
export const quality: Readable<Quality> = derived(voiceWindow, judgeWindow);

let interval: ReturnType<typeof setInterval> | null = null;
/** The last poll's cumulative voice counts [frames, concealed, networkLost]. */
let last: [number, number, number] = [0, 0, 0];

/** The server carrying voice, while it is connected; null otherwise. The loss
 *  is the call's, wherever the user is looking. */
const voiceConnection: Readable<string | null> = derived(
  [voiceServer, connectionState.at(voiceServer)],
  ([$server, $state]) => ($state === "connected" ? $server : null),
);

voiceConnection.subscribe(($server) => {
  if (interval) {
    clearInterval(interval);
    interval = null;
    voiceWindow.set({ frames: 0, concealed: 0, networkLost: 0 });
    uplinkLossPercent.set(null);
  }
  if ($server === null) return;
  // Counters are per connection; a reconnect or a move to another server
  // starts from other totals, and carrying the old ones over would report one
  // enormous loss spike. The first tick only takes the baseline.
  let primed = false;
  interval = setInterval(() => {
    // [played, lost] of every lane (the self-test's), then the voice lanes'
    // [frames, concealed, networkLost], then the uplink figure (null: none lately)
    invoke<[number, number, number, number, number, (number | null)?]>("get_voice_stats")
      .then(([, , frames, hidden, netLost, uplink]) => {
        uplinkLossPercent.set(uplink ?? null);
        const now: [number, number, number] = [frames, hidden, netLost];
        const [f0, c0, n0] = last;
        last = now;
        if (!primed) {
          primed = true;
          return;
        }
        voiceWindow.set({ frames: frames - f0, concealed: hidden - c0, networkLost: netLost - n0 });
      })
      .catch(() => {});
  }, POLL_MS);
});
