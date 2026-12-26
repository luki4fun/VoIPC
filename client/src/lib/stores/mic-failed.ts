// A microphone that should be open and is not (voice activation, always on), and when it is
// tried again. VoiceKeys.svelte does the trying, while its own conditions hold.

import { get, writable } from "svelte/store";

import { failureOf } from "../failure-rules.js";
import { deviceOpened, forgetDevice } from "./device-notice.js";

/** `refused`: the system or the browser said no, which asking again does not change.
 *  `lost`: it was open; the backend opens it again by itself. */
export interface MicFailed {
  why: "refused" | "did_not_open" | "lost";
}

export const micFailed = writable<MicFailed | null>(null);

export const RETRY_MS = 5000;

/** How long until the microphone is opened (again); null: not before the person says so. */
export function micRetryIn(failed: MicFailed | null): number | null {
  if (failed?.why === "refused") return null;
  return failed?.why === "did_not_open" ? RETRY_MS : 0;
}

/** A start failed. A new object each time, so whoever waits for the next try hears of it. */
export function micNotOpened(error: unknown): void {
  const why = failureOf(error).code === "mic_refused" ? "refused" : "did_not_open";
  micFailed.set({ why });
  if (why === "refused") watchPermission();
}

/** The backend lost it in the middle of a call. */
export function micLost(): void {
  micFailed.set({ why: "lost" });
}

/** A start succeeded. A lost microphone is back only when the backend says so. */
export function micOpened(): void {
  if (get(micFailed)?.why === "lost") return;
  micFailed.set(null);
  deviceOpened("mic");
}

/** Start afresh: the person asks for it, picked another device or allowed the microphone, or
 *  the call, the mute or the mode it failed in is over. The next failure is said again. */
export function tryMicAgain(): void {
  micFailed.set(null);
  forgetDevice("mic");
}

/** Another room, or the mute or audio setup it failed before is over: its failure is no longer
 *  what is so. Not a lost one's: the backend goes on with it and has said so once, so nothing
 *  would say it again. That ends with its transmission or its call (voice.ts). */
export function micSeatChanged(): void {
  if (get(micFailed)?.why !== "lost") tryMicAgain();
}

let watching = false;

/** The browser tells when the person allows the microphone after all. */
function watchPermission(): void {
  if (watching || typeof navigator === "undefined" || !navigator.permissions?.query) return;
  watching = true;
  navigator.permissions
    .query({ name: "microphone" as PermissionName })
    .then((status) => {
      status.addEventListener("change", () => {
        if (status.state === "granted" && get(micFailed)?.why === "refused") tryMicAgain();
      });
    })
    // A browser that does not know this permission's name
    .catch(() => {});
}
