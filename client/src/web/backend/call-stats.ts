// The call's numbers for the stats panel (1.15 T5.1), the browser's twin of commands.rs
// `CallStats`: what the mixer worklet counted, the relay's last summary of our voice, and the
// browser's own playback underruns where it reports them. Counts on this device only; nothing
// here goes on the wire.

import type { CallStats } from "./types";

/** The worklet's voice counts: [frames, concealed, network-lost, FEC-rebuilt, stall]. */
export type VoiceCounts = [number, number, number, number, number];

/** Times the browser's audio output ran dry since the context was made, where it says:
 *  `AudioContext.playbackStats.underrunEvents` (Chromium), else the older
 *  `playoutStats.fallbackFramesEvents`; null in a browser that reports neither. */
export function playbackUnderruns(ctx: unknown): number | null {
  const c = ctx as {
    playbackStats?: { underrunEvents?: unknown };
    playoutStats?: { fallbackFramesEvents?: unknown };
  } | null;
  try {
    const now = c?.playbackStats?.underrunEvents;
    if (typeof now === "number" && Number.isFinite(now) && now >= 0) return now;
    const old = c?.playoutStats?.fallbackFramesEvents;
    if (typeof old === "number" && Number.isFinite(old) && old >= 0) return old;
  } catch {
    // a getter that throws is a browser without the numbers
  }
  return null;
}

/** The stats panel's numbers from the worklet's counts. The browser decodes no DRED and its
 *  worklet has no re-buffer count: those read 0 and null. */
export function callStatsOf(
  counts: VoiceCounts,
  jitterFrames: number,
  uplinkPercent: number | null,
  listeners: [number, number] | null,
  underruns: number | null,
): CallStats {
  const [frames, concealed, networkLost, fec, stall] = counts;
  const stalls = Math.min(stall, concealed);
  return {
    frames,
    network_lost: networkLost,
    fec,
    dred: 0,
    plc: concealed - stalls,
    stall: stalls,
    rebuffers: null,
    underruns,
    jitter_ms: jitterFrames * 20,
    uplink_percent: uplinkPercent,
    listeners: uplinkPercent === null || !listeners ? null : listeners[0],
    lossy_listeners: uplinkPercent === null || !listeners ? null : listeners[1],
  };
}
