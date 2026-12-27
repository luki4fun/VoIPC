// A phone's own camera while the app, or the page in its browser, is on no screen: off, its device
// closed and the room told, for Android gives no camera to an app in the background (its browser
// tells the page nothing, and the others kept looking at a frozen face), and nobody films from a
// pocket. Back on the screen, in the same call, it comes on again; after a cut it stays off, and
// the reconnect says so. The screen stays on while it films, and a camera test in Settings ends.

import { derived, get, type Unsubscriber } from "svelte/store";
import type { Facing } from "../camera-stage-rules.js";
import { cameraButtonState, cameraHeldAway, cameraWanted, ownCamera, turnCameraOff, turnCameraOn } from "./camera.js";
import { cameraTesting, stopCameraTest } from "./camera-test.js";
import { voice } from "./channels.js";
import { keepAwake } from "./keep-awake.js";
import { addNotification } from "./notifications.js";
import { pageShown } from "./page-shown.js";
import { isMobile } from "./platform.js";

const seat = () => {
  const v = get(voice);
  return v ? `${v.server}\u0000${v.channelId}` : null;
};

export function followAway(): Unsubscriber {
  /** The camera that was on as the app left the screen. */
  let was: { seat: string | null; facing: Facing | null } | null = null;
  let letSleep: (() => void) | null = null;

  const note = (now: typeof was) => {
    was = now;
    cameraHeldAway.set(now !== null);
  };

  return derived([pageShown, ownCamera, voice, cameraTesting], (v) => v).subscribe(([shown, own, , testing]) => {
    if (own.on) letSleep ??= keepAwake();
    else {
      letSleep?.();
      letSleep = null;
    }
    if (was && was.seat !== seat()) note(null);
    if (!shown) {
      // One that is still opening too, once it is open: the permission's own dialog hides the page
      if (testing) void stopCameraTest();
      if (own.on && !was && cameraWanted()) {
        note({ seat: seat(), facing: own.facing });
        void turnCameraOff();
      }
      return;
    }
    if (!was) return;
    const { facing } = was;
    note(null);
    // Silenced here, or the room's cameras switched off meanwhile: the device stays closed
    const button = get(cameraButtonState);
    if (!button.shown) return;
    if (button.off) {
      addNotification(button.off, "info");
      return;
    }
    void turnCameraOn(facing).then((on) => {
      if (on) addNotification("Your camera is on again.", "info");
    });
  });
}

if (get(isMobile)) followAway();
