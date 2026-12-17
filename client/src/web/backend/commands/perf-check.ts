// The performance check (1.17): the browser's answers to the desktop's perf_check.rs commands.
// Each entry mirrors the Tauri command of the same name.

import { perfCheck } from "../perf-check";
import { fail, optStr } from "./args";
import type { Handler } from "./args";

/** A device id from the browser's list, or null for its choice. */
function deviceId(v: unknown): string | null {
  const id = optStr(v, "deviceId");
  if (id !== null && id.length > 512) fail("invalid deviceId");
  return id || null;
}

export const perfCheckCommands: Record<string, Handler> = {
  perf_check_encode: () => perfCheck.encode(),
  perf_check_play: () => perfCheck.play(),
  perf_check_tiles: ({ count }) => {
    if (typeof count !== "number" || !Number.isInteger(count) || count < 0) fail("invalid count");
    return perfCheck.tilesNow(count as number);
  },
  perf_check_status: () => perfCheck.status(),
  perf_check_stop: () => perfCheck.stop(),
  perf_check_webcam: ({ deviceId: id }) => perfCheck.webcam(deviceId(id)),
};
