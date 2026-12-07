// Whether this page is on a screen (1.17): the page shown by its host (`visibilityState`) and, in
// the desktop app, its window neither minimized nor in the tray, which the backend says
// (`window-shown`, main_window.rs): WebView2 keeps such a window's page "visible". In the browser
// and on Android nothing says the latter, and the page's own visibility is the whole answer.

import type { Event } from "@tauri-apps/api/event";
import { derived, readable, writable, type Readable } from "svelte/store";

/** The desktop app's window on screen, as the backend last said; true where nothing says. */
const windowShown = writable(true);

function visibleNow(): boolean {
  return typeof document === "undefined" || document.visibilityState !== "hidden";
}

/** The page's own visibility, followed while anyone listens. */
const pageVisible = readable(visibleNow(), (set) => {
  if (typeof document === "undefined") return;
  const follow = () => set(visibleNow());
  document.addEventListener("visibilitychange", follow);
  follow();
  return () => document.removeEventListener("visibilitychange", follow);
});

/** Whether this page is on a screen: shown, and its desktop window neither minimized nor in the
 *  tray. The camera tiles watch nothing while it is false (camera-watch.ts). */
export const pageShown: Readable<boolean> = derived([pageVisible, windowShown], ([visible, window]) => visible && window);

/** The backend's word on the desktop window (`listenAppTable`). */
export const pageShownAppListeners = {
  "window-shown": (event: Event<{ shown: boolean }>) => windowShown.set(event.payload.shown === true),
};
