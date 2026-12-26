// Screen shares as the backend reports them: who shares, who watches, frames and errors.

import type { Event } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { inVoice } from "../stores/channels.js";
import { users } from "../stores/users.js";
import { addNotification } from "../stores/notifications.js";
import { shareEndedLine } from "../share-ended.js";
import { fromServer } from "../connect.js";
import { shareChannelHistory } from "../stores/settings.js";
import { patchRosters } from "../stores/rosters.js";
import {
  addScreenShare,
  removeScreenShare,
  watchingUserId,
  isSharingScreen,
  viewerCount,
  pickerSwitchMode,
  screenAudioEnabled,
  currentFrame,
  previewFrame,
  poppedOut,
} from "../stores/screenshare.js";
import { givePausedUp, shareIsBack, sharePaused } from "../stores/share-away.js";
import { watchAnswered } from "../stores/user-menu.js";
import { frameArrived } from "../view-timing.js";
import { viewStats, type ViewFigures } from "../share-view-stats.js";
import { POPOUT_VIEW_EVENT, popoutDrew } from "../stores/share-stats.js";
import { POPOUT_TOO_LARGE_EVENT, startPull, stopPull } from "../native-view.js";
import type { ShareCodec } from "../video-sink.js";
import type { SharedFrame } from "../view-tally.js";

/** A watched share whose picture is larger than VoIPC shows ends, in words: this window's pull
 *  found it, or the pop-out's, which tells this window (`POPOUT_TOO_LARGE_EVENT`). */
function shareTooLarge(): void {
  invoke("stop_watching_screen_share").catch(() => {});
  watchingUserId.set(null);
  currentFrame.set(null);
  addNotification("Screen share ended: its picture is larger than VoIPC shows", "info");
}

/** Our own share ended, not by our Stop. An open "Switch source" picker has nothing left to
 *  switch: it starts a share now. */
function ownShareEnded(): void {
  isSharingScreen.set(false);
  viewerCount.set(0);
  pickerSwitchMode.set(false);
}

/** What a relay before 1.18.0-rc.3 answers to a stop of what had already ended (a watch, or our
 *  share behind a room move), as an error: no word about the share we have now. */
const STOP_OF_NOTHING = /^(not watching any screen share|screen share not found|not screen sharing)$/;

/** How a relay before protocol 25 refuses a watch of a share that just ended: as an error, with no
 *  `watch-refused`. About that share, never ours. */
const WATCH_REFUSED_OLD = "user is not screen sharing";

