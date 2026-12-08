// Notification sounds: synthesised cues (no file access in the browser).
// Each entry mirrors the Tauri command of the same name.

import { getConfig, updateConfig } from "../config";
import { playCue } from "../sounds";
import type { SoundSettings } from "../../../lib/stores/settings";
import { fail, str } from "./args";
import type { Handler } from "./args";

export const soundsCommands: Record<string, Handler> = {
  play_notification_sound: ({ name }) => playCue(str(name, "name"), getConfig().sounds),
  // The settings panel passes the event name where the desktop passes a file path
  preview_sound: ({ path }) => playCue(str(path, "path"), null),
  browse_sound_file: () => null,
  set_sound_settings: ({ settings }) => {
    if (!settings || typeof settings !== "object") fail("invalid settings");
    updateConfig((c) => {
      c.sounds = settings as SoundSettings;
    });
  },
};
