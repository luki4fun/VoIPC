// Keeps the screen on while somebody's share or camera is on it: a canvas, unlike a playing
// `<video>`, does not, and the display went dark in the middle of the stream. The one owner of
// the page's screen lock; whoever shows a picture holds it (`$effect(() => keepAwake())`).

import { derived, writable } from "svelte/store";

import { pageShown } from "./page-shown.js";

/** How many pictures want the screen on. */
const holders = writable(0);

/** Hold the screen on until the returned function is called. */
export function keepAwake(): () => void {
  let held = true;
  holders.update((n) => n + 1);
  return () => {
    if (!held) return;
    held = false;
    holders.update((n) => n - 1);
  };
}

let wanted = false;
let lock: WakeLockSentinel | null = null;

/** The Android app's window does it (MainActivity.kt `setKeepScreenOn`): its WebView has no lock
 *  of its own to rely on. Whether there is such a window. */
function androidWindow(on: boolean): boolean {
  const bridge = (globalThis as { __VoIPC?: { setKeepScreenOn?: (on: boolean) => void } }).__VoIPC;
  if (!bridge?.setKeepScreenOn) return false;
  bridge.setKeepScreenOn(on);
  return true;
}

async function follow(on: boolean): Promise<void> {
  wanted = on;
  if (androidWindow(on)) return;
  if (!on) {
    const was = lock;
    lock = null;
    await was?.release().catch(() => {});
    return;
  }
  try {
    // The browser takes a lock back itself when the page is hidden; shown again, a new one is asked
    const got = await navigator.wakeLock?.request("screen");
    if (!got) return;
    if (!wanted || (lock && !lock.released)) await got.release();
    else lock = got;
  } catch (e) {
    // Refused (power saving) or not known here: the screen follows the system's own timer
    console.info("the screen is not kept on:", e);
  }
}

derived([holders, pageShown], ([$holders, $shown]) => $holders > 0 && $shown).subscribe((on) => {
  if (on !== wanted) void follow(on);
});
