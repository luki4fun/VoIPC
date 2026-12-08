// The cameras' page state (1.17): what the backend reported of our own camera and of whose camera is
// on in our voice room, what this host and this device allow (support, the data saver), and the
// actions behind the camera button and its preview. The backend's events fill it
// (events/camera.ts); which tiles ask for a camera is camera-watch.ts; where tiles go,
// camera-stage-rules.ts; the browser's backend half, web/backend/camera.ts and camera-view.ts.

import { invoke } from "@tauri-apps/api/core";
import { derived, get, writable, type Readable } from "svelte/store";
import { scoped } from "./scoped.js";
import { voice, voiceChannel, voiceServer } from "./channels.js";
import { voiceListenOnly } from "./channel-ui.js";
import { voiceRestriction } from "./restrictions.js";
import { olderRelay } from "./relay.js";
import { userId } from "./connection.js";
import { addNotification } from "./notifications.js";
import { isWeb } from "./platform.js";
import { setNativeCameraCanvas } from "../native-camera-view.js";
import {
  NO_CAMERA_SUPPORT,
  cameraButton,
  camerasMarked,
  cameraErrorWords,
  cameraSupportOf,
  camerasShown,
  type CameraButtonState,
  type CameraSupport,
} from "../camera-stage-rules.js";

/** Our own camera as its connection reports it (`camera-own`). */
export interface OwnCamera {
  /** The device is open: the preview shows, or the camera is on. */
  preview: boolean;
  /** Turned on: the room is told and may watch. */
  on: boolean;
  viewers: number;
  /** The face ladder's level (camera-rules.ts); `paused` past its last rung. */
  level: number;
  /** "Paused: weak link": the link has no room for it now. */
  paused: boolean;
}

const OFF: OwnCamera = { preview: false, on: false, viewers: 0, level: 0, paused: false };

/** Our own camera per server (only the one carrying voice has one); gone with its connection. */
export const ownCameraOf = scoped<OwnCamera>(() => OFF);
/** Our own camera, on the server that carries the call. */
export const ownCamera: Readable<OwnCamera> = ownCameraOf.at(voiceServer);

/** Our camera's own picture on the desktop app, a JPEG data URL (`camera-own-picture`), for the
 *  preview and our tile while the device is open; the browser shows its stream instead and
 *  never sets it. */
export const ownCameraPictureOf = scoped<string | null>(() => null);
export const ownCameraPicture: Readable<string | null> = ownCameraPictureOf.at(voiceServer);

/** Whose camera is on in our voice room on that server, ours included (`camera-started`). */
export const camerasOnOf = scoped<ReadonlySet<number>>(() => new Set());
/** Whose camera is on in the call. */
export const camerasOn: Readable<ReadonlySet<number>> = camerasOnOf.at(voiceServer);

/** Per camera in the call, how many canvases it drew its first picture on (`camera-frame`): a
 *  tile shows its canvas over the avatar once this passes what it was when the tile handed its
 *  canvas over. */
export const cameraFramesOf = scoped<ReadonlyMap<number, number>>(() => new Map());
export const cameraFrames: Readable<ReadonlyMap<number, number>> = cameraFramesOf.at(voiceServer);

/** A server that carries no camera at all (a 1.16 relay's refusal): the button goes there, for
 *  this connection (a reconnect may find the relay updated). */
export const noCamerasOf = scoped<boolean>(() => false);

/** What this host can do with a camera (`camera_support`). The desktop app sends and views
 *  cameras; the Android app only views them (no camera button there). */
export const cameraSupport = writable<CameraSupport>(NO_CAMERA_SUPPORT);
if (typeof window !== "undefined") {
  invoke("camera_support")
    .then((v) => cameraSupport.set(cameraSupportOf(v)))
    .catch(() => {});
}

// ── The data saver ─────────────────────────────────────────────────────────

const INCOMING_KEY = "voipc.camerasIncoming";

