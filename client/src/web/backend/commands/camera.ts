// Cameras (1.17): our own (the devices, its preview, turning it on and off) and the ones we
// watch. Each entry mirrors the Tauri command of the same name.

import { Camera } from "../camera";
import { fail, ids, voice } from "./args";
import type { Handler } from "./args";

/** A device id from the list `camera_devices` gave, or null for the browser's choice. */
function deviceId(v: unknown): string | null {
  if (v === null || v === undefined || v === "") return null;
  if (typeof v !== "string" || v.length > 256) fail("invalid deviceId");
  return v;
}

export const cameraCommands: Record<string, Handler> = {
  // What this host can do: the page shows the camera button and draws cameras by it
  camera_support: () => Camera.support(),
  camera_devices: () => Camera.devices(),
  // The preview: the device opens, nothing goes out (privacy rule 2)
  open_camera_preview: ({ deviceId: id }) => voice().camera.openPreview(deviceId(id)),
  close_camera_preview: () => voice().camera.closePreview(),
  // "Turn on": the room is told, frames go once someone watches
  start_camera: () => voice().camera.turnOn(),
  stop_camera: () => voice().camera.stop(),
  // The tiles on screen, in order: the cameras among them are watched (at most nine)
  watch_cameras: ({ userIds }) => voice().cameras.watch(ids(userIds, "userIds")),
  get_camera_stats: () => {
    const s = voice();
    return { own: s.camera.getStats(), watched: s.cameras.getStats(), on: s.cameras.camerasOn() };
  },
};
