// The uplink figure (1.15.0): our own voice lost on the way to the server, as the relay
// counts it in `VoiceLossSummary` (protocol 27), sent once a second while we talk. The
// desktop's twin is `VoiceQuality::uplink_percent` in network.rs.

/** How long the figure stands after the relay's last summary: then nothing is shown
 *  rather than an old number (network.rs `UPLINK_FIGURE_MS`). */
export const UPLINK_FIGURE_MS = 3000;

/** Our voice lost on the way to the server, whole percent, from the relay's last summary
 *  (`permille`, which came at `at`); null when none came lately (an older relay, or we are
 *  not talking). */
export function uplinkPercent(permille: number, at: number | null, now: number): number | null {
  if (at === null || now - at >= UPLINK_FIGURE_MS) return null;
  return Math.floor((permille + 5) / 10);
}
