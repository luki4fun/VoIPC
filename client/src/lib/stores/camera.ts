// The cameras' page state (1.17): what the backend reported of our own camera and of whose camera is
// on in our voice room, what this host and this device allow (support, the data saver), and the
// actions behind the camera button and its device menu. The backend's events fill it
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
import { isMobile, isWeb } from "./platform.js";
import { pageShown } from "./page-shown.js";
import { setNativeCameraCanvas } from "../native-camera-view.js";
import { CAMERA_LEVELS, cameraTop } from "../camera-rules.js";
import { CameraBlocked, CameraRefused, cameraAllowed, openAppSettings } from "../android-camera.js";
import {
  NO_CAMERA_SUPPORT,
  cameraButton,
  camerasMarked,
  cameraDeviceGone,
  cameraErrorWords,
  cameraSupportOf,
  camerasShown,
  type CameraButtonState,
  type CameraSupport,
  type Facing,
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
  /** Which way it looks, where the host knows (a phone's). */
  facing: Facing | null;
}

const OFF: OwnCamera = { preview: false, on: false, viewers: 0, level: 0, paused: false, facing: null };

/** How many cameras this device has, counted whenever one opens. */
const cameraCount = writable(0);

/** Our own camera per server (only the one carrying voice has one); gone with its connection. */
export const ownCameraOf = scoped<OwnCamera>(() => OFF);
/** When our own camera last went off, per server. */
const wentOff = new Map<string, number>();

/** What the connection says of our own camera now. */
export function setOwnCamera(server: string, state: OwnCamera): void {
  const own = ownCameraOf.of(server);
  if (get(own).on && !state.on) wentOff.set(server, Date.now());
  if (state.facing && !get(own).preview) void cameraDevices().then((d) => cameraCount.set(d.length));
  own.set(state);
}

/** Our camera is off only while the Android app is on no screen, and comes back with it
 *  (camera-away.ts). */
export const cameraHeldAway = writable(false);

/** Whether our camera was on as this connection dropped, for the person: a relay that says goodbye
 *  has it closed just before the drop is told, and one held off comes back after no cut. */
export function cameraOnAtDrop(server: string): boolean {
  return get(ownCameraOf.peek(server)).on || get(cameraHeldAway) || Date.now() - (wentOff.get(server) ?? -Infinity) < 1000;
}

/** Our own camera, on the server that carries the call. */
export const ownCamera: Readable<OwnCamera> = ownCameraOf.at(voiceServer);

/** Our camera is on and can turn round: a phone's, which has another one (a laptop's built-in
 *  camera can say which way it looks too). */
export const cameraFlips: Readable<boolean> = derived(
  [ownCamera, cameraCount, isMobile],
  ([$own, $count, $mobile]) => $mobile && $own.on && $own.facing !== null && $count > 1,
);

/** Our camera's own picture in the app, a JPEG data URL (`camera-own-picture`), for our
 *  tile while the device is open; the browser shows its stream instead and never sets it. */
export const ownCameraPictureOf = scoped<string | null>(() => null);
export const ownCameraPicture: Readable<string | null> = ownCameraPictureOf.at(voiceServer);

/** How many places on the page draw our own picture now (our tile, the camera's settings). */
const ownPictureDrawn = writable(0);
/** One of them, on a page that is on a screen: only then does the desktop app make the picture. */
const ownPictureShown = derived([ownPictureDrawn, pageShown], ([$drawn, $shown]) => $drawn > 0 && $shown);
/** What the backend was told; it makes the picture until it is told anything. */
let ownPictureTold: boolean | null = null;
let ownPictureTelling = false;

/** Told once the page has settled: one place giving way to another says nothing. */
function tellOwnPicture(): void {
  if (ownPictureTelling) return;
  ownPictureTelling = true;
  queueMicrotask(() => {
    ownPictureTelling = false;
    const on = get(ownPictureShown);
    if (on === ownPictureTold) return;
    ownPictureTold = on;
    invoke("set_own_picture_shown", { on }).catch(() => (ownPictureTold = null));
  });
}

let ownPictureFollowed = false;
/** Our own picture is drawn here from now on: the returned function says it is not any more. */
export function ownPictureOnScreen(): () => void {
  ownPictureDrawn.update((n) => n + 1);
  // From the first place that draws it on: a window that never does has nothing to say. The
  // browser shows its stream, which costs nothing unseen
  if (!isWeb && !ownPictureFollowed) {
    ownPictureFollowed = true;
    ownPictureShown.subscribe(tellOwnPicture);
  }
  return () => ownPictureDrawn.update((n) => n - 1);
}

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

/** What this host can do with a camera (`camera_support`): no camera button where none can open. */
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

