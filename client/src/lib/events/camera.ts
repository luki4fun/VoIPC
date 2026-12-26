// Cameras as the backend reports them (1.17): our own camera's state, whose camera came on or went
// off in our room, and refusals and errors in plain words.

import { get } from "svelte/store";
import { inVoice } from "../stores/channels.js";
import { addNotification } from "../stores/notifications.js";
import { fromServer } from "../connect.js";
import { users } from "../stores/users.js";
import { shortName } from "../username.js";
import { startCameraPull } from "../native-camera-view.js";
import type { ShareCodec } from "../video-sink.js";
import {
  cameraDrew,
  cameraStarted,
  cameraStopped,
  noCamerasOf,
  ownCameraPictureOf,
  setOwnCamera,
  type OwnCamera,
} from "../stores/camera.js";
import { setCameraStalled } from "../stores/camera-stall.js";
import { facingOf } from "../camera-stage-rules.js";

/** What each of this area's server events does, by name (`listenTable`). */
export const cameraListeners = {
  // Our own camera: its device, on or off, its viewers and whether the link paused it
  "camera-own": (server: string, data: OwnCamera) => {
    setOwnCamera(server, {
      preview: data.preview === true,
      on: data.on === true,
      viewers: Number(data.viewers) || 0,
      level: Number(data.level) || 0,
      paused: data.paused === true,
      facing: facingOf(data.facing),
    });
  },
  // Our own picture in the app (our tile), none once the device closed
  "camera-own-picture": (server: string, data: { url: string | null }) => {
    ownCameraPictureOf.of(server).set(typeof data.url === "string" ? data.url : null);
  },
  // Cameras ride on the voice connection: only the call's room has them
  "camera-started": (server: string, data: { user_id: number }) => {
    if (inVoice(server)) cameraStarted(server, data.user_id);
  },
  "camera-stopped": (server: string, data: { user_id: number }) => {
    if (inVoice(server)) cameraStopped(server, data.user_id);
  },
  // The Android app's WebView decodes this tile itself: its frames are pulled under `gen`
  "camera-pull": (server: string, data: { user_id: number; gen: number; codec: ShareCodec }) => {
    if (inVoice(server)) startCameraPull(data.user_id, data.gen, data.codec);
  },
  // A camera's first picture on a tile's canvas: the tile shows it from now on
  "camera-frame": (server: string, data: { user_id: number }) => {
    if (inVoice(server)) cameraDrew(server, data.user_id);
  },
  // A camera we watch sends nothing any more, or does again
  "camera-stalled": (server: string, data: { user_id: number; stalled: boolean }) =>
    setCameraStalled(server, data.user_id, data.stalled === true),
  // Never on, or no longer (the backend closed the device): said in a toast
  "camera-refused": (server: string, data: { reason: string; no_cameras: boolean }) => {
    if (data.no_cameras) noCamerasOf.of(server).set(true);
    addNotification(`${fromServer(server)}${data.reason}`, "info");
  },
  // The device went away, an encoder failed, or a camera we watch cannot be drawn here
  "camera-error": (server: string, data: { reason: string; user_id?: number }) => {
    if (data.user_id === undefined) {
      addNotification(`${fromServer(server)}${data.reason}`, "error");
      return;
    }
    const who = get(users.peek(server)).find((u) => u.user_id === data.user_id)?.username;
    addNotification(`${fromServer(server)}${who ? `${shortName(who)}'s camera: ` : ""}${data.reason}`, "info");
  },
};