function storedIncoming(): boolean {
  if (typeof localStorage === "undefined") return true;
  try {
    return localStorage.getItem(INCOMING_KEY) !== "off";
  } catch {
    return true;
  }
}

/** This device shows other people's cameras (Settings: the data saver turns it off). Remembered on
 *  this device only. */
export const incomingCameras = writable<boolean>(storedIncoming());
incomingCameras.subscribe((on) => {
  if (typeof localStorage === "undefined") return;
  try {
    if (on) localStorage.removeItem(INCOMING_KEY);
    else localStorage.setItem(INCOMING_KEY, "off");
  } catch {
    // None here, or full: it is only a preference
  }
});

// ── What the page shows ────────────────────────────────────────────────────

/** Whose tile shows a camera now (camera-stage-rules.ts camerasShown). */
export const camerasShownNow: Readable<Set<number>> = derived(
  [camerasOn, userId.at(voiceServer), ownCamera, incomingCameras, cameraSupport],
  ([$on, $me, $own, $incoming, $support]) =>
    camerasShown({ on: $on, own: $me, ownOn: $own.on, incoming: $incoming, canView: $support.view }),
);

/** Whose camera mark shows in the call (camera-stage-rules.ts camerasMarked): ours is this
 *  device's own camera, never the relay's word. */
export const camerasMarkedNow: Readable<Set<number>> = derived(
  [camerasOn, userId.at(voiceServer), ownCamera],
  ([$on, $me, $own]) => camerasMarked($on, $me, $own.on),
);

/** The camera button in the voice bar (camera-stage-rules.ts cameraButton). */
export const cameraButtonState: Readable<CameraButtonState> = derived(
  [voice, voiceChannel, voiceListenOnly, voiceRestriction, olderRelay.at(voiceServer), noCamerasOf.at(voiceServer), cameraSupport, ownCamera],
  ([$voice, $channel, $listenOnly, $restriction, $older, $none, $support, $own]) =>
    cameraButton({
      inVoice: $voice !== null,
      canSend: $support.send,
      relayProtocol: $older?.protocol ?? null,
      noCameras: $none,
      channelCameras: $channel?.cameras,
      listenOnly: !!$channel && $listenOnly.has($channel.channel_id),
      voiceHeld: !!$restriction?.voice,
      active: $own.on || $own.preview,
    }),
);

// ── Our own camera ─────────────────────────────────────────────────────────

/** The preview dialog is open (CameraPreview.svelte). */
export const cameraPreviewOpen = writable(false);
/** Why the preview could not open or the camera not turn on, in plain words; null when fine. */
export const cameraPreviewError = writable<string | null>(null);

const DEVICE_KEY = "voipc.cameraDevice";

/** The camera this device picked last, or null for the browser's choice. */
export function rememberedCameraDevice(): string | null {
  if (typeof localStorage === "undefined") return null;
  try {
    return localStorage.getItem(DEVICE_KEY);
  } catch {
    return null;
  }
}

function rememberCameraDevice(id: string | null): void {
  if (typeof localStorage === "undefined") return;
  try {
    if (id) localStorage.setItem(DEVICE_KEY, id);
    else localStorage.removeItem(DEVICE_KEY);
  } catch {
    // Only a preference
  }
}

export interface CameraDevice {
  deviceId: string;
  label: string;
}

export async function cameraDevices(): Promise<CameraDevice[]> {
  try {
    return await invoke<CameraDevice[]>("camera_devices");
  } catch {
    return [];
  }
}

/** The camera button: opens the preview (privacy rule 2: nothing goes out yet). */
export function openCameraPreview(): void {
  cameraPreviewError.set(null);
  cameraPreviewOpen.set(true);
}

/** Opens `deviceId` (null: the browser's choice) in the preview; the device is chosen here. */
export async function showCameraDevice(deviceId: string | null): Promise<boolean> {
  cameraPreviewError.set(null);
  try {
    await invoke("open_camera_preview", { deviceId });
    rememberCameraDevice(deviceId);
    return true;
  } catch (e) {
    cameraPreviewError.set(cameraErrorWords(e));
    return false;
  }
}

