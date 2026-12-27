// What the phone does for the Android app's own camera, through its shell (MainActivity.kt): the
// permission, asked on the first use, and how far the screen is turned, which the backend stands
// the pictures upright by (camera_capture/android.rs). Nothing here on any other host.

import { invoke } from "@tauri-apps/api/core";
import { isAndroidApp } from "./stores/platform.js";

interface Shell {
  askCamera?: () => void;
  openAppSettings?: () => void;
}

const shell = (): Shell | undefined => (globalThis as { __VoIPC?: Shell }).__VoIPC;

/** Android asks no more: only its own settings allow the camera now. */
export class CameraBlocked extends Error {}
/** The person said no, or closed the question: the next press asks again. */
export class CameraRefused extends Error {}

let asking: Promise<void> | null = null;

/** Resolves once the camera may be used, after the system asked where it had to; rejects in the
 *  person's words when it was refused. */
export function cameraAllowed(): Promise<void> {
  const phone = shell();
  if (!phone?.askCamera) return Promise.resolve();
  asking ??= new Promise<void>((resolve, reject) => {
    (globalThis as { __voipc_camera_answer?: (a: string) => void }).__voipc_camera_answer = (answer) => {
      asking = null;
      if (answer === "yes") resolve();
      else if (answer === "never") {
        reject(new CameraBlocked("Android is blocking the camera. Allow it for VoIPC in the phone's settings."));
      } else reject(new CameraRefused("VoIPC may not use the camera until you allow it."));
    };
    phone.askCamera!();
  });
  return asking;
}

/** VoIPC's own page in the phone's settings, where a blocked permission is given back. */
export function openAppSettings(): void {
  shell()?.openAppSettings?.();
}

if (isAndroidApp && typeof screen !== "undefined") {
  const tell = () => void invoke("set_screen_turn", { degrees: screen.orientation?.angle ?? 0 }).catch(() => {});
  screen.orientation?.addEventListener("change", tell);
  tell();
}