/** The camera button was clicked and the camera is opening: a click now cancels it. */
export const cameraOpening = writable(false);

const DEVICE_KEY = "voipc.cameraDevice";

/** The camera this device picked last, or null for the system's choice. */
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

const QUALITY_KEY = "voipc.cameraQuality";

function storedQuality(): number {
  let kept: string | null = null;
  try {
    if (typeof localStorage !== "undefined") kept = localStorage.getItem(QUALITY_KEY);
  } catch {
    // None here: the default
  }
  return CAMERA_LEVELS[cameraTop(Number(kept))].height;
}

/** The quality our camera opens at, by its picture's height (camera-rules.ts CAMERA_CHOICES).
 *  Remembered on this device only. */
export const cameraQuality = writable<number>(storedQuality());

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

/**
 * Opens the camera picked on this device, at the quality picked, with `command` (the call's
 * `open_camera_preview`, or the Settings test's `open_camera_test`); one that is gone gives way to the system's choice, and stays
 * picked for when it is back. `facing` asks for a camera that looks that way, the picked one if it
 * does; a phone with none picked starts with its front one, and asks for its permission first.
 * `stale`: the caller gave up meanwhile (nothing opens then).
 */
export async function openPickedCamera(
  command: string,
  stale: () => boolean,
  facing: Facing | null = null,
): Promise<unknown> {
  await cameraAllowed();
  if (stale()) return;
  const wanted = rememberedCameraDevice();
  const looks = facing ?? (wanted === null && get(isMobile) ? "user" : null);
  if (looks) return openCamera(command, { deviceId: wanted, facing: looks });
  try {
    return await openCamera(command, { deviceId: wanted });
  } catch (e) {
    if (wanted === null || !cameraDeviceGone(e) || stale()) throw e;
    return openCamera(command, { deviceId: null });
  }
}

/** Which camera: this one, or the system's choice, where it is asked for one that looks `facing`. */
type Which = { deviceId: string | null; facing?: Facing };

/** What the call's camera was opened with last: what is on, while it is on. */
let opened: (Which & { resolution: number }) | null = null;

/** Opens `which` at the quality picked. */
async function openCamera(command: string, which: Which): Promise<unknown> {
  const asked = { ...which, resolution: get(cameraQuality) };
  const answer = await invoke(command, asked);
  if (command === "open_camera_preview") opened = asked;
  return answer;
}

/** Counts what is done to the camera: an opening overtaken (turned off, cancelled, or the seat
 *  changed) says nothing. */
let turn = 0;
/** The person wants it on. The backend's `on` stays true until a device turned off has closed. */
let wanted = false;

export const cameraWanted = (): boolean => wanted;

function noLongerWanted(): void {
  turn++;
  wanted = false;
  cameraOpening.set(false);
}

/** The person turned our camera on: the layout shows our own tile (privacy rule 3). An event, so a
 *  counter; a camera that comes back by itself moves nothing on the screen. */
export const showOwnCameraRequested = writable(0);

/**
 * The camera button, off (as Discord's): the camera this device picked opens and goes on at once,
 * and our tile shows it. One that is gone gives way to the system's choice, which is not
 * remembered over it. A refusal is said in a toast and the device closes (privacy rules 1 and 3:
 * only a click opens it, and it is closed whenever it is not on). `facing`: the one that looks that
 * way, for a camera that was on a moment ago (camera-away.ts).
 */
export async function turnCameraOn(facing: Facing | null = null): Promise<boolean> {
  if (get(cameraOpening)) return false;
  const mine = ++turn;
  wanted = true;
  cameraOpening.set(true);
  try {
    await openPickedCamera("open_camera_preview", () => mine !== turn, facing);
    if (mine !== turn) return false;
    await invoke("start_camera");
    // Another quality picked while it opened
    if (mine === turn && opened?.resolution !== get(cameraQuality)) await switchCamera(null);
    return mine === turn;
  } catch (e) {
    if (mine !== turn) return false;
    wanted = false;
    invoke("close_camera_preview").catch(() => {});
    if (e instanceof CameraRefused) {
      addNotification("Your camera stays off. Press the camera button again to allow it.", "info");
      return false;
    }
    addNotification(
      `Could not turn the camera on: ${cameraErrorWords(e, isWeb)}`,
      "error",
      undefined,
      e instanceof CameraBlocked ? { label: "Open settings", run: openAppSettings } : undefined,
    );
    return false;
  } finally {
    if (mine === turn) cameraOpening.set(false);
  }
}

/** The button clicked again while the camera opens: it does not go on, and its device closes. */
export function cancelCameraOn(): void {
  if (!get(cameraOpening)) return;
  noLongerWanted();
  invoke("stop_camera").catch(() => {});
}

