// The app's own voice devices and its global push-to-talk keys.

import type { Event } from "@tauri-apps/api/event";
import { get } from "svelte/store";
import { isTransmitting } from "../stores/connection.js";
import type { DeviceTrouble } from "../device-notice-rules.js";
import { deviceBack } from "../stores/device-notice.js";
import { keysDoNotWork } from "../stores/global-keys.js";
import { micFailed, micOpened } from "../stores/mic-failed.js";
import { voiceRestriction } from "../stores/restrictions.js";
import { deviceTrouble, stopTransmit } from "../stores/voice.js";

/** The app-wide events of this area, by name (`listenAppTable`). */
export const voiceAppListeners = {
  "audio-device-error": (event: Event<DeviceTrouble>) => deviceTrouble(event.payload),
  "audio-device-restored": (event: Event<Pick<DeviceTrouble, "device">>) => {
    if (event.payload.device === "mic") micFailed.set(null);
    deviceBack(event.payload.device);
  },
  // Push-to-talk that only works while the window is focused is the kind of
  // thing you find out about in a call. Sticky, because it is the setting
  // they have to change, and it is said once per run.
  "global-keys-unavailable": (event: Event<{ reason: string }>) => keysDoNotWork(event.payload.reason),
  // Global PTT shortcut events from Rust backend
  "ptt-global-pressed": () => {
    isTransmitting.set(true);
    // As a press in the window does (stores/voice.ts)
    micOpened();
    // The hotkey opens the capture in Rust and only then says so
    if (get(voiceRestriction)?.voice) void stopTransmit();
  },
  "ptt-global-released": () => {
    isTransmitting.set(false);
  },
};
