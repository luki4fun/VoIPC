// The page's conditions the sessions follow: mobile data, whether it is shown, its leaving, and
// the one clock keyholders upload by.

import { ReadyClock } from "./live";
import { sessions } from "./sessions";

/** How often a keyholder's waiting upload looks at its transport (live.ts `DRAIN_POLL_MS`). */
const GK_UPLOAD_LOOK_MS = 5;
// The page going (a reload, a closed tab) or hidden: each account's counters that moved go to
// this browser's store now, not at a timer the page may not live to see (dive 1 F1)
function gkMirrorsNow(): void {
  for (const s of sessions.values()) s.gk.mirrorSave();
}
globalThis.addEventListener?.("pagehide", gkMirrorsNow);
globalThis.document?.addEventListener("visibilitychange", () => {
  if (globalThis.document?.visibilityState === "hidden") gkMirrorsNow();
});
/** The page's one clock for keyholders' uploads, a worker's: a hidden tab clamps its own
 *  timers to a second or more, and a voice keyholder keeps its duty there (plan 3g). */
let uploadTicks: Worker | undefined;
export const uploadClock = new ReadyClock((tick) => {
  uploadTicks ??= new Worker(new URL("./worklets/tick-worker.js", import.meta.url), { type: "module" });
  uploadTicks.onmessage = tick;
  uploadTicks.postMessage({ type: "start", intervalMs: GK_UPLOAD_LOOK_MS });
  return () => uploadTicks?.postMessage({ type: "stop" });
});
/** On mobile data, as the front end last said. */
export let metered = false;

/** On mobile data or not: a large key job asks first, and fewer sessions open at once. */
export function setMetered(on: boolean): void {
  metered = on;
  for (const s of sessions.values()) s.signal.liveSetMetered(on);
}

/** Whether the page is shown. */
export function pageVisible(): boolean {
  return globalThis.document?.visibilityState !== "hidden";
}

/** The page shown or hidden, a call begun or ended: every connection's offer to hold text
 *  keys follows (plan 3g, choice 31). */
export function gkPageState(): void {
  for (const s of sessions.values()) s.gk.pageState();
}
globalThis.document?.addEventListener("visibilitychange", gkPageState);