/** A camera picked in the device menu (null: the system's choice): remembered on this device,
 *  and while the camera is on, its picture switches to it at once. */
export async function pickCameraDevice(deviceId: string | null): Promise<void> {
  rememberCameraDevice(deviceId);
  if (get(ownCamera).on) await switchCamera({ deviceId });
}

/** A quality picked: remembered on this device, and while the camera is on, the same camera opens
 *  again at it. */
export async function pickCameraQuality(resolution: number): Promise<void> {
  rememberCameraQuality(resolution);
  if (get(ownCamera).on) await switchCamera(null);
}

function rememberCameraQuality(resolution: number): void {
  cameraQuality.set(resolution);
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(QUALITY_KEY, String(resolution));
  } catch {
    // Only a preference
  }
}

/** The switch to make next: the camera to take (null: the one that is on, again), and the turn it
 *  was asked in. */
let next: { to: Which | null; turn: number } | null = null;
let switching = false;

/** Another camera, or the one that is on (null) at another quality, takes its place. One opens at a
 *  time, then only the last one asked for: two at once are in each other's way (one camera sends
 *  one size). */
async function switchCamera(to: Which | null): Promise<void> {
  next = { to: to ?? next?.to ?? null, turn };
  if (switching) return;
  switching = true;
  for (let now = takeNext(); now; now = takeNext()) {
    if (now.turn !== turn) continue;
    try {
      await openCamera("open_camera_preview", now.to ?? opened ?? { deviceId: rememberedCameraDevice() });
    } catch (e) {
      // Turned off, the call left, or yet another one picked while this one opened: nothing went wrong
      if (now.turn !== turn || next) continue;
      // The one before goes on, at its quality
      if (opened) rememberCameraQuality(opened.resolution);
      addNotification(`Could not switch the camera: ${cameraErrorWords(e, isWeb)}`, "error");
    }
  }
  switching = false;
}

function takeNext(): typeof next {
  const now = next;
  next = null;
  return now;
}

let flipping = false;

/** Our camera turned round while it is on: the phone's other one takes its place. Not remembered:
 *  a camera turned on again starts with the one picked here. */
export async function flipCamera(): Promise<void> {
  if (flipping) return;
  flipping = true;
  const facing: Facing = get(ownCamera).facing === "environment" ? "user" : "environment";
  await switchCamera({ deviceId: null, facing });
  flipping = false;
}

/** Off: the device closes and the room is told. */
export async function turnCameraOff(): Promise<void> {
  noLongerWanted();
  try {
    await invoke("stop_camera");
  } catch (e) {
    addNotification(`Could not turn the camera off: ${cameraErrorWords(e, isWeb)}`, "error");
  }
}

/**
 * Our camera's own picture, for our tile: the browser's stream over the bridge
 * the web backend keeps (components never import src/web); the app's is
 * `ownCameraPicture`. Not reactive: read it again when `ownCamera` changes.
 */
export function ownCameraStream(): MediaStream | null {
  if (typeof window === "undefined") return null;
  const bridge = (window as unknown as { __voipc_web?: { cameraStream?: () => MediaStream | null } }).__voipc_web;
  return bridge?.cameraStream?.() ?? null;
}

/** The canvas each person's camera is drawn on now: the last one a tile handed over. */
const handed = new Map<number, HTMLCanvasElement>();

/** Hands a tile's canvas to the backend, which draws that person's camera on it: the browser's
 *  over its bridge, the apps' through native-camera-view.ts. One canvas per person: the last one
 *  handed over is drawn on. */
export function setCameraCanvas(user: number, canvas: HTMLCanvasElement): void {
  handed.set(user, canvas);
  tellCanvas(user, canvas);
}

/** A tile's canvas went: the backend stops drawing on it, unless another tile took the person's
 *  camera since (a tile made before the old one was gone), whose canvas stays. */
export function dropCameraCanvas(user: number, canvas: HTMLCanvasElement): void {
  if (handed.get(user) !== canvas) return;
  handed.delete(user);
  tellCanvas(user, null);
}

function tellCanvas(user: number, canvas: HTMLCanvasElement | null): void {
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
// again, after the move), and a camera still opening for the old room is dropped without a word,
// its device closed by the backend on the move (cam-a review F10)
let seat: string | null = null;
voice.subscribe((v) => {
  const now = v ? `${v.server}\u0000${v.channelId}` : null;
  if (now === seat) return;
  const was = seat;
  seat = now;
  if (was === null) return;
  noLongerWanted();
  // Peeked first: a server already forgotten (closed, cut) gets no entry back
  const server = was.split("\u0000")[0];
  if (get(camerasOnOf.peek(server)).size > 0) camerasOnOf.of(server).set(new Set());
});
