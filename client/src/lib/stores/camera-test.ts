// The camera test in Settings (1.18): one in the backend (camera_test.rs, and the browser's
// web/backend/camera-test.ts), so one writer here, as the microphone test's (mic-test.ts). It
// opens the camera picked on this device (stores/camera.ts openPickedCamera) in or out of a call,
// shows its picture on this page only, and ends when Settings stops it, when its device stops
// (`camera-test-error`), or when the call's camera takes the device.

import { get, writable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isWeb } from "./platform.js";
import { openPickedCamera, ownCamera } from "./camera.js";
import { CameraBlocked } from "../android-camera.js";
import { cameraErrorWords, facingOf } from "../camera-stage-rules.js";

/** The test's device is open. */
export const cameraTesting = writable(false);
/** The test is opening its device. */
export const cameraTestOpening = writable(false);
/** Its camera looks away from the person (a phone's back camera): its picture is no mirror. */
export const cameraTestAway = writable(false);
/** Its picture in the app, a JPEG data URL (`camera-test-picture`); the browser shows
 *  its stream instead (`cameraTestStream`). */
export const cameraTestPicture = writable<string | null>(null);
/** Why the last test did not open or ended early, in plain words. */
export const cameraTestError = writable<string | null>(null);
/** Only the phone's settings allow the camera now: a button beside the error goes there. */
export const cameraTestBlocked = writable(false);

let unlisten: Array<() => void> = [];
/** Bumped by every start and stop: a start they overtook says nothing. */
let gen = 0;

/** Starts the test on the camera picked here, or opens it again on a newly picked one. */
export async function startCameraTest(): Promise<void> {
  const mine = ++gen;
  cameraTestError.set(null);
  cameraTestBlocked.set(false);
  cameraTestOpening.set(true);
  try {
    if (unlisten.length === 0) {
      const mineOnly = [
        await listen<{ url: string | null }>("camera-test-picture", (e) => cameraTestPicture.set(e.payload.url ?? null)),
        await listen<{ reason: string }>("camera-test-error", (e) => {
          cameraTestError.set(e.payload.reason);
          void stopCameraTest();
        }),
      ];
      // Stopped meanwhile, its close already sent: an open now would leave the camera on with no
      // button to end it
      if (mine !== gen) {
        for (const u of mineOnly) u();
        return;
      }
      unlisten = mineOnly;
    }
    const facing = await openPickedCamera("open_camera_test", () => mine !== gen);
    if (mine === gen) {
      cameraTestAway.set(facingOf(facing) === "environment");
      cameraTesting.set(true);
    }
  } catch (e) {
    if (mine !== gen) return;
    cameraTestError.set(cameraErrorWords(e, isWeb));
    cameraTestBlocked.set(e instanceof CameraBlocked);
    await stopCameraTest();
  } finally {
    if (mine === gen) cameraTestOpening.set(false);
  }
}

/** Ends the test: its device closes. Its last error stays said. */
export async function stopCameraTest(): Promise<void> {
  gen++;
  cameraTesting.set(false);
  cameraTestOpening.set(false);
  cameraTestPicture.set(null);
  for (const u of unlisten.splice(0)) u();
  await invoke("close_camera_test").catch(() => {});
}

/** The test's picture in the browser: its stream over the bridge the web backend keeps
 *  (components never import src/web). Not reactive: read it again when `cameraTesting` changes. */
export function cameraTestStream(): MediaStream | null {
  if (typeof window === "undefined") return null;
  const bridge = (window as unknown as { __voipc_web?: { cameraTestStream?: () => MediaStream | null } }).__voipc_web;
  return bridge?.cameraTestStream?.() ?? null;
}

// The call's camera takes the device (both backends close the test first): the test is over
ownCamera.subscribe((own) => {
  if (own.preview && (get(cameraTesting) || get(cameraTestOpening))) {
    gen++;
    cameraTesting.set(false);
    cameraTestOpening.set(false);
    cameraTestPicture.set(null);
    for (const u of unlisten.splice(0)) u();
  }
});
