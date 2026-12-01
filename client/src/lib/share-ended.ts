// Why a screen share we were watching ended, in words (W-3). The relay names it by a code
// (`StoppedWatchingScreenShare` in crates/voipc-server session.rs and state.rs), the
// browser backend adds one of its own (web/backend/video.ts), and the toast used to show
// the code itself: "Screen share ended: sharer_stopped".

const WORDS: Record<string, string> = {
  // The sharer pressed Stop
  sharer_stopped: "the sharer stopped sharing",
  // The sharer left the channel, was moved or kicked out of it, went offline, or the
  // channel itself went away: the relay sends the same code for all of them
  sharer_left: "the sharer is no longer in the channel",
  // The edge server that carried it to us went away, and no other could take us
  edge_lost: "the server that carried it to you went away",
  // No decoder here plays the share's codec (the browser backend, after its own error toast)
  unsupported: "this device cannot play it",
};

/** The toast for a watch that ended, or null for one we ended ourselves. A code this app
 *  does not know yet (a newer relay's) reads as its words, not as a code. */
export function shareEndedLine(reason: string): string | null {
  if (reason === "requested") return null;
  const words = WORDS[reason] ?? (/^[a-z0-9_]+$/.test(reason) ? reason.replace(/_/g, " ") : reason);
  return `Screen share ended: ${words}`;
}
