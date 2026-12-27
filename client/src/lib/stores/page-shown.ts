// Whether this page is on a screen (1.17): the page shown by its host (`visibilityState`) and, in
// the desktop app, its window neither minimized nor in the tray, which the backend says
// (`window-shown`, main_window.rs): WebView2 keeps such a window's page "visible". In the browser
// and on Android nothing says the latter, and the page's own visibility is the whole answer.
// `pageInFront` is the narrower one: the person has it in front of them, so what arrives in the
// open conversation is read (chat-arrival.ts, chat.ts) and needs no notification.

import type { Event } from "@tauri-apps/api/event";
import { derived, readable, writable, type Readable } from "svelte/store";
import { pageInView } from "../notify-rules.js";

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

/** The app's own window has the focus (Tauri tells the desktop and the phone; a browser has none):
 *  under Android's shade the page goes on saying it is shown and focused. */
const windowFocused = writable(true);

export function setWindowFocused(focused: boolean): void {
  windowFocused.set(focused);
}

const inViewNow = () => typeof window === "undefined" || pageInView(document);

/** The page's own word: shown, and focused. */
const pageLooked = readable(inViewNow(), (set) => {
  if (typeof window === "undefined") return;
  const follow = () => set(inViewNow());
  document.addEventListener("visibilitychange", follow);
  window.addEventListener("focus", follow);
  window.addEventListener("blur", follow);
  follow();
  return () => {
    document.removeEventListener("visibilitychange", follow);
    window.removeEventListener("focus", follow);
    window.removeEventListener("blur", follow);
  };
});

/** Whether the person has this page in front of them: on a screen, and the window they are in.
 *  True where there is no page (a test). */
export const pageInFront: Readable<boolean> = derived(
  [pageLooked, windowShown, windowFocused],
  ([looked, shown, focused]) => looked && shown && focused,
);

/** The backend's word on the desktop window (`listenAppTable`). */
export const pageShownAppListeners = {
  "window-shown": (event: Event<{ shown: boolean }>) => windowShown.set(event.payload.shown === true),
};
