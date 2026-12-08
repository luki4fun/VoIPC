// The app's own voice devices and its global push-to-talk keys.

import type { Event } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { isTransmitting } from "../stores/connection.js";
import { addNotification } from "../stores/notifications.js";
import { voiceRestriction } from "../stores/restrictions.js";
import { stopTransmit } from "../stores/voice.js";

/** The background-keys warning is sticky; one is enough per run. */
let keysToastShown = false;

/** The app-wide events of this area, by name (`listenAppTable`). */
export const voiceAppListeners = {
  "audio-device-error": (event: Event<{ error: string; retrying?: boolean }>) => {
    addNotification(
      `Audio device error: ${event.payload.error}${event.payload.retrying ? " — retrying…" : ""}`,
      "error",
    );
  },
  "audio-device-restored": () => {
    addNotification("Audio device restored", "info");
  },
  // Push-to-talk that only works while the window is focused is the kind of
  // thing you find out about in a call. Sticky, because it is the setting
  // they have to change, and it is said once per run.
  "global-keys-unavailable": (event: Event<{ reason: string }>) => {
    if (keysToastShown) return;
    keysToastShown = true;
    addNotification(`Push-to-talk outside the window: ${event.payload.reason}`, "warning", 0);
  },
  // Global PTT shortcut events from Rust backend
  "ptt-global-pressed": () => {
    isTransmitting.set(true);
    // The hotkey opens the capture in Rust and only then says so
    if (get(voiceRestriction)?.voice) void stopTransmit();
  },
  "ptt-global-released": () => {
    isTransmitting.set(false);
  },
};
