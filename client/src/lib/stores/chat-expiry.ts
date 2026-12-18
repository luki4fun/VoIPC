// Messages with a destruction timer go when their moment comes: one sweep for the whole app.

import { dropExpired } from "../chat-rules.js";
import { channelMessages, dmMessages } from "./chat-state.js";
import { scheduleSave } from "./chat-save.js";

// ---------------------------------------------------------------------------
// Destruction timers
// ---------------------------------------------------------------------------

/**
 * How often the app looks for messages whose timer has run out.
 *
 * Not a timer per message: a channel of five hundred messages would be five
 * hundred timeouts, and the deadline is an absolute moment anyway, so a sweep
 * that compares it against the clock says the same thing. Ten seconds is under
 * what anybody reads as "it is still there".
 */
const SWEEP_INTERVAL_MS = 10_000;

/**
 * Drop every message that has come due, from every conversation.
 *
 * Exported so a test can run one sweep without waiting for the interval.
 * Returns how many went, which is also what decides whether to save: a sweep
 * that finds nothing must not rewrite the whole archive every ten seconds.
 */
export function sweepExpired(now = Date.now()): number {
  let dropped = 0;
  const prune = (store: typeof channelMessages) => {
    store.update((map) => {
      let changed = false;
      const next = new Map(map);
      for (const [key, msgs] of map) {
        const live = dropExpired(msgs, now);
        if (live === msgs) continue;
        dropped += msgs.length - live.length;
        changed = true;
        if (live.length > 0) next.set(key, live);
        else next.delete(key);
      }
      return changed ? next : map;
    });
  };
  prune(channelMessages);
  prune(dmMessages);
  if (dropped > 0) scheduleSave();
  return dropped;
}

let sweepTimer: ReturnType<typeof setInterval> | null = null;

/** Start the sweep. Idempotent, so a reconnect does not stack timers. */
export function startExpirySweep(): void {
  if (sweepTimer !== null) return;
  sweepTimer = setInterval(() => sweepExpired(), SWEEP_INTERVAL_MS);
}
