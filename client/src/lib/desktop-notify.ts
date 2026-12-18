// System notifications while the app's window is out of sight, at most one every two seconds.

import { pageInView } from "./notify-rules.js";
import { isWeb } from "./stores/platform.js";

// OS notification when the window is not focused (DMs and pokes)
// At most one system notification every two seconds: a peer's DMs or
// pokes at the relay's full rate would otherwise stack dozens a second on
// the desktop. The unread counts still say what arrived.
let lastNotifyAt = -Infinity;

/** The app's own window has focus: on Android the shade pulled over the app takes it while
 *  the page goes on saying it is shown and focused (rc.2 device run, pass 3). */
let windowFocused = true;

export async function notifyUnfocused(title: string, body: string) {
  if (pageInView(document, windowFocused)) return;
  const now = performance.now();
  if (now - lastNotifyAt < 2000) return;
  lastNotifyAt = now;
  try {
    const notif = await import("@tauri-apps/plugin-notification");
    let granted = await notif.isPermissionGranted();
    // A browser grants it only from a click: Settings asks (H5-13)
    if (!granted && !isWeb) {
      granted = (await notif.requestPermission()) === "granted";
    }
    // Freedesktop daemons render the body as markup; peers must not be
    // able to inject links or styling into a system notification. Nothing
    // else does, and there "<3" would arrive as "&lt;3".
    const markup = !isWeb && /Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent);
    const esc = (s: string) =>
      markup ? s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;") : s;
    if (granted) notif.sendNotification({ title: esc(title), body: esc(body) });
  } catch (e) {
    console.error("Desktop notification failed:", e);
  }
}

/** The window gained or lost focus (Tauri tells the desktop and the phone; a browser has none). */
export function setWindowFocused(focused: boolean): void {
  windowFocused = focused;
}
