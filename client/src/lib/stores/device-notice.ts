// The one toast of a microphone or speaker that does not work: said once, replaced when the
// reason changes, taken away when the device works again.

import { deviceWords, type DeviceTrouble } from "../device-notice-rules.js";
import { addNotification, removeNotification } from "./notifications.js";

type Device = DeviceTrouble["device"];

/** What was said of each device last, whether or not the person closed the toast since. */
const said = new Map<Device, { id: number; text: string; fallback: boolean }>();

/**
 * Say it, once: a retry that fails the same way says nothing new. `tryAgain` is the button of a
 * microphone the system refused, which nothing opens again by itself.
 */
export function deviceFailed(trouble: DeviceTrouble, pushToTalk: boolean, tryAgain: () => void): void {
  const { text, refused } = deviceWords(trouble, pushToTalk);
  if (text !== trouble.error) console.warn(`${trouble.device}: ${trouble.error}`);
  if (said.get(trouble.device)?.text === text) return;
  forgetDevice(trouble.device);
  const action = refused && !pushToTalk ? { label: "Try again", run: tryAgain } : undefined;
  const id = addNotification(text, "warning", 0, action);
  said.set(trouble.device, { id, text, fallback: !!trouble.fallback });
}

/** The device works again (the backend says so). */
export function deviceBack(device: Device): void {
  if (!forgetDevice(device)) return;
  addNotification(device === "mic" ? "Your microphone is back." : "Your sound is back.", "info");
}

/** It opened: only what stands in for another device is still news. */
export function deviceOpened(device: Device): void {
  if (!said.get(device)?.fallback) forgetDevice(device);
}

/** Its trouble is over or nobody's concern any more. Whether there was any. */
export function forgetDevice(device: Device): boolean {
  const was = said.get(device);
  if (!was) return false;
  removeNotification(was.id);
  return said.delete(device);
}
