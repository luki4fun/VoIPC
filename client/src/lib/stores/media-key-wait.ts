// The "waiting for the channel's key" warning: one at a time, about the call's server.

import { addNotification, removeNotification } from "./notifications.js";

/** The "waiting for the channel's key" warning, and the server it is about. */
let mediaKeyToast: { server: string; id: number } | null = null;

/** The call waits for its channel's key: said once, until it comes. */
export function showMediaKeyWait(server: string): void {
  if (mediaKeyToast === null) {
    mediaKeyToast = {
      server,
      id: addNotification(
        "Waiting for the channel's encryption key — voice and screen share are held back until a member sends it",
        "error",
        0,
      ),
    };
  }
}

/** The warning about `server` goes: its key came, or its session ended. */
export function dropMediaKeyWait(server: string): void {
  if (mediaKeyToast?.server === server) {
    removeNotification(mediaKeyToast.id);
    mediaKeyToast = null;
  }
}

// The warning is about the call, and the call can move without either event
// above ever arriving: to another server, or out of voice. Wherever it went,
// the old server's missing key is not what the user is waiting on any more.
/** The call is on `at` now (null: in no call): a warning about another server goes. */
export function dropMediaKeyWaitElsewhere(at: string | null): void {
  if (mediaKeyToast && mediaKeyToast.server !== at) {
    removeNotification(mediaKeyToast.id);
    mediaKeyToast = null;
  }
}
