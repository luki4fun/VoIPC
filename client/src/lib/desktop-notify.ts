// System notifications while the app's window is out of sight, at most one every two seconds
// (the newest of the rest follows when they are over), and what a click on one does.

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import { type NotePlace, noteId } from "./notify-rules.js";
import { pageInFront } from "./stores/page-shown.js";
import { isAndroidApp, isWeb } from "./stores/platform.js";
import { isSharingScreen } from "./stores/screenshare.js";

// OS notification when the window is not focused (DMs and pokes)
// At most one system notification every two seconds: a peer's DMs or
// pokes at the relay's full rate would otherwise stack dozens a second on
// the desktop. The unread counts still say what arrived.
let lastNotifyAt = -Infinity;
const GAP_MS = 2000;

/** The newest one the two seconds held back, until they are over. */
let waiting: { place?: NotePlace; timer: ReturnType<typeof setTimeout> } | null = null;

function dropWaiting() {
  if (waiting) clearTimeout(waiting.timer);
  waiting = null;
}

/** The notifications shown and not yet taken away, by their conversation's id. */
const shown = new Set<number>();

/** `place`: the conversation it is about, which a click opens; none for word about a connection. */
export async function notifyUnfocused(title: string, body: string, place?: NotePlace) {
  if (get(pageInFront)) return;
  if (!isWeb && !isAndroidApp) void flashWindow();
  const left = lastNotifyAt + GAP_MS - performance.now();
  dropWaiting();
  if (left > 0) {
    const timer = setTimeout(() => {
      waiting = null;
      // Read since, or being read
      if (!get(pageInFront)) void show(title, body, place);
    }, left);
    waiting = { place, timer };
    return;
  }
  await show(title, body, place);
}

async function show(title: string, body: string, place?: NotePlace) {
  lastNotifyAt = performance.now();
  // It would show over what is being shared: not who wrote, nor what
  if (place && get(isSharingScreen)) [title, body] = ["VoIPC", "New message"];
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
    if (!granted) return;
    const about = place ? { id: noteId(place), extra: { ...place } } : {};
    notif.sendNotification({ title: esc(title), body: esc(body), ...about });
    if (place) shown.add(noteId(place));
  } catch (e) {
    console.error("Desktop notification failed:", e);
  }
}

/** The taskbar entry asks for a look. From the page, which knows who is blocked. */
async function flashWindow() {
  try {
    const { getCurrentWindow, UserAttentionType } = await import("@tauri-apps/api/window");
    await getCurrentWindow().requestUserAttention(UserAttentionType.Informational);
  } catch (e) {
    console.warn("the window could not ask for attention:", e);
  }
}

/** A click on a notification, from now on, brings the window back and hands its conversation to
 *  `open`. Asked for at start: one shown before that reports no click. */
export async function onNotificationClick(open: (place: NotePlace) => void): Promise<void> {
  try {
    const { onAction } = await import("@tauri-apps/plugin-notification");
    await onAction((event) => {
      // Android opens the app by itself, and the browser's shim its tab
      if (!isWeb && !isAndroidApp) void invoke("raise_main_window").catch(() => {});
      const place = event.notification?.extra as Partial<NotePlace> | undefined;
      if (place?.server && place.kind && place.name) open(place as NotePlace);
    });
  } catch (e) {
    console.warn("clicks on notifications are not heard:", e);
  }
}

/** That conversation was read: its notification goes (Windows keeps it, it takes none back). */
export async function withdrawNotification(place: NotePlace): Promise<void> {
  const id = noteId(place);
  if (waiting?.place && noteId(waiting.place) === id) dropWaiting();
  if (!shown.delete(id)) return;
  try {
    const { removeActive } = await import("@tauri-apps/plugin-notification");
    await removeActive([{ id }]);
  } catch (e) {
    console.warn("a notification could not be taken away:", e);
  }
}
