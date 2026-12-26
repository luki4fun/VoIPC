// What the page says of media that does not open on this device (the backends'
// `key_health.rs` / `key-health.ts`): the tile's mark, the share viewer's words, and the one
// line about the call. Pure: who, by name, in; words out.

import { listNames } from "./gk-rules.ts";

/** What the app is doing about it, and what the person can do if that does not help. Which
 *  side fell out of step cannot be told from here (a key for their epoch or seat is missing
 *  either way), so the words blame neither and the way out names both. */
const DOING = "VoIPC is asking for the room's keys again. If this stays, leave the call and join it again, or ask them to.";

/** The mark on a tile whose sound and picture do not open here. */
export const UNREADABLE_MARK = "Their sound and picture do not open with the room's keys this device holds";

/** The share viewer's words while the watched share does not open here. */
export const UNREADABLE_SHARE = `This stream does not open with the room's keys this device holds yet. ${DOING}`;

/**
 * The one line about the call while media of `names` does not open (each as shown in the call;
 * `unnamed`: how many more the page has no name for). Null with nobody.
 */
export function unreadableLine(names: readonly string[], unnamed = 0): string | null {
  const who = listNames(names, unnamed) ?? (unnamed > 0 ? (unnamed === 1 ? "someone in the call" : `${unnamed} people in the call`) : null);
  if (who === null) return null;
  return `You cannot hear or see ${who} yet: what they send does not open with the room's keys this device holds. ${DOING}`;
}
