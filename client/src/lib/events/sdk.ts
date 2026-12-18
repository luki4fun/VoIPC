// The game SDK: what a game placing people says, and its talk button.

import type { Event } from "@tauri-apps/api/event";
import { transmitHeldByGame } from "../stores/connection.js";
import { addNotification } from "../stores/notifications.js";
import { audibleIds, drivenBy, positions, selectedUserId, syncing } from "../stores/room.js";

/** game/resource/channel of the last "a game is placing people" toast, so a
 *  bridge that reconnects every two seconds cannot paper the screen. */
let lastSdkToast: string | null = null;

/** The same for "a game could not place you", which a mod retries. */
let lastSdkRefusal: string | null = null;

/** The app-wide events of this area, by name (`listenAppTable`). */
export const sdkAppListeners = {
  // A game took over the positions (or gave them back): the room shows
  // them but stops accepting drags, and our own sharing is off — the
  // backend already cleared it when the game said hello.
  "sdk-status": (event: Event<{
    connected?: boolean;
    game?: string;
    resource?: string;
    channel?: string;
    beacon?: boolean;
    transmit?: boolean;
    refused?: string;
  }>) => {
      const { connected, game, resource, channel, beacon, transmit, refused } = event.payload;
      // The game is told only "wrong_server", whatever the cause, so the
      // player is the one who learns which (once per cause, not per retry).
      if (refused) {
        const key = `${game}/${resource}/${refused}`;
        if (key !== lastSdkRefusal) {
          lastSdkRefusal = key;
          const who = resource ? `${game} (${resource})` : game || "A game";
          addNotification(`${who} could not place you: ${refused}`, "warning");
        }
        return;
      }
      if (connected === undefined) return; // a listener-status update
      drivenBy.set(connected ? game || "a game" : null);
      if (!connected) {
        audibleIds.set(null);
        return;
      }
      syncing.set(false);
      positions.set(new Map());
      selectedUserId.set(null);
      // Say it out loud, once per game and channel. A game placing people
      // also moves the user into the channel it named, and until now the
      // only sign of either was a line in a settings panel nobody has
      // open. The strings are capped and stripped backend-side.
      const key = `${game}/${resource}/${channel}/${beacon}/${transmit}`;
      if (key !== lastSdkToast) {
        lastSdkToast = key;
        const who = resource ? `${game} (${resource})` : game || "A game";
        const where = channel ? ` in #${channel}` : "";
        // …and what it is allowed to do *to* them, not just for them. A
        // switch ticked once months ago is not consent anybody remembers
        // giving, so it is named every time a game takes over.
        const also = [
          beacon ? "broadcasting your position to the channel" : null,
          transmit ? "allowed to press your push-to-talk" : null,
        ].filter(Boolean);
        const tail = also.length ? `, and is ${also.join(" and ")}` : "";
        addNotification(`${who} is placing people for you${where}${tail}`, "info");
      }
    },
  // Who the game currently lets us hear. Everyone else is greyed out in
  // the member list and the mixer: leaving somebody out is how a game
  // culls by distance, and also how one would silence a person.
  "sdk-audible": (event: Event<{ ids: number[] | null }>) => {
    // null is "nobody is culling any more" — the game let go — and is a
    // different thing from an empty list, which is a game saying nobody
    // is in earshot.
    audibleIds.set(event.payload.ids ? new Set(event.payload.ids) : null);
  },
  // A game pressing push-to-talk for us, so the voice bar can say so
  "sdk-transmit": (event: Event<{ held: boolean }>) => {
    transmitHeldByGame.set(event.payload.held);
  },
};
