// Web replacement for @tauri-apps/plugin-notification over the browser
// Notification API.

export interface Options {
  title: string;
  body?: string;
  icon?: string;
  /** Goes back to `onAction` with a click. */
  id?: number;
  extra?: Record<string, unknown>;
}

const supported = typeof Notification !== "undefined";

export async function isPermissionGranted(): Promise<boolean> {
  return supported && Notification.permission === "granted";
}

export async function requestPermission(): Promise<NotificationPermission> {
  if (!supported) return "denied";
  return Notification.requestPermission();
}

type Heard = (event: { actionId: string; inputValue: null; notification: Options }) => void;
const listeners = new Set<Heard>();
/** What is still shown, by its id: closed when its conversation is read. */
const shown = new Map<number, Notification>();

export function sendNotification(options: Options | string): void {
  if (!supported || Notification.permission !== "granted") return;
  const sent = typeof options === "string" ? { title: options } : options;
  const { title, body, icon, id } = sent;
  try {
    const n = new Notification(title, { body, icon });
    if (id !== undefined) {
      shown.get(id)?.close();
      shown.set(id, n);
      n.onclose = () => {
        if (shown.get(id) === n) shown.delete(id);
      };
    }
    n.onclick = () => {
      window.focus();
      n.close();
      for (const heard of listeners) heard({ actionId: "tap", inputValue: null, notification: sent });
    };
  } catch (e) {
    console.warn("notification failed:", e);
  }
}

export async function onAction(cb: Heard): Promise<{ unregister: () => Promise<void> }> {
  listeners.add(cb);
  return { unregister: async () => void listeners.delete(cb) };
}

export async function removeActive(notifications: { id: number }[]): Promise<void> {
  for (const { id } of notifications) shown.get(id)?.close();
}
