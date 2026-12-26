// The share we watch while a phone's page is on no screen (the app in the background, the screen
// locked, another tab): after 20 s its video stops coming, which nobody sees and which costs
// mobile data, battery and the sharer's encoder. `watchingUserId` stays, so the call view keeps
// its layout, and with the page back the share is asked for again. One whose sound plays goes on:
// somebody may be listening. The call's end, a cut or another room end the watch itself
// (stores/voice.ts, events/roster.ts), so a page the Android app only wakes to reconnect asks for
// nothing. The backends know of no pause: to them it is a stop, and later a watch.

import { invoke } from "@tauri-apps/api/core";
import { derived, get, writable, type Unsubscriber } from "svelte/store";
import { pageShown } from "./page-shown.js";
import { isMobile } from "./platform.js";
import { currentFrame, screenAudioReceiving, watchingUserId } from "./screenshare.js";

const AWAY_MS = 20_000;

/** The sharer whose video we stopped, until the relay answers the watch asked for on the way
 *  back; null with none. */
const paused = writable<number | null>(null);

/** Whether the share watched is one we paused: the relay's answer to that stop ends no watch. */
export const sharePaused = (): boolean => get(paused) !== null;

/** The relay started a watch: nothing is paused (events/share.ts). */
export function shareIsBack(): void {
  paused.set(null);
}

/** The watch is over here, its place in the call view with it. */
export function givePausedUp(): void {
  watchingUserId.set(null);
  currentFrame.set(null);
}

function pause(sharer: number): void {
  paused.set(sharer);
  // Its last picture would be an old one on the way back
  currentFrame.set(null);
  invoke("stop_watching_screen_share").catch(() => {});
}

export function followShareAway(): Unsubscriber {
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** Asked for again since the page is back. */
  let asked = false;

  return derived([pageShown, watchingUserId, screenAudioReceiving, paused], (v) => v).subscribe(
    ([shown, watching, sound, held]) => {
      // It ended meanwhile: the share, the call or its connection, or our own Stop
      if (held !== null && held !== watching) return paused.set(null);
      const unseen = !shown && watching !== null && held === null && !sound;
      if (!unseen && timer !== null) {
        clearTimeout(timer);
        timer = null;
      } else if (unseen) {
        timer ??= setTimeout(() => {
          timer = null;
          pause(watching);
        }, AWAY_MS);
      }
      if (!shown || held === null) asked = false;
      else if (!asked) {
        asked = true;
        invoke("watch_screen_share", { sharerUserId: held }).catch(givePausedUp);
      }
    },
  );
}

if (get(isMobile)) followShareAway();