/** What each of this area's server events does, by name (`listenTable`). */
export const shareListeners = {
  // Screen share events. Shares ride on the voice connection; another
  // server's flags still mark its member rows.
  "screenshare-started": (server: string, data: { user_id: number; username: string; resolution: number }) => {
    if (inVoice(server)) addScreenShare(data);
    // Update user list to reflect screen sharing status
    users.of(server).update((u) =>
      u.map((user) =>
        user.user_id === data.user_id ? { ...user, is_screen_sharing: true } : user,
      ),
    );
    patchRosters(server, data.user_id, { is_screen_sharing: true });
  },
  "screenshare-stopped": (server: string, data: { user_id: number }) => {
    // Update user list
    users.of(server).update((u) =>
      u.map((user) =>
        user.user_id === data.user_id ? { ...user, is_screen_sharing: false } : user,
      ),
    );
    patchRosters(server, data.user_id, { is_screen_sharing: false });
    if (!inVoice(server)) return;
    removeScreenShare(data.user_id);
    // If we were watching this user, clear viewer state
    if (get(watchingUserId) === data.user_id) {
      watchingUserId.set(null);
      currentFrame.set(null);
    }
  },
  "watching-screenshare": (
    server: string,
    data: { sharer_user_id: number; codec: ShareCodec; view?: string; gen?: number; same_clock?: boolean },
  ) => {
    if (!inVoice(server)) return;
    watchAnswered(data.sharer_user_id);
    shareIsBack();
    watchingUserId.set(data.sharer_user_id);
    currentFrame.set(null);
    // What this watch's stats show starts here (share-view-stats.ts)
    viewStats.start();
    // The app hands this share to the WebView's own decoder (native-view.ts), in the window that
    // draws it: the pop-out, while one is open, takes it over itself (`takeShareView`)
    if (data.view === "webview" && data.gen && !get(poppedOut)) {
      startPull(data.gen, data.codec, {
        first: () => currentFrame.set("canvas"),
        tooLarge: shareTooLarge,
      }, { sharer: data.sharer_user_id, sameClock: data.same_clock === true });
    } else {
      stopPull();
    }
  },
  "stopped-watching-screenshare": (server: string, data: { reason: string }) => {
    if (!inVoice(server)) return;
    stopPull();
    // The stop of a pause: the watch is not over (stores/share-away.ts)
    if (data.reason === "requested" && sharePaused()) return;
    watchAnswered();
    watchingUserId.set(null);
    currentFrame.set(null);
    // In words, not the relay's code (W-3); none for a watch we ended ourselves
    const line = shareEndedLine(data.reason);
    if (line) addNotification(line, "info");
  },
  "viewer-count-changed": (server: string, data: { viewer_count: number }) => {
    if (!inVoice(server)) return;
    // Capture follows this (captureWanted, above)
    viewerCount.set(data.viewer_count);
  },
  // A watch the relay would not start (protocol 25): about that share, never ours
  "watch-refused": (server: string, data: { sharer_user_id: number; reason: string }) => {
    watchAnswered(data.sharer_user_id);
    // One we paused, asked for on the way back: nothing plays in its place
    if (sharePaused() && get(watchingUserId) === data.sharer_user_id) givePausedUp();
    addNotification(`${fromServer(server)}${data.reason}`, "error");
  },
  "screenshare-error": (server: string, data: { reason: string }) => {
    if (STOP_OF_NOTHING.test(data.reason)) return;
    addNotification(`${fromServer(server)}Screen share error: ${data.reason}`, "error");
    if (data.reason === WATCH_REFUSED_OLD) return watchAnswered();
    // A share we watch that this device cannot decode comes the same way
    // (the browser's and the desktop's decoders say "cannot decode"), and
    // is no reason to end a share of our own (B1-N1)
    const watchedOne = get(watchingUserId) !== null && /cannot decode/i.test(data.reason);
    // The server refused or ended our share (a channel can switch sharing
    // off under us): it ends here whole, capture and all, with nothing to
    // tell the server, unless it still holds one of ours whose stop it
    // dropped. What we watch goes on.
    if (inVoice(server) && get(isSharingScreen) && !watchedOne) {
      ownShareEnded();
      const tell = data.reason === "already screen sharing";
      invoke("stop_screen_share", { tell }).catch(() => {});
    }
  },
  // What we shared and watched ended with the room we left (a move, a kick)
  "screen-share-force-stopped": (server: string) => {
    if (!inVoice(server)) return;
    stopPull();
    watchAnswered();
    ownShareEnded();
    watchingUserId.set(null);
    currentFrame.set(null);
    invoke("stop_screen_capture").catch(() => {});
  },
};

/** The app-wide events of this area, by name (`listenAppTable`). */
export const shareAppListeners = {
  // Another tab of this browser moved the switch
  "share-switch": (event: Event<boolean>) => shareChannelHistory.set(event.payload),
  // Our share's sound did not start or stopped, and counts as off now: its picture goes on. The
  // note button tries it again, or on Windows says that only a new share does.
  "share-sound-failed": (event: Event<{ reason: string }>) => {
    console.warn("share sound:", event.payload.reason);
    screenAudioEnabled.set(false);
    addNotification("Your share goes out without its sound.", "warning", 0);
  },
  "screenshare-frame": (event: Event<SharedFrame | string>) => {
    viewStats.cameShown(event.payload);
    currentFrame.set(frameArrived(event.payload));
  },
  // What the share's pop-out drew (stores/share-stats.ts `tellMainWindow`), for this window's stats
  [POPOUT_VIEW_EVENT]: (event: Event<ViewFigures>) => popoutDrew(event.payload),
  // The pop-out's pull ended the share as too large to show (native-view.ts): said here
  [POPOUT_TOO_LARGE_EVENT]: () => shareTooLarge(),
  // What our own share sends, for the preview (native only)
  "screenshare-preview": (event: Event<string>) => {
    if (get(isSharingScreen)) previewFrame.set(event.payload);
  },
  // Our capture ended by itself (the shared window closed, the desktop's or the browser's own
  // "stop sharing"), or it failed (`reason`; screenshare/mod.rs): end the share as Stop does,
  // and say why
  "screenshare-source-ended": (event: Event<{ reason?: string } | null>) => {
    if (!get(isSharingScreen)) return;
    ownShareEnded();
    invoke("stop_screen_share").catch(() => {});
    const why =
      event.payload?.reason ??
      "the system stopped capturing it (the shared window closed, or sharing was stopped outside VoIPC)";
    addNotification(`Your screen share ended: ${why}`, "info");
  },
};