/** "Turn on": the room is told; frames go once someone watches. */
export async function turnCameraOn(): Promise<boolean> {
  cameraPreviewError.set(null);
  try {
    await invoke("start_camera");
    cameraPreviewOpen.set(false);
    return true;
  } catch (e) {
    cameraPreviewError.set(cameraErrorWords(e));
    return false;
  }
}

/** The preview closed without turning on: the device closes. A camera already on stays on. */
export function closeCameraPreview(): void {
  cameraPreviewOpen.set(false);
  cameraPreviewError.set(null);
  if (get(ownCamera).on) return;
  invoke("close_camera_preview").catch(() => {});
}

/** Off: the device closes and the room is told. */
export async function turnCameraOff(): Promise<void> {
  try {
    await invoke("stop_camera");
  } catch (e) {
    addNotification(`Could not turn the camera off: ${cameraErrorWords(e)}`, "error");
  }
}

/**
 * Our camera's own picture, for the preview and our tile: the browser's stream over the bridge
 * the web backend keeps (components never import src/web); the desktop app's is
 * `ownCameraPicture`. Not reactive: read it again when `ownCamera` changes.
 */
export function ownCameraStream(): MediaStream | null {
  if (typeof window === "undefined") return null;
  const bridge = (window as unknown as { __voipc_web?: { cameraStream?: () => MediaStream | null } }).__voipc_web;
  return bridge?.cameraStream?.() ?? null;
}

/** Hands a tile's canvas to the backend, which draws that person's camera on it (null: gone):
 *  the browser's over its bridge, the apps' through native-camera-view.ts. */
export function setCameraCanvas(user: number, canvas: HTMLCanvasElement | null): void {
  if (typeof window === "undefined") return;
  if (!isWeb) {
    // Told as the browser's `camera-frame` is, for the call's server
    const server = get(voiceServer);
    setNativeCameraCanvas(server, user, canvas, () => {
      if (server !== null) cameraDrew(server, user);
    });
    return;
  }
  const bridge = (window as unknown as {
    __voipc_web?: { setCameraCanvas?: (u: number, c: HTMLCanvasElement | null) => void };
  }).__voipc_web;
  bridge?.setCameraCanvas?.(user, canvas);
}

// ── What the backend says ──────────────────────────────────────────────────

/** A camera came on in our voice room on `server`. */
export function cameraStarted(server: string, user: number): void {
  camerasOnOf.of(server).update((s) => (s.has(user) ? s : new Set([...s, user])));
}

/** A camera's first picture on a tile's canvas. */
export function cameraDrew(server: string, user: number): void {
  cameraFramesOf.of(server).update((m) => new Map(m).set(user, (m.get(user) ?? 0) + 1));
}

/** A camera went off in our voice room on `server`. */
export function cameraStopped(server: string, user: number): void {
  camerasOnOf.of(server).update((s) => {
    if (!s.has(user)) return s;
    const next = new Set(s);
    next.delete(user);
    return next;
  });
}

// Another room or no call: every camera we knew was the old room's (the relay tells the new room's
// again, after the move), and a preview open for the old room goes, its device closed by the
// backend on the move (cam-a review F10: it stayed open without a picture)
let seat: string | null = null;
voice.subscribe((v) => {
  const now = v ? `${v.server}\u0000${v.channelId}` : null;
  if (now === seat) return;
  const was = seat;
  seat = now;
  if (was === null) return;
  if (get(cameraPreviewOpen)) closeCameraPreview();
  // Peeked first: a server already forgotten (closed, cut) gets no entry back
  const server = was.split("\u0000")[0];
  if (get(camerasOnOf.peek(server)).size > 0) camerasOnOf.of(server).set(new Set());
});
