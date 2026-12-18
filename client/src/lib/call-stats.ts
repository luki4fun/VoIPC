// The call's numbers for the stats panel (1.15 T5.1): what this device counted of the call
// it is in, on every host alike (commands.rs `CallStats` on the desktop and Android,
// web/backend/call-stats.ts in the browser). Counts only, all local: nothing here is sent.

/** The call's numbers as `get_call_stats` returns them: counts since the connection was
 *  made, then a few figures of now. */
export interface CallStats {
  /** Voice frames played: decoded, rebuilt, or concealed. */
  frames: number;
  /** Of those, frames whose own packet the network lost. */
  network_lost: number;
  /** Lost frames rebuilt from the next packet's in-band FEC. */
  fec: number;
  /** Lost frames rebuilt from a later packet's DRED (never in a browser). */
  dred: number;
  /** Lost frames concealed (Opus PLC), stalls not included. */
  plc: number;
  /** Frames concealed while a late packet was not here yet. */
  stall: number;
  /** Stalls that ran past the bridge; null where it is not counted (the browser). */
  rebuffers: number | null;
  /** Times the playback device ran short; null where the browser does not say. */
  underruns: number | null;
  /** The deepest voice lane's jitter buffer target now, in milliseconds. */
  jitter_ms: number;
  /** Our voice lost on the way to the server, percent; null without a recent summary
   *  (an older relay, or we are not talking). */
  uplink_percent: number | null;
  /** The same summary's listeners of our voice, and of those the lossy ones. */
  listeners: number | null;
  lossy_listeners: number | null;
}

/** The counts of the call in progress: `now` less what they were when it started (`base`).
 *  A count below its base belongs to a new connection, and is shown whole. The figures of
 *  now (jitter, the relay's summary) are taken as they are. */
export function sinceJoin(now: CallStats, base: CallStats | null): CallStats {
  if (!base) return now;
  const less = (a: number, b: number) => (a >= b ? a - b : a);
  const lessOrNull = (a: number | null, b: number | null) => (a === null ? null : less(a, b ?? 0));
  return {
    ...now,
    frames: less(now.frames, base.frames),
    network_lost: less(now.network_lost, base.network_lost),
    fec: less(now.fec, base.fec),
    dred: less(now.dred, base.dred),
    plc: less(now.plc, base.plc),
    stall: less(now.stall, base.stall),
    rebuffers: lessOrNull(now.rebuffers, base.rebuffers),
    underruns: lessOrNull(now.underruns, base.underruns),
  };
}

/** Percent of `part` in `whole`, one decimal, for the panel. */
export function percentOf(part: number, whole: number): string {
  return whole > 0 ? ((part / whole) * 100).toFixed(1) : "0.0";
}
